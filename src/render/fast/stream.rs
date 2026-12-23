//! Dibujo en flujo: cada bloque aceptado del contenido se rasteriza directamente
//! sobre bandas acumuladoras, sin construir ni unir la escena entera.
//!
//! Cada hilo de bandas conserva el estado de color y el lote pendiente de sus
//! bandas entre bloques, así que la secuencia de pintado por píxel coincide
//! con la de la escena completa. Si algo no encaja, se abandona y el llamador
//! sigue por el camino general.

use super::bbox;
use super::flatten::Region;
use super::font_glyphs::FontStore;
use super::glyphs::GlyphBBoxes;
use super::plan;
use super::rect_stroke::{GridSpill, RectStroke};
use super::subpixel::{self, MIN_OPS, SIMPLE_BAND_HEIGHT, StreamBands};
use super::tiny::invertible;
use crate::content::optional;
use crate::content::parallel::render::{OpenPath, Phase, ScenePool, add_phase, reset_phases};
use crate::content::parallel::{DirectEnd, DirectSource, OutputChunk, Tail};
use crate::document::Document;
use crate::error::Error;
use crate::geom::Rect;
use crate::handoff::Signal;
use crate::image::Image;
use crate::pages::PageInfo;
use crate::pauses::{Point, pause_at};
use crate::scene::{Blend, Op, Paint, PathData, PathId, Scene, VERB_CUBIC, VERB_MOVE};
use crate::view::View;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
mod direct_tests;
#[cfg(test)]
mod embedded_tests;
mod tail;

const WORKER_STACK_SIZE: usize = 64 * 1024 * 1024;
/// Bloques preparados que puede tener en cola cada hilo de bandas.
const QUEUE_PER_WORKER: usize = 4;
/// Lo que gira un hilo de bandas sin trabajo antes de dormir, además de lo
/// que cuesta despertar.
const SPIN: Duration = Duration::ZERO;
/// Puntos como mucho de un relleno dibujado en flujo.
const MAX_FILL_POINTS: usize = 1 << 14;
/// Bloques tras los que se exige un mínimo de operaciones: con pocas, el
/// dibujo por bandas no compensa y conviene volver pronto al camino general.
const EARLY_BLOCKS: usize = 4;
const EARLY_MIN_OPS: usize = 1000;

struct PreparedChunk {
    scene: Option<Scene>,
    pool: ScenePool,
    ops: Vec<Op>,
    boxes: Vec<Region>,
    strokes: Vec<Option<Arc<RectStroke>>>,
    band_offsets: Vec<u32>,
    band_ops: Vec<u32>,
    path_override: Option<(PathId, PathData)>,
}

impl Drop for PreparedChunk {
    fn drop(&mut self) {
        if let Some(scene) = self.scene.take() {
            crate::content::parallel::render::return_scene(&self.pool, scene);
        }
    }
}

struct InboxState {
    queue: VecDeque<Arc<PreparedChunk>>,
    done: bool,
    aborted: bool,
}

struct Inbox {
    state: Mutex<InboxState>,
    /// Para el hilo de bandas: llegó un bloque, o se acabó o se abortó.
    work: Signal,
    /// Para quien reparte: la cola bajó a la mitad, o se abortó.
    space: Signal,
}

impl Inbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(InboxState {
                queue: VecDeque::new(),
                done: false,
                aborted: false,
            }),
            work: Signal::default(),
            space: Signal::default(),
        }
    }
}

fn push_all(inboxes: &[Arc<Inbox>], chunk: &Arc<PreparedChunk>) -> bool {
    for inbox in inboxes {
        pause_at(Point::Publish);
        let mut st = inbox.state.lock().unwrap();
        while st.queue.len() >= QUEUE_PER_WORKER && !st.aborted {
            st = inbox.space.wait(&inbox.state, st, SPIN);
        }
        if st.aborted {
            return false;
        }
        st.queue.push_back(chunk.clone());
        inbox.work.notify_one();
    }
    true
}

/// Si el hilo muere por un pánico, aborta las colas: los demás terminan en
/// vez de esperar un bloque que no llegará.
struct AbortOnPanic<'a>(&'a [Arc<Inbox>]);

impl Drop for AbortOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            abort_all(self.0);
        }
    }
}

fn abort_all(inboxes: &[Arc<Inbox>]) {
    for inbox in inboxes {
        // Se llama también mientras un hilo muere por un pánico: un cerrojo
        // envenenado no puede provocar otro, que abortaría el proceso.
        let mut st = inbox.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.aborted = true;
        inbox.work.notify();
        inbox.space.notify();
    }
}

fn close_all(inboxes: &[Arc<Inbox>]) {
    for inbox in inboxes {
        let mut st = inbox.state.lock().unwrap();
        st.done = true;
        inbox.work.notify();
        inbox.space.notify();
    }
}

