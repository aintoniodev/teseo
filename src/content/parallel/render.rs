//! Tubería común del camino en flujo: infla por bloques, interpreta en
//! paralelo y entrega los bloques aceptados en orden a quien los dibuje.

use super::stream::{
    Pipeline, PipelineLimits, SinkFn, Wait, decode_prefix, inflate_blocks, inflate_raws,
    produce_blocks, produce_blocks_slice, run_stream_block, slice_blocks, take_next,
};
use super::{ChunkKind, OutputChunk, ParallelStats, Session, SpecTry, TableCounts};
use crate::content::interp::PathState;
use crate::content::state::GraphicsState;
use crate::document::Document;
use crate::pages::PageInfo;
use crate::scene::Scene;
use std::sync::{Arc, Mutex};
use std::thread;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Tiempos de CPU sumados entre hilos del último recorrido en flujo.
#[derive(Clone, Copy, Default, Debug)]
pub struct StreamPhases {
    pub total: Duration,
    pub inflate: Duration,
    pub interpret: Duration,
    pub prepare: Duration,
    pub draw: Duration,
    pub finish: Duration,
    /// Bloques del intérprete directo repetidos con el estado real, y su CPU.
    pub redo: Duration,
    pub blocks: u64,
    pub redone: u64,
}

/// Fase del camino en flujo a la que se suma un tiempo.
#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Total,
    Inflate,
    Interpret,
    Prepare,
    Draw,
    Finish,
    Redo,
}

const PHASE_COUNT: usize = 7;
static PHASE_NANOS: [AtomicU64; PHASE_COUNT] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static BLOCKS: AtomicU64 = AtomicU64::new(0);
static REDONE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn reset_phases() {
    for slot in &PHASE_NANOS {
        slot.store(0, Ordering::Relaxed);
    }
    BLOCKS.store(0, Ordering::Relaxed);
    REDONE.store(0, Ordering::Relaxed);
}

/// Suma a `phase` el tiempo pasado desde `start`. Se llama una vez por
/// bloque y fase, así que su coste no se nota.
pub(crate) fn add_phase(phase: Phase, start: Instant) {
    let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    PHASE_NANOS[phase as usize].fetch_add(nanos, Ordering::Relaxed);
}

/// Cuenta un bloque interpretado.
pub(crate) fn count_block() {
    BLOCKS.fetch_add(1, Ordering::Relaxed);
}

/// Cuenta un bloque repetido con el estado real.
pub(crate) fn count_redo() {
    REDONE.fetch_add(1, Ordering::Relaxed);
}

/// Tiempos del último recorrido en flujo. Si se dibujan varias páginas a la
/// vez, se mezclan: solo sirve para medir una página cada vez.
pub fn last_stream_phases() -> StreamPhases {
    let get =
        |phase: Phase| Duration::from_nanos(PHASE_NANOS[phase as usize].load(Ordering::Relaxed));
    StreamPhases {
        total: get(Phase::Total),
        inflate: get(Phase::Inflate),
        interpret: get(Phase::Interpret),
        prepare: get(Phase::Prepare),
        draw: get(Phase::Draw),
        finish: get(Phase::Finish),
        redo: get(Phase::Redo),
        blocks: BLOCKS.load(Ordering::Relaxed),
        redone: REDONE.load(Ordering::Relaxed),
    }
}

/// Tamaño de bloque objetivo al dibujar en flujo.
pub(crate) const STREAM_BLOCK: usize = 512 << 10;

/// Límites para dibujar en flujo: bloques medianos y cola acotada, para que
/// la memoria viva no dependa del tamaño del contenido. Con menos cola, un
/// hilo retrasado por otros procesos frena toda la tubería.
pub(super) const STREAM_LIMITS: PipelineLimits = PipelineLimits {
    target_block: STREAM_BLOCK,
    max_queue_bytes: 3 << 20,
    max_ahead: 8,
    checked_cuts: true,
};

/// Escenas vacías reutilizables entre bloques. Se conservan las capacidades
/// de las tablas grandes para no llenar el asignador de basura.
pub(crate) type ScenePool = Arc<Mutex<Vec<Scene>>>;

pub(crate) fn new_scene_pool() -> ScenePool {
    Arc::new(Mutex::new(Vec::new()))
}

