//! Dibujo en flujo: cada bloque aceptado del contenido se rasteriza directamente
//! sobre bandas acumuladoras, sin construir ni unir la escena entera.
//!
//! Cada hilo de bandas conserva el estado de color y el lote pendiente de sus
//! bandas entre bloques, así que la secuencia de pintado por píxel coincide
//! con la de la escena completa. Si algo no encaja, se abandona y el llamador
//! sigue por el camino general.

use super::bbox;
use super::flatten::Region;
use super::glyphs::GlyphBBoxes;
use super::plan;
use super::rect_stroke::RectStroke;
use super::subpixel::{MIN_OPS, SIMPLE_BAND_HEIGHT, StreamBands};
use super::tiny::invertible;
use crate::document::Document;
use crate::error::Error;
use crate::image::Image;
use crate::pages::PageInfo;
use crate::scene::{Blend, Op, Paint, PathData, PathId, Scene};
use crate::view::View;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

const WORKER_STACK_SIZE: usize = 64 * 1024 * 1024;
const QUEUE_PER_WORKER: usize = 2;

struct PreparedChunk {
    scene: Option<Scene>,
    pool: crate::content::parallel::render::ScenePool,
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
    cond: Condvar,
}

impl Inbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(InboxState {
                queue: VecDeque::new(),
                done: false,
                aborted: false,
            }),
            cond: Condvar::new(),
        }
    }
}

fn push_all(inboxes: &[Arc<Inbox>], chunk: &Arc<PreparedChunk>) -> bool {
    for inbox in inboxes {
        let mut st = inbox.state.lock().unwrap();
        while st.queue.len() >= QUEUE_PER_WORKER && !st.aborted {
            st = inbox.cond.wait(st).unwrap();
        }
        if st.aborted {
            return false;
        }
        st.queue.push_back(chunk.clone());
        inbox.cond.notify_one();
    }
    true
}

fn abort_all(inboxes: &[Arc<Inbox>]) {
    for inbox in inboxes {
        let mut st = inbox.state.lock().unwrap();
        st.aborted = true;
        inbox.cond.notify_all();
    }
}

