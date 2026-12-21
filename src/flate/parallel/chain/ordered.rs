//! Lectura en orden y en flujo del inflado en paralelo.
//!
//! La cadena es la de `inflate_chunks`; cambia la entrega. Quien resuelve un
//! trozo lo deja en `Shared::ready` y el consumidor los toma por turno en su
//! hilo. Un trozo resuelto sigue contando en los bytes en vuelo hasta que se
//! consume, así que un consumidor lento frena a los hilos. Ante cualquier
//! fallo se sigue en serie, saltando lo ya entregado: la salida y el error
//! son los de `Decoder`.

use std::io::Read;
use std::sync::Mutex;

use super::super::marker::ChunkBody;
use super::super::window::{Feed, Window};
use super::super::{Config, Pools};
use super::{
    Delivery, Shared, adler32_combine, build_shared, delivery_buffer, guarded_worker, lock,
    perform_delivery, return_u8, run_work,
};
use crate::error::Error;
use crate::flate::{Decoder, adler32_update, parse_zlib_header};
use crate::handoff::{SPIN, Signal};

/// Trozo comprimido de cada plan: con la expansión habitual, poco más de
/// 1 MiB de salida.
const CHUNK_BYTES: usize = 384 << 10;
/// Tope de salida por plan.
const MAX_OUTPUT: usize = 1 << 20;
/// Tope de bytes inflados sin consumir, contando las decodificaciones en curso.
const AHEAD: usize = 8 << 20;
/// Reserva por decodificación en curso.
const DECODE_RESERVE: usize = 1536 << 10;
/// Hilos que inflan mientras el consumidor interpreta.
const WORKERS: usize = 3;

/// Un trozo resuelto: `head` son los bytes que hubo que traducir y `tail`,
/// los que ya salieron como bytes.
pub(super) struct Piece {
    head: Vec<u8>,
    tail: Vec<u8>,
}

/// Resuelve las marcas y calcula el Adler de una entrega sin copiar lo que ya
/// son bytes.
fn resolve(delivery: Delivery<'_>, pools: &Pools) -> Result<(Piece, u32), Error> {
    let Delivery {
        plan_id,
        order,
        offset,
        mem_bytes,
        body,
        window_before,
        ..
    } = delivery;
    let (head_body, head_len, tail) = match body {
        ChunkBody::Plain(tail) => (None, 0, tail),
        ChunkBody::Split { old, tail } => {
            let len = old.len();
            let body = ChunkBody::U16 {
                values: old,
                start: 0,
                len,
            };
            (Some(body), len, tail)
        }
        ChunkBody::U16 { values, start, len } => {
            let body = ChunkBody::U16 { values, start, len };
            (Some(body), len - start, Vec::new())
        }
    };
    let mut head = Vec::new();
    let mut adler = 1;
    if let Some(body) = head_body {
        head = delivery_buffer(pools, head_len)?;
        head.truncate(head_len);
        let delivery = Delivery {
            plan_id,
            order,
            offset,
            len: head_len,
            mem_bytes,
            body,
            window_before,
            dest: Some(&mut head[..]),
        };
        adler = perform_delivery(delivery, None, pools)?;
    }
    adler = adler32_update(adler, &tail);
    Ok((Piece { head, tail }, adler))
}

/// Parte de un hilo en una entrega del modo en orden.
pub(super) fn deliver(
    shared: &Mutex<Shared<'_>>,
    cv: &Signal,
    delivery: Delivery<'_>,
    pools: &Pools,
) {
    let order = delivery.order;
    let mem_bytes = delivery.mem_bytes;
    let result = resolve(delivery, pools);
    let mut state = lock(shared);
    if state.abort {
        return;
    }
    match result {
        Ok((piece, adler)) => {
            state.delivery_adlers[order] = Some(adler);
            state.deliveries_pending -= 1;
            state.drop_in_flight(mem_bytes);
            state.add_in_flight(piece.head.len() + piece.tail.len());
            state.ready.insert(order, piece);
        }
        Err(e) => state.fail(e),
    }
    cv.notify_all(&state);
}

enum Step {
    Piece(Piece),
    End,
    Failed,
}

