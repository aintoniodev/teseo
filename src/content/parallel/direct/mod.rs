//! Intérprete directo del camino en flujo.
//!
//! Cada bloque inflado se lee y se ejecuta en una sola pasada que deja la
//! escena mínima que dibujan las bandas, sin construir el estado especulativo
//! del intérprete general. Los bloques se interpretan en paralelo suponiendo
//! el estado inicial; quien los consume en orden comprueba la suposición con
//! el estado real y, si falla, repite el bloque con ese estado. El resultado
//! es el mismo que interpretando en serie, con cualquier número de hilos.
//!
//! Si el contenido usa algo que este intérprete no sabe, devuelve
//! `DirectEnd::Unsupported` y el llamador vuelve al intérprete general.

mod exec;
mod lex;
mod res;
mod session;
mod text;

use super::OutputChunk;
use super::render::{
    OpenPath, Phase, STREAM_LIMITS, ScenePool, add_phase, count_block, count_redo,
};
use super::stream::{
    Pipeline, PipelineLimits, SinkFn, Wait, inflate_blocks, produce_blocks, take_next,
};
use crate::document::Document;
use crate::pages::PageInfo;
use exec::{BlockOut, Fail, run_block};
use res::Resources;
use session::Session;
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
    /// Interpretado ya con el estado real.
    exact: bool,
}

fn take_scene(pool: &ScenePool) -> crate::scene::Scene {
    pool.lock().unwrap().pop().unwrap_or_default()
}

/// Interpreta un bloque con el estado real de la sesión.
fn run_exact(
    res: &Resources<'_>,
    session: &Session,
    block: &[u8],
    pool: &ScenePool,
    phase: Phase,
) -> Result<BlockOut, Fail> {
    let start = Instant::now();
    let exact = session.exact_start();
    let result = run_block(res, block, take_scene(pool), Some(&exact));
    add_phase(phase, start);
    if let Phase::Redo = phase {
        count_redo();
    }
    result.map_err(|_| Fail::Unsupported)
}

/// Acepta un bloque en orden: comprueba lo supuesto, lo repite si hace falta
/// y se lo pasa a `on_chunk` con el trazado abierto.
fn deliver(
    res: &Resources<'_>,
    session: &mut Session,
    tried: &Tried,
    result: Result<BlockOut, Fail>,
    pool: &ScenePool,
    on_chunk: &mut impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> DirectEnd {
    let (out, exact) = match result {
        Ok(out) if tried.exact => (out, true),
        Ok(out) if session.matches(&out) => (out, false),
        Ok(out) => {
            super::render::return_scene(pool, out.scene);
            match run_exact(res, session, &tried.block, pool, Phase::Redo) {
                Ok(out) => (out, true),
                Err(_) => return DirectEnd::Unsupported,
            }
        }
        Err(Fail::NotReady) => match run_exact(res, session, &tried.block, pool, Phase::Redo) {
            Ok(out) => (out, true),
            Err(_) => return DirectEnd::Unsupported,
        },
        Err(Fail::Unsupported) => return DirectEnd::Unsupported,
    };
    let Ok((chunk, reset)) = session.accept(out, exact) else {
        return DirectEnd::Unsupported;
    };
    let open = OpenPath {
        builder: &mut session.path,
        ctm: session.path_ctm,
        open: session.has_path,
        reset,
    };
    if on_chunk(chunk, open) {
        DirectEnd::Completed
    } else {
        DirectEnd::Stopped
    }
}

/// Recorre el contenido con `interpreters` hilos de intérprete y entrega los
/// bloques en orden a `on_chunk`.
pub(crate) fn stream_direct(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    interpreters: usize,
    block: usize,
    pool: &ScenePool,
    mut on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> DirectEnd {
    let res = Resources::new(doc, page);
    let pipeline: Pipeline<Tried> = Pipeline::new(PipelineLimits {
        target_block: block,
        checked_cuts: false,
        ..STREAM_LIMITS
    });
    let work = |index: usize, block: Vec<u8>| {
        let start = Instant::now();
        let span = crate::trace::span("interp", index);
        let result = run_block(&res, &block, take_scene(pool), None);
        drop(span);
        add_phase(Phase::Interpret, start);
        count_block();
        let tried = Tried {
            result,
            block,
            exact: false,
        };
        pipeline.put_result(index, tried);
    };
    let work = &work;
    thread::scope(|scope| {
        let pipeline = &pipeline;
        let res = &res;
        scope.spawn(move || produce_blocks(doc.source(), raws, pipeline, work));
        for _ in 0..interpreters.max(1) {
            scope.spawn(move || {
                crate::trace::role("interp");
                pipeline.serve(work)
            });
        }
        let _guard = pipeline.abort_on_panic();
        let mut session = Session::new();
        let mut expected = 0usize;
        loop {
            match take_next(pipeline, expected) {
                Wait::Result(mut tried) => {
                    let result = std::mem::replace(&mut tried.result, Err(Fail::NotReady));
                    let span = crate::trace::span("deliver", expected);
                    let end = deliver(res, &mut session, &tried, result, pool, &mut on_chunk);
                    drop(span);
                    pipeline.recycle(tried.block);
                    if end != DirectEnd::Completed {
                        pipeline.fail();
                        return end;
                    }
                    expected += 1;
                    pipeline.mark_consumed(expected);
                }
                Wait::Done => return DirectEnd::Completed,
                Wait::Abort => return DirectEnd::Stopped,
            }
        }
    })
}

/// Igual que `stream_direct`, todo en el hilo que llama y con el estado real
/// desde el principio. Los bloques son los mismos que en la tubería.
pub(crate) fn stream_direct_serial(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    block: usize,
    pool: &ScenePool,
    mut on_chunk: impl FnMut(OutputChunk, OpenPath<'_>) -> bool,
) -> DirectEnd {
    let res = Resources::new(doc, page);
    let mut session = Session::new();
    let mut end = DirectEnd::Completed;
    let sink = SinkFn::new(|block: Vec<u8>| {
        count_block();
        let result = run_exact(&res, &session, &block, pool, Phase::Interpret);
        let tried = Tried {
            result: Err(Fail::NotReady),
            block,
            exact: true,
        };
        end = deliver(&res, &mut session, &tried, result, pool, &mut on_chunk);
        (end == DirectEnd::Completed).then_some(tried.block)
    });
    let completed = inflate_blocks(doc.source(), raws, block, false, sink);
    match end {
        DirectEnd::Completed if !completed => DirectEnd::Stopped,
        other => other,
    }
}