fn close_all(inboxes: &[Arc<Inbox>]) {
    for inbox in inboxes {
        let mut st = inbox.state.lock().unwrap();
        st.done = true;
        inbox.cond.notify_all();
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
    let mut cursor: Vec<usize> = offsets[..band_count]
        .iter()
        .map(|&v| v as usize)
        .collect();
    for (i, b) in boxes.iter().enumerate() {
        if b.is_empty() {
            continue;
        }
        let b0 = (b.y0.max(0) as usize) / bh;
        let b1 = (((b.y1.max(1) as usize) - 1) / bh).min(band_count - 1);
        if b0 > b1 || b0 >= band_count {
            continue;
        }
        for band in b0..=b1 {
            let slot = cursor[band];
            cursor[band] += 1;
            band_ops[slot] = u32::try_from(i).ok()?;
        }
    }
    Some((offsets, band_ops))
}

fn prepare_chunk(
    scene: Scene,
    ops: Vec<Op>,
    path_override: Option<(PathId, PathData)>,
    glyph_bbox: &GlyphBBoxes,
    view: &View,
    band_count: usize,
    band_height: usize,
    pool: &crate::content::parallel::render::ScenePool,
) -> Option<PreparedChunk> {
    if !scene_is_simple(&scene) {
        return None;
    }
    let ov = path_override.as_ref().map(|(pid, data)| (*pid, data));
    let mut boxes = Vec::with_capacity(ops.len());
    let mut strokes = Vec::with_capacity(ops.len());
    for op in &ops {
        match *op {
            Op::Fill { path, to_node, .. } => {
                if !invertible(&scene.matrices[to_node.index()]) {
                    return None;
                }
                let has_path = match ov {
                    Some((pid, data)) if pid == path => data.segments().next().is_some(),
                    _ => scene
                        .paths
                        .get(path)
                        .is_some_and(|p| p.segments().next().is_some()),
                };
                if !has_path {
                    return None;
                }
                strokes.push(None);
            }
            Op::Stroke { to_node, .. } => {
                if !invertible(&scene.matrices[to_node.index()]) {
                    return None;
                }
                let fast = plan::build_rect_stroke(
                    &scene,
                    op,
                    &view.page_to_pixel,
                    false,
                    false,
                    band_count,
                    band_height,
                    view.width,
                    view.height,
                    ov.map(|(_, data)| data),
                )?;
                strokes.push(Some(fast));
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
        boxes.push(bbox::simple_op_box(glyph_bbox, &scene, op, view, ov));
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

struct Splits {
    interpreters: usize,
    band_workers: usize,
}

fn split_threads(threads: usize) -> Splits {
    if threads <= 3 {
        return Splits {
            interpreters: 1,
            band_workers: 1,
        };
    }
    let work = threads - 2;
    let interpreters = (work / 2).max(1);
    let band_workers = (work - interpreters).max(1);
    Splits {
        interpreters,
        band_workers,
    }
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
) -> Option<Vec<(usize, Vec<u8>)>> {
    let mut bands = StreamBands::new(view, first, end, band_height);
    let inbox = &inboxes[worker_id];
    loop {
        let chunk = {
            let mut st = inbox.state.lock().unwrap();
            loop {
                if st.aborted {
                    return None;
                }
                if let Some(chunk) = st.queue.pop_front() {
                    inbox.cond.notify_all();
                    break chunk;
                }
                if st.done {
                    #[cfg(feature = "bench_phases")]
                    let t_finish = std::time::Instant::now();
                    let out = bands.finish();
                    #[cfg(feature = "bench_phases")]
                    crate::content::parallel::render::add_phase("finish", t_finish.elapsed());
                    return Some(out);
                }
                st = inbox.cond.wait(st).unwrap();
            }
        };
        let Some(scene) = chunk.scene.as_ref() else {
            abort_all(inboxes);
            return None;
        };
        #[cfg(feature = "bench_phases")]
        let t_draw = std::time::Instant::now();
        let ok = bands
            .draw_chunk(
                scene,
                &chunk.ops,
                &chunk.boxes,
                glyph_bbox,
                &chunk.strokes,
                view,
                &chunk.band_offsets,
                &chunk.band_ops,
                chunk
                    .path_override
                    .as_ref()
                    .map(|(pid, data)| (*pid, data)),
            )
            .is_ok();
        #[cfg(feature = "bench_phases")]
        crate::content::parallel::render::add_phase("draw", t_draw.elapsed());
        if !ok {
            abort_all(inboxes);
            return None;
        }
    }
}

fn assemble_bands(
    view: &View,
    band_count: usize,
    band_height: usize,
    results: Vec<Vec<(usize, Vec<u8>)>>,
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

/// Intenta dibujar la página en flujo. Devuelve `None` si el contenido o la
/// escena no encajan y conviene seguir por el camino general.
pub(super) fn render_streaming(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    view: &View,
) -> Result<Option<Image>, Error> {
    #[cfg(feature = "bench_phases")]
    let t_total = std::time::Instant::now();
    #[cfg(feature = "bench_phases")]
    crate::content::parallel::render::reset_phases();
    let threads = crate::pool::thread_count();
    if threads < 2
        || page.group.is_some()
        || view.width == 0
        || view.height == 0
        || view.page_to_pixel.invert().is_none()
        || view.width > u16::MAX as u32
        || view.height > u16::MAX as u32
    {
        return Ok(None);
    }
    let Ok(glyph_bbox) = GlyphBBoxes::all_winansi(true) else {
        return Ok(None);
    };
    let band_height = SIMPLE_BAND_HEIGHT;
    let band_count = (view.height as usize).div_ceil(band_height);
    if band_count == 0 {
        return Ok(None);
    }
    let splits = split_threads(threads);
    let workers = splits.band_workers.min(band_count).max(1);
    let ranges = (0..workers)
        .map(|i| (band_count * i / workers, band_count * (i + 1) / workers))
        .collect::<Vec<_>>();
    let inboxes: Vec<Arc<Inbox>> = (0..workers).map(|_| Arc::new(Inbox::new())).collect();
    let pool = crate::content::parallel::render::new_scene_pool();
    let image = thread::scope(|scope| {
        let pool_ref = &pool;
        let mut handles = Vec::with_capacity(workers);
        for (worker, &(first, end)) in ranges.iter().enumerate() {
            let inboxes = inboxes.clone();
            let glyph = &glyph_bbox;
            let handle = thread::Builder::new()
                .stack_size(WORKER_STACK_SIZE)
                .spawn_scoped(scope, move || {
                    run_band_worker(worker, &inboxes, first, end, view, band_height, glyph)
                })
                .expect("no se pudo crear un hilo de bandas");
            handles.push(handle);
        }
        let mut total_ops = 0usize;
        let completed = crate::content::parallel::stream_accepted(
            doc,
            page,
            raws,
            splits.interpreters,
            pool_ref,
            |chunk| {
                #[cfg(feature = "bench_phases")]
                let t_prepare = std::time::Instant::now();
                let Some(prepared) = prepare_chunk(
                    chunk.scene,
                    chunk.ops,
                    chunk.path_override,
                    &glyph_bbox,
                    view,
                    band_count,
                    band_height,
                    pool_ref,
                ) else {
                    return false;
                };
                #[cfg(feature = "bench_phases")]
                crate::content::parallel::render::add_phase("prepare", t_prepare.elapsed());
                total_ops += prepared.ops.len();
                let chunk = Arc::new(prepared);
                push_all(&inboxes, &chunk)
            },
        );
        if completed {
            close_all(&inboxes);
        } else {
            abort_all(&inboxes);
        }
        let mut workers_ok = completed && total_ops >= MIN_OPS;
        let mut results = Vec::with_capacity(workers);
        for handle in handles {
            match handle.join() {
                Ok(Some(bands)) if workers_ok => results.push(bands),
                _ => workers_ok = false,
            }
        }
        if !workers_ok {
            return None;
        }
        assemble_bands(view, band_count, band_height, results)
    });
    #[cfg(feature = "bench_phases")]
    {
        crate::content::parallel::render::add_phase("total", t_total.elapsed());
        if std::env::var_os("TESEO_PHASES").is_some()
            && let Some(p) = crate::content::last_stream_phases()
        {
            eprintln!("fases total={:?} inflate={:?} interpret={:?} prepare={:?} draw={:?} finish={:?} blocks={}", p.total, p.inflate, p.interpret, p.prepare, p.draw, p.finish, p.blocks);
        }
    }
    Ok(image)
}