/// El lado consumidor de la cadena.
struct Chain<'s, 'a> {
    shared: &'s Mutex<Shared<'a>>,
    cv: &'s Signal,
    feed: &'s Feed<'a>,
    /// Ventana propia, por si el consumidor ayuda a inflar.
    window: Window,
    next: usize,
    adler: u32,
}

impl Chain<'_, '_> {
    fn take(&mut self) -> Step {
        let pools = super::super::global_pools();
        let mut state = lock(self.shared);
        loop {
            if let Some(piece) = state.ready.remove(&self.next) {
                let adler = state.delivery_adlers[self.next].unwrap_or(0);
                self.adler = adler32_combine(self.adler, adler, state.order_lens[self.next]);
                self.next += 1;
                return Step::Piece(piece);
            }
            if state.abort {
                return Step::Failed;
            }
            if state.stream_finished && self.next == state.next_order {
                return if state.expected_adler == Some(self.adler) {
                    Step::End
                } else {
                    Step::Failed
                };
            }
            // Quien espera el siguiente trozo lo ayuda a salir en vez de dormir.
            if let Some(work) = state.select_work(None) {
                drop(state);
                let mut preferred = None;
                let go = run_work(
                    self.feed,
                    self.shared,
                    self.cv,
                    pools,
                    &mut self.window,
                    work,
                    &mut preferred,
                );
                state = lock(self.shared);
                if !go {
                    return Step::Failed;
                }
                continue;
            }
            state = self.cv.wait(self.shared, state, SPIN);
        }
    }

    fn release(&self, piece: Piece, pools: &Pools) {
        let bytes = piece.head.len() + piece.tail.len();
        return_u8(pools, piece.head);
        return_u8(pools, piece.tail);
        let mut state = lock(self.shared);
        state.drop_in_flight(bytes);
        super::wake(self.cv, &state);
    }

    fn stop(&self) {
        let mut state = lock(self.shared);
        state.abort = true;
        self.cv.notify_all(&state);
    }
}

/// El resto en serie, desde donde se quedó el paralelo.
struct Serial<'a> {
    decoder: Decoder<'a>,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    skip: u64,
}

/// Salida inflada en orden. `next_slice` presta los bytes sin copiarlos.
pub struct OrderedReader<'s, 'a> {
    input: &'a [u8],
    chain: Option<Chain<'s, 'a>>,
    piece: Piece,
    /// Posición en el trozo actual, contando `head` y `tail` seguidos.
    at: usize,
    delivered: u64,
    serial: Option<Serial<'a>>,
    pools: &'static Pools,
}

impl<'s, 'a> OrderedReader<'s, 'a> {
    fn new(input: &'a [u8], chain: Option<Chain<'s, 'a>>) -> Self {
        Self {
            input,
            chain,
            piece: Piece {
                head: Vec::new(),
                tail: Vec::new(),
            },
            at: 0,
            delivered: 0,
            serial: None,
            pools: super::super::global_pools(),
        }
    }

    /// Siguientes bytes, como mucho `max`; vacío al acabar el flujo.
    pub fn next_slice(&mut self, max: usize) -> std::io::Result<&[u8]> {
        while self.chain.is_some() && self.at == self.piece.head.len() + self.piece.tail.len() {
            self.advance();
        }
        if self.chain.is_none() {
            return self.serial_slice(max);
        }
        let head = self.piece.head.len();
        let from = self.at;
        let rest = if from < head {
            &self.piece.head[from..]
        } else {
            &self.piece.tail[from - head..]
        };
        let n = rest.len().min(max);
        self.at += n;
        self.delivered += n as u64;
        Ok(&rest[..n])
    }

    /// Máximo de bytes en vuelo hasta ahora, para comprobar el tope.
    #[cfg(test)]
    pub(super) fn max_in_flight(&self) -> usize {
        self.chain
            .as_ref()
            .map_or(0, |c| lock(c.shared).stats.max_in_flight_bytes)
    }

    fn advance(&mut self) {
        let Some(chain) = self.chain.as_mut() else {
            return;
        };
        let used = Piece {
            head: std::mem::take(&mut self.piece.head),
            tail: std::mem::take(&mut self.piece.tail),
        };
        self.at = 0;
        chain.release(used, self.pools);
        match chain.take() {
            Step::Piece(piece) => self.piece = piece,
            // Al acabar bien no queda nada que saltar ni que leer.
            Step::End => {
                chain.stop();
                self.chain = None;
                self.serial = Some(Serial::finished());
            }
            Step::Failed => {
                chain.stop();
                self.chain = None;
            }
        }
    }