pub(crate) fn return_scene(pool: &ScenePool, mut scene: Scene) {
    scene.root = crate::scene::NodeId(0);
    scene.nodes.clear();
    scene.nodes.push(crate::scene::Node::default());
    scene.paths.verbs.clear();
    scene.paths.points.clear();
    scene.paths.spans.clear();
    scene.states.clear();
    scene.clips.clear();
    scene.shadings.clear();
    scene.images.clear();
    scene.strokes.clear();
    scene.matrices.clear();
    scene.matrices.push(crate::geom::Matrix::identity());
    scene.paints.clear();
    scene.tilings.clear();
    scene.runs.clear();
    scene.glyphs.clear();
    if scene.paths.verbs.capacity() > 1 << 20 || scene.paths.points.capacity() > 1 << 16 {
        scene.paths.verbs = Vec::new();
        scene.paths.points = Vec::new();
        scene.paths.spans = Vec::new();
    }
    if scene.glyphs.capacity() > 1 << 20 {
        scene.glyphs = Vec::new();
    }
    if scene.runs.capacity() > 1 << 16 {
        scene.runs = Vec::new();
    }
    if scene.nodes[0].ops.capacity() > 1 << 16 {
        scene.nodes[0].ops = Vec::new();
    }
    let mut pool = pool.lock().unwrap();
    if pool.len() < 4 {
        pool.push(scene);
    }
}

/// Comprueba rápido si el prefijo del contenido contiene un operador de
/// recorte (`W` o `W*`) antes de arrancar los hilos de flujo.
pub(crate) fn prefix_has_clip(raws: &[&[u8]]) -> bool {
    let Some(prefix) = decode_prefix(raws) else {
        return false;
    };
    let is_delim = |b: u8| {
        matches!(
            b,
            b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | 0 | b']' | b')' | b'>'
        )
    };
    prefix
        .windows(3)
        .any(|w| is_delim(w[0]) && w[1] == b'W' && (is_delim(w[2]) || w[2] == b'*'))
}

/// Predice el estado inicial de los bloques con el prefijo del contenido.
fn predict_only(doc: &Document, page: &PageInfo, raws: &[&[u8]]) -> Option<super::Predicted> {
    let prefix = decode_prefix(raws)?;
    let chunks = vec![prefix, vec![b' ']];
    let total: u64 = chunks.iter().map(|c| c.len() as u64).sum();
    Some(super::predict_state(doc, page, &chunks, total))
}

/// Como `predict_only`, y además infla de antemano el contenido si es pequeño.
fn stream_predict(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
) -> Option<(super::Predicted, Option<Vec<u8>>)> {
    Some((predict_only(doc, page, raws)?, inflate_raws(raws)))
}

fn new_session() -> Session {
    Session {
        skips: Default::default(),
        fonts: Vec::new(),
        patterns: Vec::new(),
        shadings: Vec::new(),
        state: GraphicsState::default(),
        saved: Vec::new(),
        path: PathState::new(),
        bx_depth: 0,
        counts: TableCounts::initial(),
        outputs: Vec::new(),
        stats: ParallelStats::default(),
        meshes: Default::default(),
    }
}

/// Trazado abierto de la sesión justo después de aceptar un bloque. Quien
/// dibuja puede quitar del principio subtrazados completos ya leídos, para no
/// guardar entero un trazado enorme que cruza muchos bloques.
pub(crate) struct OpenPath<'a> {
    pub(crate) builder: &'a mut crate::scene::PathBuilder,
    /// Matriz con la que se construyó el trazado abierto.
    pub(crate) ctm: crate::geom::Matrix,
    pub(crate) open: bool,
    /// El trazado abierto antes del bloque acabó en él, pintado o descartado.
    pub(crate) reset: bool,
}

impl Session {
    /// Acepta un bloque y lo entrega con el trazado que queda abierto.
    fn accept_and_deliver(
        &mut self,
        chunk: super::SpecChunk,
        predicted: &super::Predicted,
        on_chunk: &mut impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
    ) -> bool {
        let reset = chunk.spec.resets > 0;
        let Some((scene, ops, path_override, bases)) = self.accept_spec(chunk, predicted) else {
            return false;
        };
        let accepted = OutputChunk {
            run_boxes: Vec::new(),
            kind: ChunkKind::Spec,
            scene,
            ops,
            path_override,
            bases,
        };
        let open = OpenPath {
            builder: &mut self.path.builder,
            ctm: self.path.path_ctm,
            open: self.path.has_path,
            reset,
        };
        on_chunk(accepted, open)
    }
}

