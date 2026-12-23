//! Descompresión Flate especulativa en paralelo.
//!
//! El flujo comprimido se parte en trozos por posición comprimida. Cada hilo
//! busca en su trozo un comienzo de bloque creíble y decodifica desde ahí sin
//! conocer los 32 KiB anteriores: en esa primera fase la salida se guarda en
//! `u16`, con marcas para los bytes de la ventana desconocida. Cuando los
//! últimos 32 KiB ya no tienen marcas, se pasa al decodificador normal de
//! bytes. Al encadenar los trozos en orden, un trozo vale solo si empieza en
//! el bit exacto en que acaba el anterior; si no, se rehace desde la posición
//! correcta con la ventana ya conocida.
//!
//! Los hilos viven de principio a fin de la llamada. La cadena avanza en orden
//! y solo calcula la ventana de 32 KiB de cada trozo; la entrega (resolver
//! marcas, Adler y llamar a `f`) la hace preferentemente el hilo que acaba de
//! decodificar su trozo. La memoria en vuelo se acota limitando cuántos trozos
//! van por delante de la cadena y el tamaño máximo de salida de cada trozo:
//! al pasar ese límite, el trozo para en la siguiente frontera de bloque y su
//! continuación la decodifica el mismo hilo especulativamente, en paralelo
//! con las demás cadenas de segmentos.

use crate::error::Error;
use std::sync::{Mutex, OnceLock};

mod chain;
#[cfg(test)]
mod difftests;
mod marker;
mod search;
#[cfg(test)]
mod tests;
mod window;

pub use chain::{
    OrderedReader, inflate_chunks, inflate_chunks_bounded, inflate_chunks_windowed,
    inflate_ordered, inflate_ordered_with_ahead, inflate_parallel, inflate_parallel_limited,
};

/// Flujos menores que esto van por el camino en serie.
pub(super) const SERIAL_THRESHOLD: usize = 1 << 10;
/// Tamaño mínimo de trozo cuando se elige de forma adaptativa.
const MIN_CHUNK: usize = 64;
/// Tamaño máximo de trozo cuando se elige de forma adaptativa.
const MAX_CHUNK: usize = 2 << 20;
/// Flujos comprimidos mayores que esto usan trozos y topes propios.
pub(super) const HUGE_STREAM: usize = 208 << 20;
/// Estimación inicial de expansión al reservar la salida de un trozo.
const EXPANSION_ESTIMATE: usize = 3;
/// Tope de la reserva inicial por trozo para no inflar la memoria con datos basura.
const MAX_INITIAL_CHUNK_OUTPUT: usize = 16 << 20;
/// Presupuesto de memoria propia con 10 hilos: cuerpos en `u16`, buffers de
/// entrega y copias de ventana. Se reparte entre los trozos en vuelo.
const MEMORY_BUDGET: usize = 300 << 20;
/// Tope absoluto de salida por trozo, para flujos que se expanden muchísimo.
const MAX_CHUNK_OUTPUT_CAP: usize = 32 << 20;
/// Mínimo de salida por trozo para no trocear en exceso con muchos hilos.
const MIN_CHUNK_OUTPUT_CAP: usize = 1 << 20;
/// Tope de bytes decodificados y aún sin entregar, contando `u16` como dos
/// bytes. Deja margen para las decodificaciones en curso y los grupos de
/// búferes dentro de los 400 MB de memoria propia.
pub(super) const IN_FLIGHT_BUDGET: usize = 192 << 20;
/// El mismo tope en los flujos enormes, donde manda la memoria máxima.
pub(super) const HUGE_IN_FLIGHT_BUDGET: usize = 96 << 20;
/// Reserva mínima de memoria por decodificación en curso.
const MIN_DECODE_RESERVE: usize = 4 << 20;
/// Memoria que conservan los grupos de búferes reutilizables entre llamadas
/// para que las arenas del asignador de los hilos no acumulen reservas nuevas
/// en cada flujo.
pub(super) const U16_POOL_BUDGET: usize = 300 << 20;
pub(super) const U8_POOL_BUDGET: usize = 16 << 20;

/// Reserva por decodificación en curso. Un trozo puede pasarse de
/// `max_output` en su última frontera de bloque y, antes de cambiar a bytes,
/// su prefijo ocupa dos bytes por valor: tres veces `max_output` cubre el
/// cuerpo más grande medido antes de cambiar la reserva por el tamaño real.
pub(super) fn decode_reserve(max_output: usize) -> usize {
    max_output.saturating_mul(3).max(MIN_DECODE_RESERVE)
}

pub(super) fn invalid(what: &'static str) -> Error {
    Error::Invalid(what.into())
}

