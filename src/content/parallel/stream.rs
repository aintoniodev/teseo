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
use crate::handoff::Signal;
use crate::pages::PageInfo;
use crate::scene::Scene;
use crate::source::Source;
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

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

/// Lo que gira el productor con la cola llena antes de interpretar él mismo
/// un bloque. Las demás esperas giran lo que cuesta despertar, que aprenden.
const HELP_AFTER: Duration = Duration::from_micros(30);
const SPIN: Duration = Duration::ZERO;

/// Tubería de bloques inflados: un productor, varios intérpretes que dejan
/// un resultado `R` por bloque y un consumidor que los toma en orden.
pub(super) struct Pipeline<R = SpecTry> {
    state: Mutex<QueueState<R>>,
    /// Para los intérpretes: hay un bloque, avanzó la ventana o se acabó.
    work: Signal,
    /// Para el productor: la cola bajó a la mitad o se abortó.
    space: Signal,
    /// Para quien toma los resultados en orden.
    results: Signal,
    limits: PipelineLimits,
    /// Búferes de bloques ya interpretados, para no pedir memoria nueva por
    /// cada bloque.
    spare: Mutex<Vec<Vec<u8>>>,
}

/// Búferes de bloque que se guardan para reutilizar.
const SPARE_BLOCKS: usize = 8;

impl<R> Pipeline<R> {
    pub(super) fn new(mut limits: PipelineLimits) -> Self {
        limits.max_queue_bytes = crate::trace::knob("QMB", limits.max_queue_bytes >> 20) << 20;
        limits.max_ahead = crate::trace::knob("AHEADBLK", limits.max_ahead);
        Self {
            state: Mutex::new(QueueState::default()),
            work: Signal::default(),
            space: Signal::default(),
            results: Signal::default(),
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

    /// Avisa a todas las etapas.
    fn notify_all(&self) {
        self.work.notify();
        self.space.notify();
        self.results.notify();
    }

    /// Mientras viva, si el hilo muere por un pánico aborta la tubería: así
    /// las demás etapas terminan en vez de esperar un bloque que no llegará.
    pub(super) fn abort_on_panic(&self) -> AbortOnPanic<'_, R> {
        AbortOnPanic(self)
    }

    /// Entrega un bloque. Con la cola llena, en vez de dormir hasta que haya
    /// sitio, el productor interpreta él mismo un bloque con `help`; solo
    /// duerme si no hay ninguno que pueda tomar.
    fn push_block(&self, block: Vec<u8>, help: &dyn Fn(usize, Vec<u8>)) {
        let mut st = self.state.lock().unwrap();
        loop {
            if st.aborted {
                return;
            }
            if st.queued_bytes < self.limits.max_queue_bytes || st.queue.is_empty() {
                break;
            }
            let (guard, notified) = self.space.spin_wait(&self.state, st, HELP_AFTER);
            st = guard;
            if notified {
                continue;
            }
            if let Some((index, taken)) = self.poll_block(&mut st) {
                drop(st);
                help(index, taken);
                st = self.state.lock().unwrap();
            } else {
                st = self.space.wait(&self.state, st, SPIN);
            }
        }
        let index = st.produced;
        st.produced += 1;
        st.queued_bytes += block.len();
        st.queue.push_back((index, block));
        self.work.notify_one();
    }

    pub(super) fn finish(&self) {
        let mut st = self.state.lock().unwrap();
        st.finished = true;
        self.notify_all();
    }

    pub(super) fn fail(&self) {
        // Se llama también mientras un hilo muere por un pánico: un cerrojo
        // envenenado no puede provocar otro, que abortaría el proceso.
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.aborted = true;
        self.notify_all();
    }

    pub(super) fn aborted(&self) -> bool {
        self.state.lock().unwrap().aborted
    }

    /// Toma el primer bloque si la ventana de lectura por delante del
    /// consumidor lo permite.
    fn poll_block(&self, st: &mut QueueState<R>) -> Option<(usize, Vec<u8>)> {
        let (index, _) = st.queue.front()?;
        if *index >= st.consumed + self.limits.max_ahead {
            return None;
        }
        let (index, block) = st.queue.pop_front()?;
        st.queued_bytes -= block.len();
        st.active += 1;
        // Al productor solo se le despierta con la cola a la mitad: así
        // trabaja de una tirada en vez de una vez por bloque.
        if st.queued_bytes <= self.limits.max_queue_bytes / 2 {
            self.space.notify_one();
        }
        Some((index, block))
    }

    pub(super) fn pop_block(&self) -> Option<(usize, Vec<u8>)> {
        let mut st = self.state.lock().unwrap();
        loop {
            if st.aborted {
                return None;
            }
            if let Some(block) = self.poll_block(&mut st) {
                return Some(block);
            }
            if st.finished && st.queue.is_empty() {
                return None;
            }
            st = self.work.wait(&self.state, st, SPIN);
        }
    }

    /// Hilo intérprete: toma bloques y los trabaja con `work` hasta que no
    /// quedan.
    pub(super) fn serve(&self, work: &dyn Fn(usize, Vec<u8>)) {
        let _guard = self.abort_on_panic();
        loop {
            let span = crate::trace::span("wait_block", 0);
            let taken = self.pop_block();
            drop(span);
            let Some((index, block)) = taken else { break };
            work(index, block);
        }
    }

    pub(super) fn mark_consumed(&self, next: usize) {
        let mut st = self.state.lock().unwrap();
        st.consumed = next;
        self.work.notify();
        // Con la cola llena, la ventana abierta le da al productor un bloque
        // que interpretar.
        if st.queued_bytes >= self.limits.max_queue_bytes {
            self.space.notify();
        }
    }

    pub(super) fn put_result(&self, index: usize, result: R) {
        let mut st = self.state.lock().unwrap();
        st.results.insert(index, result);
        st.active -= 1;
        self.results.notify();
    }
}

/// Ver `Pipeline::abort_on_panic`.
pub(super) struct AbortOnPanic<'a, R>(&'a Pipeline<R>);