    fn serial_slice(&mut self, max: usize) -> std::io::Result<&[u8]> {
        if self.serial.is_none() {
            let decoder = Decoder::new(self.input).map_err(std::io::Error::other)?;
            self.serial = Some(Serial {
                decoder,
                buf: vec![0; 64 << 10],
                start: 0,
                end: 0,
                skip: self.delivered,
            });
        }
        let serial = self.serial.as_mut().expect("recién creado");
        while serial.start == serial.end {
            let n = serial.decoder.read(&mut serial.buf)?;
            if n == 0 {
                return Ok(&[]);
            }
            let skipped = serial.skip.min(n as u64);
            serial.skip -= skipped;
            serial.start = skipped as usize;
            serial.end = n;
        }
        let from = serial.start;
        serial.start = serial.end.min(from.saturating_add(max));
        Ok(&serial.buf[from..serial.start])
    }
}

impl Serial<'_> {
    /// Lector ya agotado.
    fn finished() -> Self {
        /// Flujo zlib vacío.
        const EMPTY: &[u8] = &[0x78, 0x01, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01];
        Self {
            decoder: Decoder::new(EMPTY).expect("flujo vacío válido"),
            buf: vec![0; 1],
            start: 0,
            end: 0,
            skip: 0,
        }
    }
}

impl Read for OrderedReader<'_, '_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let slice = self.next_slice(out.len())?;
        out[..slice.len()].copy_from_slice(slice);
        Ok(slice.len())
    }
}

/// Al soltarse para a los hilos, que si no esperarían a un consumidor.
impl Drop for OrderedReader<'_, '_> {
    fn drop(&mut self) {
        if let Some(chain) = &self.chain {
            chain.stop();
        }
    }
}

/// Infla `input` en paralelo mientras `consume` lo lee en orden en este hilo.
pub fn inflate_ordered<T>(
    input: &[u8],
    consume: impl FnOnce(&mut OrderedReader<'_, '_>) -> T,
) -> T {
    inflate_ordered_with_ahead(input, AHEAD, consume)
}

/// Igual que `inflate_ordered`, con un tope propio de bytes por delante.
pub fn inflate_ordered_with_ahead<T>(
    input: &[u8],
    ahead: usize,
    consume: impl FnOnce(&mut OrderedReader<'_, '_>) -> T,
) -> T {
    let threads = crate::pool::thread_count().min(WORKERS);
    let cfg = Config {
        chunk_bytes: CHUNK_BYTES,
        threads,
        max_output: MAX_OUTPUT,
        expansion_percent: 400,
        in_flight_limit: None,
    };
    inflate_ordered_with(input, cfg, ahead, consume)
}

pub(super) fn inflate_ordered_with<T>(
    input: &[u8],
    cfg: Config,
    ahead: usize,
    consume: impl FnOnce(&mut OrderedReader<'_, '_>) -> T,
) -> T {
    // Sin cabecera válida, el lector en serie da su propio error.
    let Ok(payload) = parse_zlib_header(input) else {
        return consume(&mut OrderedReader::new(input, None));
    };
    let mut state = build_shared(payload, cfg, None, None);
    state.ordered = true;
    state.in_flight_limit = ahead;
    state.decode_reserve = DECODE_RESERVE;
    let shared = Mutex::new(state);
    let cv = Signal::new();
    let feed = Feed::new(payload);
    let pools = super::super::global_pools();
    let work = || guarded_worker(&feed, &shared, &cv, pools);
    // Los hilos del pool inflan y este hilo consume, y ayuda si espera. Un hilo
    // que aún no ha empezado cuando acaba el consumidor se retira.
    let helpers = cfg.threads;
    crate::pool::scoped(
        helpers,
        crate::pool::Latecomers::Revoke,
        &|_| work(),
        || {
            let chain = Chain {
                shared: &shared,
                cv: &cv,
                feed: &feed,
                window: Window::default(),
                next: 0,
                adler: 1,
            };
            // El lector se suelta antes de esperar a los hilos, y los para.
            let mut reader = OrderedReader::new(input, Some(chain));
            consume(&mut reader)
        },
    )
}
