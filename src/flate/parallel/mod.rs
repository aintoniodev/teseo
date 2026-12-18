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
mod marker;
mod search;
#[cfg(test)]
mod tests;

pub use chain::{inflate_chunks, inflate_chunks_with_threads, inflate_parallel};

/// Flujos menores que esto van por el camino en serie.
pub(super) const SERIAL_THRESHOLD: usize = 1 << 10;
/// Tamaño mínimo de trozo cuando se elige de forma adaptativa.
const MIN_CHUNK: usize = 64;
/// Tamaño máximo de trozo cuando se elige de forma adaptativa.
const MAX_CHUNK: usize = 1 << 20;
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
/// Reserva mínima de memoria por decodificación en curso.
const MIN_DECODE_RESERVE: usize = 4 << 20;
/// Memoria que conservan los grupos de búferes reutilizables entre llamadas
/// para que las arenas del asignador de los hilos no acumulen reservas nuevas
/// en cada flujo.
pub(super) const U16_POOL_BUDGET: usize = 16 << 20;
pub(super) const U8_POOL_BUDGET: usize = 8 << 20;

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

/// Suelta los búferes reutilizables que guardan las arenas de los hilos.
pub fn release_pools() {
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
}

fn choose_chunk_bytes(payload_len: usize, threads: usize) -> usize {
    let target = payload_len.div_ceil(threads.saturating_mul(32).max(1));
    // Con un solo hilo no hay reparto que equilibrar y trozos algo mayores
    // ahorran búsquedas; con más hilos se prioriza que quepan en caché.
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
    config_for_threads(payload_len, crate::pool::thread_count())
}

pub(super) fn config_for_threads(payload_len: usize, threads: usize) -> Config {
    let threads = threads.max(1);
    // Los flujos enormes usan el presupuesto de memoria más estrecho (128 MB):
    // trozos de 1 MiB de salida dejan reserva para que todos los hilos decodifiquen
    // a la vez. En flujos menores el tope es 192 MB y compensa trozos mayores,
    // que ahorran cabeceras y entregas en flujos muy comprimidos.
    let max_output = if payload_len > 208 << 20 {
        (MEMORY_BUDGET / threads.max(1).saturating_mul(30).max(1))
            .clamp(MIN_CHUNK_OUTPUT_CAP, MAX_CHUNK_OUTPUT_CAP)
    } else if payload_len > 8 << 20 {
        (MEMORY_BUDGET / threads.max(1).saturating_mul(100).max(1))
            .clamp(MIN_CHUNK_OUTPUT_CAP, MAX_CHUNK_OUTPUT_CAP)
    } else {
        default_max_output(threads)
    };
    Config {
        chunk_bytes: choose_chunk_bytes(payload_len, threads),
        threads,
        max_output,
    }
}