fn scene_is_simple(scene: &Scene) -> bool {
    if scene.nodes.len() != 1 || !scene.clips.is_empty() {
        return false;
    }
    let node = &scene.nodes[0];
    if node.group.is_some() || node.bbox.is_some() {
        return false;
    }
    for state in &scene.states {
        if state.clip.is_some()
            || state.blend != Blend::Normal
            || state.fill_alpha != 1.0
            || state.stroke_alpha != 1.0
            || state.soft_mask.is_some()
        {
            return false;
        }
    }
    !scene.paints.iter().any(|p| !matches!(p, Paint::Rgb(_)))
}

fn route_bands(
    boxes: &[Region],
    band_count: usize,
    band_height: usize,
) -> Option<(Vec<u32>, Vec<u32>)> {
    let bh = band_height.max(1);
    let mut counts = vec![0usize; band_count];
    for b in boxes {
        if b.is_empty() {
            continue;
        }
        let b0 = (b.y0.max(0) as usize) / bh;
        let b1 = (((b.y1.max(1) as usize) - 1) / bh).min(band_count - 1);
        if b0 > b1 || b0 >= band_count {
            continue;
        }
        for count in &mut counts[b0..=b1] {
            *count += 1;
        }
    }
    let mut offsets = Vec::with_capacity(band_count + 1);
    let mut total = 0usize;
    offsets.push(0u32);
    for count in counts {
        total = total.checked_add(count)?;
        let total_u32 = u32::try_from(total).ok()?;
        offsets.push(total_u32);
    }
    let mut band_ops = vec![0u32; total];
    let mut cursor: Vec<usize> = offsets[..band_count].iter().map(|&v| v as usize).collect();
    for (i, b) in boxes.iter().enumerate() {
        if b.is_empty() {
            continue;
        }
        let b0 = (b.y0.max(0) as usize) / bh;
        let b1 = (((b.y1.max(1) as usize) - 1) / bh).min(band_count - 1);
        if b0 > b1 || b0 >= band_count {
            continue;
        }
        let index = u32::try_from(i).ok()?;
        for slot in &mut cursor[b0..=b1] {
            band_ops[*slot] = index;
            *slot += 1;
        }
    }
    Some((offsets, band_ops))
}

#[allow(clippy::too_many_arguments)]
fn prepare_chunk(
    scene: Scene,
    ops: Vec<Op>,
    path_override: Option<(PathId, PathData)>,
    glyph_bbox: &GlyphBBoxes,
    view: &View,
    band_count: usize,
    band_height: usize,
    pool: &ScenePool,
    mut prefix: Option<GridSpill>,
    run_boxes: &[Option<Rect>],
) -> Option<PreparedChunk> {
    if !scene_is_simple(&scene) {
        return None;
    }
    debug_assert!(run_boxes.is_empty() || run_boxes.len() == scene.runs.len());
    let ov = path_override.as_ref().map(|(pid, data)| (*pid, data));
    let mut boxes = Vec::with_capacity(ops.len());
    let mut strokes = Vec::with_capacity(ops.len());
    for op in &ops {
        match *op {
            Op::Fill { path, to_node, .. } => {
                if !invertible(&scene.matrices[to_node.index()]) {
                    return None;
                }
                if prefix.is_some() && ov.is_some_and(|(pid, _)| pid == path) {
                    return None;
                }
                let data = match ov {
                    Some((pid, data)) if pid == path => data.path_ref(),
                    _ => scene.paths.get(path)?,
                };
                // Cada banda recorre el trazado entero: un relleno enorme
                // cuesta mucho más aquí que en el camino general.
                if data.segments().next().is_none() || data.point_count() > MAX_FILL_POINTS {
                    return None;
                }
                strokes.push(None);
            }
            Op::Stroke { to_node, .. } => {
                if !invertible(&scene.matrices[to_node.index()]) {
                    return None;
                }
                let layout = BandLayout {
                    height: band_height,
                    count: band_count,
                };
                let (fast, whole_page) =
                    prepare_stroke_any(&scene, op, view, ov, &mut prefix, layout)?;
                strokes.push(fast);
                if whole_page {
                    // Los rectángulos ya leídos no están en el trazado: la
                    // caja es la página entera y cada banda mira los suyos.
                    boxes.push(Region {
                        x0: 0,
                        y0: 0,
                        x1: view.width as i32,
                        y1: view.height as i32,
                    });
                    continue;
                }
            }
            Op::Glyphs { run, .. } => {
                let glyph_run = scene.runs.get(run.index())?;
                if !invertible(&glyph_run.to_node) {
                    return None;
                }
                strokes.push(None);
            }
            _ => return None,
        }
        let measured = bbox::simple_op_box(glyph_bbox, &scene, op, view, ov, run_boxes);
        boxes.push(measured);
    }
    let (band_offsets, band_ops) = route_bands(&boxes, band_count, band_height)?;
    Some(PreparedChunk {
        scene: Some(scene),
        pool: pool.clone(),
        ops,
        boxes,
        strokes,
        band_offsets,
        band_ops,
        path_override,
    })
}

