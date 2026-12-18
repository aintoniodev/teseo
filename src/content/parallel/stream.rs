//! Interpretación en flujo de un contenido enorme: se descomprime por
//! trozos, se corta en bloques seguros y cada bloque se interpreta y se une a
//! la escena en cuanto queda aceptado, sin guardar el flujo inflado entero.
//!
//! Si algún bloque no se acepta a la primera, el llamador vuelve al camino
//! general con el contenido completo: aquí no se rehace nada.

use super::merge::IncrementalMerge;
use super::{
    ChunkKind, OutputChunk, ParallelStats, Predicted, Session, SpecTry, TableCounts, predict_state,
};
use crate::content::interp::PathState;
use crate::content::state::GraphicsState;
use crate::document::Document;
use crate::error::Error;
use crate::pages::PageInfo;
use crate::scene::Scene;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Read;
#[cfg(feature = "bench_phases")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;
#[cfg(feature = "bench_phases")]
use std::time::Instant;

/// Tiempos y volúmenes de la última construcción en flujo. Solo se rellenan
/// con la característica `bench_phases`; sin ella quedan a cero.
#[derive(Clone, Copy, Default, Debug)]
pub struct StreamPhases {
    pub inflate: Duration,
    pub copy: Duration,
    pub cut: Duration,
    pub interpret: Duration,
    pub merge: Duration,
    pub blocks: u64,
    pub bytes: u64,
}

#[cfg(feature = "bench_phases")]
static LAST_PHASES: Mutex<Option<StreamPhases>> = Mutex::new(None);

fn last_phases() -> Option<StreamPhases> {
    #[cfg(feature = "bench_phases")]
    {
        *LAST_PHASES.lock().unwrap()
    }
    #[cfg(not(feature = "bench_phases"))]
    {
        None
    }
}

pub fn public_last_phases() -> Option<StreamPhases> {
    last_phases()
}

#[cfg(feature = "bench_phases")]
pub(crate) static C_COPY: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
pub(crate) static C_CUT: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
pub(crate) static C_INFLATE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
pub(crate) static C_INTERP: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
pub(crate) static C_MERGE: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
pub(crate) static C_BLOCKS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "bench_phases")]
pub(crate) static C_BYTES: AtomicU64 = AtomicU64::new(0);

/// Tamaño de bloque objetivo del contenido inflado.
const TARGET_BLOCK: usize = 2 << 20;
/// Tamaño de bloque del contenido ya inflado en paralelo.
const SLICE_BLOCK: usize = 1 << 20;
/// Tope de bytes de bloques esperando intérprete.
const MAX_QUEUE_BYTES: usize = 4 << 20;
/// Máximo de bloques por delante del que consume resultados.
const MAX_AHEAD: usize = 12;
/// Tope duro de un bloque si no aparece un corte seguro.
const MAX_BLOCK: usize = 64 << 20;
/// Tamaño del prefijo para predecir el estado inicial.
const PREDICT_PREFIX: usize = 64 << 10;
/// Tope de contenido comprimido para inflarlo entero en paralelo.
const INFLATED_PARALLEL_LIMIT: usize = 16 << 20;
/// Tope de bytes inflados esperando recomposición en orden. El trozo que la
/// recomposición necesita ahora siempre puede entrar, así que la espera no
/// puede bloquearse.
const MAX_PENDING_BYTES: usize = 4 << 20;

#[derive(Default)]
struct QueueState {
    queue: VecDeque<(usize, Vec<u8>)>,
    queued_bytes: usize,
    produced: usize,
    active: usize,
    consumed: usize,
    finished: bool,
    aborted: bool,
    results: HashMap<usize, SpecTry>,
}

struct Pipeline {
    state: Mutex<QueueState>,
    cond: Condvar,
    buffers: Mutex<Vec<Vec<u8>>>,
}

impl Pipeline {
    fn new() -> Self {
        Self {
            state: Mutex::new(QueueState::default()),
            cond: Condvar::new(),
            buffers: Mutex::new(Vec::new()),
        }
    }

    /// Reutiliza búferes de bloque para no dejar basura en el asignador.
    fn take_buffer(&self, min_capacity: usize) -> Vec<u8> {
        let mut pool = self.buffers.lock().unwrap();
        if let Some(index) = pool.iter().position(|b| b.capacity() >= min_capacity) {
            let mut buf = pool.swap_remove(index);
            buf.clear();
            return buf;
        }
        Vec::with_capacity(min_capacity)
    }

