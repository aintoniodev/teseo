//! Cadena en orden, hilos persistentes y entrega.
//!
//! Cada hilo toma el siguiente plan de trozo, busca su comienzo, lo decodifica
//! y deja el resultado en la cadena. Quien avanza la cadena solo calcula la
//! ventana de 32 KiB de cada trozo y lo marca listo para entregar. La entrega
//! (resolver marcas, Adler y llamar a `f`) la hace el hilo que decodificó el
//! trozo si su ventana ya está lista; si no, toma otra tarea, y una entrega
//! lista tiene prioridad sobre decodificar un trozo nuevo.

use std::collections::VecDeque;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Condvar, Mutex, MutexGuard};

use super::super::{
    BitReader, DecodeTables, HUFFMAN_SLACK, adler32_update, decode_huffman_block, parse_zlib_header,
};
use super::marker::{
    ChunkBody, HISTORY, ResolveLut, U16Buf, body_len, decode_marker_huffman, needs_window,
    resolve_values_into, resolve_values_lut, should_switch, window_after_body,
};
use super::search::find_candidate;
use super::{
    Config, EXPANSION_ESTIMATE, IN_FLIGHT_BUDGET, MAX_INITIAL_CHUNK_OUTPUT, Pools,
    SERIAL_THRESHOLD, U8_POOL_BUDGET, U16_POOL_BUDGET, config_for_threads, decode_reserve,
    default_config, invalid,
};
use crate::error::Error;

/// Resultado de decodificar un trozo.
struct DecodedChunk {
    start_bit: u64,
    end_bit: u64,
    finished: bool,
    expected_adler: Option<u32>,
    body: ChunkBody,
}

// ---------------------------------------------------------------------------
// Lectura de Adler y modo en bytes
// ---------------------------------------------------------------------------