/// Un trazo que no es rejilla se puede dibujar en flujo con el trazador
/// general: su trazado existe, no es tan grande que cada banda pague por
/// recorrerlo entero y no hay rejilla ya leída que dependa de él.
fn general_stroke_fits(
    scene: &Scene,
    path: PathId,
    ov: Option<(PathId, &PathData)>,
    has_spill: bool,
) -> bool {
    if has_spill {
        return false;
    }
    let data = match ov {
        Some((pid, data)) if pid == path => Some(data.path_ref()),
        _ => scene.paths.get(path),
    };
    data.is_some_and(subpixel::general_stroke_fits)
}

/// Plan de un trazo: la rejilla rápida si lo es y, si no, `None` en su sitio
/// (guiones, curvas de verdad, otra matriz): se dibuja con el trazador
/// general en su lugar del orden de pintado. De `prefix` se lleva los
/// rectángulos ya leídos de su trazado, si es el abierto; el trazador general
/// no los ve, así que con alguno pendiente no se usa.
fn prepare_stroke_any(
    scene: &Scene,
    op: &Op,
    view: &View,
    ov: Option<(PathId, &PathData)>,
    prefix: &mut Option<GridSpill>,
    layout: BandLayout,
) -> Option<(Option<Arc<RectStroke>>, bool)> {
    let Op::Stroke { path, .. } = *op else {
        return None;
    };
    let pending = prefix.is_some();
    let spill = match ov {
        Some((pid, _)) if pid == path => prefix.take(),
        _ => None,
    };
    let fast = prepare_stroke(scene, op, view, ov, spill, layout.count, layout.height);
    if let Some((fast, whole_page)) = fast {
        return Some((Some(fast), whole_page));
    }
    general_stroke_fits(scene, path, ov, pending).then_some((None, false))
}

/// El trazado sustituido, solo si es el de esta operación y no el de otro
/// trazo del mismo bloque.
fn own_override<'a>(op: &Op, ov: Option<(PathId, &'a PathData)>) -> Option<&'a PathData> {
    ov.filter(|(pid, _)| matches!(*op, Op::Stroke { path, .. } if path == *pid))
        .map(|(_, data)| data)
}

/// Plan de un trazo de rectángulos. Con `spill`, los rectángulos ya leídos
/// del trazado sustituido se dibujan desde la rejilla y la caja del trazo es
/// la página entera (segundo valor `true`).
fn prepare_stroke(
    scene: &Scene,
    op: &Op,
    view: &View,
    ov: Option<(PathId, &PathData)>,
    spill: Option<GridSpill>,
    band_count: usize,
    band_height: usize,
) -> Option<(Arc<RectStroke>, bool)> {
    if let (Some(spill), Some((_, data))) = (spill, ov) {
        let fast = plan::build_spilled_rect_stroke(
            scene,
            op,
            &view.page_to_pixel,
            spill,
            data,
            band_count,
            band_height,
            view.width,
            view.height,
        )?;
        return Some((fast, true));
    }
    let fast = plan::build_rect_stroke(
        scene,
        op,
        &view.page_to_pixel,
        false,
        false,
        band_count,
        band_height,
        view.width,
        view.height,
        own_override(op, ov),
    )
    .or_else(|| {
        let m = &view.page_to_pixel;
        let data = own_override(op, ov);
        plan::build_framed_stroke(scene, op, m, band_count, band_height, view, data)
    })?;
    Some((fast, false))
}

struct Splits {
    interpreters: usize,
    band_workers: usize,
}

/// Más intérpretes no caben en la ventana de bloques adelantados.
const MAX_INTERPRETERS: usize = 8;
/// Cada hilo de bandas guarda sus lotes y su caché de glifos.
const MAX_BAND_WORKERS: usize = 32;

/// Reparte los hilos entre interpretar y dibujar. Hay más hilos que
/// procesadores a propósito: cada etapa espera a las otras buena parte del
/// tiempo, y lo que fija la pared es el hilo que más tarda en acabar lo suyo.
/// Cada hilo de bandas tiene sus bandas fijas, así que con pocos el dibujo
/// entero se reparte entre pocos.
fn split_threads(threads: usize) -> Splits {
    if threads <= 3 {
        return Splits {
            interpreters: 1,
            band_workers: 1,
        };
    }
    let work = threads - 2;
    let interpreters = (work * 3 / 4).clamp(1, MAX_INTERPRETERS);
    let band_workers = work.min(MAX_BAND_WORKERS);
    Splits {
        interpreters,
        band_workers,
    }
}