    fn recycle_buffer(&self, mut buf: Vec<u8>) {
        if buf.capacity() > 4 << 20 || buf.capacity() < TARGET_BLOCK {
            return;
        }
        buf.clear();
        let mut pool = self.buffers.lock().unwrap();
        if pool.len() < 6 {
            pool.push(buf);
        }
    }

    fn push_block(&self, block: Vec<u8>) {
        let mut st = self.state.lock().unwrap();
        while !st.aborted && st.queued_bytes >= MAX_QUEUE_BYTES && !st.queue.is_empty() {
            st = self.cond.wait(st).unwrap();
        }
        if st.aborted {
            return;
        }
        let index = st.produced;
        st.produced += 1;
        st.queued_bytes += block.len();
        st.queue.push_back((index, block));
        self.cond.notify_all();
    }

    fn finish(&self) {
        let mut st = self.state.lock().unwrap();
        st.finished = true;
        self.cond.notify_all();
    }

    fn fail(&self) {
        let mut st = self.state.lock().unwrap();
        st.aborted = true;
        self.cond.notify_all();
    }

    fn aborted(&self) -> bool {
        self.state.lock().unwrap().aborted
    }

    fn pop_block(&self) -> Option<(usize, Vec<u8>)> {
        let mut st = self.state.lock().unwrap();
        loop {
            if st.aborted {
                return None;
            }
            if let Some((index, _)) = st.queue.front()
                && *index >= st.consumed + MAX_AHEAD
            {
                st = self.cond.wait(st).unwrap();
                continue;
            }
            if let Some((index, block)) = st.queue.pop_front() {
                st.queued_bytes -= block.len();
                st.active += 1;
                self.cond.notify_all();
                return Some((index, block));
            }
            if st.finished {
                return None;
            }
            st = self.cond.wait(st).unwrap();
        }
    }

    fn mark_consumed(&self, next: usize) {
        let mut st = self.state.lock().unwrap();
        st.consumed = next;
        self.cond.notify_all();
    }

    fn put_result(&self, index: usize, result: SpecTry) {
        let mut st = self.state.lock().unwrap();
        st.results.insert(index, result);
        st.active -= 1;
        self.cond.notify_all();
    }
}

enum Wait {
    Result(SpecTry),
    Done,
    Abort,
}

fn take_next(pipeline: &Pipeline, expected: usize) -> Wait {
    let mut st = pipeline.state.lock().unwrap();
    loop {
        if let Some(result) = st.results.remove(&expected) {
            return Wait::Result(result);
        }
        if st.aborted {
            return Wait::Abort;
        }
        if st.finished && st.queue.is_empty() && st.active == 0 && expected >= st.produced {
            return Wait::Done;
        }
        st = pipeline.cond.wait(st).unwrap();
    }
}

const fn break_table() -> [bool; 256] {
    let mut table = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = b == 0x00
            || b == 0x09
            || b == 0x0a
            || b == 0x0c
            || b == 0x0d
            || b == 0x20
            || b == b'('
            || b == b')'
            || b == b'<'
            || b == b'>'
            || b == b'['
            || b == b']'
            || b == b'{'
            || b == b'}'
            || b == b'/'
            || b == b'%';
        i += 1;
    }
    table
}

static BREAK: [bool; 256] = break_table();

/// Operadores tras los que se puede cerrar un bloque sin dejar texto abierto
/// ni operandos colgando. Se evitan a propósito los de texto (`BT`, `Tf`,
/// `Td`, `Tj`...) salvo `ET`, y `q`/`Q`, `W`/`W*`, `Do` y `sh`.
fn safe_operator(token: &[u8]) -> bool {
    matches!(
        token,
        b"ET"
            | b"re"
            | b"l"
            | b"m"
            | b"h"
            | b"c"
            | b"v"
            | b"y"
            | b"S"
            | b"s"
            | b"f"
            | b"F"
            | b"B"
            | b"b"
            | b"n"
            | b"rg"
            | b"RG"
            | b"g"
            | b"G"
            | b"k"
            | b"K"
            | b"w"
            | b"J"
            | b"j"
            | b"M"
            | b"d"
    )
}

/// Busca el final de un operador seguro a partir de `start`. Los tokens se
/// leen completos; si el último queda cortado por el fin del búfer se espera
/// a más bytes.
fn find_cut(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    let mut i = start.min(len);
    while i < len && !BREAK[bytes[i] as usize] {
        i += 1;
    }
    loop {
        while i < len && BREAK[bytes[i] as usize] {
            i += 1;
        }
        if i >= len {
            return None;
        }
        let begin = i;
        while i < len && !BREAK[bytes[i] as usize] {
            i += 1;
        }
        if i >= len {
            return None;
        }
        if safe_operator(&bytes[begin..i]) {
            return Some(i);
        }
    }
}

