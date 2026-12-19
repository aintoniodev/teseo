//! Interpretación en flujo de un contenido enorme: se descomprime por
//! trozos, se corta en bloques seguros y cada bloque se interpreta y se une a
//! la escena en cuanto queda aceptado, sin guardar el flujo inflado entero.
//!
//! Si algún bloque no se acepta a la primera, el llamador vuelve al camino
//! general con el contenido completo: aquí no se rehace nada.

use super::cut::{Cutter, Uncuttable, find_likely_operator};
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
use crate::source::Source;
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::{Condvar, Mutex};

/// Tamaño de bloque del contenido ya inflado en paralelo.
const SLICE_BLOCK: usize = 1 << 20;
/// Tope duro de un bloque si no aparece un corte seguro.
const MAX_BLOCK: usize = 64 << 20;
/// Tamaño del prefijo para predecir el estado inicial.
const PREDICT_PREFIX: usize = 64 << 10;
/// Tope de contenido comprimido para inflarlo entero en paralelo.
const INFLATED_PARALLEL_LIMIT: usize = 16 << 20;

/// Tamaños de la tubería de bloques.
#[derive(Clone, Copy)]
pub(super) struct PipelineLimits {
    /// Tamaño de bloque objetivo del contenido inflado.
    pub(super) target_block: usize,
    /// Tope de bytes de bloques esperando intérprete.
    pub(super) max_queue_bytes: usize,
    /// Máximo de bloques por delante del que consume resultados.
    pub(super) max_ahead: usize,
    /// Cortar solo fuera de cadenas y comentarios. Quien no lo pide debe
    /// rechazar el bloque que acabe dentro de uno.
    pub(super) checked_cuts: bool,
}

/// Límites para construir la escena entera: bloques grandes y mucha cola.
const SCENE_LIMITS: PipelineLimits = PipelineLimits {
    target_block: 2 << 20,
    max_queue_bytes: 8 << 20,
    max_ahead: 12,
    checked_cuts: true,
};

struct QueueState<R> {
    queue: VecDeque<(usize, Vec<u8>)>,
    queued_bytes: usize,
    produced: usize,
    active: usize,
    consumed: usize,
    finished: bool,
    aborted: bool,
    results: HashMap<usize, R>,
}

impl<R> Default for QueueState<R> {
    fn default() -> Self {
        Self {
            queue: VecDeque::new(),
            queued_bytes: 0,
            produced: 0,
            active: 0,
            consumed: 0,
            finished: false,
            aborted: false,
            results: HashMap::new(),
        }
    }
}

/// Tubería de bloques inflados: un productor, varios intérpretes que dejan
/// un resultado `R` por bloque y un consumidor que los toma en orden.
pub(super) struct Pipeline<R = SpecTry> {
    state: Mutex<QueueState<R>>,
    cond: Condvar,
    limits: PipelineLimits,
    /// Búferes de bloques ya interpretados, para no pedir memoria nueva por
    /// cada bloque.
    spare: Mutex<Vec<Vec<u8>>>,
}

/// Búferes de bloque que se guardan para reutilizar.
const SPARE_BLOCKS: usize = 8;

impl<R> Pipeline<R> {
    pub(super) fn new(limits: PipelineLimits) -> Self {
        Self {
            state: Mutex::new(QueueState::default()),
            cond: Condvar::new(),
            limits,
            spare: Mutex::new(Vec::new()),
        }
    }

    /// Devuelve el búfer de un bloque ya interpretado.
    pub(super) fn recycle(&self, block: Vec<u8>) {
        let mut spare = self.spare.lock().unwrap();
        if spare.len() < SPARE_BLOCKS {
            spare.push(block);
        }
    }