fn finish_bands(bands: StreamBands) -> BandResults {
    let start = Instant::now();
    let out = bands.finish();
    add_phase(Phase::Finish, start);
    out
}

#[allow(clippy::too_many_arguments)]
fn run_band_worker(
    worker_id: usize,
    inboxes: &[Arc<Inbox>],
    first: usize,
    end: usize,
    view: &View,
    band_height: usize,
    glyph_bbox: &GlyphBBoxes,
    fonts: Arc<FontStore>,
) -> Option<BandResults> {
    let _guard = AbortOnPanic(inboxes);
    let stride = inboxes.len();
    let mut bands = StreamBands::new(view, first, end, stride, band_height);
    bands.use_fonts(fonts);
    let inbox = &inboxes[worker_id];
    loop {
        let chunk = {
            let mut st = inbox.state.lock().unwrap();
            loop {
                if st.aborted {
                    return None;
                }
                if let Some(chunk) = st.queue.pop_front() {
                    // A la mitad, no con cada bloque: quien reparte trabaja
                    // de una tirada en vez de despertar una vez por bloque.
                    if st.queue.len() <= QUEUE_PER_WORKER / 2 {
                        inbox.space.notify();
                    }
                    break Some(chunk);
                }
                if st.done {
                    break None;
                }
                st = inbox.work.wait(&inbox.state, st, SPIN);
            }
        };
        // Sin el cerrojo de la cola: un pánico al terminar no lo envenena.
        let Some(chunk) = chunk else {
            return Some(finish_bands(bands));
        };
        pause_at(Point::Start);
        let start = Instant::now();
        let ok = draw_prepared(&mut bands, &chunk, glyph_bbox, view);
        add_phase(Phase::Draw, start);
        if !ok {
            abort_all(inboxes);
            return None;
        }
    }
}

/// Dibuja un bloque preparado en las bandas; `false` si algo no encaja.
fn draw_prepared(
    bands: &mut StreamBands,
    chunk: &PreparedChunk,
    glyph_bbox: &GlyphBBoxes,
    view: &View,
) -> bool {
    let Some(scene) = chunk.scene.as_ref() else {
        return false;
    };
    bands
        .draw_chunk(
            scene,
            &chunk.ops,
            &chunk.boxes,
            glyph_bbox,
            &chunk.strokes,
            view,
            &chunk.band_offsets,
            &chunk.band_ops,
            chunk.path_override.as_ref().map(|(pid, data)| (*pid, data)),
        )
        .is_ok()
}

fn assemble_bands(
    view: &View,
    band_count: usize,
    band_height: usize,
    results: Vec<BandResults>,
) -> Option<Image> {
    let mut bands: Vec<Option<Vec<u8>>> = (0..band_count).map(|_| None).collect();
    for worker in results {
        for (index, bytes) in worker {
            if index >= bands.len() || bands[index].is_some() {
                return None;
            }
            bands[index] = Some(bytes);
        }
    }
    let width = view.width as usize;
    let height = view.height as usize;
    let mut rgb = vec![0u8; width * height * 3];
    for (index, slot) in bands.into_iter().enumerate() {
        let bytes = slot?;
        let top = index * band_height;
        if top >= height {
            return None;
        }
        let rows = (height - top).min(band_height);
        let len = rows * width * 3;
        if bytes.len() != len {
            return None;
        }
        let start = top * width * 3;
        rgb[start..start + len].copy_from_slice(&bytes);
    }
    Image::new(view.width, view.height, rgb).ok()
}

/// Bandas ya convertidas a bytes de un hilo, con su índice.
type BandResults = Vec<(usize, Vec<u8>)>;

/// Espera a todos los hilos de bandas y junta sus resultados si todo fue bien.
///
/// Un hilo que entró en pánico cuenta como uno que no pudo dibujar: la página
/// se redibuja por el camino general, a propósito, porque una página lenta es
/// mejor que ninguna. El mensaje del pánico ya salió por stderr. El intento
/// fallido no deja nada a medias: sus colas y sus bandas son solo suyas.
fn join_band_workers(
    handles: Vec<thread::ScopedJoinHandle<'_, Option<BandResults>>>,
    mut ok: bool,
) -> Option<Vec<BandResults>> {
    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        match handle.join() {
            Ok(Some(bands)) if ok => results.push(bands),
            _ => ok = false,
        }
    }
    ok.then_some(results)
}

/// La página y la vista admiten el dibujo en flujo por bandas.
fn fits_streaming(page: &PageInfo, view: &View) -> bool {
    page.group.is_none()
        && view.width > 0
        && view.height > 0
        && view.page_to_pixel.invert().is_some()
        && view.width <= u32::from(u16::MAX)
        && view.height <= u32::from(u16::MAX)
}

