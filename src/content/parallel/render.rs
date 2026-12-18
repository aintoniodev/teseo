//! Tubería común del camino en flujo: infla por bloques, interpreta en
//! paralelo y entrega los bloques aceptados en orden a quien los dibuje.

use super::stream::{
    Pipeline, Wait, decode_prefix, inflate_raws, produce_blocks, produce_blocks_slice,
    run_stream_block, take_next,
};
use super::{ChunkKind, OutputChunk, ParallelStats, Session, SpecTry, TableCounts};
use crate::content::interp::PathState;
use crate::content::state::GraphicsState;
use crate::document::Document;
use crate::pages::PageInfo;
use crate::scene::Scene;
use std::sync::{Arc, Mutex};
use std::thread;

#[cfg(feature = "bench_phases")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
#[cfg(feature = "bench_phases")]
use std::time::Instant;

/// Tiempos del último recorrido en flujo; solo se llenan con `bench_phases`.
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

#[cfg(feature = "bench_phases")]
static P_INFLATE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
static P_INTERP: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
static P_PREPARE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
static P_DRAW: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
static P_FINISH: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
static P_BLOCKS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
static P_TOTAL: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "bench_phases")]
pub(crate) fn reset_phases() {
    for a in [
        &P_INFLATE,
        &P_INTERP,
        &P_PREPARE,
        &P_DRAW,
        &P_FINISH,
        &P_BLOCKS,
        &P_TOTAL,
    ] {
        a.store(0, Ordering::Relaxed);
    }
}

#[cfg(feature = "bench_phases")]
pub(crate) fn add_phase(phase: &str, elapsed: Duration) {
    let target = match phase {
        "inflate" => &P_INFLATE,
        "interpret" => &P_INTERP,
        "prepare" => &P_PREPARE,
        "draw" => &P_DRAW,
        "finish" => &P_FINISH,
        "total" => &P_TOTAL,
        _ => return,
    };
    target.fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
}

#[cfg(feature = "bench_phases")]
pub(crate) fn count_block() {
    P_BLOCKS.fetch_add(1, Ordering::Relaxed);
}

/// Tiempos del último recorrido en flujo.
pub fn last_stream_phases() -> Option<StreamPhases> {
    #[cfg(feature = "bench_phases")]
    {
        let ns = |a: &AtomicU64| Duration::from_nanos(a.load(Ordering::Relaxed));
        Some(StreamPhases {
            total: ns(&P_TOTAL),
            inflate: ns(&P_INFLATE),
            interpret: ns(&P_INTERP),
            prepare: ns(&P_PREPARE),
            draw: ns(&P_DRAW),
            finish: ns(&P_FINISH),
            blocks: P_BLOCKS.load(Ordering::Relaxed),
        })
    }
    #[cfg(not(feature = "bench_phases"))]
    {
        None
    }
}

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

fn stream_predict(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
) -> Option<(Vec<u8>, Vec<u8>, super::Predicted, Option<Vec<u8>>)> {
    let prefix = decode_prefix(raws)?;
    let mut chunks = vec![prefix, vec![b' ']];
    let total: u64 = chunks.iter().map(|c| c.len() as u64).sum();
    let predicted = super::predict_state(doc, page, &chunks, total);
    chunks.clear();
    let preloaded = inflate_raws(raws);
    Some((Vec::new(), Vec::new(), predicted, preloaded))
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
    let Some((_, _, predicted, preloaded)) = stream_predict(doc, page, raws) else {
        return false;
    };
    let pipeline = Pipeline::new();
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
                    let scene = pool.lock().unwrap().pop().unwrap_or_else(Scene::new);
                    #[cfg(feature = "bench_phases")]
                    let t = Instant::now();
                    let result = run_stream_block(doc, page, block, &predicted, scene);
                    #[cfg(feature = "bench_phases")]
                    {
                        add_phase("interpret", t.elapsed());
                        count_block();
                    }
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