/// Trozos ya inflados que esperan turno para recomponer el orden.
struct Reorder {
    state: Mutex<ReorderState>,
    cond: Condvar,
}

#[derive(Default)]
struct ReorderState {
    pending: BTreeMap<u64, Vec<u8>>,
    free: Vec<Vec<u8>>,
    next: u64,
    bytes: usize,
    done: bool,
    cancelled: bool,
}

impl Reorder {
    fn new() -> Self {
        Self {
            state: Mutex::new(ReorderState::default()),
            cond: Condvar::new(),
        }
    }

    fn push(&self, offset: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut st = self.state.lock().unwrap();
        while !st.cancelled
            && offset != st.next
            && st.bytes.saturating_add(bytes.len()) > MAX_PENDING_BYTES
        {
            st = self.cond.wait(st).unwrap();
        }
        if st.cancelled {
            return;
        }
        #[cfg(feature = "bench_phases")]
        let t = Instant::now();
        let mut buffer = st.free.pop().unwrap_or_default();
        buffer.clear();
        buffer.extend_from_slice(bytes);
        st.bytes += buffer.len();
        st.pending.insert(offset, buffer);
        #[cfg(feature = "bench_phases")]
        C_COPY.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        self.cond.notify_all();
    }

    /// Devuelve al montón un búfer ya copiado para no crear basura.
    fn release(&self, mut buffer: Vec<u8>) {
        let mut st = self.state.lock().unwrap();
        if st.free.len() < 64
            && st.free.iter().map(Vec::capacity).sum::<usize>() + buffer.capacity()
                <= MAX_PENDING_BYTES
        {
            buffer.clear();
            st.free.push(buffer);
        }
    }

    fn take(&self) -> Option<Vec<u8>> {
        let mut st = self.state.lock().unwrap();
        loop {
            if st.cancelled {
                return None;
            }
            let next = st.next;
            if let Some(chunk) = st.pending.remove(&next) {
                st.next += chunk.len() as u64;
                st.bytes -= chunk.len();
                self.cond.notify_all();
                return Some(chunk);
            }
            if st.done {
                return None;
            }
            st = self.cond.wait(st).unwrap();
        }
    }

    fn finish(&self) {
        let mut st = self.state.lock().unwrap();
        st.done = true;
        self.cond.notify_all();
    }

    fn cancel(&self) {
        let mut st = self.state.lock().unwrap();
        st.cancelled = true;
        st.pending.clear();
        st.free.clear();
        self.cond.notify_all();
    }
}

/// Hilos dedicados al inflado dentro del camino en flujo.
fn inflate_threads_for(threads: usize) -> usize {
    (threads / 5).clamp(2, 3)
}