fn read_adler_at(payload: &[u8], base_byte: usize, bits: &mut BitReader<'_>) -> Result<u32, Error> {
    bits.align_to_byte();
    let rel_bit = bits.bit_position();
    let byte_pos = base_byte + (rel_bit / 8) as usize;
    let Some(end) = byte_pos.checked_add(4) else {
        return Err(invalid("flate: entrada truncada"));
    };
    if end > payload.len() {
        return Err(invalid("flate: entrada truncada"));
    }
    let b = &payload[byte_pos..end];
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Lee el Adler final de un candidato especulativo y exige que justo después
/// acabe la entrada: un final de flujo prematuro es un candidato falso.
fn read_adler_spec(
    payload: &[u8],
    base_byte: usize,
    bits: &mut BitReader<'_>,
) -> Result<u32, Error> {
    let expected = read_adler_at(payload, base_byte, bits)?;
    let rel_bit = bits.bit_position();
    let byte_pos = base_byte + (rel_bit / 8) as usize;
    if byte_pos + 4 != payload.len() {
        return Err(invalid("flate: final de flujo prematuro"));
    }
    Ok(expected)
}

fn prepare_tail(tail: &mut Vec<u8>, min_len: usize) -> Result<(), Error> {
    if tail.len() < min_len {
        let delta = min_len - tail.len();
        tail.try_reserve_exact(delta)
            .map_err(|_| invalid("flate: sin memoria"))?;
        tail.resize(min_len, 0);
    }
    Ok(())
}

fn grow_tail(tail: &mut Vec<u8>, needed: usize) -> Result<(), Error> {
    if tail.len() >= needed {
        return Ok(());
    }
    let grown = tail
        .len()
        .saturating_add(tail.len() / 2)
        .saturating_add(64 << 10);
    prepare_tail(tail, grown.max(needed))
}

enum ByteState {
    Huffman { last: bool },
    Header,
}

struct ByteFinish {
    out_pos: usize,
    end_bit: u64,
    finished: bool,
    expected_adler: Option<u32>,
}

/// Contexto de un trozo que ya decode en modo bytes.
struct ByteContext {
    base_byte: usize,
    history_len: usize,
    output_offset: usize,
    max_output: usize,
    limit: Option<u64>,
}

#[allow(clippy::too_many_arguments)]
fn run_byte_mode(
    payload: &[u8],
    bits: &mut BitReader<'_>,
    tables: &mut DecodeTables,
    buf: &mut Vec<u8>,
    mut out_pos: usize,
    mut state: ByteState,
    ctx: &ByteContext,
    initial_new: usize,
) -> Result<ByteFinish, Error> {
    let base_bits = ctx.base_byte as u64 * 8;
    let initial_target = out_pos
        .saturating_add(initial_new)
        .saturating_add(HUFFMAN_SLACK);
    prepare_tail(
        buf,
        initial_target.max(out_pos.saturating_add(HUFFMAN_SLACK)),
    )?;
    loop {
        match state {
            ByteState::Huffman { last } => {
                if out_pos.saturating_add(HUFFMAN_SLACK) > buf.len() {
                    grow_tail(buf, out_pos.saturating_add(HUFFMAN_SLACK))?;
                }
                let outcome = decode_huffman_block(bits, tables, buf, out_pos)?;
                out_pos = outcome.end;
                if !outcome.eob {
                    grow_tail(buf, out_pos.saturating_add(HUFFMAN_SLACK))?;
                    continue;
                }
                let end_bit = base_bits + bits.bit_position();
                if last {
                    let expected = read_adler_at(payload, ctx.base_byte, bits)?;
                    return Ok(ByteFinish {
                        out_pos,
                        end_bit,
                        finished: true,
                        expected_adler: Some(expected),
                    });
                }
                if ctx.limit.is_some_and(|l| end_bit >= l) {
                    return Ok(ByteFinish {
                        out_pos,
                        end_bit,
                        finished: false,
                        expected_adler: None,
                    });
                }
                if ctx.output_offset + (out_pos - ctx.history_len) > ctx.max_output {
                    return Ok(ByteFinish {
                        out_pos,
                        end_bit,
                        finished: false,
                        expected_adler: None,
                    });
                }
                state = ByteState::Header;
            }
            ByteState::Header => {
                let last = bits.read_bits(1)? != 0;
                let btype = bits.read_bits(2)?;
                match btype {
                    0 => {
                        bits.align_to_byte();
                        let len = bits.read_bits(16)? as usize;
                        let nlen = bits.read_bits(16)? as usize;
                        if (len ^ nlen) != 0xFFFF {
                            return Err(invalid("flate: LEN y NLEN no coinciden"));
                        }
                        let end_pos = out_pos
                            .checked_add(len)
                            .ok_or_else(|| invalid("flate: sin memoria"))?;
                        prepare_tail(buf, end_pos)?;
                        bits.read_aligned_exact(&mut buf[out_pos..end_pos])?;
                        out_pos = end_pos;
                        let end_bit = base_bits + bits.bit_position();
                        if last {
                            let expected = read_adler_at(payload, ctx.base_byte, bits)?;
                            return Ok(ByteFinish {
                                out_pos,
                                end_bit,
                                finished: true,
                                expected_adler: Some(expected),
                            });
                        }
                        if ctx.limit.is_some_and(|l| end_bit >= l)
                            || ctx.output_offset + (out_pos - ctx.history_len) > ctx.max_output
                        {
                            return Ok(ByteFinish {
                                out_pos,
                                end_bit,
                                finished: false,
                                expected_adler: None,
                            });
                        }
                    }
                    1 => {
                        tables.build_fixed();
                        state = ByteState::Huffman { last };
                    }
                    2 => {
                        tables.build_dynamic(bits)?;
                        state = ByteState::Huffman { last };
                    }
                    _ => return Err(invalid("flate: tipo de bloque 3")),
                }
            }
        }
    }
}

fn span_estimate(payload_len: usize, start_bit: u64, limit: Option<u64>) -> usize {
    let start_byte = (start_bit >> 3) as usize;
    let end_byte = match limit {
        Some(l) => ((l >> 3) as usize).min(payload_len),
        None => payload_len,
    };
    let span = end_byte.saturating_sub(start_byte);
    span.saturating_mul(EXPANSION_ESTIMATE)
        .clamp(64 << 10, MAX_INITIAL_CHUNK_OUTPUT)
}

// ---------------------------------------------------------------------------
// Decodificación de un trozo
// ---------------------------------------------------------------------------

fn decode_speculative_from(
    payload: &[u8],
    start_bit: u64,
    limit: Option<u64>,
    max_output: usize,
    scratch: &mut Vec<u16>,
) -> Result<DecodedChunk, Error> {
    let payload_bits = payload.len() as u64 * 8;
    if start_bit >= payload_bits {
        return Err(invalid("flate: entrada truncada"));
    }
    let base_byte = (start_bit >> 3) as usize;
    let skip = (start_bit & 7) as u32;
    let mut bits = BitReader::new(&payload[base_byte..]);
    if skip > 0 {
        bits.read_bits(skip)?;
    }
    let base_bits = base_byte as u64 * 8;
    let mut tables = Box::new(DecodeTables::default());
    let est_entries =
        span_estimate(payload.len(), start_bit, limit).min(max_output.saturating_add(64 << 10));
    // Cuando la estimación por expansión pide varios MiB por hilo en `u16`,
    // se empieza por 512 KiB y se crece solo si de verdad hacen falta. Así
    // baja la memoria con 10 hilos en los flujos que más reservan.
    let est_entries = if est_entries >= 4 << 20 {
        est_entries.min(1 << 18)
    } else {
        est_entries
    };
    let mut out = U16Buf::new(scratch, est_entries)?;

    loop {
        let last = bits.read_bits(1)? != 0;
        let btype = bits.read_bits(2)?;
        match btype {
            0 => {
                bits.align_to_byte();
                let len = bits.read_bits(16)? as usize;
                let nlen = bits.read_bits(16)? as usize;
                if (len ^ nlen) != 0xFFFF {
                    return Err(invalid("flate: LEN y NLEN no coinciden"));
                }
                let mut remaining = len;
                let mut tmp = [0u8; 4096];
                out.ensure(len)?;
                while remaining > 0 {
                    let want = remaining.min(tmp.len());
                    bits.read_aligned_exact(&mut tmp[..want])?;
                    for &b in &tmp[..want] {
                        out.push(b as u16);
                    }
                    remaining -= want;
                }
            }
            1 | 2 => {
                if btype == 1 {
                    tables.build_fixed();
                } else {
                    tables.build_dynamic(&mut bits)?;
                }
                decode_marker_huffman(&mut bits, &tables, &mut out)?;
            }
            _ => return Err(invalid("flate: tipo de bloque 3")),
        }
        let end_bit = base_bits + bits.bit_position();
        if last {
            let expected = read_adler_spec(payload, base_byte, &mut bits)?;
            let (values, len) = out.into_parts();
            return Ok(DecodedChunk {
                start_bit,
                end_bit,
                finished: true,
                expected_adler: Some(expected),
                body: ChunkBody::U16 { values, len },
            });
        }
        if limit.is_some_and(|l| end_bit >= l) {
            let (values, len) = out.into_parts();
            return Ok(DecodedChunk {
                start_bit,
                end_bit,
                finished: false,
                expected_adler: None,
                body: ChunkBody::U16 { values, len },
            });
        }
        if out.len > max_output {
            let (values, len) = out.into_parts();
            return Ok(DecodedChunk {
                start_bit,
                end_bit,
                finished: false,
                expected_adler: None,
                body: ChunkBody::U16 { values, len },
            });
        }
        if should_switch(&out) {
            let out_len = out.len;
            let prefix_len = out_len - HISTORY;
            let slice = out.as_slice();
            let mut tail: Vec<u8> = slice[prefix_len..]
                .iter()
                .map(|&v| {
                    debug_assert!(v < super::marker::MARKER_BASE);
                    v as u8
                })
                .collect();
            let old: Vec<u16> = slice[..prefix_len].to_vec();
            let est = span_estimate(payload.len(), start_bit, limit)
                .min(max_output.saturating_add(64 << 10));
            let ctx = ByteContext {
                base_byte,
                history_len: HISTORY,
                output_offset: prefix_len,
                max_output,
                limit,
            };
            let finish = run_byte_mode(
                payload,
                &mut bits,
                &mut tables,
                &mut tail,
                HISTORY,
                ByteState::Header,
                &ctx,
                est,
            )?;
            if finish.out_pos < tail.len() {
                tail.truncate(finish.out_pos);
            }
            return Ok(DecodedChunk {
                start_bit,
                end_bit: finish.end_bit,
                finished: finish.finished,
                expected_adler: finish.expected_adler,
                body: ChunkBody::Split { old, tail },
            });
        }
    }
}

/// Busca y decodifica especulativamente un trozo dentro de su segmento.
/// Si un candidato no decodifica, sigue buscando más adelante.
fn decode_speculative(
    payload: &[u8],
    first_candidate: Option<u64>,
    search_start_bit: u64,
    search_end_bit: u64,
    limit: Option<u64>,
    max_output: usize,
    pools: &Pools,
) -> Result<Option<DecodedChunk>, Error> {
    let mut cursor = search_start_bit;
    let mut next_candidate = first_candidate;
    let mut scratch = pools
        .u16_pool
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop()
        .unwrap_or_default();
    loop {
        let candidate = match next_candidate.take() {
            Some(p) => p,
            None => match find_candidate(payload, cursor, search_end_bit) {
                Some(p) => p,
                None => {
                    if !scratch.is_empty() {
                        return_u16(pools, scratch);
                    }
                    return Ok(None);
                }
            },
        };
        match decode_speculative_from(payload, candidate, limit, max_output, &mut scratch) {
            Ok(chunk) => {
                if !scratch.is_empty() {
                    return_u16(pools, std::mem::take(&mut scratch));
                }
                return Ok(Some(chunk));
            }
            Err(_) => {
                cursor = candidate.saturating_add(1);
                if cursor >= search_end_bit {
                    if !scratch.is_empty() {
                        return_u16(pools, scratch);
                    }
                    return Ok(None);
                }
            }
        }
    }
}

/// Decodifica un trozo desde una posición de bit ya verificada, usando la
/// ventana conocida como historia.
fn decode_exact_chunk(
    payload: &[u8],
    start_bit: u64,
    limit: Option<u64>,
    window: &[u8],
    max_output: usize,
    pools: &Pools,
) -> Result<DecodedChunk, Error> {
    let payload_bits = payload.len() as u64 * 8;
    if start_bit >= payload_bits {
        return Err(invalid("flate: entrada truncada"));
    }
    let base_byte = (start_bit >> 3) as usize;
    let skip = (start_bit & 7) as u32;
    let mut bits = BitReader::new(&payload[base_byte..]);
    if skip > 0 {
        bits.read_bits(skip)?;
    }
    let mut tables = Box::new(DecodeTables::default());
    let hist_len = window.len();
    // Reutiliza el búfer del grupo sin ponerlo a cero: el decodificador
    // escribe desde `hist_len` hacia delante y luego se recorta el resultado.
    let mut buf = pools
        .u8_pool
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop()
        .unwrap_or_default();
    if buf.len() < hist_len {
        let delta = hist_len - buf.len();
        buf.try_reserve(delta)
            .map_err(|_| invalid("flate: sin memoria"))?;
        buf.resize(hist_len, 0);
    }
    buf[..hist_len].copy_from_slice(window);
    let est =
        span_estimate(payload.len(), start_bit, limit).min(max_output.saturating_add(64 << 10));
    let ctx = ByteContext {
        base_byte,
        history_len: hist_len,
        output_offset: 0,
        max_output,
        limit,
    };
    let finish = run_byte_mode(
        payload,
        &mut bits,
        &mut tables,
        &mut buf,
        hist_len,
        ByteState::Header,
        &ctx,
        est,
    )?;
    let out_len = finish.out_pos - hist_len;
    if hist_len > 0 && finish.out_pos > hist_len {
        buf.copy_within(hist_len..finish.out_pos, 0);
    }
    buf.truncate(out_len);
    Ok(DecodedChunk {
        start_bit,
        end_bit: finish.end_bit,
        finished: finish.finished,
        expected_adler: finish.expected_adler,
        body: ChunkBody::Plain(buf),
    })
}

// ---------------------------------------------------------------------------
// Cadena, hilos y entrega
// ---------------------------------------------------------------------------

pub(super) fn adler32_combine(adler1: u32, adler2: u32, len2: u64) -> u32 {
    const BASE: u64 = 65521;
    let rem = len2 % BASE;
    let mut sum1 = (adler1 & 0xFFFF) as u64;
    let mut sum2 = (rem * sum1) % BASE;
    sum1 += (adler2 & 0xFFFF) as u64 + BASE - 1;
    sum2 += ((adler1 >> 16) & 0xFFFF) as u64 + ((adler2 >> 16) & 0xFFFF) as u64 + BASE - rem;
    if sum1 >= BASE {
        sum1 -= BASE;
    }
    if sum1 >= BASE {
        sum1 -= BASE;
    }
    if sum2 >= BASE << 1 {
        sum2 -= BASE << 1;
    }
    if sum2 >= BASE {
        sum2 -= BASE;
    }
    ((sum2 as u32) << 16) | sum1 as u32
}

fn read_payload_bits(payload: &[u8], start: u64, count: u32) -> Option<u32> {
    if start.checked_add(u64::from(count))? > payload.len() as u64 * 8 {
        return None;
    }
    let mut value = 0u32;
    for i in 0..count {
        let bit = start + u64::from(i);
        let byte = (bit >> 3) as usize;
        value |= u32::from((payload[byte] >> (bit & 7)) & 1) << i;
    }
    Some(value)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlanKind {
    Fixed,
    Continuation,
}

#[derive(Clone, Copy)]
struct Plan {
    next: Option<usize>,
    kind: PlanKind,
    candidate: Option<u64>,
    search_start: u64,
    search_end: u64,
    limit: Option<u64>,
    exact: bool,
    cancelled: bool,
    issued: bool,
    /// Plan que se prueba a especular durante una recuperación.
    probe: bool,
}

enum Outcome {
    Exact(Result<DecodedChunk, Error>),
    Spec(Result<Option<DecodedChunk>, Error>),
    Redone(Result<DecodedChunk, Error>),
}

struct RedoRequest {
    plan_id: usize,
    start_bit: u64,
    limit: Option<u64>,
    window: Vec<u8>,
}

struct Delivery<'a> {
    plan_id: usize,
    order: usize,
    offset: u64,
    len: usize,
    mem_bytes: usize,
    body: ChunkBody,
    window_before: Vec<u8>,
    dest: Option<&'a mut [u8]>,
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Stats {
    pub(super) spec_chunks: usize,
    pub(super) exact_chunks: usize,
    pub(super) redone: usize,
    pub(super) capped: usize,
    pub(super) skipped: usize,
    /// Máximo de bytes decodificados y aún sin entregar, contando `u16`
    /// como dos bytes.
    pub(super) max_in_flight_bytes: usize,
    /// Veces que se ha reanudado la especulación con un trozo de prueba tras
    /// un tramo en serie.
    pub(super) resumes: usize,
    /// Trozos de prueba aceptados por la cadena al volver a especular.
    pub(super) resumed_spec_chunks: usize,
}

/// Bytes que ocupa el cuerpo de un trozo ya decodificado.
fn body_memory(body: &ChunkBody) -> usize {
    match body {
        ChunkBody::U16 { len, .. } => len.saturating_mul(2),
        ChunkBody::Split { old, tail } => old.len().saturating_mul(2).saturating_add(tail.len()),
        ChunkBody::Plain(bytes) => bytes.len(),
    }
}

fn outcome_memory(outcome: &Outcome) -> usize {
    match outcome {
        Outcome::Exact(Ok(chunk)) | Outcome::Redone(Ok(chunk)) | Outcome::Spec(Ok(Some(chunk))) => {
            body_memory(&chunk.body)
        }
        _ => 0,
    }
}

/// Devuelve los búferes de un cuerpo descartado al grupo compartido para que
/// no queden retenidos en las arenas del hilo que lo decodificó.
fn recycle_body(body: ChunkBody, pools: &Pools) {
    match body {
        ChunkBody::U16 { values, .. } => return_u16(pools, values),
        ChunkBody::Split { old, tail } => {
            return_u16(pools, old);
            return_u8(pools, tail);
        }
        ChunkBody::Plain(bytes) => return_u8(pools, bytes),
    }
}

fn recycle_outcome(outcome: Outcome, pools: &Pools) {
    match outcome {
        Outcome::Exact(Ok(chunk)) | Outcome::Redone(Ok(chunk)) | Outcome::Spec(Ok(Some(chunk))) => {
            recycle_body(chunk.body, pools)
        }
        _ => {}
    }
}

type Callback<'a> = &'a (dyn Fn(u64, &[u8]) + Sync + 'a);

/// Tras un fallo de especulación, el plan actual se decodifica exacto y el
/// siguiente tramo en serie lo absorbe el plan con un límite más lejano. El
/// tramo en serie empieza en un segmento y se duplica con cada fallo seguido
/// de una prueba; con un acierto vuelve a un segmento. Mientras dura la
/// recuperación solo se especula el trozo de prueba, que es el primer plan
/// fijo que queda tras el tramo en serie.
struct Shared<'a> {
    payload: &'a [u8],
    cfg: Config,
    plans: Vec<Plan>,
    results: Vec<Option<Outcome>>,
    cursor: Option<usize>,
    redo_plan: Option<usize>,
    pending_redo: Option<RedoRequest>,
    prev_end_bit: u64,
    window: Vec<u8>,
    total_len: u64,
    expected_adler: Option<u32>,
    stream_finished: bool,
    decode_queue: VecDeque<usize>,
    deliveries: VecDeque<Delivery<'a>>,
    next_order: usize,
    order_lens: Vec<u64>,
    delivery_adlers: Vec<Option<u32>>,
    deliveries_pending: usize,
    active_decodes: usize,
    in_flight_bytes: usize,
    decode_reserve: usize,
    in_flight_limit: usize,
    recovering: bool,
    serial_span: usize,
    abort: bool,
    overflow: bool,
    error: Option<Error>,
    panic: Option<Box<dyn std::any::Any + Send + 'static>>,
    callback: Option<Callback<'a>>,
    direct_storage: Option<&'a mut [u8]>,
    pools: &'static Pools,
    stats: Stats,
}

enum Work<'a> {
    Decode { plan_id: usize, plan: Plan },
    Redo(RedoRequest),
    Deliver(Delivery<'a>, Option<Callback<'a>>),
}

impl<'a> Shared<'a> {
    fn fail(&mut self, err: Error) {
        if self.error.is_none() {
            self.error = Some(err);
        }
        self.abort = true;
    }

    fn reserve_dest(&mut self, len: usize) -> Option<&'a mut [u8]> {
        if self.callback.is_some() {
            return None;
        }
        let Some(rem) = self.direct_storage.take() else {
            self.overflow = true;
            self.abort = true;
            return None;
        };
        if rem.len() < len {
            self.overflow = true;
            self.abort = true;
            return None;
        }
        let (head, tail) = rem.split_at_mut(len);
        self.direct_storage = Some(tail);
        Some(head)
    }

    /// Crea el plan de continuación de un trozo que se ha parado en el límite
    /// de salida. El mismo hilo que decodificó el trozo lo decodificará justo
    /// después, sin esperar a que la cadena lo pida.
    fn create_continuation(&mut self, plan_id: usize, plan: Plan, end_bit: u64) -> Option<usize> {
        if self.abort || self.stream_finished {
            return None;
        }
        let new_id = self.plans.len();
        let old_next = self.plans[plan_id].next;
        self.plans.push(Plan {
            next: old_next,
            kind: PlanKind::Continuation,
            candidate: Some(end_bit),
            search_start: end_bit,
            search_end: end_bit,
            limit: plan.limit,
            exact: false,
            cancelled: false,
            issued: false,
            probe: plan.probe,
        });
        self.plans[plan_id].next = Some(new_id);
        self.results.push(None);
        self.decode_queue.push_front(new_id);
        self.stats.capped += 1;
        Some(new_id)
    }

    fn add_in_flight(&mut self, bytes: usize) {
        self.in_flight_bytes = self.in_flight_bytes.saturating_add(bytes);
        self.stats.max_in_flight_bytes = self.stats.max_in_flight_bytes.max(self.in_flight_bytes);
    }

    fn drop_in_flight(&mut self, bytes: usize) {
        self.in_flight_bytes = self.in_flight_bytes.saturating_sub(bytes);
    }

    /// Cancela las continuaciones especulativas colgadas de un plan y deja su
    /// `next` apuntando al siguiente plan fijo. Las que ya tenían resultado
    /// sueltan su ficha y su memoria aquí; las que siguen en un hilo la sueltan
    /// al ver la marca de canceladas.
    fn cancel_continuations_after(&mut self, plan_id: usize) {
        let mut next = self.plans[plan_id].next;
        let mut first_fixed = None;
        while let Some(id) = next {
            let plan = self.plans[id];
            if plan.kind != PlanKind::Continuation {
                first_fixed = Some(id);
                break;
            }
            self.plans[id].cancelled = true;
            if let Some(outcome) = self.results[id].take() {
                let bytes = outcome_memory(&outcome);
                self.drop_in_flight(bytes);
                recycle_outcome(outcome, self.pools);
            }
            next = plan.next;
        }
        self.plans[plan_id].next = first_fixed;
    }

    /// Cancela un plan y suelta su resultado y su memoria si ya lo tenía.
    fn cancel_plan_node(&mut self, id: usize) {
        self.plans[id].cancelled = true;
        if let Some(outcome) = self.results[id].take() {
            let bytes = outcome_memory(&outcome);
            self.drop_in_flight(bytes);
            recycle_outcome(outcome, self.pools);
        }
    }

    /// Alarga el plan actual para que absorba `segments` segmentos fijos
    /// seguidos y cancela los planes intermedios. Devuelve el nuevo límite y
    /// el primer plan fijo que queda después, que será el trozo de prueba.
    #[cold]
    #[inline(never)]
    fn absorb_serial_stretch(
        &mut self,
        plan_id: usize,
        segments: usize,
    ) -> (Option<u64>, Option<usize>) {
        let mut new_limit = self.plans[plan_id].limit;
        let probe = if segments <= 1 {
            self.plans[plan_id].next
        } else {
            let mut remaining = segments - 1;
            let mut next = self.plans[plan_id].next;
            let mut found = None;
            while let Some(id) = next {
                let plan = self.plans[id];
                if plan.kind == PlanKind::Continuation {
                    self.cancel_plan_node(id);
                    next = plan.next;
                    continue;
                }
                if remaining > 0 {
                    new_limit = plan.limit;
                    remaining -= 1;
                    self.cancel_plan_node(id);
                    next = plan.next;
                    continue;
                }
                found = Some(id);
                break;
            }
            found
        };
        self.plans[plan_id].limit = new_limit;
        self.plans[plan_id].next = probe;
        self.plans[plan_id].probe = false;
        if let Some(probe_id) = probe {
            self.plans[probe_id].probe = true;
            self.stats.resumes += 1;
        }
        (new_limit, probe)
    }

    /// Tras un fallo de especulación programa un rehecho exacto desde la
    /// posición verificada de la cadena. El rehecho cubre el tramo en serie
    /// actual y deja marcado un trozo de prueba para reanudar después.
    #[cold]
    #[inline(never)]
    fn schedule_failure_redo(&mut self, plan_id: usize, no_candidate: bool) -> RedoRequest {
        if no_candidate {
            self.stats.skipped += 1;
        } else {
            self.stats.redone += 1;
        }
        self.cancel_continuations_after(plan_id);
        let segments = if self.recovering {
            self.serial_span = self.serial_span.saturating_mul(2);
            self.serial_span
        } else {
            self.recovering = true;
            self.serial_span = 1;
            1
        };
        let (limit, _) = self.absorb_serial_stretch(plan_id, segments);
        self.redo_plan = Some(plan_id);
        RedoRequest {
            plan_id,
            start_bit: self.prev_end_bit,
            limit,
            window: self.window.clone(),
        }
    }

    /// Un bloque guardado se lee por su cabecera `LEN/NLEN`. Si la cadena
    /// espera un comienzo en `prev` y el trozo se decodificó desde unos bits
    /// antes dentro de la misma alineación de byte, sus bits extra de cabecera
    /// caen en lo que el bloque real ignora al alinear y leen el mismo
    /// `LEN/NLEN`. Si en `prev` hay un bloque guardado no final (los tres bits
    /// de cabecera valen cero), ambos trozos decodifican lo mismo y el
    /// desplazado vale.
    #[cold]
    #[inline(never)]
    fn stored_shift_equivalent(&self, chunk: &DecodedChunk) -> bool {
        if chunk.finished || chunk.start_bit >= self.prev_end_bit {
            return false;
        }
        if (chunk.start_bit + 10) >> 3 != (self.prev_end_bit + 10) >> 3 {
            return false;
        }
        // El candidato tiene que haberse leído como bloque guardado (tipo 0)
        // y en la posición esperada tiene que haber otro bloque guardado no
        // final (last = 0 y tipo = 0).
        read_payload_bits(self.payload, chunk.start_bit + 1, 2) == Some(0)
            && read_payload_bits(self.payload, self.prev_end_bit, 3) == Some(0)
    }

    /// Avanza la cadena todo lo que pueda. Devuelve una petición de rehacer
    /// exacto si el trozo actual no encaja; quien llama la ejecuta fuera del
    /// cerrojo.
    fn advance(&mut self) -> Option<RedoRequest> {
        if self.abort || self.redo_plan.is_some() {
            return None;
        }
        loop {
            if self.abort {
                return None;
            }
            let plan_id = self.cursor?;
            let outcome = self.results[plan_id].take()?;
            let plan = self.plans[plan_id];
            let chunk = match outcome {
                Outcome::Exact(Ok(chunk)) => {
                    self.stats.exact_chunks += 1;
                    chunk
                }
                Outcome::Exact(Err(e)) => {
                    self.fail(e);
                    return None;
                }
                Outcome::Redone(Ok(chunk)) => {
                    self.stats.exact_chunks += 1;
                    if let Some(req) = self.process_chunk(plan_id, plan, chunk, true) {
                        return Some(req);
                    }
                    if self.stream_finished {
                        return None;
                    }
                    continue;
                }
                Outcome::Redone(Err(e)) => {
                    self.fail(e);
                    return None;
                }
                Outcome::Spec(Ok(Some(chunk)))
                    if chunk.start_bit == self.prev_end_bit
                        || self.stored_shift_equivalent(&chunk) =>
                {
                    self.stats.spec_chunks += 1;
                    if self.recovering {
                        self.stats.resumed_spec_chunks += 1;
                        self.recovering = false;
                        self.serial_span = 1;
                    }
                    chunk
                }
                Outcome::Spec(Ok(None)) => {
                    return Some(self.schedule_failure_redo(plan_id, true));
                }
                other => {
                    let bytes = outcome_memory(&other);
                    self.drop_in_flight(bytes);
                    recycle_outcome(other, self.pools);
                    return Some(self.schedule_failure_redo(plan_id, false));
                }
            };
            if let Some(req) = self.process_chunk(plan_id, plan, chunk, false) {
                return Some(req);
            }
            if self.stream_finished {
                return None;
            }
        }
    }

    /// Incorpora un trozo ya decodificado a la cadena y programa su entrega.
    fn process_chunk(
        &mut self,
        plan_id: usize,
        plan: Plan,
        chunk: DecodedChunk,
        redone: bool,
    ) -> Option<RedoRequest> {
        let finished = chunk.finished;
        let end_bit = chunk.end_bit;
        let expected_adler = chunk.expected_adler;
        let body = chunk.body;
        let bytes = body_memory(&body);
        let offset = self.total_len;
        let len_here = body_len(&body);
        let window_before = if needs_window(&body) {
            self.window.clone()
        } else {
            Vec::new()
        };
        let new_window = match window_after_body(&body, &self.window) {
            Ok(w) => w,
            Err(e) => {
                self.drop_in_flight(bytes);
                recycle_body(body, self.pools);
                self.fail(e);
                return None;
            }
        };
        self.window = new_window;
        self.total_len += len_here as u64;
        self.prev_end_bit = end_bit;
        let dest = self.reserve_dest(len_here);
        if self.abort {
            self.drop_in_flight(bytes);
            recycle_body(body, self.pools);
            return None;
        }
        let order = self.next_order;
        self.next_order += 1;
        self.order_lens.push(len_here as u64);
        self.delivery_adlers.push(None);
        self.deliveries.push_back(Delivery {
            plan_id,
            order,
            offset,
            len: len_here,
            mem_bytes: bytes,
            body,
            window_before,
            dest,
        });
        self.deliveries_pending += 1;
        if finished {
            self.stream_finished = true;
            self.expected_adler = expected_adler;
            self.cursor = None;
            return None;
        }
        if redone {
            let capped = plan.limit.is_none_or(|l| end_bit < l);
            if capped {
                self.stats.capped += 1;
                self.redo_plan = Some(plan_id);
                return Some(RedoRequest {
                    plan_id,
                    start_bit: self.prev_end_bit,
                    limit: plan.limit,
                    window: self.window.clone(),
                });
            }
            self.cursor = self.plans[plan_id].next;
            if self.cursor.is_none() {
                self.fail(invalid("flate: entrada truncada"));
            }
            return None;
        }
        let next = self.plans[plan_id].next;
        if next.is_none() {
            self.fail(invalid("flate: entrada truncada"));
        } else {
            self.cursor = next;
        }
        None
    }

    fn finished(&self) -> bool {
        self.abort || (self.stream_finished && self.deliveries_pending == 0)
    }

    /// El plan que la cadena espera ahora siempre puede ejecutarse, aunque el
    /// tope de bytes esté lleno. Si no, sus bytes guardados por delante no se
    /// podrían entregar hasta que la cadena llegara a ellos, y la cadena no
    /// puede llegar sin decodificar este plan: bloqueo mutuo. Cuando el cursor
    /// es una continuación, su sucesora también se deja pasar porque nace de
    /// ella y es el siguiente eslabón que la cadena pedirá sin soltar antes
    /// sus entregas.
    fn is_chain_needed(&self, plan_id: usize) -> bool {
        let Some(cursor) = self.cursor else {
            return false;
        };
        if plan_id == cursor {
            return true;
        }
        self.plans[cursor].kind == PlanKind::Continuation
            && self.plans[cursor].next == Some(plan_id)
    }

    fn select_work(&mut self, preferred: Option<usize>) -> Option<Work<'a>> {
        if let Some(plan_id) = preferred
            && let Some(pos) = self
                .deliveries
                .iter()
                .position(|delivery| delivery.plan_id == plan_id)
        {
            let delivery = self.deliveries.remove(pos)?;
            return Some(Work::Deliver(delivery, self.callback));
        }
        if let Some(delivery) = self.deliveries.pop_front() {
            return Some(Work::Deliver(delivery, self.callback));
        }
        if let Some(req) = self.pending_redo.take() {
            return Some(Work::Redo(req));
        }
        if self.stream_finished || self.cursor.is_none() {
            return None;
        }
        if let Some(pos) = self.decode_queue.iter().position(|&plan_id| {
            !self.plans[plan_id].cancelled
                && !self.plans[plan_id].issued
                && self.is_chain_needed(plan_id)
        }) {
            let plan_id = self.decode_queue.remove(pos)?;
            self.plans[plan_id].issued = true;
            self.active_decodes += 1;
            return Some(Work::Decode {
                plan_id,
                plan: self.plans[plan_id],
            });
        }
        let projected = self
            .in_flight_bytes
            .saturating_add(self.active_decodes.saturating_mul(self.decode_reserve));
        if projected.saturating_add(self.decode_reserve) > self.in_flight_limit {
            return None;
        }
        if self.recovering {
            let pos = self.decode_queue.iter().position(|&plan_id| {
                !self.plans[plan_id].cancelled
                    && !self.plans[plan_id].issued
                    && self.plans[plan_id].probe
            })?;
            let plan_id = self.decode_queue.remove(pos)?;
            self.plans[plan_id].issued = true;
            self.active_decodes += 1;
            return Some(Work::Decode {
                plan_id,
                plan: self.plans[plan_id],
            });
        }
        while let Some(plan_id) = self.decode_queue.pop_front() {
            if self.plans[plan_id].cancelled || self.plans[plan_id].issued {
                continue;
            }
            self.plans[plan_id].issued = true;
            self.active_decodes += 1;
            return Some(Work::Decode {
                plan_id,
                plan: self.plans[plan_id],
            });
        }
        None
    }
}

