//! Precarga de los patrones de mosaico de una página: recorrer el grafo de
//! patrones y descomprimir sus flujos a la vez.
//!
//! El recorrido resuelve los objetos uno a uno y no se puede repartir. Cada
//! flujo encontrado entra en una cola de la que otros hilos lo descomprimen
//! mientras el recorrido sigue, así que descomprimir ya no se suma a recorrer.

use crate::content::resources::{PatternHeader, parse_tiling_pattern_header};
use crate::document::Document;
use crate::filters::Cap;
use crate::syntax::{Dict, Obj, ObjRef, Stream};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Por debajo de tantos patrones la precarga no compensa.
const PATTERN_PREFETCH_MIN: usize = 8;
const PATTERN_PREFETCH_WORKERS: usize = 4;
/// Desde cuántos patrones se descomprimen en paralelo. Con las tablas de
/// Flate reutilizadas, unas decenas de flujos pequeños ya pagan los hilos.
const PATTERN_PREFETCH_PARALLEL_MIN: usize = 32;
/// Desde cuántos bytes comprimidos se descomprime en paralelo aunque haya
/// pocos patrones.
const PATTERN_PREFETCH_PARALLEL_BYTES: usize = 1 << 20;

pub(super) type PrefetchedPatterns = (HashMap<ObjRef, Vec<u8>>, HashMap<ObjRef, PatternHeader>);

type Decoded = Option<(Vec<u8>, PatternHeader)>;

/// Flujos y cabeceras de todos los patrones de mosaico alcanzables desde
/// `resources`, o `None` si alguno no se entiende o hay pocos.
pub(super) fn prefetch_pattern_streams(
    doc: &Document,
    resources: &Arc<Dict>,
) -> Option<PrefetchedPatterns> {
    resources.get(b"Pattern")?;
    let queue = Queue::default();
    let results = Mutex::new(Vec::new());
    let walked = std::thread::scope(|scope| {
        let threads = crate::pool::thread_count().min(PATTERN_PREFETCH_WORKERS);
        let mut started = threads <= 1;
        let mut start_workers = || {
            if !started {
                started = true;
                let (queue, results) = (&queue, &results);
                // Un hilo arranca a los demás: el recorrido no espera por ellos.
                scope.spawn(move || {
                    for _ in 1..threads {
                        scope.spawn(move || decode_queue(doc, queue, results));
                    }
                    decode_queue(doc, queue, results);
                });
            }
        };
        let closer = CloseOnDrop(&queue);
        let mut bytes = 0usize;
        let walked = walk_patterns(doc, resources, |reference, stream| {
            bytes += stream.range.end.saturating_sub(stream.range.start) as usize;
            let count = queue.push(reference, stream);
            if count >= PATTERN_PREFETCH_PARALLEL_MIN || bytes >= PATTERN_PREFETCH_PARALLEL_BYTES {
                start_workers();
            }
        });
        drop(closer);
        // El hilo que llama también descomprime lo que quede; sin hilos, todo.
        if walked.is_some() && queue.len() >= PATTERN_PREFETCH_MIN {
            decode_queue(doc, &queue, &results);
        }
        walked
    });
    walked?;
    let items = queue.into_items();
    if items.len() < PATTERN_PREFETCH_MIN {
        return None;
    }
    let mut decoded = results.into_inner().unwrap_or_else(|e| e.into_inner());
    decoded.sort_unstable_by_key(|(index, _)| *index);
    let mut streams = HashMap::with_capacity(items.len());
    let mut headers = HashMap::with_capacity(items.len());
    for ((reference, _), (_, value)) in items.iter().zip(decoded) {
        let (data, header) = value?;
        streams.insert(*reference, data);
        headers.insert(*reference, header);
    }
    Some((streams, headers))
}