/// Puntos del trazado abierto a partir de los que sus subtrazados completos se
/// leen ya como rejilla de rectángulos, en vez de guardarlos.
const SPILL_POINTS: usize = 1 << 16;

/// Parte ya leída del trazado abierto, cuando es una rejilla enorme de
/// rectángulos que cruza muchos bloques: se guarda un rectángulo de 16 bytes
/// por subtrazado en vez de sus puntos.
#[derive(Default)]
struct PathSpill {
    spill: Option<GridSpill>,
}

impl PathSpill {
    /// Prefijo del trazado que acabó en este bloque. `None` si el bloque usa
    /// el trazado leído de un modo que no se sabe dibujar.
    fn ended(&mut self, chunk: &OutputChunk, open: &OpenPath<'_>) -> Option<Option<GridSpill>> {
        if self.spill.is_none() {
            return Some(None);
        }
        if !open.reset {
            // Sigue abierto; si el bloque lo usara sin cerrarlo, faltarían
            // los rectángulos ya leídos.
            return chunk.path_override.is_none().then_some(None);
        }
        Some(self.spill.take())
    }

    /// Tras un bloque, lee los subtrazados completos de un trazado abierto
    /// enorme y los quita de la sesión. `false` si no son una rejilla: ese
    /// trazado no se podría dibujar en flujo de todos modos.
    fn absorb(&mut self, open: OpenPath<'_>, view: &View) -> bool {
        if !open.open || open.builder.points.len() < SPILL_POINTS {
            return true;
        }
        let m = open.ctm.then(view.page_to_pixel);
        if !(plan::grid_matrix(&m) || plan::tilted_matrix(&m)) || !invertible(&open.ctm) {
            return self.spill.is_none();
        }
        let spill = self.spill.get_or_insert_with(|| GridSpill::new(&m));
        if !plan::same_matrix(&m, &spill.matrix()) {
            return false;
        }
        let verbs = &open.builder.verbs;
        let Some(last) = verbs.iter().rposition(|&v| v == VERB_MOVE) else {
            return true;
        };
        let points: usize = verbs[..last]
            .iter()
            .map(|&v| match v {
                VERB_CUBIC => 3,
                VERB_MOVE | crate::scene::VERB_LINE => 1,
                _ => 0,
            })
            .sum();
        if points > open.builder.points.len()
            || spill
                .feed(&verbs[..last], &open.builder.points[..points])
                .is_none()
        {
            return false;
        }
        open.builder.verbs.drain(..last);
        open.builder.points.drain(..points);
        true
    }
}

/// Bandas de la página: alto y número.
#[derive(Clone, Copy)]
struct BandLayout {
    height: usize,
    count: usize,
}

/// Intenta dibujar la página en flujo. Devuelve `None` si el contenido o la
/// escena no encajan y conviene seguir por el camino general.
pub(super) fn render_streaming(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    view: &View,
) -> Result<Option<Image>, Error> {
    let tuning = StreamTuning {
        threads: crate::pool::thread_count(),
        // TESEO_NO_DIRECT fuerza el lector general, para comparar ambos caminos.
        direct: std::env::var_os("TESEO_NO_DIRECT").is_none(),
        ..StreamTuning::default()
    };
    Ok(render_streaming_tuned(doc, page, raws, view, tuning).0)
}

/// Ajustes del dibujo en flujo. Las pruebas los bajan para que el camino en
/// flujo se use también con contenidos pequeños.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StreamTuning {
    pub(crate) threads: usize,
    /// Probar primero el intérprete directo.
    pub(crate) direct: bool,
    /// Tamaño de bloque objetivo del intérprete directo.
    pub(crate) block: usize,
    /// Operaciones mínimas para quedarse con el dibujo en flujo.
    pub(crate) min_ops: usize,
    /// Operaciones mínimas tras los primeros bloques.
    pub(crate) early_min_ops: usize,
    /// Bytes que el directo debe llevar dibujados para dejar un final al
    /// intérprete general; con menos, repetirlo todo en flujo cuesta poco.
    pub(crate) tail_after: usize,
}

impl Default for StreamTuning {
    fn default() -> Self {
        Self {
            threads: 1,
            direct: true,
            block: crate::content::parallel::STREAM_BLOCK,
            min_ops: MIN_OPS,
            early_min_ops: EARLY_MIN_OPS,
            tail_after: 8 << 20,
        }
    }
}