/// Infla en paralelo y entrega bloques seguros en orden a la tubería.
fn produce_blocks_parallel(raws: &[&[u8]], pipeline: &Pipeline) -> bool {
    let reorder = Reorder::new();
    std::thread::scope(|scope| {
        let assembler = scope.spawn(|| assemble_blocks(&reorder, pipeline));
        let mut base = 0u64;
        let mut ok = true;
        let threads = crate::pool::thread_count().max(1);
        // Deja núcleos para el intérprete; el inflado no debe acumular
        // demasiados bloques por delante.
        let inflate_threads = inflate_threads_for(threads);
        for raw in raws {
            let start = base;
            #[cfg(feature = "bench_phases")]
            let ti = Instant::now();
            let result =
                crate::flate::inflate_chunks_with_threads(raw, inflate_threads, |offset, bytes| {
                    reorder.push(start + offset, bytes);
                });
            #[cfg(feature = "bench_phases")]
            C_INFLATE.fetch_add(ti.elapsed().as_nanos() as u64, Ordering::Relaxed);
            match result {
                Ok(total) => base += total,
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        crate::flate::release_pools();
        if ok {
            reorder.finish();
        } else {
            reorder.cancel();
            pipeline.fail();
        }
        let assembled = assembler.join().unwrap_or(false);
        ok && assembled
    })
}

fn assemble_blocks(reorder: &Reorder, pipeline: &Pipeline) -> bool {
    let mut current: Vec<u8> = pipeline.take_buffer(TARGET_BLOCK + (1 << 20));
    #[cfg(feature = "bench_phases")]
    let tcut = Instant::now();
    while let Some(piece) = reorder.take() {
        current.extend_from_slice(&piece);
        reorder.release(piece);
        loop {
            if current.len() < TARGET_BLOCK {
                break;
            }
            if let Some(cut) = find_cut(&current, TARGET_BLOCK)
                && cut > 0
                && cut <= current.len()
            {
                let mut next = pipeline.take_buffer(TARGET_BLOCK + (1 << 20));
                next.extend_from_slice(&current[cut..]);
                current.truncate(cut);
                let block = std::mem::replace(&mut current, next);
                pipeline.push_block(block);
                if pipeline.aborted() {
                    reorder.cancel();
                    return false;
                }
                continue;
            }
            if current.len() >= MAX_BLOCK {
                reorder.cancel();
                pipeline.fail();
                return false;
            }
            break;
        }
    }
    #[cfg(feature = "bench_phases")]
    C_CUT.fetch_add(tcut.elapsed().as_nanos() as u64, Ordering::Relaxed);
    if pipeline.aborted() {
        reorder.cancel();
        return false;
    }
    if !current.is_empty() {
        pipeline.push_block(current);
    } else {
        pipeline.recycle_buffer(current);
    }
    pipeline.finish();
    true
}

/// Infla los flujos de un contenido pequeño en paralelo; `None` si no toca
/// o si algún flujo no se deja inflar.
fn inflate_raws(raws: &[&[u8]]) -> Option<Vec<u8>> {
    let raw_total: usize = raws.iter().map(|r| r.len()).sum();
    if raw_total > INFLATED_PARALLEL_LIMIT {
        return None;
    }
    let parts: Vec<Result<Vec<u8>, Error>> = crate::pool::parallel_map(raws.len(), |i| {
        let raw = raws[i];
        crate::flate::inflate_parallel(raw, Some(raw.len().saturating_mul(4)))
    });
    let mut data = Vec::new();
    for part in parts {
        match part {
            Ok(out) => data.extend_from_slice(&out),
            Err(_) => return None,
        }
    }
    Some(data)
}

/// Reparte un contenido ya inflado en bloques seguros y los entrega al
/// intérprete; evita la descompresión en serie cuando el flujo es pequeño.
fn produce_blocks_slice(data: &[u8], pipeline: &Pipeline) {
    let mut pos = 0usize;
    while data.len() - pos > SLICE_BLOCK {
        let Some(cut) = find_cut(data, pos + SLICE_BLOCK) else {
            // Sin operador seguro hasta el final: el resto va en un bloque,
            // con el mismo tope que el camino en streaming.
            if data.len() - pos >= MAX_BLOCK {
                pipeline.fail();
                return;
            }
            break;
        };
        if cut <= pos || cut > data.len() {
            pipeline.fail();
            return;
        }
        pipeline.push_block(data[pos..cut].to_vec());
        pos = cut;
    }
    if pos < data.len() {
        pipeline.push_block(data[pos..].to_vec());
    }
    pipeline.finish();
}

fn decode_prefix(raws: &[&[u8]]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(PREDICT_PREFIX + 1024);
    let mut buf = vec![0u8; PREDICT_PREFIX];
    for raw in raws {
        if out.len() >= PREDICT_PREFIX {
            break;
        }
        let mut decoder = crate::flate::Decoder::new(raw).ok()?;
        while out.len() < PREDICT_PREFIX {
            let n = decoder.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            let take = (PREDICT_PREFIX - out.len()).min(n);
            out.extend_from_slice(&buf[..take]);
            if take < n {
                return Some(out);
            }
        }
    }
    Some(out)
}

/// Construye la escena de un contenido Flate enorme en flujo. Devuelve `None`
/// si conviene seguir por el camino general (un hilo, otro filtro, error o un
/// bloque que no se puede aceptar a la primera).
pub(crate) fn build_scene_streaming(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
) -> Result<Option<Scene>, Error> {
    #[cfg(feature = "bench_phases")]
    {
        *LAST_PHASES.lock().unwrap() = None;
    }
    let threads = crate::pool::thread_count();
    if threads <= 1 {
        return Ok(None);
    }
    let Some(prefix) = decode_prefix(raws) else {
        return Ok(None);
    };
    let mut chunks = vec![prefix, vec![b' ']];
    let total: u64 = chunks.iter().map(|c| c.len() as u64).sum();
    let predicted = predict_state(doc, page, &chunks, total);
    chunks.clear();
    let preloaded = inflate_raws(raws);

    let pipeline = Pipeline::new();
    let mut session = Session {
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
    };
    let recycled: Mutex<Vec<Scene>> = Mutex::new(Vec::new());
    let mut merger = IncrementalMerge::new();
    let preloaded_ref = preloaded.as_deref();
    let pipeline_ref = &pipeline;
    #[cfg(feature = "bench_phases")]
    for (a, _) in [
        (&C_COPY, 0),
        (&C_CUT, 0),
        (&C_INFLATE, 0),
        (&C_INTERP, 0),
        (&C_MERGE, 0),
        (&C_BLOCKS, 0),
        (&C_BYTES, 0),
    ] {
        a.store(0, Ordering::Relaxed);
    }
    let completed = std::thread::scope(|scope| {
        scope.spawn(move || {
            if let Some(data) = preloaded_ref {
                produce_blocks_slice(data, pipeline_ref);
            } else {
                produce_blocks_parallel(raws, pipeline_ref);
            }
        });
        let workers = threads
            .saturating_sub(inflate_threads_for(threads) + 1)
            .clamp(1, MAX_AHEAD);
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some((index, block)) = pipeline.pop_block() {
                    #[cfg(feature = "bench_phases")]
                    let t = Instant::now();
                    #[cfg(feature = "bench_phases")]
                    C_BLOCKS.fetch_add(1, Ordering::Relaxed);
                    #[cfg(feature = "bench_phases")]
                    C_BYTES.fetch_add(block.len() as u64, Ordering::Relaxed);
                    let scene = recycled.lock().unwrap().pop().unwrap_or_default();
                    let result =
                        run_stream_block(doc, page, block, &predicted, scene, pipeline_ref);
                    #[cfg(feature = "bench_phases")]
                    C_INTERP.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    pipeline.put_result(index, result);
                }
            });
        }
        let ok = consume_results(&pipeline, &predicted, &mut session, &mut merger, &recycled);
        pipeline.fail();
        ok
    });
    if !completed {
        return Ok(None);
    }
    session.stats.chunks = session.stats.accepted_first;
    let mut scene = merger.finish(page.group);
    if scene.nodes.is_empty() {
        scene.nodes.push(crate::scene::Node::default());
    }
    scene.nodes[0].group = page.group;
    scene.validate()?;
    #[cfg(feature = "bench_phases")]
    {
        *LAST_PHASES.lock().unwrap() = Some(StreamPhases {
            inflate: Duration::from_nanos(C_INFLATE.load(Ordering::Relaxed)),
            copy: Duration::from_nanos(C_COPY.load(Ordering::Relaxed)),
            cut: Duration::from_nanos(C_CUT.load(Ordering::Relaxed)),
            interpret: Duration::from_nanos(C_INTERP.load(Ordering::Relaxed)),
            merge: Duration::from_nanos(C_MERGE.load(Ordering::Relaxed)),
            blocks: C_BLOCKS.load(Ordering::Relaxed),
            bytes: C_BYTES.load(Ordering::Relaxed),
        });
    }
    Ok(Some(scene))
}