fn lock<'a, T>(mutex: &'a Mutex<T>) -> MutexGuard<'a, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

const DELIVERY_SLICE: usize = 512 << 10;

fn return_u16(pools: &Pools, values: Vec<u16>) {
    if values.is_empty() {
        return;
    }
    let bytes = values.capacity().saturating_mul(2);
    if bytes > U16_POOL_BUDGET {
        return;
    }
    let mut pool = pools.u16_pool.lock().unwrap_or_else(|e| e.into_inner());
    let used: usize = pool
        .iter()
        .map(|buf| buf.capacity().saturating_mul(2))
        .sum();
    if pool.len() < 16 && used.saturating_add(bytes) <= U16_POOL_BUDGET {
        pool.push(values);
    }
}

fn return_u8(pools: &Pools, buf: Vec<u8>) {
    let bytes = buf.capacity();
    if bytes > U8_POOL_BUDGET {
        return;
    }
    let mut pool = pools.u8_pool.lock().unwrap_or_else(|e| e.into_inner());
    let used: usize = pool.iter().map(|b| b.capacity()).sum();
    if pool.len() < 16 && used.saturating_add(bytes) <= U8_POOL_BUDGET {
        pool.push(buf);
    }
}

fn deliver_bytes(
    bytes: &[u8],
    base_offset: u64,
    written: &mut usize,
    adler: &mut u32,
    callback: Callback<'_>,
) {
    for slice in bytes.chunks(DELIVERY_SLICE) {
        if slice.is_empty() {
            continue;
        }
        *adler = adler32_update(*adler, slice);
        callback(base_offset + *written as u64, slice);
        *written += slice.len();
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_values(
    values: &[u16],
    window: &[u8],
    lut: Option<&ResolveLut>,
    base_offset: u64,
    written: &mut usize,
    adler: &mut u32,
    buf: &mut [u8],
    callback: Callback<'_>,
) -> Result<(), Error> {
    for slice in values.chunks(DELIVERY_SLICE) {
        let n = slice.len();
        match lut {
            Some(lut) => resolve_values_lut(slice, lut, &mut buf[..n]),
            None => resolve_values_into(slice, window, &mut buf[..n])?,
        }
        *adler = adler32_update(*adler, &buf[..n]);
        callback(base_offset + *written as u64, &buf[..n]);
        *written += n;
    }
    Ok(())
}

fn delivery_buffer(pools: &Pools, want: usize) -> Result<Vec<u8>, Error> {
    let mut buf = pools
        .u8_pool
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop()
        .unwrap_or_default();
    if buf.len() < want {
        let delta = want - buf.len();
        buf.try_reserve_exact(delta)
            .map_err(|_| invalid("flate: sin memoria"))?;
        buf.resize(want, 0);
    }
    Ok(buf)
}

fn perform_delivery(
    delivery: Delivery<'_>,
    callback: Option<Callback<'_>>,
    pools: &Pools,
) -> Result<u32, Error> {
    let Delivery {
        len,
        body,
        window_before,
        dest,
        offset,
        ..
    } = delivery;
    if let Some(dest) = dest {
        let mut adler = 1u32;
        match body {
            ChunkBody::Plain(bytes) => {
                for (to, from) in dest
                    .chunks_mut(DELIVERY_SLICE)
                    .zip(bytes.chunks(DELIVERY_SLICE))
                {
                    to.copy_from_slice(from);
                    adler = adler32_update(adler, to);
                }
                return_u8(pools, bytes);
            }
            ChunkBody::U16 { values, len } => {
                let lut = ResolveLut::new(&window_before);
                let mut values_left = &values[..len];
                let mut rest = dest;
                while !values_left.is_empty() {
                    let n = values_left.len().min(DELIVERY_SLICE);
                    let (to, tail) = rest.split_at_mut(n);
                    match &lut {
                        Some(lut) => resolve_values_lut(&values_left[..n], lut, to),
                        None => resolve_values_into(&values_left[..n], &window_before, to)?,
                    }
                    adler = adler32_update(adler, to);
                    values_left = &values_left[n..];
                    rest = tail;
                }
                return_u16(pools, values);
            }
            ChunkBody::Split { old, tail } => {
                let lut = ResolveLut::new(&window_before);
                let mut rest = dest;
                let mut old_left = &old[..];
                while !old_left.is_empty() {
                    let n = old_left.len().min(DELIVERY_SLICE);
                    let (to, rest_tail) = rest.split_at_mut(n);
                    match &lut {
                        Some(lut) => resolve_values_lut(&old_left[..n], lut, to),
                        None => resolve_values_into(&old_left[..n], &window_before, to)?,
                    }
                    adler = adler32_update(adler, to);
                    old_left = &old_left[n..];
                    rest = rest_tail;
                }
                for (to, from) in rest
                    .chunks_mut(DELIVERY_SLICE)
                    .zip(tail.chunks(DELIVERY_SLICE))
                {
                    to.copy_from_slice(from);
                    adler = adler32_update(adler, to);
                }
                return_u16(pools, old);
                return_u8(pools, tail);
            }
        }
        return Ok(adler);
    }
    let Some(callback) = callback else {
        return Err(invalid("flate: falta quien reciba la salida"));
    };
    let mut adler = 1u32;
    let mut written = 0usize;
    match body {
        ChunkBody::Plain(bytes) => {
            deliver_bytes(&bytes, offset, &mut written, &mut adler, callback);
            return_u8(pools, bytes);
        }
        ChunkBody::Split { old, tail } => {
            if !old.is_empty() {
                let want = old.len().min(DELIVERY_SLICE);
                let mut buf = delivery_buffer(pools, want)?;
                let lut = ResolveLut::new(&window_before);
                let result = deliver_values(
                    &old,
                    &window_before,
                    lut.as_ref(),
                    offset,
                    &mut written,
                    &mut adler,
                    &mut buf[..want],
                    callback,
                );
                return_u16(pools, old);
                return_u8(pools, buf);
                result?;
            }
            deliver_bytes(&tail, offset, &mut written, &mut adler, callback);
            return_u8(pools, tail);
        }
        ChunkBody::U16 { values, len } => {
            let want = len.min(DELIVERY_SLICE);
            let mut buf = delivery_buffer(pools, want)?;
            let lut = ResolveLut::new(&window_before);
            let result = deliver_values(
                &values[..len],
                &window_before,
                lut.as_ref(),
                offset,
                &mut written,
                &mut adler,
                &mut buf[..want],
                callback,
            );
            return_u16(pools, values);
            return_u8(pools, buf);
            result?;
        }
    }
    if written != len {
        return Err(invalid("flate: longitud de entrega inesperada"));
    }
    Ok(adler)
}

fn store_decoded(
    shared: &Mutex<Shared<'_>>,
    cv: &Condvar,
    plan_id: usize,
    plan: Plan,
    outcome: Outcome,
) {
    let mut state = lock(shared);
    state.active_decodes = state.active_decodes.saturating_sub(1);
    if state.abort {
        recycle_outcome(outcome, state.pools);
        cv.notify_all();
        return;
    }
    if state.stream_finished || state.plans[plan_id].cancelled {
        recycle_outcome(outcome, state.pools);
        cv.notify_all();
        return;
    }
    let end_bit = match &outcome {
        Outcome::Exact(Ok(chunk)) | Outcome::Spec(Ok(Some(chunk))) => {
            if !chunk.finished && plan.limit.is_none_or(|l| chunk.end_bit < l) {
                Some(chunk.end_bit)
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(end_bit) = end_bit {
        let _ = state.create_continuation(plan_id, plan, end_bit);
    }
    let bytes = outcome_memory(&outcome);
    state.add_in_flight(bytes);
    state.results[plan_id] = Some(outcome);
    if let Some(req) = state.advance() {
        state.pending_redo = Some(req);
    }
    cv.notify_all();
}

fn store_redo(
    shared: &Mutex<Shared<'_>>,
    cv: &Condvar,
    plan_id: usize,
    result: Result<DecodedChunk, Error>,
) {
    let mut state = lock(shared);
    let outcome = Outcome::Redone(result);
    if state.abort {
        state.redo_plan = None;
        recycle_outcome(outcome, state.pools);
        cv.notify_all();
        return;
    }
    if state.plans[plan_id].cancelled {
        state.redo_plan = None;
        recycle_outcome(outcome, state.pools);
        cv.notify_all();
        return;
    }
    let bytes = outcome_memory(&outcome);
    state.add_in_flight(bytes);
    state.results[plan_id] = Some(outcome);
    state.redo_plan = None;
    if let Some(req) = state.advance() {
        state.pending_redo = Some(req);
    }
    cv.notify_all();
}

fn worker_loop(worker_id: usize, shared: &Mutex<Shared<'_>>, cv: &Condvar, pools: &Pools) {
    let _ = worker_id;
    let mut preferred: Option<usize> = None;
    loop {
        let work = {
            let mut state = lock(shared);
            loop {
                if state.finished() {
                    return;
                }
                if let Some(work) = state.select_work(preferred.take()) {
                    break Some(work);
                }
                state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(work) = work else { return };
        match work {
            Work::Decode { plan_id, plan } => {
                let (payload, cfg) = {
                    let state = lock(shared);
                    if state.abort {
                        return;
                    }
                    (state.payload, state.cfg)
                };
                let outcome = if plan.exact {
                    Outcome::Exact(decode_exact_chunk(
                        payload,
                        0,
                        plan.limit,
                        &[],
                        cfg.max_output,
                        pools,
                    ))
                } else {
                    Outcome::Spec(decode_speculative(
                        payload,
                        plan.candidate,
                        plan.search_start,
                        plan.search_end,
                        plan.limit,
                        cfg.max_output,
                        pools,
                    ))
                };
                store_decoded(shared, cv, plan_id, plan, outcome);
                preferred = Some(plan_id);
            }
            Work::Redo(req) => {
                let plan_id = req.plan_id;
                let (payload, cfg) = {
                    let state = lock(shared);
                    if state.abort {
                        return;
                    }
                    (state.payload, state.cfg)
                };
                let result = decode_exact_chunk(
                    payload,
                    req.start_bit,
                    req.limit,
                    &req.window,
                    cfg.max_output,
                    pools,
                );
                store_redo(shared, cv, plan_id, result);
                preferred = Some(plan_id);
            }
            Work::Deliver(delivery, callback) => {
                let order = delivery.order;
                let mem_bytes = delivery.mem_bytes;
                let result = perform_delivery(delivery, callback, pools);
                let mut state = lock(shared);
                if state.abort {
                    return;
                }
                match result {
                    Ok(adler) => {
                        state.delivery_adlers[order] = Some(adler);
                        state.deliveries_pending -= 1;
                        state.drop_in_flight(mem_bytes);
                    }
                    Err(e) => state.fail(e),
                }
                cv.notify_all();
            }
        }
    }
}

enum RunOutcome {
    Done(u64, Stats),
    Overflow,
}

fn build_shared<'a>(
    payload: &'a [u8],
    cfg: Config,
    callback: Option<Callback<'a>>,
    storage: Option<&'a mut [u8]>,
) -> Shared<'a> {
    let payload_len = payload.len();
    let payload_bits = payload_len as u64 * 8;
    let segments = payload_len.div_ceil(cfg.chunk_bytes).max(1);
    let mut plans = Vec::with_capacity(segments + 16);
    for seg in 0..segments {
        let start_byte = seg * cfg.chunk_bytes;
        let end_byte = (start_byte + cfg.chunk_bytes).min(payload_len);
        let start_bit = start_byte as u64 * 8;
        let end_bit = end_byte as u64 * 8;
        let next = if seg + 1 < segments {
            Some(seg + 1)
        } else {
            None
        };
        let limit = if seg + 1 < segments {
            Some((start_byte + cfg.chunk_bytes) as u64 * 8)
        } else {
            None
        };
        let _ = payload_bits;
        plans.push(Plan {
            next,
            kind: PlanKind::Fixed,
            candidate: if seg == 0 { Some(0) } else { None },
            search_start: start_bit,
            search_end: end_bit,
            limit,
            exact: seg == 0,
            cancelled: false,
            issued: false,
            probe: false,
        });
    }
    let mut decode_queue = VecDeque::with_capacity(segments);
    for id in 0..segments {
        decode_queue.push_back(id);
    }
    Shared {
        payload,
        cfg,
        plans,
        results: (0..segments).map(|_| None).collect(),
        cursor: Some(0),
        redo_plan: None,
        pending_redo: None,
        prev_end_bit: 0,
        window: Vec::new(),
        total_len: 0,
        expected_adler: None,
        stream_finished: false,
        decode_queue,
        deliveries: VecDeque::new(),
        next_order: 0,
        order_lens: Vec::new(),
        delivery_adlers: Vec::new(),
        deliveries_pending: 0,
        active_decodes: 0,
        in_flight_bytes: 0,
        decode_reserve: decode_reserve(cfg.max_output),
        in_flight_limit: if payload_len > 208 << 20 {
            128 << 20
        } else {
            IN_FLIGHT_BUDGET
        },
        recovering: false,
        serial_span: 1,
        abort: false,
        overflow: false,
        error: None,
        panic: None,
        callback,
        direct_storage: storage,
        pools: super::global_pools(),
        stats: Stats::default(),
    }
}

fn run_pipeline<'a>(
    payload: &'a [u8],
    cfg: Config,
    callback: Option<Callback<'a>>,
    storage: Option<&'a mut [u8]>,
) -> Result<RunOutcome, Error> {
    let shared = Mutex::new(build_shared(payload, cfg, callback, storage));
    let cv = Condvar::new();
    let pools = super::global_pools();
    let work = |worker_id: usize| {
        let result = catch_unwind(AssertUnwindSafe(|| {
            worker_loop(worker_id, &shared, &cv, pools);
        }));
        if let Err(payload) = result {
            let mut state = lock(&shared);
            if state.panic.is_none() {
                state.panic = Some(payload);
            }
            state.abort = true;
            cv.notify_all();
        }
    };
    let workers = cfg.threads.max(1);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers.saturating_sub(1));
        for worker_id in 1..workers {
            let work = &work;
            handles.push(scope.spawn(move || work(worker_id)));
        }
        work(0);
        for handle in handles {
            if let Err(payload) = handle.join() {
                let mut state = lock(&shared);
                if state.panic.is_none() {
                    state.panic = Some(payload);
                }
                state.abort = true;
                cv.notify_all();
            }
        }
    });
    let mut state = lock(&shared);
    if let Some(payload) = state.panic.take() {
        std::panic::resume_unwind(payload);
    }
    if state.overflow {
        return Ok(RunOutcome::Overflow);
    }
    if let Some(err) = state.error.take() {
        return Err(err);
    }
    if !state.stream_finished {
        return Err(invalid("flate: entrada truncada"));
    }
    let mut adler = 1u32;
    for (i, &len) in state.order_lens.iter().enumerate() {
        let Some(chunk_adler) = state.delivery_adlers[i] else {
            return Err(invalid("flate: entrega incompleta"));
        };
        adler = adler32_combine(adler, chunk_adler, len);
    }
    if state.expected_adler != Some(adler) {
        return Err(invalid("flate: Adler-32 incorrecto"));
    }
    Ok(RunOutcome::Done(state.total_len, state.stats))
}

// ---------------------------------------------------------------------------
// Interfaz
// ---------------------------------------------------------------------------

/// Con un solo hilo no se especula: se decodifica en serie por tramos con el
/// decodificador de bytes y se entrega cada tramo a `f`.
fn inflate_chunks_serial(
    input: &[u8],
    f: &(dyn Fn(u64, &[u8]) + Sync),
) -> Result<(u64, Stats), Error> {
    const CHUNK: usize = 1 << 20;
    let mut decoder = crate::flate::Decoder::new(input)?;
    let mut buf = vec![0u8; CHUNK];
    let mut offset = 0u64;
    loop {
        let n = decoder.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f(offset, &buf[..n]);
        offset += n as u64;
    }
    Ok((offset, Stats::default()))
}

pub(super) fn inflate_chunks_with_config_stats(
    input: &[u8],
    cfg: Config,
    f: &(dyn Fn(u64, &[u8]) + Sync),
) -> Result<(u64, Stats), Error> {
    if cfg.threads.max(1) == 1 {
        return inflate_chunks_serial(input, f);
    }
    let payload = parse_zlib_header(input)?;
    match run_pipeline(payload, cfg, Some(f), None)? {
        RunOutcome::Done(total, stats) => Ok((total, stats)),
        RunOutcome::Overflow => Err(invalid("flate: memoria de salida insuficiente")),
    }
}

#[cfg(test)]
pub(super) fn inflate_chunks_with_config(
    input: &[u8],
    cfg: Config,
    f: impl Fn(u64, &[u8]) + Sync,
) -> Result<u64, Error> {
    let (total, _) = inflate_chunks_with_config_stats(input, cfg, &f)?;
    Ok(total)
}

pub(super) fn inflate_parallel_with_config(
    input: &[u8],
    size_hint: Option<usize>,
    cfg: Config,
) -> Result<Vec<u8>, Error> {
    if cfg.threads.max(1) == 1 {
        return crate::flate::inflate(input, size_hint);
    }
    let payload = parse_zlib_header(input)?;
    let mut capacity = size_hint
        .filter(|&h| h > 0)
        .unwrap_or_else(|| payload.len().saturating_mul(5))
        .clamp(1 << 20, 1 << 30);
    loop {
        let mut storage = vec![0u8; capacity];
        match run_pipeline(payload, cfg, None, Some(&mut storage))? {
            RunOutcome::Done(total, _) => {
                if total as usize > capacity {
                    return Err(invalid("flate: longitud inesperada"));
                }
                storage.truncate(total as usize);
                return Ok(storage);
            }
            RunOutcome::Overflow => {
                drop(storage);
                capacity = capacity.saturating_mul(2);
            }
        }
    }
}

/// Entrega la salida por trozos, en cualquier orden y desde varios hilos a la vez.
/// Cada byte se entrega una sola vez con su desplazamiento absoluto.
/// Si devuelve error, lo entregado no vale.
pub fn inflate_chunks(input: &[u8], f: impl Fn(u64, &[u8]) + Sync) -> Result<u64, Error> {
    let payload = parse_zlib_header(input)?;
    if payload.len() < SERIAL_THRESHOLD {
        let out = crate::flate::inflate(input, None)?;
        if !out.is_empty() {
            f(0, &out);
        }
        return Ok(out.len() as u64);
    }
    let cfg = default_config(payload.len());
    let (total, _) = inflate_chunks_with_config_stats(input, cfg, &f)?;
    Ok(total)
}

/// Como `inflate_chunks`, pero con un número de hilos distinto del global.
/// Sirve para repartir la máquina entre el inflado y quien consume sus trozos.
pub fn inflate_chunks_with_threads(
    input: &[u8],
    threads: usize,
    f: impl Fn(u64, &[u8]) + Sync,
) -> Result<u64, Error> {
    let threads = threads.max(1);
    let payload = parse_zlib_header(input)?;
    if payload.len() < SERIAL_THRESHOLD {
        let out = crate::flate::inflate(input, None)?;
        if !out.is_empty() {
            f(0, &out);
        }
        return Ok(out.len() as u64);
    }
    if threads == 1 {
        return inflate_chunks_serial(input, &f).map(|(total, _)| total);
    }
    let cfg = config_for_threads(payload.len(), threads);
    let (total, _) = inflate_chunks_with_config_stats(input, cfg, &f)?;
    Ok(total)
}

/// Igual que `inflate`, repartido entre núcleos. Los flujos pequeños van por el
/// camino en serie.
pub fn inflate_parallel(input: &[u8], size_hint: Option<usize>) -> Result<Vec<u8>, Error> {
    let payload = parse_zlib_header(input)?;
    if payload.len() < SERIAL_THRESHOLD {
        return crate::flate::inflate(input, size_hint);
    }
    let cfg = default_config(payload.len());
    inflate_parallel_with_config(input, size_hint, cfg)
}