/// Recorre el contenido en flujo y llama a `on_chunk` con cada bloque ya
/// aceptado, en orden. Si la tubería no puede seguir, devuelve `false`.
pub(crate) fn stream_accepted(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    interpreters: usize,
    pool: &ScenePool,
    on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> bool {
    let Some((predicted, preloaded)) = stream_predict(doc, page, raws) else {
        return false;
    };
    stream_accepted_with(
        doc,
        page,
        raws,
        interpreters,
        pool,
        predicted,
        preloaded,
        on_chunk,
    )
}

/// Como `stream_accepted`, pero sin preinflar el flujo entero: permite abortar
/// pronto en páginas que no encajan.
pub(crate) fn stream_accepted_lazy(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    interpreters: usize,
    pool: &ScenePool,
    on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> bool {
    let Some(predicted) = predict_only(doc, page, raws) else {
        return false;
    };
    stream_accepted_with(
        doc,
        page,
        raws,
        interpreters,
        pool,
        predicted,
        None,
        on_chunk,
    )
}

#[allow(clippy::too_many_arguments)]
fn stream_accepted_with(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    interpreters: usize,
    pool: &ScenePool,
    predicted: super::Predicted,
    preloaded: Option<Vec<u8>>,
    mut on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> bool {
    let pipeline = Pipeline::new(STREAM_LIMITS);
    let pipeline_ref = &pipeline;
    let work = |index: usize, block: Vec<u8>| {
        let scene = pool.lock().unwrap().pop().unwrap_or_default();
        let start = Instant::now();
        let (result, block) = run_stream_block(doc, page, block, &predicted, scene);
        add_phase(Phase::Interpret, start);
        pipeline_ref.recycle(block);
        BLOCKS.fetch_add(1, Ordering::Relaxed);
        pipeline_ref.put_result(index, result);
    };
    let work = &work;
    thread::scope(|scope| {
        // Antes de lanzar: si falla la creación de un hilo, los demás acaban.
        let _guard = pipeline.abort_on_panic();
        let preloaded_ref = preloaded.as_deref();
        scope.spawn(move || {
            if let Some(data) = preloaded_ref {
                produce_blocks_slice(data, pipeline_ref, work);
            } else {
                produce_blocks(doc.source(), raws, pipeline_ref, work);
            }
        });
        for _ in 0..interpreters.max(1) {
            scope.spawn(move || pipeline_ref.serve(work));
        }
        let mut session = new_session();
        let mut expected = 0usize;
        loop {
            match take_next(&pipeline, expected) {
                Wait::Result(SpecTry::Ready(chunk)) => {
                    if !session.accept_and_deliver(*chunk, &predicted, &mut on_chunk) {
                        pipeline.fail();
                        return false;
                    }
                    expected += 1;
                    pipeline.mark_consumed(expected);
                }
                Wait::Result(SpecTry::NotReady) => {
                    pipeline.fail();
                    return false;
                }
                Wait::Done => return true,
                Wait::Abort => return false,
            }
        }
    })
}

/// Igual que `stream_accepted`, pero todo en el hilo que llama: cada bloque
/// se infla, se interpreta y se entrega en cuanto se corta. Los bloques son
/// los mismos que en la tubería, así que el resultado no depende de los hilos.
pub(crate) fn stream_accepted_serial(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    pool: &ScenePool,
    on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> bool {
    let Some((predicted, preloaded)) = stream_predict(doc, page, raws) else {
        return false;
    };
    stream_accepted_serial_with(doc, page, raws, pool, predicted, preloaded, on_chunk)
}

/// Como `stream_accepted_serial`, sin preinflar el flujo entero.
pub(crate) fn stream_accepted_lazy_serial(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    pool: &ScenePool,
    on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> bool {
    let Some(predicted) = predict_only(doc, page, raws) else {
        return false;
    };
    stream_accepted_serial_with(doc, page, raws, pool, predicted, None, on_chunk)
}

fn stream_accepted_serial_with(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    pool: &ScenePool,
    predicted: super::Predicted,
    preloaded: Option<Vec<u8>>,
    mut on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> bool {
    let mut session = new_session();
    let sink = SinkFn::new(|block: Vec<u8>| {
        let scene = pool.lock().unwrap().pop().unwrap_or_default();
        let start = Instant::now();
        let (result, block) = run_stream_block(doc, page, block, &predicted, scene);
        add_phase(Phase::Interpret, start);
        BLOCKS.fetch_add(1, Ordering::Relaxed);
        let SpecTry::Ready(chunk) = result else {
            return None;
        };
        session
            .accept_and_deliver(*chunk, &predicted, &mut on_chunk)
            .then_some(block)
    });
    match preloaded.as_deref() {
        Some(data) => slice_blocks(data, sink),
        None => inflate_blocks(doc.source(), raws, STREAM_LIMITS.target_block, true, sink),
    }
}