impl<R> Drop for AbortOnPanic<'_, R> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.fail();
        }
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
        let span = crate::trace::span("wait_result", expected);
        st = pipeline.results.wait(&pipeline.state, st, SPIN);
        drop(span);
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

/// Destino de bloques que es la tubería: con la cola llena, el productor
/// interpreta bloques con `help` en vez de dormir.
pub(super) struct Feeder<'a, R> {
    pipeline: &'a Pipeline<R>,
    help: &'a dyn Fn(usize, Vec<u8>),
}

impl<R> BlockSink for Feeder<'_, R> {
    fn push(&mut self, block: Vec<u8>) -> bool {
        let _span = crate::trace::span("push", 0);
        self.pipeline.push_block(block, self.help);
        !self.pipeline.aborted()
    }

    fn spare(&mut self) -> Vec<u8> {
        self.pipeline
            .spare
            .lock()
            .unwrap()
            .pop()
            .unwrap_or_default()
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
        let span = crate::trace::span("inflate_wait", 0);
        let step = reader.next_slice(PIECE);
        drop(span);
        super::render::add_phase(super::render::Phase::Inflate, start);
        match step {
            Ok([]) => return true,
            Ok(piece) => {
                let _feed = crate::trace::span("feed", 0);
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
pub(super) fn produce_blocks<R>(
    source: &Source,
    raws: &[&[u8]],
    pipeline: &Pipeline<R>,
    help: &dyn Fn(usize, Vec<u8>),
) {
    crate::trace::role("producer");
    let _guard = pipeline.abort_on_panic();
    let limits = pipeline.limits;
    let sink = Feeder { pipeline, help };
    if inflate_blocks(source, raws, limits.target_block, limits.checked_cuts, sink)
        && !pipeline.aborted()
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
pub(super) fn produce_blocks_slice(
    data: &[u8],
    pipeline: &Pipeline,
    help: &dyn Fn(usize, Vec<u8>),
) {
    let _guard = pipeline.abort_on_panic();
    let sink = Feeder { pipeline, help };
    if slice_blocks(data, sink) && !pipeline.aborted() {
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
    let pipeline_ref = &pipeline;
    let work = |index: usize, block: Vec<u8>| {
        let scene = recycled.lock().unwrap().pop().unwrap_or_default();
        let (result, block) = run_stream_block(doc, page, block, &predicted, scene);
        pipeline.recycle(block);
        pipeline.put_result(index, result);
    };
    let work = &work;
    let completed = std::thread::scope(|scope| {
        // En flujo y no inflado entero de antemano: el contenido inflado
        // sería lo más grande de la memoria y no acorta la página.
        scope.spawn(move || produce_blocks(doc.source(), raws, pipeline_ref, work));
        for _ in 0..threads.clamp(1, SCENE_LIMITS.max_ahead) {
            scope.spawn(move || pipeline_ref.serve(work));
        }
        let _guard = pipeline.abort_on_panic();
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    const BLOCK: usize = 1000;

    /// Tubería de cola corta: cuatro bloques llenan la cola.
    fn small() -> Pipeline<usize> {
        Pipeline::new(PipelineLimits {
            target_block: BLOCK,
            max_queue_bytes: 4 * BLOCK,
            max_ahead: 8,
            checked_cuts: false,
        })
    }

    /// Corre `body` en un hilo y falla si no acaba: un hilo colgado es el
    /// fallo que estas pruebas vigilan.
    fn finishes<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, wait) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(body());
        });
        wait.recv_timeout(Duration::from_secs(30))
            .expect("la tubería se ha quedado colgada")
    }

    /// Entrega `count` bloques como lo haría el productor de la tubería.
    fn feed(pipeline: &Pipeline<usize>, count: usize, help: &dyn Fn(usize, Vec<u8>)) {
        let _guard = pipeline.abort_on_panic();
        let mut sink = Feeder { pipeline, help };
        for n in 0..count {
            if !sink.push(vec![n as u8; BLOCK]) {
                return;
            }
        }
        pipeline.finish();
    }

    /// Toma resultados en orden hasta el final; devuelve los que llegaron.
    fn drain(pipeline: &Pipeline<usize>) -> Vec<usize> {
        let mut got = Vec::new();
        loop {
            match take_next(pipeline, got.len()) {
                Wait::Result(value) => {
                    got.push(value);
                    pipeline.mark_consumed(got.len());
                }
                Wait::Done | Wait::Abort => return got,
            }
        }
    }

    #[test]
    fn producer_interprets_when_the_queue_is_full_and_nobody_else_does() {
        // Sin intérpretes, la cola llena no puede bloquear al productor: él
        // mismo toma bloques. Si durmiera, esta prueba no acabaría.
        let got = finishes(|| {
            let pipeline = small();
            let helped = AtomicUsize::new(0);
            let help = |index: usize, block: Vec<u8>| {
                helped.fetch_add(1, Ordering::Relaxed);
                pipeline.put_result(index, usize::from(block[0]));
            };
            let got = std::thread::scope(|scope| {
                scope.spawn(|| {
                    feed(&pipeline, 40, &help);
                    // Lo que queda en la cola al acabar lo toma el mismo hilo.
                    pipeline.serve(&help);
                });
                drain(&pipeline)
            });
            assert_eq!(helped.load(Ordering::Relaxed), 40);
            got
        });
        assert_eq!(got, (0..40).collect::<Vec<_>>());
    }

    #[test]
    fn interpreters_and_producer_share_the_blocks_once_each_in_order() {
        let got = finishes(|| {
            let pipeline = small();
            let work = |index: usize, block: Vec<u8>| {
                pipeline.recycle(block.clone());
                pipeline.put_result(index, usize::from(block[0]) * 2);
            };
            std::thread::scope(|scope| {
                scope.spawn(|| feed(&pipeline, 200, &work));
                for _ in 0..3 {
                    scope.spawn(|| pipeline.serve(&work));
                }
                drain(&pipeline)
            })
        });
        let want: Vec<usize> = (0..200).map(|n| (n % 256) * 2).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn producer_wakes_only_once_the_queue_is_half_empty() {
        let pipeline = small();
        // Cola llena: cuatro bloques y ninguno que tomar para ayudar.
        let mut st = pipeline.state.lock().unwrap();
        for index in 0..4 {
            st.queue.push_back((index, vec![0; BLOCK]));
            st.queued_bytes += BLOCK;
        }
        st.produced = 4;
        // Se retira el primero: queda por encima de la mitad.
        assert!(pipeline.poll_block(&mut st).is_some());
        let before = pipeline.space.epoch_for_tests();
        assert!(pipeline.poll_block(&mut st).is_some());
        // Dos bloques son la mitad: ahora sí avisa, una sola vez.
        assert_eq!(pipeline.space.epoch_for_tests(), before + 1);
        assert!(pipeline.poll_block(&mut st).is_some());
        assert_eq!(pipeline.space.epoch_for_tests(), before + 2);
    }

    #[test]
    fn stopping_midway_releases_every_stage() {
        finishes(|| {
            let pipeline = small();
            let work = |index: usize, block: Vec<u8>| {
                pipeline.put_result(index, usize::from(block[0]));
            };
            std::thread::scope(|scope| {
                scope.spawn(|| feed(&pipeline, 10_000, &work));
                for _ in 0..3 {
                    scope.spawn(|| pipeline.serve(&work));
                }
                let mut seen = 0;
                while let Wait::Result(_) = take_next(&pipeline, seen) {
                    seen += 1;
                    pipeline.mark_consumed(seen);
                    if seen == 25 {
                        pipeline.fail();
                    }
                }
                assert!(seen >= 25);
            });
        });
    }

    #[test]
    fn a_panic_in_an_interpreter_stops_the_pipeline_and_comes_out() {
        let outcome = finishes(|| {
            let pipeline = small();
            let work = |index: usize, block: Vec<u8>| {
                assert!(index != 5, "fallo de prueba en el intérprete");
                pipeline.put_result(index, usize::from(block[0]));
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                std::thread::scope(|scope| {
                    scope.spawn(|| feed(&pipeline, 1000, &work));
                    scope.spawn(|| pipeline.serve(&work));
                    let _guard = pipeline.abort_on_panic();
                    drain(&pipeline).len()
                })
            }))
        });
        assert!(outcome.is_err(), "el pánico debe llegar a quien llama");
    }

    #[test]
    fn a_panic_in_the_producer_while_helping_comes_out() {
        let outcome = finishes(|| {
            let pipeline = small();
            let help = |index: usize, _block: Vec<u8>| {
                panic!("fallo de prueba al ayudar en el bloque {index}");
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                std::thread::scope(|scope| {
                    scope.spawn(|| feed(&pipeline, 1000, &help));
                    let _guard = pipeline.abort_on_panic();
                    drain(&pipeline).len()
                })
            }))
        });
        assert!(outcome.is_err());
    }
}