/// Recorre en profundidad los patrones de `resources` y de los recursos de
/// cada patrón, llamando a `found` con cada patrón de mosaico. `None` si
/// alguno no lo es o no se puede leer.
fn walk_patterns(
    doc: &Document,
    resources: &Arc<Dict>,
    mut found: impl FnMut(ObjRef, Arc<Stream>),
) -> Option<()> {
    let mut pending = Vec::new();
    push_pattern_refs(doc, resources, &mut pending)?;
    let mut seen = HashSet::new();
    while let Some(reference) = pending.pop() {
        if !seen.insert(reference) {
            continue;
        }
        let resolved = doc.resolve(reference).ok()?;
        let Obj::Stream(stream) = resolved else {
            return None;
        };
        let pattern_type = stream.dict.get(b"PatternType")?;
        let pattern_type = doc.deref(pattern_type).ok()?;
        if pattern_type.as_i64() != Some(1) {
            return None;
        }
        if let Some(raw) = stream.dict.get(b"Resources") {
            let resolved = doc.deref(raw).ok()?;
            let Obj::Dict(own) = resolved else {
                return None;
            };
            push_pattern_refs(doc, &own, &mut pending)?;
        }
        found(reference, stream);
    }
    Some(())
}

fn push_pattern_refs(doc: &Document, resources: &Dict, out: &mut Vec<ObjRef>) -> Option<()> {
    let Some(raw) = resources.get(b"Pattern") else {
        return Some(());
    };
    let resolved = doc.deref(raw).ok()?;
    let Obj::Dict(pattern_dict) = resolved else {
        return None;
    };
    for (_, value) in pattern_dict.iter() {
        if let Some(reference) = value.as_ref() {
            out.push(reference);
        }
    }
    Some(())
}

/// Descomprime patrones de la cola hasta que se cierra y se vacía.
fn decode_queue(doc: &Document, queue: &Queue, results: &Mutex<Vec<(usize, Decoded)>>) {
    let mut local = Vec::new();
    while let Some((index, reference, stream)) = queue.pop() {
        let value = queue.decode(doc, &stream).and_then(|data| {
            let header = parse_tiling_pattern_header(doc, reference, stream).ok()?;
            Some((data, header))
        });
        local.push((index, value));
    }
    results
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(local);
}

/// Patrones encontrados, en orden, y cuántos se han repartido ya.
#[derive(Default)]
struct QueueState {
    items: Vec<(ObjRef, Arc<Stream>)>,
    next: usize,
    closed: bool,
}

#[derive(Default)]
struct Queue {
    /// Bytes ya descomprimidos y retenidos.
    decoded: AtomicUsize,
    state: Mutex<QueueState>,
    ready: Condvar,
}

/// Lo que la precarga retiene como mucho, por patrón y en total. Si no cabe,
/// se sigue por el camino general, que descomprime de uno en uno.
const PREFETCH_STREAM_LIMIT: usize = 16 << 20;
const PREFETCH_TOTAL_LIMIT: usize = 128 << 20;

impl Queue {
    fn decode(&self, doc: &Document, stream: &Stream) -> Option<Vec<u8>> {
        if self.decoded.load(Ordering::Relaxed) > PREFETCH_TOTAL_LIMIT {
            return None;
        }
        let cap = Cap::strict(PREFETCH_STREAM_LIMIT);
        let data = doc.stream_data_capped(stream, cap).ok()?;
        self.decoded.fetch_add(data.len(), Ordering::Relaxed);
        Some(data)
    }

    /// Añade un patrón y devuelve cuántos hay.
    fn push(&self, reference: ObjRef, stream: Arc<Stream>) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.items.push((reference, stream));
        self.ready.notify_one();
        state.items.len()
    }

    /// El siguiente patrón sin repartir; espera mientras la cola siga abierta.
    fn pop(&self) -> Option<(usize, ObjRef, Arc<Stream>)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((reference, stream)) = state.items.get(state.next).cloned() {
                let index = state.next;
                state.next += 1;
                return Some((index, reference, stream));
            }
            if state.closed {
                return None;
            }
            state =
                crate::sys::threads::wait(&self.ready, state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .len()
    }

    fn close(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.ready.notify_all();
    }

    fn into_items(self) -> Vec<(ObjRef, Arc<Stream>)> {
        self.state
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .items
    }
}

/// Cierra la cola al salir, también si hay un pánico: ningún hilo se queda
/// esperando.
struct CloseOnDrop<'a>(&'a Queue);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}