    fn push_block(&self, block: Vec<u8>) {
        let mut st = self.state.lock().unwrap();
        while !st.aborted && st.queued_bytes >= self.limits.max_queue_bytes && !st.queue.is_empty()
        {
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

    pub(super) fn finish(&self) {
        let mut st = self.state.lock().unwrap();
        st.finished = true;
        self.cond.notify_all();
    }

    pub(super) fn fail(&self) {
        let mut st = self.state.lock().unwrap();
        st.aborted = true;
        self.cond.notify_all();
    }

    pub(super) fn aborted(&self) -> bool {
        self.state.lock().unwrap().aborted
    }

    pub(super) fn pop_block(&self) -> Option<(usize, Vec<u8>)> {
        let mut st = self.state.lock().unwrap();
        loop {
            if st.aborted {
                return None;
            }
            if let Some((index, _)) = st.queue.front()
                && *index >= st.consumed + self.limits.max_ahead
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

    pub(super) fn mark_consumed(&self, next: usize) {
        let mut st = self.state.lock().unwrap();
        st.consumed = next;
        self.cond.notify_all();
    }

    pub(super) fn put_result(&self, index: usize, result: R) {
        let mut st = self.state.lock().unwrap();
        st.results.insert(index, result);
        st.active -= 1;
        self.cond.notify_all();
    }
}

pub(super) enum Wait<R = SpecTry> {
    Result(R),
    Done,
    Abort,
}

pub(super) fn take_next<R>(pipeline: &Pipeline<R>, expected: usize) -> Wait<R> {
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

/// Trozo de salida inflada que se pide cada vez al descompresor: pequeño,
/// para que el resto que pasa al bloque siguiente tras un corte sea corto.
const PIECE: usize = 64 << 10;

/// Destino de los bloques ya cortados: la tubería o un consumidor en serie.
pub(super) trait BlockSink {
    /// Entrega un bloque; `false` si hay que dejar de producir.
    fn push(&mut self, block: Vec<u8>) -> bool;
    /// Búfer vacío para el bloque siguiente, si hay alguno para reutilizar.
    fn spare(&mut self) -> Vec<u8> {
        Vec::new()
    }
}

/// Consumidor en serie: cada bloque se procesa en cuanto se corta y la
/// función devuelve su búfer para el siguiente, o `None` si hay que parar.
pub(super) struct SinkFn<F> {
    consume: F,
    spare: Vec<u8>,
}

impl<F: FnMut(Vec<u8>) -> Option<Vec<u8>>> SinkFn<F> {
    pub(super) fn new(consume: F) -> Self {
        Self {
            consume,
            spare: Vec::new(),
        }
    }
}

impl<F: FnMut(Vec<u8>) -> Option<Vec<u8>>> BlockSink for SinkFn<F> {
    fn push(&mut self, block: Vec<u8>) -> bool {
        match (self.consume)(block) {
            Some(spare) => {
                self.spare = spare;
                true
            }
            None => false,
        }
    }

    fn spare(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.spare)
    }
}

impl<R> BlockSink for &Pipeline<R> {
    fn push(&mut self, block: Vec<u8>) -> bool {
        self.push_block(block);
        !self.aborted()
    }

    fn spare(&mut self) -> Vec<u8> {
        self.spare.lock().unwrap().pop().unwrap_or_default()
    }
}

struct Chunker<S> {
    sink: S,
    target: usize,
    current: Vec<u8>,
    cutter: Cutter,
    checked: bool,
}

impl<S: BlockSink> Chunker<S> {
    fn new(sink: S, target: usize, checked: bool) -> Self {
        Self {
            sink,
            target,
            current: Vec::with_capacity(target + 2 * PIECE),
            cutter: Cutter::default(),
            checked,
        }
    }

    /// Añade inflado y corta un bloque si ya hay bastante; `false` si el
    /// destino no quiere más o no aparece un corte seguro.
    fn feed(&mut self, piece: &[u8]) -> bool {
        self.current.extend_from_slice(piece);
        // Con bloques más pequeños que una pieza, salen varios por pieza.
        while self.current.len() >= self.target {
            let cut = match self.find_cut() {
                Ok(Some(cut)) => cut,
                Ok(None) => return self.current.len() < MAX_BLOCK,
                Err(Uncuttable) => return false,
            };
            let mut next = self.sink.spare();
            next.clear();
            next.reserve(self.target + 2 * PIECE);
            next.extend_from_slice(&self.current[cut..]);
            self.current.truncate(cut);
            let block = std::mem::replace(&mut self.current, next);
            if !self.sink.push(block) {
                return false;
            }
        }
        true
    }

    /// Aparte para que no estorbe al inflado al integrarse.
    #[inline(never)]
    fn find_cut(&mut self) -> Result<Option<usize>, Uncuttable> {
        if self.checked {
            self.cutter.cut(&self.current, self.target)
        } else {
            Ok(find_likely_operator(&self.current, self.target))
        }
    }

    /// Separa un flujo del siguiente como el lector general, para el que la
    /// frontera acaba cualquier pieza y cualquier comentario; `false` si
    /// quedaba una cadena abierta, que él rechaza.
    fn end_stream(&mut self) -> bool {
        if !self.cutter.closes(&self.current) {
            return false;
        }
        self.current.push(b'\n');
        true
    }

    fn finish(&mut self) -> bool {
        if self.current.is_empty() {
            return true;
        }
        let mut block = std::mem::take(&mut self.current);
        // Un comentario que llega al final del contenido no es un mal corte.
        block.push(b'\n');
        self.sink.push(block)
    }
}

/// Infla `reader` entero y lo entrega por bloques; `false` si falla.
fn pump<S: BlockSink>(reader: &mut impl Read, chunker: &mut Chunker<S>, buf: &mut [u8]) -> bool {
    loop {
        let start = std::time::Instant::now();
        let step = reader.read(buf);
        super::render::add_phase(super::render::Phase::Inflate, start);
        match step {
            Ok(0) => return true,
            Ok(n) => {
                if !chunker.feed(&buf[..n]) {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}

/// Comprimido a partir del que un flujo se infla en paralelo: por debajo no
/// compensa la CPU de la decodificación en dos pasadas.
const PARALLEL_STREAM: usize = 16 << 20;
/// Hilos a partir de los que el inflado en paralelo gana tiempo.
const PARALLEL_THREADS: usize = 4;

fn inflates_in_parallel(raw: &[u8]) -> bool {
    raw.len() >= PARALLEL_STREAM && crate::pool::thread_count() >= PARALLEL_THREADS
}

/// Como `pump`, sin copia intermedia: el lector en orden presta sus trozos.
/// La fase de inflado mide aquí solo la espera.
fn pump_ordered<S: BlockSink>(
    reader: &mut crate::flate::OrderedReader<'_, '_>,
    chunker: &mut Chunker<S>,
) -> bool {
    loop {
        let start = std::time::Instant::now();
        let step = reader.next_slice(PIECE);
        super::render::add_phase(super::render::Phase::Inflate, start);
        match step {
            Ok([]) => return true,
            Ok(piece) => {
                if !chunker.feed(piece) {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
}

/// Infla los flujos y los corta en bloques seguros de unos `target` bytes.
/// Si un flujo sale del archivo, se lee por ventanas con `read_at` en vez de
/// por el mapeo, para que el contenido comprimido no quede en memoria
/// residente. Devuelve `false` si algo falla o el destino se detiene.
pub(super) fn inflate_blocks(
    source: &Source,
    raws: &[&[u8]],
    target: usize,
    checked: bool,
    sink: impl BlockSink,
) -> bool {
    let mut chunker = Chunker::new(sink, target, checked);
    let mut buf = vec![0u8; PIECE];
    for (i, raw) in raws.iter().enumerate() {
        if i > 0 && !chunker.end_stream() {
            return false;
        }
        let ok = match source.offset_of(raw) {
            _ if inflates_in_parallel(raw) => {
                crate::flate::inflate_ordered(raw, |reader| pump_ordered(reader, &mut chunker))
            }
            Some(offset) => {
                let fetch = |at: usize, out: &mut [u8]| source.read_at(offset + at, out);
                match crate::flate::WindowDecoder::new(raw.len(), fetch) {
                    Ok(mut decoder) => pump(&mut decoder, &mut chunker, &mut buf),
                    Err(_) => false,
                }
            }
            None => match crate::flate::Decoder::new(raw) {
                Ok(mut decoder) => pump(&mut decoder, &mut chunker, &mut buf),
                Err(_) => false,
            },
        };
        if !ok {
            return false;
        }
    }
    chunker.finish()
}

/// Productor de la tubería: infla, corta y avisa del final o del fallo.
pub(super) fn produce_blocks<R>(source: &Source, raws: &[&[u8]], pipeline: &Pipeline<R>) {
    let limits = pipeline.limits;
    if inflate_blocks(
        source,
        raws,
        limits.target_block,
        limits.checked_cuts,
        pipeline,
    ) && !pipeline.aborted()
    {
        pipeline.finish();
    } else {
        pipeline.fail();
    }
}

/// Infla los flujos de un contenido pequeño en paralelo; `None` si no toca
/// o si algún flujo no se deja inflar.
pub(super) fn inflate_raws(raws: &[&[u8]]) -> Option<Vec<u8>> {
    let raw_total: usize = raws.iter().map(|r| r.len()).sum();
    if raw_total > INFLATED_PARALLEL_LIMIT {
        return None;
    }
    let parts: Vec<Result<Vec<u8>, Error>> = crate::pool::parallel_map(raws.len(), |i| {
        let raw = raws[i];
        crate::flate::inflate_parallel(raw, Some(raw.len().saturating_mul(4)))
    });
    let parts = parts.into_iter().collect::<Result<Vec<_>, _>>().ok()?;
    // Con los separadores contados: crecer sobre la marcha copiaría de más.
    let mut data = Vec::with_capacity(parts.iter().map(|part| part.len() + 1).sum());
    for (i, part) in parts.into_iter().enumerate() {
        // Como `Chunker::end_stream`.
        if i > 0 {
            if !Cutter::default().closes(&data) {
                return None;
            }
            data.push(b'\n');
        }
        data.extend_from_slice(&part);
    }
    Some(data)
}

/// Reparte un contenido ya inflado en bloques seguros y los entrega al
/// intérprete; evita la descompresión en serie cuando el flujo es pequeño.
pub(super) fn produce_blocks_slice(data: &[u8], pipeline: &Pipeline) {
    if slice_blocks(data, pipeline) && !pipeline.aborted() {
        pipeline.finish();
    } else {
        pipeline.fail();
    }
}

/// Corta un contenido ya inflado en bloques seguros de `SLICE_BLOCK` bytes.
pub(super) fn slice_blocks(data: &[u8], mut sink: impl BlockSink) -> bool {
    let mut pos = 0usize;
    let mut cutter = Cutter::default();
    while data.len() - pos > SLICE_BLOCK {
        let Ok(found) = cutter.cut(&data[pos..], SLICE_BLOCK) else {
            return false;
        };
        let Some(cut) = found.map(|cut| pos + cut) else {
            // Sin operador seguro hasta el final: el resto va en un bloque,
            // con el mismo tope que el camino en streaming.
            if data.len() - pos >= MAX_BLOCK {
                return false;
            }
            break;
        };
        if !sink.push(data[pos..cut].to_vec()) {
            return false;
        }
        pos = cut;
    }
    pos >= data.len() || sink.push(data[pos..].to_vec())
}

pub(super) fn decode_prefix(raws: &[&[u8]]) -> Option<Vec<u8>> {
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

    let pipeline = Pipeline::new(SCENE_LIMITS);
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
    let completed = std::thread::scope(|scope| {
        scope.spawn(move || {
            if let Some(data) = preloaded_ref {
                produce_blocks_slice(data, pipeline_ref);
            } else {
                produce_blocks(doc.source(), raws, pipeline_ref);
            }
        });
        for _ in 0..threads.clamp(1, SCENE_LIMITS.max_ahead) {
            scope.spawn(|| {
                while let Some((index, block)) = pipeline.pop_block() {
                    let scene = recycled.lock().unwrap().pop().unwrap_or_default();
                    let (result, block) = run_stream_block(doc, page, block, &predicted, scene);
                    pipeline.recycle(block);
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
    Ok(Some(scene))
}

pub(super) fn run_stream_block(
    doc: &Document,
    page: &PageInfo,
    block: Vec<u8>,
    predicted: &Predicted,
    mut scene: Scene,
) -> (SpecTry, Vec<u8>) {
    scene.matrices.clear();
    scene.matrices.push(crate::geom::Matrix::identity());
    scene.nodes.truncate(1);
    scene.nodes[0] = crate::scene::Node::default();
    let end = block.len() as u64;
    let chunks = [block];
    let range = super::ExecRange { start: 0, end };
    let result = super::run_spec_chunk_scene(doc, page, &chunks, &range, predicted, scene, false);
    let [block] = chunks;
    (result, block)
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