/// Como `render_streaming`, con ajustes dados. Devuelve también si el dibujo
/// salió del intérprete directo.
pub(crate) fn render_streaming_tuned(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    view: &View,
    tuning: StreamTuning,
) -> (Option<Image>, bool) {
    let start = Instant::now();
    reset_phases();
    if !fits_streaming(page, view) {
        return (None, false);
    }
    let Some(glyph_bbox) = GlyphBBoxes::winansi() else {
        return (None, false);
    };
    let height = SIMPLE_BAND_HEIGHT;
    let count = (view.height as usize).div_ceil(height);
    if count == 0 {
        return (None, false);
    }
    let layout = BandLayout { height, count };
    let mut image = (None, false);
    for reader in [Reader::Direct, Reader::General] {
        // El directo no sabe de capas: con contenido opcional, ni empieza.
        if reader == Reader::Direct && (!tuning.direct || optional::is_declared(doc)) {
            continue;
        }
        // El directo suma a las tablas los glifos de las fuentes del PDF.
        let fonts = Arc::new(FontStore::default());
        let with_fonts;
        let glyph_bbox = match reader {
            Reader::Direct => {
                with_fonts = GlyphBBoxes::with_fonts(glyph_bbox, fonts.clone());
                &with_fonts
            }
            Reader::General => glyph_bbox,
        };
        let run = Run {
            reader,
            tuning,
            layout,
            glyph_bbox,
            fonts,
        };
        let attempt = if tuning.threads < 2 {
            render_serial(doc, page, raws, view, &run)
        } else {
            render_parallel(doc, page, raws, view, &run)
        };
        if let Some(result) = attempt {
            image = (result, reader == Reader::Direct);
            break;
        }
    }
    add_phase(Phase::Total, start);
    image
}

/// Lo que comparte un intento de dibujo en flujo con un intérprete.
struct Run<'g> {
    reader: Reader,
    tuning: StreamTuning,
    layout: BandLayout,
    glyph_bbox: &'g GlyphBBoxes,
    fonts: Arc<FontStore>,
}

/// Intérprete con el que se lee el contenido en flujo.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reader {
    /// El directo, de una pasada; si no sabe leer algo, se prueba el otro.
    Direct,
    /// El especulativo general.
    General,
}

/// Recorre el contenido con el intérprete de `run`. `None` si el directo no
/// sabe leerlo; si no, si llegó al final y el final que dejó sin dibujar.
fn read_parallel(
    run: &Run<'_>,
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    interpreters: usize,
    pool: &ScenePool,
    on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> Option<Read> {
    use crate::content::parallel::{stream_accepted, stream_direct};
    match run.reader {
        Reader::General => Some((
            stream_accepted(doc, page, raws, interpreters, pool, on_chunk),
            None,
        )),
        Reader::Direct => {
            let source = direct_source(run, doc, page, raws);
            direct_read(stream_direct(source, interpreters, pool, on_chunk))
        }
    }
}

fn direct_source<'a>(
    run: &'a Run<'_>,
    doc: &'a Document,
    page: &'a PageInfo,
    raws: &'a [&'a [u8]],
) -> DirectSource<'a> {
    DirectSource {
        doc,
        page,
        raws,
        fonts: &run.fonts,
        block: run.tuning.block,
        tail_after: run.tuning.tail_after,
        run_boxes: run.glyph_bbox,
    }
}

/// Si la lectura llegó al final y lo que quedó para el intérprete general.
type Read = (bool, Option<Tail>);

fn direct_read((end, tail): (DirectEnd, Option<Tail>)) -> Option<Read> {
    match end {
        DirectEnd::Completed => Some((true, tail)),
        DirectEnd::Stopped => Some((false, None)),
        DirectEnd::Unsupported => None,
    }
}