/// Grupos de buffers reutilizables; los trozos son grandes y el coste de
/// reservar de nuevo no compensa.
#[derive(Default)]
pub(super) struct Pools {
    pub(super) u16_pool: Mutex<Vec<Vec<u16>>>,
    pub(super) u8_pool: Mutex<Vec<Vec<u8>>>,
}

/// Grupo compartido entre llamadas, acotado por los presupuestos de memoria.
pub(super) fn global_pools() -> &'static Pools {
    static POOLS: OnceLock<Pools> = OnceLock::new();
    POOLS.get_or_init(Pools::default)
}

/// Suelta los búferes reutilizables acumulados tras una lectura enorme.
pub(crate) fn clear_pools() {
    let pools = global_pools();
    pools
        .u16_pool
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    pools
        .u8_pool
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

#[derive(Clone, Copy)]
pub(super) struct Config {
    pub(super) chunk_bytes: usize,
    pub(super) threads: usize,
    pub(super) max_output: usize,
    /// Salida esperada por cada 100 bytes comprimidos, para la reserva
    /// inicial de cada trozo.
    pub(super) expansion_percent: usize,
    /// Tope propio de bytes en vuelo, o `None` para usar el general.
    pub(super) in_flight_limit: Option<usize>,
}

/// Tope de trozo al escribir en un destino ya reservado. Lo que cada hilo tiene
/// a medio entregar crece con el trozo y se suma al destino en la memoria
/// máxima; `inflate_chunks` no reserva la salida y conserva trozos grandes.
/// Por debajo de 512 KiB hay más comienzos especulativos, con sus búsquedas y
/// marcas que resolver, y en la malla suben la CPU y el tiempo de página.
const FIXED_OUTPUT_MAX_CHUNK: usize = 512 << 10;

impl Config {
    pub(super) fn for_fixed_output(mut self, payload_len: usize, size_hint: Option<usize>) -> Self {
        self.chunk_bytes = self.chunk_bytes.min(FIXED_OUTPUT_MAX_CHUNK);
        // Reservar de más se paga en memoria, porque el búfer se pone a cero;
        // quedarse corto solo cuesta agrandarlo.
        if let Some(hint) = size_hint.filter(|&h| h > 0) {
            self.expansion_percent = (hint.saturating_mul(100) / payload_len.max(1))
                .clamp(100, EXPANSION_ESTIMATE * 100);
        }
        self
    }
}

fn choose_chunk_bytes(payload_len: usize, threads: usize) -> usize {
    let target = payload_len.div_ceil(threads.saturating_mul(8).max(1));
    // Con un solo hilo no hay reparto que equilibrar y trozos algo mayores
    // ahorran búsquedas; con más hilos se prioriza que quepan en caché. En
    // los flujos enormes los trozos mayores ahorran algo de CPU, pero cada
    // hilo retiene una ventana y una salida más grandes.
    let max_chunk = if threads == 1 { 3 << 20 } else { MAX_CHUNK };
    target.clamp(MIN_CHUNK, max_chunk)
}

/// Tamaño máximo de salida por trozo. Con más hilos entran más trozos en vuelo
/// y el cupo por trozo baja para que la suma quede dentro del presupuesto.
pub(super) fn default_max_output(threads: usize) -> usize {
    let per_chunk = MEMORY_BUDGET / threads.max(1).saturating_mul(5).max(1);
    per_chunk.clamp(MIN_CHUNK_OUTPUT_CAP, MAX_CHUNK_OUTPUT_CAP)
}

pub(super) fn default_config(payload_len: usize) -> Config {
    let threads = crate::pool::thread_count();
    // Los flujos enormes usan el presupuesto de memoria más estrecho (96 MiB):
    // trozos de unos 2,7 MiB de salida con 10 hilos dejan reserva para que
    // todos decodifiquen a la vez y no parten en exceso la cadena, cuyo avance
    // va con el cerrojo tomado. Con menos bytes en vuelo los hilos esperan a
    // la cadena. En flujos menores el tope es 192 MiB y compensan
    // trozos mayores, que ahorran cabeceras y entregas en flujos muy
    // comprimidos.
    let max_output = if payload_len > HUGE_STREAM {
        (MEMORY_BUDGET / threads.max(1).saturating_mul(11).max(1))
            .clamp(MIN_CHUNK_OUTPUT_CAP, MAX_CHUNK_OUTPUT_CAP)
    } else {
        default_max_output(threads)
    };
    Config {
        chunk_bytes: choose_chunk_bytes(payload_len, threads),
        threads,
        max_output,
        expansion_percent: EXPANSION_ESTIMATE * 100,
        in_flight_limit: None,
    }
}
