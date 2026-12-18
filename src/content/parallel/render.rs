//! Tubería común del camino en flujo: infla por bloques, interpreta en
//! paralelo y entrega los bloques aceptados en orden a quien los dibuje.

use super::stream::{
    Pipeline, PipelineLimits, Wait, decode_prefix, inflate_raws, produce_blocks,
    produce_blocks_slice, run_stream_block, take_next,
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
    pub blocks: u64,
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
}

const PHASE_COUNT: usize = 6;
static PHASE_NANOS: [AtomicU64; PHASE_COUNT] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static BLOCKS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn reset_phases() {
    for slot in &PHASE_NANOS {
        slot.store(0, Ordering::Relaxed);
    }
    BLOCKS.store(0, Ordering::Relaxed);
}

/// Suma a `phase` el tiempo pasado desde `start`. Se llama una vez por
/// bloque y fase, así que su coste no se nota.
pub(crate) fn add_phase(phase: Phase, start: Instant) {
    let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    PHASE_NANOS[phase as usize].fetch_add(nanos, Ordering::Relaxed);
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
        blocks: BLOCKS.load(Ordering::Relaxed),
    }
}

/// Límites para dibujar en flujo: bloques medianos y cola acotada, para que
/// la memoria viva no dependa del tamaño del contenido. Con menos cola, un
/// hilo retrasado por otros procesos frena toda la tubería.
const STREAM_LIMITS: PipelineLimits = PipelineLimits {
    target_block: 512 << 10,
    max_queue_bytes: 8 << 20,
    max_ahead: 16,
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
    if pool.len() < 32 {
        pool.push(scene);
    }
}

/// Predice el estado inicial de los bloques con el prefijo del contenido y,
/// si el contenido es pequeño, lo infla entero de antemano.
fn stream_predict(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
) -> Option<(super::Predicted, Option<Vec<u8>>)> {
    let prefix = decode_prefix(raws)?;
    let chunks = vec![prefix, vec![b' ']];
    let total: u64 = chunks.iter().map(|c| c.len() as u64).sum();
    let predicted = super::predict_state(doc, page, &chunks, total);
    Some((predicted, inflate_raws(raws)))
}

fn new_session() -> Session {
    Session {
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
    mut on_chunk: impl FnMut(OutputChunk) -> bool,
) -> bool {
    let Some((predicted, preloaded)) = stream_predict(doc, page, raws) else {
        return false;
    };
    let pipeline = Pipeline::new(STREAM_LIMITS);
    let pipeline_ref = &pipeline;
    thread::scope(|scope| {
        let preloaded_ref = preloaded.as_deref();
        scope.spawn(move || {
            if let Some(data) = preloaded_ref {
                produce_blocks_slice(data, pipeline_ref);
            } else {
                produce_blocks(raws, pipeline_ref);
            }
        });
        for _ in 0..interpreters.max(1) {
            let pipeline = &pipeline;
            let pool = pool.clone();
            scope.spawn(move || {
                while let Some((index, block)) = pipeline.pop_block() {
                    let scene = pool.lock().unwrap().pop().unwrap_or_default();
                    let start = Instant::now();
                    let result = run_stream_block(doc, page, block, &predicted, scene);
                    add_phase(Phase::Interpret, start);
                    BLOCKS.fetch_add(1, Ordering::Relaxed);
                    pipeline.put_result(index, result);
                }
            });
        }
        let mut session = new_session();
        let mut expected = 0usize;
        loop {
            match take_next(&pipeline, expected) {
                Wait::Result(SpecTry::Ready(chunk)) => {
                    let Some((scene, ops, path_override, bases)) =
                        session.accept_spec(*chunk, &predicted)
                    else {
                        pipeline.fail();
                        return false;
                    };
                    let accepted = OutputChunk {
                        kind: ChunkKind::Spec,
                        scene,
                        ops,
                        path_override,
                        bases,
                    };
                    if !on_chunk(accepted) {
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