/// Igual que `read_parallel`, todo en el hilo que llama.
fn read_serial(
    run: &Run<'_>,
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    pool: &ScenePool,
    on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> Option<Read> {
    use crate::content::parallel::render::stream_accepted_serial;
    use crate::content::parallel::stream_direct_serial;
    match run.reader {
        Reader::General => Some((
            stream_accepted_serial(doc, page, raws, pool, on_chunk),
            None,
        )),
        Reader::Direct => {
            let source = direct_source(run, doc, page, raws);
            direct_read(stream_direct_serial(source, pool, on_chunk))
        }
    }
}

/// Lleva la cuenta de operaciones y bloques, y decide si seguir en flujo.
struct Progress {
    ops: usize,
    blocks: usize,
    early_min_ops: usize,
}

impl Progress {
    fn new(tuning: StreamTuning) -> Self {
        Self {
            ops: 0,
            blocks: 0,
            early_min_ops: tuning.early_min_ops,
        }
    }

    /// Anota un bloque; `false` si tras los primeros hay pocas operaciones.
    fn add(&mut self, ops: usize) -> bool {
        self.ops += ops;
        self.blocks += 1;
        self.blocks < EARLY_BLOCKS || self.ops >= self.early_min_ops
    }
}

/// Prepara un bloque aceptado, midiendo el tiempo.
fn prepare_timed(
    chunk: crate::content::parallel::OutputChunk,
    glyph_bbox: &GlyphBBoxes,
    view: &View,
    layout: BandLayout,
    pool: &ScenePool,
    prefix: Option<GridSpill>,
) -> Option<PreparedChunk> {
    let start = Instant::now();
    let prepared = prepare_chunk(
        chunk.scene,
        chunk.ops,
        chunk.path_override,
        glyph_bbox,
        view,
        layout.count,
        layout.height,
        pool,
        prefix,
        &chunk.run_boxes,
    );
    add_phase(Phase::Prepare, start);
    prepared
}

/// Todo en el hilo que llama: con un solo hilo, mismo dibujo que en paralelo.
/// `None` si el intérprete directo no sabe leer el contenido.
fn render_serial(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    view: &View,
    run: &Run<'_>,
) -> Option<Option<Image>> {
    let (layout, glyph_bbox) = (run.layout, run.glyph_bbox);
    let pool = crate::content::parallel::render::new_scene_pool();
    let mut bands = StreamBands::new(view, 0, layout.count, 1, layout.height);
    bands.use_fonts(run.fonts.clone());
    let mut progress = Progress::new(run.tuning);
    let mut spill = PathSpill::default();
    let (completed, tail) = read_serial(run, doc, page, raws, &pool, |chunk, open| {
        let Some(prefix) = spill.ended(&chunk, &open) else {
            return false;
        };
        let Some(prepared) = prepare_timed(chunk, glyph_bbox, view, layout, &pool, prefix) else {
            return false;
        };
        if !progress.add(prepared.ops.len()) || !spill.absorb(open, view) {
            return false;
        }
        let start = Instant::now();
        let ok = draw_prepared(&mut bands, &prepared, glyph_bbox, view);
        add_phase(Phase::Draw, start);
        ok
    })?;
    if !completed || progress.ops < run.tuning.min_ops {
        return Some(None);
    }
    let start = Instant::now();
    let results = vec![bands.finish()];
    add_phase(Phase::Finish, start);
    let image = assemble_bands(view, layout.count, layout.height, results);
    with_tail(doc, page, view, image, tail)
}

/// La imagen de las bandas con el final encima, si lo hay. `None` si el final
/// no se supo pintar: queda el lector siguiente.
fn with_tail(
    doc: &Document,
    page: &PageInfo,
    view: &View,
    image: Option<Image>,
    tail: Option<Tail>,
) -> Option<Option<Image>> {
    match (image, tail) {
        (Some(image), Some(tail)) => tail::paint_tail(doc, page, view, &image, tail).map(Some),
        (image, _) => Some(image),
    }
}

/// Tubería con hilos de intérprete y de bandas. `None` si el intérprete
/// directo no sabe leer el contenido.
fn render_parallel(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    view: &View,
    run: &Run<'_>,
) -> Option<Option<Image>> {
    let (layout, glyph_bbox) = (run.layout, run.glyph_bbox);
    let splits = split_threads(run.tuning.threads);
    let workers = splits.band_workers.min(layout.count).max(1);
    // Cada hilo toma una banda de cada `workers`: el contenido suele ir por
    // zonas y así cada bloque reparte su dibujo entre varios hilos.
    let ranges = (0..workers).map(|i| (i, layout.count)).collect::<Vec<_>>();
    let inboxes: Vec<Arc<Inbox>> = (0..workers).map(|_| Arc::new(Inbox::new())).collect();
    let pool = crate::content::parallel::render::new_scene_pool();
    thread::scope(|scope| {
        // Antes de lanzar ninguno: si falla la creación de un hilo, los que ya
        // están esperando en su buzón tienen que acabar.
        let _guard = AbortOnPanic(&inboxes);
        let mut handles = Vec::with_capacity(workers);
        for (worker, &(first, end)) in ranges.iter().enumerate() {
            let inboxes = inboxes.clone();
            let fonts = run.fonts.clone();
            let handle = thread::Builder::new()
                .stack_size(WORKER_STACK_SIZE)
                .spawn_scoped(scope, move || {
                    run_band_worker(
                        worker,
                        &inboxes,
                        first,
                        end,
                        view,
                        layout.height,
                        glyph_bbox,
                        fonts,
                    )
                })
                .expect("no se pudo crear un hilo de bandas");
            handles.push(handle);
        }
        let mut progress = Progress::new(run.tuning);
        let mut spill = PathSpill::default();
        let read = read_parallel(
            run,
            doc,
            page,
            raws,
            splits.interpreters,
            &pool,
            |chunk, open| {
                let Some(prefix) = spill.ended(&chunk, &open) else {
                    return false;
                };
                let Some(prepared) = prepare_timed(chunk, glyph_bbox, view, layout, &pool, prefix)
                else {
                    return false;
                };
                let ok = progress.add(prepared.ops.len()) && spill.absorb(open, view);
                ok && push_all(&inboxes, &Arc::new(prepared))
            },
        );
        let completed = matches!(read, Some((true, _)));
        if completed {
            close_all(&inboxes);
        } else {
            abort_all(&inboxes);
        }
        let results = join_band_workers(handles, completed && progress.ops >= run.tuning.min_ops);
        let (_, tail) = read?;
        let image = results.and_then(|r| assemble_bands(view, layout.count, layout.height, r));
        with_tail(doc, page, view, image, tail)
    })
}

#[cfg(test)]
mod inbox_tests {
    use super::*;
    use std::sync::mpsc;

    fn empty_chunk() -> Arc<PreparedChunk> {
        Arc::new(PreparedChunk {
            scene: None,
            pool: crate::content::parallel::render::new_scene_pool(),
            ops: Vec::new(),
            boxes: Vec::new(),
            strokes: Vec::new(),
            band_offsets: Vec::new(),
            band_ops: Vec::new(),
            path_override: None,
        })
    }

    /// Falla si `body` no acaba: un hilo colgado es lo que se vigila.
    fn finishes<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, wait) = mpsc::channel();
        thread::spawn(move || {
            let _ = done.send(body());
        });
        wait.recv_timeout(Duration::from_secs(30))
            .expect("la cola se ha quedado colgada")
    }

    /// Toma de una bandeja lo que haya, como un hilo de bandas, hasta cerrar.
    fn take_all(inbox: &Inbox) -> usize {
        let mut taken = 0;
        let mut st = inbox.state.lock().unwrap();
        loop {
            if st.queue.pop_front().is_some() {
                taken += 1;
                if st.queue.len() <= QUEUE_PER_WORKER / 2 {
                    inbox.space.notify();
                }
            } else if st.done || st.aborted {
                return taken;
            } else {
                st = inbox.work.wait(&inbox.state, st, SPIN);
            }
        }
    }

    #[test]
    fn drawing_gets_every_thread_but_the_reader_and_the_delivery() {
        for (threads, interpreters, band_workers) in [
            (1, 1, 1),
            (3, 1, 1),
            (4, 1, 2),
            (6, 3, 4),
            (10, 6, 8),
            (16, 8, 14),
            (64, 8, 32),
        ] {
            let split = split_threads(threads);
            assert_eq!(
                (split.interpreters, split.band_workers),
                (interpreters, band_workers),
                "{threads} hilos"
            );
        }
    }

    #[test]
    fn a_producer_far_ahead_of_the_band_thread_delivers_every_chunk() {
        let taken = finishes(|| {
            let inboxes = vec![Arc::new(Inbox::new())];
            let total = QUEUE_PER_WORKER * 50;
            thread::scope(|scope| {
                let reader = scope.spawn(|| take_all(&inboxes[0]));
                for _ in 0..total {
                    assert!(push_all(&inboxes, &empty_chunk()));
                }
                close_all(&inboxes);
                reader.join().unwrap()
            })
        });
        assert_eq!(taken, QUEUE_PER_WORKER * 50);
    }

    #[test]
    fn a_thread_dying_with_the_queue_locked_still_aborts_the_others() {
        let inboxes = vec![Arc::new(Inbox::new())];
        let died = thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _guard = AbortOnPanic(&inboxes);
                    let _st = inboxes[0].state.lock().unwrap();
                    panic!("muere con el cerrojo de la cola tomado");
                })
                .join()
                .is_err()
        });
        assert!(died);
        // El guardián abortó la cola con el cerrojo ya envenenado, sin un
        // segundo pánico (que habría abortado el proceso).
        let st = inboxes[0]
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert!(st.aborted);
    }

    #[test]
    fn aborting_frees_a_producer_waiting_for_room() {
        finishes(|| {
            let inboxes = vec![Arc::new(Inbox::new())];
            thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(30));
                    abort_all(&inboxes);
                });
                // Nadie toma: la cola se llena y el reparto espera hasta el aborto.
                let mut delivered = true;
                for _ in 0..QUEUE_PER_WORKER * 3 {
                    delivered &= push_all(&inboxes, &empty_chunk());
                }
                assert!(!delivered);
            });
        });
    }

    #[test]
    fn a_panicking_band_thread_aborts_the_queues_it_shares() {
        finishes(|| {
            let inboxes = vec![Arc::new(Inbox::new())];
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                thread::scope(|scope| {
                    scope.spawn(|| {
                        let _guard = AbortOnPanic(&inboxes);
                        panic!("fallo de prueba en el hilo de bandas");
                    });
                    // Sin el aborto, este reparto esperaría para siempre.
                    for _ in 0..QUEUE_PER_WORKER * 3 {
                        if !push_all(&inboxes, &empty_chunk()) {
                            break;
                        }
                    }
                });
            }));
            assert!(outcome.is_err());
        });
    }
}
