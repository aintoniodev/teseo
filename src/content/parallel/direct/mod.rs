//! Intérprete directo del camino en flujo.
//!
//! Cada bloque inflado se lee y se ejecuta en una sola pasada que deja la
//! escena mínima que dibujan las bandas, sin construir el estado especulativo
//! del intérprete general. Los bloques se interpretan en paralelo suponiendo
//! el estado inicial; quien los consume en orden comprueba la suposición con
//! el estado real y, si falla, repite el bloque con ese estado. El resultado
//! es el mismo que interpretando en serie, con cualquier número de hilos.
//!
//! Si el contenido usa algo que este intérprete no sabe, deja el final para
//! el intérprete general (`Tail`) o, si no hay dónde cortar, devuelve
//! `DirectEnd::Unsupported` y el llamador vuelve al intérprete general.

mod deliver;
mod exec;
mod lex;
mod res;
mod session;
mod text;

use super::OutputChunk;
use super::render::{OpenPath, Phase, STREAM_LIMITS, ScenePool, add_phase, count_block};
use super::stream::{
    Pipeline, PipelineLimits, SinkFn, Wait, inflate_blocks, produce_blocks, take_next,
};
use crate::document::Document;
use crate::pages::PageInfo;
use crate::render::fast::Measured;
use crate::render::fast::font_glyphs::FontStore;
use crate::scene::{Op, PathId, Scene};
use deliver::Delivery;
pub(crate) use deliver::Tail;
use exec::{BlockOut, Fail, run_block};
use res::Resources;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

/// Cómo acabó el recorrido directo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectEnd {
    /// Todo el contenido llegó a `on_chunk`.
    Completed,
    /// `on_chunk` o la tubería pidieron parar.
    Stopped,
    /// El contenido usa algo que este intérprete no sabe.
    Unsupported,
}

/// Resultado de interpretar un bloque, con sus bytes por si hay que
/// repetirlo con el estado real.
struct Tried {
    result: Result<BlockOut, Fail>,
    block: Vec<u8>,
    measured: Option<Measured>,
}

/// Quien sabe preparar un bloque para dibujarlo. `prior` es el trazado que
/// continúa el de los bloques anteriores, que aún no se conoce.
pub(crate) trait Measure: Sync {
    fn measure(&self, scene: &Scene, ops: &[Op], prior: Option<PathId>) -> Option<Measured>;
}

fn take_scene(pool: &ScenePool) -> crate::scene::Scene {
    pool.lock().unwrap().pop().unwrap_or_default()
}

/// Lo que necesita el intérprete directo además del contenido.
#[derive(Clone, Copy)]
pub(crate) struct DirectSource<'a> {
    pub(crate) doc: &'a Document,
    pub(crate) page: &'a PageInfo,
    pub(crate) raws: &'a [&'a [u8]],
    /// Donde se registran las fuentes incrustadas que se dibujen.
    pub(crate) fonts: &'a Arc<FontStore>,
    /// Tamaño de bloque objetivo.
    pub(crate) block: usize,
    /// Bytes entregados a partir de los que se puede dejar un final.
    pub(crate) tail_after: usize,
    /// Prepara cada bloque en el hilo que lo interpreta.
    pub(crate) measure: &'a dyn Measure,
}

/// Recorre el contenido con `interpreters` hilos de intérprete y entrega los
/// bloques en orden a `on_chunk`.
pub(crate) fn stream_direct(
    source: DirectSource<'_>,
    interpreters: usize,
    pool: &ScenePool,
    on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> (DirectEnd, Option<Tail>) {
    let res = Resources::new(source.doc, source.page, source.fonts.clone());
    let pipeline: Pipeline<Tried> = Pipeline::new(PipelineLimits {
        target_block: source.block,
        checked_cuts: false,
        ..STREAM_LIMITS
    });
    let work = |index: usize, block: Vec<u8>| {
        let start = Instant::now();
        let result = run_block(&res, &block, take_scene(pool), None, &mut None);
        let measured = result.as_ref().ok().and_then(|out| {
            let measure = source.measure;
            measure.measure(&out.scene, &out.ops, out.path.prior_pid)
        });
        add_phase(Phase::Interpret, start);
        count_block();
        let tried = Tried {
            result,
            block,
            measured,
        };
        pipeline.put_result(index, tried);
    };
    let work = &work;
    thread::scope(|scope| {
        let pipeline = &pipeline;
        // Antes de lanzar: si falla la creación de un hilo, los demás acaban.
        let _guard = pipeline.abort_on_panic();
        let doc = source.doc;
        scope.spawn(move || produce_blocks(doc.source(), source.raws, pipeline, work));
        for _ in 0..interpreters.max(1) {
            scope.spawn(move || pipeline.serve(work));
        }
        let mut delivery = Delivery::new(&res, pool, source.tail_after, on_chunk);
        let mut expected = 0usize;
        loop {
            match take_next(pipeline, expected) {
                Wait::Result(tried) => {
                    let guessed = Some((tried.result, tried.measured));
                    let end = delivery.block(&tried.block, guessed);
                    pipeline.recycle(tried.block);
                    if end != DirectEnd::Completed {
                        pipeline.fail();
                        return (end, None);
                    }
                    expected += 1;
                    pipeline.mark_consumed(expected);
                }
                Wait::Done => return delivery.finish(),
                Wait::Abort => return (DirectEnd::Stopped, None),
            }
        }
    })
}

/// Igual que `stream_direct`, todo en el hilo que llama y con el estado real
/// desde el principio. Los bloques son los mismos que en la tubería.
pub(crate) fn stream_direct_serial(
    source: DirectSource<'_>,
    pool: &ScenePool,
    on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> (DirectEnd, Option<Tail>) {
    let res = Resources::new(source.doc, source.page, source.fonts.clone());
    let mut delivery = Delivery::new(&res, pool, source.tail_after, on_chunk);
    let mut end = DirectEnd::Completed;
    let sink = SinkFn::new(|block: Vec<u8>| {
        count_block();
        end = delivery.block(&block, None);
        (end == DirectEnd::Completed).then_some(block)
    });
    let completed = inflate_blocks(source.doc.source(), source.raws, source.block, false, sink);
    match end {
        DirectEnd::Completed if !completed => (DirectEnd::Stopped, None),
        DirectEnd::Completed => delivery.finish(),
        other => (other, None),
    }
}