fn run_stream_block(
    doc: &Document,
    page: &PageInfo,
    block: Vec<u8>,
    predicted: &Predicted,
    mut scene: Scene,
    pipeline: &Pipeline,
) -> SpecTry {
    scene.matrices.clear();
    scene.matrices.push(crate::geom::Matrix::identity());
    scene.nodes.truncate(1);
    scene.nodes[0] = crate::scene::Node::default();
    let end = block.len() as u64;
    let chunks = [block];
    let range = super::ExecRange { start: 0, end };
    let result = super::run_spec_chunk_scene(doc, page, &chunks, &range, predicted, scene, false);
    let [block] = chunks;
    pipeline.recycle_buffer(block);
    result
}

fn consume_results(
    pipeline: &Pipeline,
    predicted: &Predicted,
    session: &mut Session,
    merger: &mut IncrementalMerge,
    recycled: &Mutex<Vec<Scene>>,
) -> bool {
    let mut expected = 0usize;
    loop {
        match take_next(pipeline, expected) {
            Wait::Result(SpecTry::Ready(chunk)) => {
                #[cfg(feature = "bench_phases")]
                let t = Instant::now();
                let Some((scene, ops, path_override, bases)) =
                    session.accept_spec(*chunk, predicted)
                else {
                    return false;
                };
                let empty = merger.append(OutputChunk {
                    kind: ChunkKind::Spec,
                    scene,
                    ops,
                    path_override,
                    bases,
                });
                recycled.lock().unwrap().push(empty);
                #[cfg(feature = "bench_phases")]
                C_MERGE.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                session.stats.accepted_first += 1;
                expected += 1;
                pipeline.mark_consumed(expected);
            }
            Wait::Result(SpecTry::NotReady) => {
                return false;
            }
            Wait::Done => return true,
            Wait::Abort => return false,
        }
    }
}
