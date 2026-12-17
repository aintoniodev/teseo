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

use crate::error::Error;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use super::{
    BitReader, CODE_LEN_BITS, CODE_LEN_MASK, CODE_LEN_ORDER, CODE_LEN_SIZE, DIST_EXTRA_SHIFT,
    DIST_PRIMARY_BITS, DIST_PRIMARY_SIZE, DIST_SUB_BITS, DIST_SUB_SIZE, DecodeTables, ENTRY_SHIFT,
    EOB, HUFFMAN_SLACK, INVALID, LENGTH, LENGTH_EXTRA_SHIFT, LITLEN_PRIMARY_BITS,
    LITLEN_PRIMARY_SIZE, LITLEN_SUB_BITS, LITLEN_SUB_SIZE, SUBTABLE, TableKind, adler32_update,
    build_table, decode_huffman_block, parse_zlib_header,
};

/// Ventana de historia que exige DEFLATE.
const HISTORY: usize = 1 << 15;
/// Las marcas de la salida en `u16` empiezan aquí; el valor es 256 + posición
/// en la ventana desconocida (0..32768).
const MARKER_BASE: u16 = 256;
/// Flujos menores que esto van por el camino en serie.
const SERIAL_THRESHOLD: usize = 1 << 10;
/// Tamaño mínimo de trozo cuando se elige de forma adaptativa.
const MIN_CHUNK: usize = 64;
/// Tamaño máximo de trozo cuando se elige de forma adaptativa.
const MAX_CHUNK: usize = 2 << 20;
/// Estimación inicial de expansión al reservar la salida de un trozo.
const EXPANSION_ESTIMATE: usize = 5;
/// Tope de la reserva inicial por trozo para no inflar la memoria con datos basura.
const MAX_INITIAL_CHUNK_OUTPUT: usize = 16 << 20;

#[derive(Default)]
struct Pools {
    u16_pool: Mutex<Vec<Vec<u16>>>,
    u8_pool: Mutex<Vec<Vec<u8>>>,
}

fn invalid(what: &'static str) -> Error {
    Error::Invalid(what.into())
}

#[derive(Clone, Copy)]
struct Config {
    chunk_bytes: usize,
    threads: usize,
}

fn env_threads() -> usize {
    if let Ok(text) = std::env::var("TESEO_THREADS")
        && let Ok(n) = text.trim().parse::<usize>()
        && n > 0
    {
        return n;
    }
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

fn choose_chunk_bytes(payload_len: usize, threads: usize) -> usize {
    let target = payload_len.div_ceil(threads.saturating_mul(16).max(1));
    target.clamp(MIN_CHUNK, MAX_CHUNK)
}

fn default_config(payload_len: usize) -> Config {
    let threads = env_threads();
    Config {
        chunk_bytes: choose_chunk_bytes(payload_len, threads),
        threads,
    }
}

/// Ejecuta `f` para `0..len` repartido entre `threads` hilos y devuelve los
/// resultados en orden. Un pánico en cualquier hilo se propaga tras unir todos.
fn run_tasks<T: Send>(threads: usize, len: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    if len == 0 {
        return Vec::new();
    }
    let threads = threads.min(len).max(1);
    if threads == 1 {
        return (0..len).map(f).collect();
    }
    let chunk = len.div_ceil(threads * 4).max(1);
    let total = len.div_ceil(chunk);
    let next = AtomicUsize::new(0);
    let parts = Mutex::new(Vec::with_capacity(total));
    let work = |_worker: usize| {
        let mut local = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= total {
                break;
            }
            let start = i * chunk;
            let end = (start + chunk).min(len);
            let values: Vec<T> = (start..end).map(&f).collect();
            local.push((start, values));
        }
        parts.lock().unwrap().extend(local);
    };
    let workers = threads.min(total);
    if workers == 1 {
        work(0);
    } else {
        thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for worker in 0..workers {
                let work = &work;
                handles.push(scope.spawn(move || work(worker)));
            }
            let mut first_panic = None;
            for handle in handles {
                if let Err(payload) = handle.join()
                    && first_panic.is_none()
                {
                    first_panic = Some(payload);
                }
            }
            if let Some(payload) = first_panic {
                std::panic::resume_unwind(payload);
            }
        });
    }
    let mut parts = parts.into_inner().unwrap();
    parts.sort_unstable_by_key(|(start, _)| *start);
    let mut out = Vec::with_capacity(len);
    for (_, values) in parts {
        out.extend(values);
    }
    out
}

// ---------------------------------------------------------------------------
// Búsqueda de comienzos de bloque
// ---------------------------------------------------------------------------

/// Comprueba la suma de Kraft y el resto de condiciones baratas de una tabla
/// Huffman, igual que `build_table`.
fn table_kraft_ok(lengths: &[u8], allow_empty: bool) -> bool {
    let mut count = [0u32; 16];
    for &len in lengths {
        if len > 15 {
            return false;
        }
        if len > 0 {
            count[len as usize] += 1;
        }
    }
    let Some(max_len) = (1..=15).rev().find(|&bits| count[bits] != 0) else {
        return allow_empty;
    };
    let mut left: i32 = 1;
    for &value in count.iter().take(max_len + 1).skip(1) {
        left = (left << 1) - value as i32;
        if left < 0 {
            return false;
        }
    }
    !(left > 0 && max_len != 1)
}

/// Valida el resto de un bloque dinámico cuya tabla de longitudes ya está
/// construida y cuyo código empieza en `code_start_bit`.
fn dynamic_lengths_valid(
    payload: &[u8],
    cl_lens: &[u8; 19],
    code_start_bit: u64,
    hlit: usize,
    hdist: usize,
) -> bool {
    let byte = (code_start_bit >> 3) as usize;
    let skip = (code_start_bit & 7) as u32;
    if byte >= payload.len() {
        return false;
    }
    let mut bits = BitReader::new(&payload[byte..]);
    if skip > 0 && bits.read_bits(skip).is_err() {
        return false;
    }
    let mut cl_table = [0u32; CODE_LEN_SIZE];
    let mut no_sub: [u32; 0] = [];
    if build_table(
        &mut cl_table,
        &mut no_sub,
        TableKind::CodeLen,
        cl_lens,
        CODE_LEN_BITS as u8,
        CODE_LEN_BITS,
    )
    .is_err()
    {
        return false;
    }

    let total = hlit + hdist;
    let mut lens = [0u8; 320];
    let mut i = 0usize;
    while i < total {
        if bits.ensure_bits(CODE_LEN_BITS).is_err() {
            return false;
        }
        let idx = (bits.bitbuf & ((1u64 << CODE_LEN_BITS) - 1)) as usize;
        let entry = cl_table[idx];
        let code_len = entry & CODE_LEN_MASK;
        if code_len == 0 {
            return false;
        }
        bits.consume(code_len);
        let sym = (entry >> 4) as u8;
        match sym {
            0..=15 => {
                lens[i] = sym;
                i += 1;
            }
            16 => {
                if i == 0 {
                    return false;
                }
                let Ok(extra) = bits.read_bits(2) else {
                    return false;
                };
                let repeat = extra as usize + 3;
                if i + repeat > total {
                    return false;
                }
                let prev = lens[i - 1];
                lens[i..i + repeat].fill(prev);
                i += repeat;
            }
            17 => {
                let Ok(extra) = bits.read_bits(3) else {
                    return false;
                };
                let repeat = extra as usize + 3;
                if i + repeat > total {
                    return false;
                }
                lens[i..i + repeat].fill(0);
                i += repeat;
            }
            18 => {
                let Ok(extra) = bits.read_bits(7) else {
                    return false;
                };
                let repeat = extra as usize + 11;
                if i + repeat > total {
                    return false;
                }
                lens[i..i + repeat].fill(0);
                i += repeat;
            }
            _ => return false,
        }
    }
    if lens[256] == 0 {
        return false;
    }
    table_kraft_ok(&lens[..hlit], false) && table_kraft_ok(&lens[hlit..total], true)
}

/// Comprueba un candidato a bloque dinámico en la posición de bit `p`.
fn dynamic_candidate_valid(payload: &[u8], p: u64) -> bool {
    let byte = (p >> 3) as usize;
    if byte >= payload.len() {
        return false;
    }
    let shift = (p & 7) as u32;
    let mut bits = BitReader::new(&payload[byte..]);
    if shift > 0 && bits.read_bits(shift).is_err() {
        return false;
    }
    if bits.read_bits(1).is_err() {
        return false;
    }
    let Ok(btype) = bits.read_bits(2) else {
        return false;
    };
    if btype != 2 {
        return false;
    }
    let Ok(hlit_raw) = bits.read_bits(5) else {
        return false;
    };
    let Ok(hdist_raw) = bits.read_bits(5) else {
        return false;
    };
    let Ok(hclen_raw) = bits.read_bits(4) else {
        return false;
    };
    let hlit_raw = hlit_raw as usize;
    let hdist_raw = hdist_raw as usize;
    if hlit_raw > 29 || hdist_raw > 29 {
        return false;
    }
    let hclen = hclen_raw as usize + 4;
    let mut cl_lens = [0u8; 19];
    let mut sum = 0u32;
    for &sym in CODE_LEN_ORDER.iter().take(hclen) {
        let Ok(len) = bits.read_bits(3) else {
            return false;
        };
        cl_lens[sym] = len as u8;
        if len > 0 {
            sum += 1 << (7 - len);
            if sum > 128 {
                return false;
            }
        }
    }
    if sum != 128 {
        return false;
    }
    let hlit = hlit_raw + 257;
    let hdist = hdist_raw + 1;
    let code_start_bit = p + 17 + hclen as u64 * 3;
    dynamic_lengths_valid(payload, &cl_lens, code_start_bit, hlit, hdist)
}

fn slow_bits(payload: &[u8], p: u64, n: u32) -> Option<u32> {
    if p + n as u64 > payload.len() as u64 * 8 {
        return None;
    }
    let mut value = 0u32;
    for i in 0..n {
        let bit = p + i as u64;
        let b = (payload[(bit >> 3) as usize] >> (bit & 7)) & 1;
        value |= (b as u32) << i;
    }
    Some(value)
}

fn slow_candidate_valid(payload: &[u8], p: u64) -> bool {
    let Some(header) = slow_bits(payload, p, 3) else {
        return false;
    };
    let btype = (header >> 1) & 3;
    match btype {
        0 => {
            let aligned = ((p + 10) >> 3) as usize;
            if aligned + 4 > payload.len() {
                return false;
            }
            let len = u16::from_le_bytes([payload[aligned], payload[aligned + 1]]) as usize;
            let nlen = u16::from_le_bytes([payload[aligned + 2], payload[aligned + 3]]) as usize;
            len ^ nlen == 0xFFFF && aligned + 4 + len <= payload.len()
        }
        2 => dynamic_candidate_valid(payload, p),
        _ => false,
    }
}

const CL_WEIGHT: [u32; 8] = [0, 64, 32, 16, 8, 4, 2, 1];

const fn make_cl4_sum() -> [u16; 4096] {
    let mut table = [0u16; 4096];
    let mut i = 0usize;
    while i < 4096 {
        table[i] = (CL_WEIGHT[i & 7]
            + CL_WEIGHT[(i >> 3) & 7]
            + CL_WEIGHT[(i >> 6) & 7]
            + CL_WEIGHT[(i >> 9) & 7]) as u16;
        i += 1;
    }
    table
}

static CL4_SUM: [u16; 4096] = make_cl4_sum();

#[inline(always)]
fn extract_bits(lo: u64, hi: u64, bit: u32, n: u32) -> u32 {
    let mask = (1u64 << n) - 1;
    if bit + n <= 64 {
        ((lo >> bit) & mask) as u32
    } else if bit >= 64 {
        ((hi >> (bit - 64)) & mask) as u32
    } else {
        (((lo >> bit) | (hi << (64 - bit))) & mask) as u32
    }
}

#[inline(always)]
fn extract3(lo: u64, hi: u64, bit: u32) -> u32 {
    extract_bits(lo, hi, bit, 3)
}

/// Busca el primer comienzo de bloque creíble en `[from_bit, to_bit)`.
fn find_candidate(payload: &[u8], from_bit: u64, to_bit: u64) -> Option<u64> {
    let len = payload.len();
    if from_bit >= to_bit || (from_bit >> 3) as usize >= len {
        return None;
    }
    let last_bit = (len as u64 * 8).min(to_bit);
    let start_byte = (from_bit >> 3) as usize;
    let end_byte = ((last_bit + 7) >> 3) as usize;
    let mut base = start_byte;
    while base < end_byte.min(len) {
        let k_start = if base == start_byte {
            (from_bit & 7) as usize
        } else {
            0
        };
        let start_mask = if k_start == 0 {
            0xFFu64
        } else {
            0xFFu64 << k_start
        };
        if base + 16 <= len {
            let lo = u64::from_le_bytes(payload[base..base + 8].try_into().unwrap());
            let hi = u64::from_le_bytes(payload[base + 8..base + 16].try_into().unwrap());
            let zero_low = (!(lo >> 1)) & 0xFF & start_mask;
            let high = (lo >> 2) & 0xFF;
            let mut stored_mask = zero_low & !high;
            while stored_mask != 0 {
                let k = stored_mask.trailing_zeros() as usize;
                stored_mask &= stored_mask - 1;
                let p = base as u64 * 8 + k as u64;
                if p >= last_bit {
                    return None;
                }
                let off = (k + 10) >> 3;
                let word32 = (lo >> (off * 8)) as u32;
                let stored_len = (word32 & 0xFFFF) as usize;
                let stored_nlen = (word32 >> 16) as usize;
                if (stored_len ^ stored_nlen) == 0xFFFF && base + off + 4 + stored_len <= len {
                    return Some(p);
                }
            }
            let mut dyn_mask = zero_low & high;
            while dyn_mask != 0 {
                let k = dyn_mask.trailing_zeros() as usize;
                dyn_mask &= dyn_mask - 1;
                let p = base as u64 * 8 + k as u64;
                if p >= last_bit {
                    return None;
                }
                let header = lo >> k;
                let hlit_raw = ((header >> 3) & 31) as usize;
                let hdist_raw = ((header >> 8) & 31) as usize;
                if hlit_raw > 29 || hdist_raw > 29 {
                    continue;
                }
                let hclen = ((header >> 13) & 15) as usize + 4;
                let mut sum = 0u32;
                let mut rem = hclen;
                let mut bit = k as u32 + 17;
                while rem >= 4 {
                    sum += CL4_SUM[extract_bits(lo, hi, bit, 12) as usize] as u32;
                    bit += 12;
                    rem -= 4;
                }
                for _ in 0..rem {
                    sum += CL_WEIGHT[extract3(lo, hi, bit) as usize];
                    bit += 3;
                }
                if sum == 128 {
                    let mut cl_lens = [0u8; 19];
                    for (i, &sym) in CODE_LEN_ORDER.iter().take(hclen).enumerate() {
                        cl_lens[sym] = extract3(lo, hi, k as u32 + 17 + i as u32 * 3) as u8;
                    }
                    let hlit = hlit_raw + 257;
                    let hdist = hdist_raw + 1;
                    let code_start_bit = p + 17 + hclen as u64 * 3;
                    if dynamic_lengths_valid(payload, &cl_lens, code_start_bit, hlit, hdist) {
                        return Some(p);
                    }
                }
            }
        } else {
            for k in k_start..8 {
                let p = base as u64 * 8 + k as u64;
                if p >= last_bit {
                    return None;
                }
                if slow_candidate_valid(payload, p) {
                    return Some(p);
                }
            }
        }
        base += 1;
    }
    None
}

// ---------------------------------------------------------------------------
// Decodificación de un trozo
// ---------------------------------------------------------------------------

enum ChunkBody {
    /// Salida en `u16` con posibles marcas. `values` puede conservar una
    /// longitud inicializada mayor que `len` para reutilizarlo.
    U16 { values: Vec<u16>, len: usize },
    /// Prefijo con posibles marcas y resto ya en bytes (tras cambiar de modo).
    Split { old: Vec<u16>, tail: Vec<u8> },
    /// Salida ya resuelta en bytes.
    Plain(Vec<u8>),
}

struct DecodedChunk {
    start_bit: u64,
    end_bit: u64,
    finished: bool,
    expected_adler: Option<u32>,
    body: ChunkBody,
}

struct U16Buf<'a> {
    values: &'a mut Vec<u16>,
    len: usize,
    step: usize,
}

impl<'a> U16Buf<'a> {
    fn new(values: &'a mut Vec<u16>, est_entries: usize) -> Result<Self, Error> {
        let initial = est_entries.max(1 << 16);
        if values.len() < initial {
            let delta = initial - values.len();
            values
                .try_reserve_exact(delta)
                .map_err(|_| invalid("flate: sin memoria"))?;
            values.resize(initial, 0);
        }
        let step = (initial / 2).max(1 << 18);
        Ok(Self {
            values,
            len: 0,
            step,
        })
    }

    #[inline(always)]
    fn ensure(&mut self, need: usize) -> Result<(), Error> {
        let required = self.len.saturating_add(need);
        if required > self.values.len() {
            let current = self.values.len();
            let grown = current.saturating_add(current.max(self.step));
            let new_len = required.max(grown);
            let delta = new_len - current;
            self.values
                .try_reserve_exact(delta)
                .map_err(|_| invalid("flate: sin memoria"))?;
            self.values.resize(new_len, 0);
        }
        Ok(())
    }

    #[inline(always)]
    fn push(&mut self, value: u16) {
        self.values[self.len] = value;
        self.len += 1;
    }

    fn as_slice(&self) -> &[u16] {
        &self.values[..self.len]
    }

    fn into_parts(self) -> (Vec<u16>, usize) {
        let values = std::mem::take(self.values);
        (values, self.len)
    }
}

#[inline(always)]
fn copy_chunk_u16(values: &mut [u16], src: usize, dst: usize, len: usize) {
    if len < 16 {
        if dst >= src + 16 {
            let chunk: [u16; 16] = values[src..src + 16].try_into().unwrap();
            values[dst..dst + 16].copy_from_slice(&chunk);
        } else {
            for i in 0..len {
                values[dst + i] = values[src + i];
            }
        }
        return;
    }
    let full = len >> 4;
    for i in 0..full {
        let off = i * 16;
        let chunk: [u16; 16] = values[src + off..src + off + 16].try_into().unwrap();
        values[dst + off..dst + off + 16].copy_from_slice(&chunk);
    }
    let rem = len & 15;
    if rem != 0 {
        let s = src + len - 16;
        let d = dst + len - 16;
        let chunk: [u16; 16] = values[s..s + 16].try_into().unwrap();
        values[d..d + 16].copy_from_slice(&chunk);
    }
}

#[allow(clippy::inline_always)]
#[inline(always)]
fn copy_match_u16_fast(out: &mut U16Buf, dist: usize, length: usize) {
    let start = out.len;
    out.len = start + length;
    let values: &mut [u16] = out.values;
    let marker_len = if start < dist {
        (dist - start).min(length)
    } else {
        0
    };
    for k in 0..marker_len {
        let pos = start + k;
        values[pos] = MARKER_BASE + (HISTORY - (dist - pos)) as u16;
    }
    let written = marker_len;
    if written == length {
        return;
    }
    let remaining = length - written;
    let dst = start + written;
    let src = dst - dist;
    if remaining <= 16 && dist >= remaining {
        for i in 0..remaining {
            values[dst + i] = values[src + i];
        }
        return;
    }
    let mut off = 0;
    while off < remaining {
        let n = (remaining - off).min(dist);
        copy_chunk_u16(values, src + off, dst + off, n);
        off += n;
    }
}

#[inline(always)]
fn ensure_bits_fast(
    inp: &mut &[u8],
    bitbuf: &mut u64,
    bitcount: &mut u32,
    need: u32,
) -> Result<(), Error> {
    while *bitcount < need {
        if inp.len() >= 8 {
            let word = u64::from_le_bytes(inp[..8].try_into().unwrap());
            let advance = ((63 - *bitcount) >> 3) as usize;
            let loaded = (advance * 8) as u32;
            *bitbuf |= (word & ((1u64 << loaded) - 1)) << *bitcount;
            *inp = &inp[advance..];
            *bitcount += loaded;
        } else if !inp.is_empty() {
            *bitbuf |= (inp[0] as u64) << *bitcount;
            *inp = &inp[1..];
            *bitcount += 8;
        } else {
            return Err(invalid("flate: entrada truncada"));
        }
    }
    Ok(())
}

#[inline(never)]
fn decode_marker_fast(
    input: &[u8],
    tables: &DecodeTables,
    out: &mut U16Buf,
    pos: usize,
    mut bitbuf: u64,
    mut bitcount: u32,
) -> Result<(usize, u64, u32, bool), Error> {
    let mut inp = &input[pos..];
    let mut len = out.len;
    while inp.len() >= 8 {
        if out.values.len() - len < 512 {
            out.len = len;
            out.ensure(512)?;
            if out.len != len {
                len = out.len;
            }
        }
        ensure_bits_fast(&mut inp, &mut bitbuf, &mut bitcount, 15)?;
        let values: &mut [u16] = out.values;

        let mut entry = tables.litlen[(bitbuf & (LITLEN_PRIMARY_SIZE as u64 - 1)) as usize];
        if entry & (INVALID | SUBTABLE | EOB | LENGTH) == 0 {
            loop {
                let nb = entry as u8 as u32;
                bitbuf >>= nb;
                bitcount -= nb;
                let next = if bitcount >= 15 {
                    tables.litlen[(bitbuf & (LITLEN_PRIMARY_SIZE as u64 - 1)) as usize]
                } else {
                    INVALID
                };
                values[len] = (entry >> ENTRY_SHIFT) as u16;
                len += 1;
                entry = next;
                if entry & (INVALID | SUBTABLE | EOB | LENGTH) != 0 {
                    break;
                }
            }
            if bitcount < 15 {
                continue;
            }
        }
        if entry & SUBTABLE != 0 {
            let offset = ((entry >> ENTRY_SHIFT) as usize) & (LITLEN_SUB_SIZE - 1);
            let sub_idx =
                ((bitbuf >> LITLEN_PRIMARY_BITS) & ((1u64 << LITLEN_SUB_BITS) - 1)) as usize;
            entry = tables.litlen_sub[(offset + sub_idx) & (LITLEN_SUB_SIZE - 1)];
            if entry & INVALID != 0 {
                out.len = len;
                return Err(invalid("flate: código literal/longitud no válido"));
            }
            if entry & EOB != 0 {
                let nb = entry as u8 as u32;
                bitbuf >>= nb;
                bitcount -= nb;
                out.len = len;
                let new_pos = input.len() - inp.len();
                return Ok((new_pos, bitbuf, bitcount, true));
            }
            if entry & LENGTH == 0 {
                let nb = entry as u8 as u32;
                bitbuf >>= nb;
                bitcount -= nb;
                values[len] = (entry >> ENTRY_SHIFT) as u16;
                len += 1;
                continue;
            }
        } else if entry & (INVALID | EOB) != 0 {
            if entry & INVALID != 0 {
                out.len = len;
                return Err(invalid("flate: código literal/longitud no válido"));
            }
            let nb = entry as u8 as u32;
            bitbuf >>= nb;
            bitcount -= nb;
            out.len = len;
            let new_pos = input.len() - inp.len();
            return Ok((new_pos, bitbuf, bitcount, true));
        }
        let total = entry as u8 as u32;
        let extra = (entry >> LENGTH_EXTRA_SHIFT) & 0xF;
        let code_len = total - extra;
        let base = ((entry >> ENTRY_SHIFT) & 0x1FF) as usize;
        bitbuf >>= code_len;
        bitcount -= code_len;
        ensure_bits_fast(&mut inp, &mut bitbuf, &mut bitcount, extra)?;
        let mask = (1u64 << extra) - 1;
        let length = base + (bitbuf & mask) as usize;
        bitbuf >>= extra;
        bitcount -= extra;

        ensure_bits_fast(&mut inp, &mut bitbuf, &mut bitcount, 15)?;
        let d_idx = (bitbuf & (DIST_PRIMARY_SIZE as u64 - 1)) as usize;
        let mut d_entry = tables.dist[d_idx];
        if d_entry & SUBTABLE != 0 {
            let offset = ((d_entry >> ENTRY_SHIFT) as usize) & (DIST_SUB_SIZE - 1);
            let sub_idx = ((bitbuf >> DIST_PRIMARY_BITS) & ((1u64 << DIST_SUB_BITS) - 1)) as usize;
            d_entry = tables.dist_sub[(offset + sub_idx) & (DIST_SUB_SIZE - 1)];
        }
        if d_entry & INVALID != 0 {
            out.len = len;
            return Err(invalid("flate: código de distancia no válido"));
        }
        let dtotal = d_entry as u8 as u32;
        let dextra = (d_entry >> DIST_EXTRA_SHIFT) & 0xF;
        let dcode_len = dtotal - dextra;
        let dbase = ((d_entry >> ENTRY_SHIFT) & 0x7FFF) as usize;
        bitbuf >>= dcode_len;
        bitcount -= dcode_len;
        ensure_bits_fast(&mut inp, &mut bitbuf, &mut bitcount, dextra)?;
        let dmask = (1u64 << dextra) - 1;
        let dist = dbase + (bitbuf & dmask) as usize;
        bitbuf >>= dextra;
        bitcount -= dextra;
        if len < HISTORY && len < dist {
            out.len = len;
            copy_match_u16_fast(out, dist, length);
            len = out.len;
        } else {
            let start = len;
            len = start + length;
            if length <= 16 {
                if dist >= length {
                    let chunk: [u16; 16] =
                        values[start - dist..start - dist + 16].try_into().unwrap();
                    values[start..start + 16].copy_from_slice(&chunk);
                } else if dist == 1 {
                    let byte = values[start - 1];
                    values[start..start + length].fill(byte);
                } else {
                    for i in 0..length {
                        values[start + i] = values[start + i - dist];
                    }
                }
            } else if dist >= length {
                copy_chunk_u16(values, start - dist, start, length);
            } else if dist == 1 {
                let byte = values[start - 1];
                values[start..start + length].fill(byte);
            } else {
                let mut off = 0;
                while off < length {
                    let n = (length - off).min(dist);
                    copy_chunk_u16(values, start + off - dist, start + off, n);
                    off += n;
                }
            }
        }
    }
    out.len = len;
    let new_pos = input.len() - inp.len();
    Ok((new_pos, bitbuf, bitcount, false))
}

fn decode_marker_huffman(
    bits: &mut BitReader<'_>,
    tables: &DecodeTables,
    out: &mut U16Buf,
) -> Result<(), Error> {
    if bits.input.len() >= 8 {
        let (new_pos, new_buf, new_count, eob) = decode_marker_fast(
            bits.input,
            tables,
            out,
            bits.pos,
            bits.bitbuf,
            bits.bitcount,
        )?;
        bits.pos = new_pos;
        bits.bitbuf = new_buf;
        bits.bitcount = new_count;
        if eob {
            return Ok(());
        }
    }
    loop {
        out.ensure(260)?;
        bits.ensure_bits(15)?;
        let mut entry = tables.litlen[(bits.bitbuf & (LITLEN_PRIMARY_SIZE as u64 - 1)) as usize];
        if entry & SUBTABLE != 0 {
            let offset = ((entry >> ENTRY_SHIFT) as usize) & (LITLEN_SUB_SIZE - 1);
            let sub_idx =
                ((bits.bitbuf >> LITLEN_PRIMARY_BITS) & ((1u64 << LITLEN_SUB_BITS) - 1)) as usize;
            entry = tables.litlen_sub[(offset + sub_idx) & (LITLEN_SUB_SIZE - 1)];
        }
        if entry & INVALID != 0 {
            return Err(invalid("flate: código literal/longitud no válido"));
        }
        if entry & EOB != 0 {
            bits.consume(entry as u8 as u32);
            return Ok(());
        }
        if entry & LENGTH == 0 {
            bits.consume(entry as u8 as u32);
            out.push((entry >> ENTRY_SHIFT) as u16);
            continue;
        }

        let total = entry as u8 as u32;
        let extra = (entry >> LENGTH_EXTRA_SHIFT) & 0xF;
        let code_len = total - extra;
        bits.consume(code_len);
        let base = ((entry >> ENTRY_SHIFT) & 0x1FF) as usize;
        let length = base
            + if extra > 0 {
                bits.read_bits(extra)? as usize
            } else {
                0
            };

        bits.ensure_bits(15)?;
        let mut d_entry = tables.dist[(bits.bitbuf & (DIST_PRIMARY_SIZE as u64 - 1)) as usize];
        if d_entry & SUBTABLE != 0 {
            let offset = ((d_entry >> ENTRY_SHIFT) as usize) & (DIST_SUB_SIZE - 1);
            let sub_idx =
                ((bits.bitbuf >> DIST_PRIMARY_BITS) & ((1u64 << DIST_SUB_BITS) - 1)) as usize;
            d_entry = tables.dist_sub[(offset + sub_idx) & (DIST_SUB_SIZE - 1)];
        }
        if d_entry & INVALID != 0 {
            return Err(invalid("flate: código de distancia no válido"));
        }
        let dtotal = d_entry as u8 as u32;
        let dextra = (d_entry >> DIST_EXTRA_SHIFT) & 0xF;
        let dcode_len = dtotal - dextra;
        bits.consume(dcode_len);
        let dbase = ((d_entry >> ENTRY_SHIFT) & 0x7FFF) as usize;
        let dist = dbase
            + if dextra > 0 {
                bits.read_bits(dextra)? as usize
            } else {
                0
            };
        if dist == 0 || dist > HISTORY {
            return Err(invalid("flate: código de distancia no válido"));
        }
        copy_match_u16_fast(out, dist, length);
    }
}

fn should_switch(out: &U16Buf) -> bool {
    let slice = out.as_slice();
    if slice.len() < HISTORY {
        return false;
    }
    !slice[slice.len() - HISTORY..]
        .iter()
        .any(|&v| v >= MARKER_BASE)
}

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

#[allow(clippy::too_many_arguments)]
fn run_byte_mode(
    payload: &[u8],
    base_byte: usize,
    bits: &mut BitReader<'_>,
    tables: &mut DecodeTables,
    buf: &mut Vec<u8>,
    mut out_pos: usize,
    mut state: ByteState,
    limit: Option<u64>,
    initial_new: usize,
) -> Result<ByteFinish, Error> {
    let base_bits = base_byte as u64 * 8;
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
                    let expected = read_adler_at(payload, base_byte, bits)?;
                    return Ok(ByteFinish {
                        out_pos,
                        end_bit,
                        finished: true,
                        expected_adler: Some(expected),
                    });
                }
                if limit.is_some_and(|l| end_bit >= l) {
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
                            let expected = read_adler_at(payload, base_byte, bits)?;
                            return Ok(ByteFinish {
                                out_pos,
                                end_bit,
                                finished: true,
                                expected_adler: Some(expected),
                            });
                        }
                        if limit.is_some_and(|l| end_bit >= l) {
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

fn decode_speculative_from(
    payload: &[u8],
    start_bit: u64,
    limit: Option<u64>,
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
    let est_entries = span_estimate(payload.len(), start_bit, limit);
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
        if should_switch(&out) {
            let out_len = out.len;
            let prefix_len = out_len - HISTORY;
            let slice = out.as_slice();
            let mut tail: Vec<u8> = slice[prefix_len..]
                .iter()
                .map(|&v| {
                    debug_assert!(v < MARKER_BASE);
                    v as u8
                })
                .collect();
            let old: Vec<u16> = slice[..prefix_len].to_vec();
            let est = span_estimate(payload.len(), start_bit, limit);
            let finish = run_byte_mode(
                payload,
                base_byte,
                &mut bits,
                &mut tables,
                &mut tail,
                HISTORY,
                ByteState::Header,
                limit,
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
    pools: &Pools,
) -> Result<Option<DecodedChunk>, Error> {
    let mut cursor = search_start_bit;
    let mut next_candidate = first_candidate;
    let mut scratch = pools.u16_pool.lock().unwrap().pop().unwrap_or_default();
    loop {
        let candidate = match next_candidate.take() {
            Some(p) => p,
            None => match find_candidate(payload, cursor, search_end_bit) {
                Some(p) => p,
                None => {
                    if !scratch.is_empty() {
                        pools.u16_pool.lock().unwrap().push(scratch);
                    }
                    return Ok(None);
                }
            },
        };
        match decode_speculative_from(payload, candidate, limit, &mut scratch) {
            Ok(chunk) => {
                if !scratch.is_empty() {
                    pools
                        .u16_pool
                        .lock()
                        .unwrap()
                        .push(std::mem::take(&mut scratch));
                }
                return Ok(Some(chunk));
            }
            Err(_) => {
                cursor = candidate.saturating_add(1);
                if cursor >= search_end_bit {
                    if !scratch.is_empty() {
                        pools.u16_pool.lock().unwrap().push(scratch);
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
    let mut buf = Vec::new();
    buf.try_reserve_exact(hist_len)
        .map_err(|_| invalid("flate: sin memoria"))?;
    buf.extend_from_slice(window);
    let est = span_estimate(payload.len(), start_bit, limit);
    let finish = run_byte_mode(
        payload,
        base_byte,
        &mut bits,
        &mut tables,
        &mut buf,
        hist_len,
        ByteState::Header,
        limit,
        est,
    )?;
    let body = if hist_len == 0 {
        buf.truncate(finish.out_pos);
        ChunkBody::Plain(buf)
    } else {
        ChunkBody::Plain(buf[hist_len..finish.out_pos].to_vec())
    };
    Ok(DecodedChunk {
        start_bit,
        end_bit: finish.end_bit,
        finished: finish.finished,
        expected_adler: finish.expected_adler,
        body,
    })
}

// ---------------------------------------------------------------------------
// Encadenado, marcas y Adler
// ---------------------------------------------------------------------------

struct ReadyChunk {
    offset: u64,
    len: u64,
    body: ChunkBody,
    window_before: Vec<u8>,
}

fn body_len(body: &ChunkBody) -> usize {
    match body {
        ChunkBody::U16 { len, .. } => *len,
        ChunkBody::Split { old, tail } => old.len() + tail.len(),
        ChunkBody::Plain(bytes) => bytes.len(),
    }
}

fn needs_window(body: &ChunkBody) -> bool {
    match body {
        ChunkBody::Plain(_) => false,
        ChunkBody::U16 { .. } => true,
        ChunkBody::Split { old, .. } => !old.is_empty(),
    }
}

fn update_window_slice(window: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.len() >= HISTORY {
        window.clear();
        window.extend_from_slice(&bytes[bytes.len() - HISTORY..]);
    } else if window.len() + bytes.len() <= HISTORY {
        window.extend_from_slice(bytes);
    } else {
        let drop = window.len() + bytes.len() - HISTORY;
        window.copy_within(drop.., 0);
        window.truncate(window.len() - drop);
        window.extend_from_slice(bytes);
    }
}

#[inline(always)]
fn resolve_values_into(values: &[u16], window: &[u8], dest: &mut [u8]) -> Result<(), Error> {
    debug_assert_eq!(values.len(), dest.len());
    let base = HISTORY - window.len();
    if base == 0 {
        let mut lut = [0u8; 65536];
        for (i, slot) in lut[..256].iter_mut().enumerate() {
            *slot = i as u8;
        }
        lut[256..256 + HISTORY].copy_from_slice(window);
        let (vchunks, vrem) = values.as_chunks::<8>();
        let (dchunks, drem) = dest.as_chunks_mut::<8>();
        for (v, d) in vchunks.iter().zip(dchunks.iter_mut()) {
            d[0] = lut[v[0] as usize];
            d[1] = lut[v[1] as usize];
            d[2] = lut[v[2] as usize];
            d[3] = lut[v[3] as usize];
            d[4] = lut[v[4] as usize];
            d[5] = lut[v[5] as usize];
            d[6] = lut[v[6] as usize];
            d[7] = lut[v[7] as usize];
        }
        for (v, d) in vrem.iter().zip(drem.iter_mut()) {
            *d = lut[*v as usize];
        }
        Ok(())
    } else {
        for (d, &v) in dest.iter_mut().zip(values.iter()) {
            if v < MARKER_BASE {
                *d = v as u8;
            } else {
                let idx = (v - MARKER_BASE) as usize;
                if idx < base {
                    return Err(invalid("flate: distancia mayor que lo escrito"));
                }
                *d = window[idx - base];
            }
        }
        Ok(())
    }
}

fn resolve_body_into(
    body: ChunkBody,
    window: &[u8],
    dest: &mut [u8],
    pools: &Pools,
) -> Result<(), Error> {
    match body {
        ChunkBody::Plain(bytes) => {
            dest.copy_from_slice(&bytes);
            Ok(())
        }
        ChunkBody::U16 { values, len } => {
            let result = resolve_values_into(&values[..len], window, dest);
            pools.u16_pool.lock().unwrap().push(values);
            result
        }
        ChunkBody::Split { old, tail } => {
            let prefix_len = old.len();
            if prefix_len > 0 {
                resolve_values_into(&old, window, &mut dest[..prefix_len])?;
            }
            dest[prefix_len..].copy_from_slice(&tail);
            Ok(())
        }
    }
}

fn window_after_body(body: &ChunkBody, window: &[u8]) -> Result<Vec<u8>, Error> {
    match body {
        ChunkBody::Plain(bytes) => {
            let mut next = window.to_vec();
            update_window_slice(&mut next, bytes);
            Ok(next)
        }
        ChunkBody::Split { old, tail } => {
            if tail.len() >= HISTORY {
                Ok(tail[tail.len() - HISTORY..].to_vec())
            } else {
                let mut next = window.to_vec();
                if !old.is_empty() {
                    let mut prefix = vec![0u8; old.len()];
                    resolve_values_into(old, window, &mut prefix)?;
                    update_window_slice(&mut next, &prefix);
                }
                update_window_slice(&mut next, tail);
                Ok(next)
            }
        }
        ChunkBody::U16 { values, len } => {
            let values = &values[..*len];
            if values.len() >= HISTORY {
                let suffix = &values[values.len() - HISTORY..];
                let mut out = vec![0u8; HISTORY];
                resolve_values_into(suffix, window, &mut out)?;
                Ok(out)
            } else {
                let mut bytes = vec![0u8; values.len()];
                resolve_values_into(values, window, &mut bytes)?;
                let mut next = window.to_vec();
                update_window_slice(&mut next, &bytes);
                Ok(next)
            }
        }
    }
}

fn adler32_combine(adler1: u32, adler2: u32, len2: u64) -> u32 {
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

struct ActiveChunk {
    seg: usize,
    candidate: Option<u64>,
    search_start: u64,
    search_end: u64,
    limit: Option<u64>,
}

enum SpecOutcome {
    Exact(Result<DecodedChunk, Error>),
    Spec(Result<Option<DecodedChunk>, Error>),
}

fn run_pipeline<D>(payload: &[u8], cfg: Config, pools: &Pools, mut deliver: D) -> Result<u64, Error>
where
    D: FnMut(&mut [ReadyChunk], &Config) -> Result<Vec<u32>, Error>,
{
    let payload_len = payload.len();
    let payload_bits = payload_len as u64 * 8;
    let segments = payload_len.div_ceil(cfg.chunk_bytes).max(1);

    // Búsqueda previa de comienzos creíbles en los segmentos.
    let candidates: Vec<Option<u64>> = run_tasks(cfg.threads, segments, |seg| {
        if seg == 0 {
            return Some(0);
        }
        let start_byte = seg.saturating_mul(cfg.chunk_bytes);
        let end_byte = start_byte.saturating_add(cfg.chunk_bytes).min(payload_len);
        if start_byte >= end_byte {
            return None;
        }
        find_candidate(payload, start_byte as u64 * 8, end_byte as u64 * 8)
    });

    let mut active: Vec<ActiveChunk> = Vec::new();
    active.push(ActiveChunk {
        seg: 0,
        candidate: Some(0),
        search_start: 0,
        search_end: payload_bits,
        limit: None,
    });
    for (seg, &candidate) in candidates.iter().enumerate().skip(1) {
        if let Some(p) = candidate {
            let start_byte = seg * cfg.chunk_bytes;
            let end_byte = (start_byte + cfg.chunk_bytes).min(payload_len);
            active.push(ActiveChunk {
                seg,
                candidate: Some(p),
                search_start: start_byte as u64 * 8,
                search_end: end_byte as u64 * 8,
                limit: None,
            });
        }
    }
    for i in 0..active.len() {
        if i + 1 < active.len() {
            let next_seg = active[i + 1].seg;
            active[i].limit = Some(next_seg as u64 * cfg.chunk_bytes as u64 * 8);
        }
    }

    let mut total_len: u64 = 0;
    let mut prev_end_bit: u64 = 0;
    let mut window: Vec<u8> = Vec::new();
    let mut adler: u32 = 1;
    let mut done = false;
    let mut expected_adler: Option<u32> = None;

    let per_chunk_bytes = cfg
        .chunk_bytes
        .saturating_mul(EXPANSION_ESTIMATE)
        .saturating_mul(2)
        .max(1 << 20);
    let memory_budget: usize = 200 << 20;
    let max_by_memory = (memory_budget / per_chunk_bytes).max(cfg.threads).max(1);
    let batch_chunks = cfg.threads.saturating_mul(2).min(max_by_memory).max(1);
    let mut start = 0usize;
    while start < active.len() && !done {
        let end = (start + batch_chunks).min(active.len());
        let count = end - start;
        let results: Vec<SpecOutcome> = run_tasks(cfg.threads, count, |k| {
            let j = start + k;
            let plan = &active[j];
            if j == 0 {
                SpecOutcome::Exact(decode_exact_chunk(payload, 0, plan.limit, &[]))
            } else {
                SpecOutcome::Spec(decode_speculative(
                    payload,
                    plan.candidate,
                    plan.search_start,
                    plan.search_end,
                    plan.limit,
                    pools,
                ))
            }
        });

        let mut ready: Vec<ReadyChunk> = Vec::new();
        for (k, outcome) in results.into_iter().enumerate() {
            let j = start + k;
            if done {
                break;
            }
            let plan = &active[j];
            let is_last = j + 1 == active.len();
            let chunk = match outcome {
                SpecOutcome::Exact(Ok(chunk)) => chunk,
                SpecOutcome::Exact(Err(e)) => return Err(e),
                SpecOutcome::Spec(Ok(Some(chunk))) if chunk.start_bit == prev_end_bit => chunk,
                SpecOutcome::Spec(Ok(Some(_))) => {
                    let limit = if is_last { None } else { plan.limit };
                    decode_exact_chunk(payload, prev_end_bit, limit, &window)?
                }
                SpecOutcome::Spec(Ok(None)) if !is_last => {
                    // Absorbido por el anterior: el siguiente lo cubrirá al rehacer.
                    continue;
                }
                SpecOutcome::Spec(Ok(_)) | SpecOutcome::Spec(Err(_)) => {
                    let limit = if is_last { None } else { plan.limit };
                    decode_exact_chunk(payload, prev_end_bit, limit, &window)?
                }
            };

            let offset = total_len;
            let len_here = body_len(&chunk.body);
            let len_u = len_here as u64;
            let window_before = if needs_window(&chunk.body) {
                window.clone()
            } else {
                Vec::new()
            };
            window = window_after_body(&chunk.body, &window)?;
            total_len += len_u;
            prev_end_bit = chunk.end_bit;
            if chunk.finished {
                done = true;
                expected_adler = chunk.expected_adler;
            }
            ready.push(ReadyChunk {
                offset,
                len: len_u,
                body: chunk.body,
                window_before,
            });
        }
        if !ready.is_empty() {
            let adlers = deliver(&mut ready, &cfg)?;
            for (chunk, chunk_adler) in ready.iter().zip(adlers) {
                adler = adler32_combine(adler, chunk_adler, chunk.len);
            }
        }
        start = end;
    }

    if !done {
        return Err(invalid("flate: entrada truncada"));
    }
    if expected_adler != Some(adler) {
        return Err(invalid("flate: Adler-32 incorrecto"));
    }
    Ok(total_len)
}

fn take_bodies(ready: &mut [ReadyChunk]) -> Vec<Mutex<Option<ChunkBody>>> {
    ready
        .iter_mut()
        .map(|chunk| {
            let body = std::mem::replace(&mut chunk.body, ChunkBody::Plain(Vec::new()));
            Mutex::new(Some(body))
        })
        .collect()
}

fn deliver_callback<F: Fn(u64, &[u8]) + Sync>(
    ready: &mut [ReadyChunk],
    cfg: &Config,
    f: &F,
    pools: &Pools,
) -> Result<Vec<u32>, Error> {
    let bodies = take_bodies(ready);
    let mut order: Vec<usize> = (0..ready.len()).collect();
    order.sort_unstable_by(|&a, &b| ready[b].len.cmp(&ready[a].len));
    let results = run_tasks(
        cfg.threads,
        ready.len(),
        |pos| -> (usize, Result<u32, Error>) {
            let i = order[pos];
            let body = bodies[i].lock().unwrap().take().unwrap();
            let len = ready[i].len as usize;
            let mut buf = pools.u8_pool.lock().unwrap().pop().unwrap_or_default();
            if buf.len() < len {
                let delta = len - buf.len();
                if let Err(e) = buf
                    .try_reserve_exact(delta)
                    .map_err(|_| invalid("flate: sin memoria"))
                {
                    return (i, Err(e));
                }
                buf.resize(len, 0);
            }
            let result = resolve_body_into(body, &ready[i].window_before, &mut buf[..len], pools)
                .map(|()| {
                    if len > 0 {
                        f(ready[i].offset, &buf[..len]);
                    }
                    adler32_update(1, &buf[..len])
                });
            pools.u8_pool.lock().unwrap().push(buf);
            (i, result)
        },
    );
    let mut adlers = vec![0u32; ready.len()];
    for (i, result) in results {
        adlers[i] = result?;
    }
    Ok(adlers)
}

fn inflate_chunks_with_config(
    input: &[u8],
    cfg: Config,
    f: impl Fn(u64, &[u8]) + Sync,
) -> Result<u64, Error> {
    let payload = parse_zlib_header(input)?;
    let pools = Pools::default();
    run_pipeline(payload, cfg, &pools, |ready, cfg| {
        deliver_callback(ready, cfg, &f, &pools)
    })
}

/// Entrega la salida por trozos, en cualquier orden y desde varios hilos a la vez.
/// Cada byte se entrega una sola vez con su desplazamiento absoluto.
/// Si devuelve error, lo entregado no vale.
pub fn inflate_chunks(input: &[u8], f: impl Fn(u64, &[u8]) + Sync) -> Result<u64, Error> {
    let payload = parse_zlib_header(input)?;
    let cfg = default_config(payload.len());
    if payload.len() < SERIAL_THRESHOLD {
        let out = super::inflate(input, None)?;
        if !out.is_empty() {
            f(0, &out);
        }
        return Ok(out.len() as u64);
    }
    inflate_chunks_with_config(input, cfg, f)
}

struct VecSink {
    output: Vec<u8>,
    len: usize,
}

impl VecSink {
    fn new(capacity: usize) -> Self {
        Self {
            output: vec![0u8; capacity],
            len: 0,
        }
    }

    fn deliver(
        &mut self,
        ready: &mut [ReadyChunk],
        cfg: &Config,
        pools: &Pools,
    ) -> Result<Vec<u32>, Error> {
        let batch_len: usize = ready
            .iter()
            .try_fold(0usize, |acc, c| acc.checked_add(c.len as usize))
            .ok_or_else(|| invalid("flate: sin memoria"))?;
        let batch_start = self.len;
        let new_len = batch_start
            .checked_add(batch_len)
            .ok_or_else(|| invalid("flate: sin memoria"))?;
        if new_len > self.output.len() {
            let grown = self.output.len().saturating_mul(2).max(new_len);
            self.output
                .try_reserve_exact(grown - self.output.len())
                .map_err(|_| invalid("flate: sin memoria"))?;
            self.output.resize(grown, 0);
        }
        let batch_slice = &mut self.output[batch_start..new_len];
        let mut dests: Vec<&mut [u8]> = Vec::with_capacity(ready.len());
        let mut rest = batch_slice;
        for chunk in ready.iter() {
            let (head, tail) = rest.split_at_mut(chunk.len as usize);
            dests.push(head);
            rest = tail;
        }
        let dests: Vec<Mutex<&mut [u8]>> = dests.into_iter().map(Mutex::new).collect();
        let bodies = take_bodies(ready);
        let mut order: Vec<usize> = (0..ready.len()).collect();
        order.sort_unstable_by(|&a, &b| ready[b].len.cmp(&ready[a].len));
        let results = run_tasks(
            cfg.threads,
            ready.len(),
            |pos| -> (usize, Result<u32, Error>) {
                let i = order[pos];
                let body = bodies[i].lock().unwrap().take().unwrap();
                let mut dest = dests[i].lock().unwrap();
                let result = resolve_body_into(body, &ready[i].window_before, &mut dest, pools)
                    .map(|()| adler32_update(1, &dest));
                (i, result)
            },
        );
        let mut adlers = vec![0u32; ready.len()];
        for (i, result) in results {
            adlers[i] = result?;
        }
        self.len = new_len;
        Ok(adlers)
    }
}

fn inflate_parallel_with_config(
    input: &[u8],
    size_hint: Option<usize>,
    cfg: Config,
) -> Result<Vec<u8>, Error> {
    let payload = parse_zlib_header(input)?;
    let initial_capacity = size_hint
        .filter(|&h| h > 0)
        .unwrap_or_else(|| payload.len().saturating_mul(5))
        .clamp(1 << 20, 1 << 30);
    let mut sink = VecSink::new(initial_capacity);
    let pools = Pools::default();
    let total = run_pipeline(payload, cfg, &pools, |ready, cfg| {
        sink.deliver(ready, cfg, &pools)
    })?;
    if sink.len != total as usize {
        return Err(invalid("flate: longitud inesperada"));
    }
    let mut out = sink.output;
    out.truncate(total as usize);
    Ok(out)
}

/// Igual que `inflate`, repartido entre núcleos. Los flujos pequeños van por el
/// camino en serie.
pub fn inflate_parallel(input: &[u8], size_hint: Option<usize>) -> Result<Vec<u8>, Error> {
    let payload = parse_zlib_header(input)?;
    if payload.len() < SERIAL_THRESHOLD {
        return super::inflate(input, size_hint);
    }
    let cfg = default_config(payload.len());
    inflate_parallel_with_config(input, size_hint, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use std::sync::Mutex;

    const VECTORS: &[(&str, &str)] = &[
        (
            "level0",
            "780101a00f5ff0312030203020312071202f663120313220546620546a202f6631203132205466207265207265207265203636370a5464202f663120\
     31322054662072652042542030203020302072672030203020302072672071204254203731320a54642071202f663120313220546620455420425420\
     42542042542051203535340a6162636465666768696a6162636465666768696a6162636465666768696a6162636465666768696a0a51205464203020\
     3020302072672042542066205464207265207265203536360a6162636465666768696a6162636465666768696a0a5120546420726520546a20425420\
     302030203020726720662051203130320a6162636465666768696a6162636465666768696a6162636465666768696a0a2f6631203132205466204554\
     20662030203020302072672066205120546420546a203239300a72652066203020302030207267207120425420726520546420302030203020726720\
     3432340a455420662051204554202f663120313220546620726520512066203131300a66203020302030207267204554207265204254207265204254\
     20546a203732300a71207120712030203020302072672051203120302030203120312030203020312066203233320a54642066206620546420302030\
     203020726720662045542071203336310a546a20512066207120425420302030203020726720662031203020302031203533310a5464203020302030\
     20726720425420726520455420712066205464203936330a7265204554203020302030207267204554204254206620662071203830350a7265207120\
     42542054642051203120302030203120662071203138350a6620546a2042542051202f6631203132205466202f663120313220546620425420726520\
     31340a546a20546420546a202f66312031322054662071203120302030203120455420546a2037310a6162636465666768696a616263646566676869\
     6a6162636465666768696a0a662031203020302031205120546a205120546a207265204554203530380a425420546a20302030203020726720455420\
     302030203020726720546420546a202f6631203132205466203235390a66205464207120302030203020726720425420546420425420302030203020\
     7267203134390a6162636465666768696a6162636465666768696a0a726520662051203020302030207267206620546420512066203436310a616263\
     6465666768696a0a30203020302072672051207120455420512051203020302030207267204254203735350a6162636465666768696a616263646566\
     6768696a0a425420546a202f6631203132205466202f663120313220546620546a20546a2031203020302031203020302030207267203537380a6162\
     636465666768696a0a662042542071205464207120726520312030203020312071203532310a6162636465666768696a6162636465666768696a0a45\
     54202f6631203132205466205464207120512030203020302072672071205464203530340a6162636465666768696a6162636465666768696a616263\
     6465666768696a6162636465666768696a0a546a2066207265204254204554207120302030203020726720546a2031380a6162636465666768696a61\
     62636465666768696a6162636465666768696a0a71203120302030203120455420302030203020726720546420546a2051202f663120313220546620\
     3835370a66204554205120662072652066205464202f6631203132205466203734320a6162636465666768696a6162636465666768696a0a31203020\
     3020312031203020302031206620546420546a20455420712066203836310a6162636465666768696a6162636465666768696a616263646566676869\
     6a0a4554202f663120313220546620546a205464207120726520312030203020312071203536340a4554204254203020302030207267202f66312031\
     3220546620302030203020726720312030203020312031203020302031204554203131370a3020302030207267202f66312031322054662071206620\
     54642071202f663120313220546620546a203337330a712066202f663120313220546620726520546a202f663120313220546620425420546a203132\
     0a4254202f6631203132205466203020302030207267202f66312031322054662042542054642054642071203433310a6162636465666768696a6162\
     636465666768696a6162636465666768696a6162636465666768696a0a3120302030203120512054642031203020302031202f663120313220546620\
     30203020302072672030203020302072672066203933310a6620546a207265204554202f663120313220546620546420512045542034300a61626364\
     65666768696a6162636465666768696a6162636465666768696a0a71204554207265203020302030207267204554203020302030207267202f663120\
     3132205466202f6631203132205466203933350a71207265202f663120313220546620546a20546420712066207265203637370a3120302030203120\
     6620546420546a205464205464204554202f6631203132205466203833390a6162636465666768696a6162636465666768696a616263646566676869\
     6a6162636465666768696a0a2f663120313220546620512071205120455420546420302030203020726720546a2034320a4554207120546a20546420\
     4554202f663120313220546620662071203539320a2f6631203132205466205464205464204254205464203020302030207267202f66312031322054\
     6620546a203536340a2f6631203132205466204254205120425420546a204554207265207265203838330a2f66312031322054662066204554202f66\
     312031322054662066205120312030203020312031203020302031203739340a6162636465666768696a6162636465666768696a0a455420546a202f\
     66312031322054662066207120546a2031203020302031205464203134350a4254204554207120512066205464203120302030203120546a20343433\
     0a4254205120546420546a202f66312031322054662051207265203020302030207267203536320a6162636465666768696a6162636465666768696a\
     6162636465666768696a6162636465666768696a0a66207265204254203020302030207267204554203120302030203120546a2072652032340a3020\
     3020302072672071204254204254204554207120312030203020312071203132380a6162636465666768696a6162636465666768696a616263646566\
     6768696a0a3020302030207267207120302030203020726720312030203020312071202f663120313220546620546420726520370a61626364656667\
     68696a6162636465666768696a6162636465666768696a0a66205120726520512051205464205464204554203530360a546420302030203020726720\
     455420662071205120546a2051203232340a6162636465666768696a0a6620512045542031203020302031206620546420546a20546a203730390a61\
     62636465666768696a6162636465666768696a6162636465666768696a6162636465666768696a6162636465666768696a0a45542031203020302031\
     2072652071202f6631203132205466202f663120313220546620712066203538340a3120302030203120546a20302030203020726720546420712042\
     542072652051203430330a45542030203020302072672066203120302030203120662042542066202f6631203132205466203832370a616263646566\
     6768696a0a546a202f66312031322054662031203020302031207120512051202f6631203132205466207265203837310a3020302030207267203020\
     302030207267203020302030207267203120302030203120455420726520312030203020312071203933300a5464202f663120313220546620302030\
     203020726720712066203020302030207267202f66312031322054662051203330320a6162636465666768696a6162636465666768696a6162636465\
     666768696a6162636465666768696a0a6620425420546420662072652071204254204254203634320a546420546a205464203120302030203120546a\
     20312030203020312066205464203237390a546a205120726520312030203020312066204554207265203020302030207267203837360a6162636465\
     666768696a6162636465666768696a0a7120302030203020726720546420546a202f6631203132205466204254202f66312031322054662071203736\
     350a6162636465666768696a6162636465666768696a6162636465666768696a0a5120512031203020302031202f6631203132205466206620455420\
     7120546a203434370a45542066204554204254202f6631203132205466207265207265204554203331320a455420512071207265202f663120313220\
     54662051203020302030207267203020302030207267203230380a546a20512071206620546420726520712066203431380a546a2031203020302031\
     207265207120512066205464204554203533380a6162636465666768696a6162636465666768696a6162636465666768696a6162636465666768696a\
     0a7120302030203020726720302030203020726720455420712071202f6631203132205466207265203736330a6162636465666768696a6162636465\
     666768696a6162636465666768696a0a5120425420302030203020726720512031203020302031205120302030203020726720546a203836360a6162\
     636465666768696a0a7120425420455420546a2030203020302072672051206620546a203135350a546a207265203120302030203120726520662042\
     5420546a2066203130300a3020302030207267202f6631203132205466204554202f6631203132205466205120726520425420312030203020312035\
     31390a31203020302031202f6631203132205466203020302030207267205120546a207120546a205464203534300a6162636465666768696a616263\
     6465666768696a6162636465666768696a0a546a202f6631203132205466202f6631203132205466206620512045542072652066203537310a312030\
     2030203120546a2051206620546a2045542071205464203430310a3120302030203120726520546a207120455420546420546a2071203732330a6162\
     636465666768696a0a7120302030203020726720455420302030203020726720546420546a205464202f6631203132205466203634300a7120726520\
     712031203020302031207120546a2072652066203136360a6162636465666768696a6162636465666768696a0a726520455420546a20302030203020\
     7267205464202f66312031322054662054642051203331320a6162636465666768696a6162636465666768696a0a3020302030207267204554207265\
     202f6631203132205466203120302030203120425420425420712032330a5464205120425420726520662071207265e20d1992",
        ),
        (
            "level1",
            "780195974b12e4340c86f739856f409cc4796ca9e200a9ea0b003d19985de6fe0b3ec9b1a4409886eaae8e634bbf7e3d2cbb73eaf9e474a69f8e9cf2\
     905e477a7d0b2fdfbfa4fa9de7a57bbdef2b3fbf54bd4fdfbffae04c4c2f7910e908fbcb4b16ea774fa54cddafbffdfefe727cfde3cf6f3f1e757b02\
     4b88aa252020f9be7895797e04aa4a70c71d344cfb487bcafdf0a8e3343a0f07bc8fbb3ab6011db6be033eaca9e76231909d86a953843df17054c476\
     7473eebb8080080bd0adbf585986be3b89e3e914e0af2fe4eb7a1e691835de478d4c7016c4338d73eec01283ca31ac378832221278570eaaadc1dee6\
     51bc65c294196b2a0474ed8b2c2b3a304e5116f35a70b2e6610f31f068546b79129635babe86fee526062522f953ee08eba541e188dbfc54eea55f3b\
     6cf11ebdb0f1df4d0f6513e252c72623eaef5b45e5697b6454ab6377558592244ce423d49a61ef18c2c99d8fcd616f29258807c5ea8a87ca4778c8b7\
     85c1c0cab206247c03e1ac0e12a0267ea6324482c122ec8211094ca0aa48a5ff1f1b1b8ec755eb209feeb5908f549d828fd8178d31cae6634d62acb3\
     b52cb8aa81556b9a077763999ebb41d7d0db53f560a6548fb4deb2e8bc7c243bdfeda0a9a5748ff4acfd813c9803ae61538d417b829bf3d2d9baab9c\
     b503c4c68bdd711989d611c8408279d7aba544d766e0b30f064490fe27a99fe819eeec8f47164c76e3dbf2f660c94c1e69039f98b7cdebc220683b9d\
     fa0ff6719a50e1aba1f26a6307f4d1361694d0f0a99637ad9d7959cc95560f351eb75cafe3734f780a52386ba401a867401a4dec53a1c0b3bfb4846e\
     96a4c1966d0820954ecd9381dcdc29149d4f20b94b23001c645ce7bbae6390d0cde30a7a842abf6c995cb6e76d2fbc018ecaea46ab64c8e6a948d5a9\
     83d21d65ea4217d7a75156b56c6e40fb2daf657edec48f016f3dc7a283ed6012ff39b56d510fb546b089d17b868f0d2a40d8d0013c26788ccde55331\
     4bdc9193e3a1e618daa59f6fe73653521148c8c137e0874780cda4c5d52858fd72a8f6ffbd5e0360881bc462d371e7a4ef9475b25d03310b066e6874\
     d5aba91fa55a6cd18f713da762f75a87182cb935b8bde69d04219e02d858b93b18fc3f074d131208b7b7933ed4dfafbea62abed98b53d8d3f8f18619\
     a2a8ee110a2dcb566d337b5eb2ac3bbe71e1ad0d3579c3b2d58b5de0ab9b9577e3b52eff72433e5da65a720f28777f39d3323fdf40821312ecc6cd55\
     958c6ef8695a24bb3a7143872a5f96464e1f1ed20399708cdd699a4f0317398221b21a0814643471690831d2d9bd4a805cc64f3b36f813826356c138\
     f938350c2c5c8c5ded69c43f111c36100f53700cd2ebed8f0c87506d39ac04559ca504b80ff2c0780b38c35a44729fca7def55ee5c21ef2fda4830d0\
     004ade6c83ba54308c3d4d2385523e1fbb483b8a8faefea36c0b7bb159475cb3745dadb031f5be8ab85ac7815aa6d4e310834eac8c294236aed2fc3a\
     8319ee5a5ef46f15ccd52da5946f19f0545e7f7c2011a11d140bec78aad7557ce4a9801a665cad11200d7c4ffec3c986d762513ac2f32fe20d1992",
        ),
        (
            "level2",
            "785e95574b72db300cddeb14bc41f915a56d677a00cdf8026d1da6cd4eb9ffa20fa048800e53b7134f249304f0f0f021ec8cc59f33a7f9529c71dedc\
     8ab9bda92fef2fa67ed6352fb7fbb8f3f5c6e2d6bcbfcacb69b09c9da7d35aedb71b6dd4cf61528acbf71f3fef2fe5f5d7efb7bfbf2d8781ae6e092a\
     00f27ee14aeb3a555485801dee689cc51cc6593f9511188bd001dc458c93386c43a9dfed02f56a8f3d278b0a6cf471610d87c143b4e2d88155e7eca2\
     34e00836aa16fc8795eced7282c75320003f7f41bcae67313e30dfa532d3a92a64f43461750b749141c6a8f69b8a147064241948589ac9ded740de62\
     a10bd78092c9d36c36d1366bc76981489b6e4b70b2c6e1501c081bd5631709656557f6207fb90983c4887b163bd07a492056e436fe55ecc96e4be555\
     7bd1df1f4dfbb41370ca639d7d58d024bab84f11d5ec3834db4c4d3111f150b9d6751f3004270ffc697b39a5b981ea8a5035d4309c6e347465296fda\
     70213fceea20086ac74f93fc9c644a6565848851505953b2ff51d8c058ae8ce754934800bc863a6b10a88b8658a7650da2ceb32d65849189656b1c52\
     7123c77937589af6f664394066a8c56c4314a70847ba38b74f42a0985eb93fe87c12649d8e472490702e2f7d5f57cb95b0432e841cc05619fb0f3c91\
     433595d0b5f13201301e040be44844cf98b93d5beb6472fb6cfe4c2c759f8ad9a19ffb462d5ee51195113888f6897d388d6310ef5a75a6884279db43\
     82102406fed85dce9d35e7ee4acb07ca8a3b1912992dcc7bc2941a11a306c09e419fae05642816515f9c4283256ab069f7eac2aa7028a04ac9e04e42\
     d2c9024e1edcb739b3e1233edb16d4092e1e11e02bf4eab0ed99f779d913ee21d108af6a4d940c3151d6b18354a1b47469c7c11803edb65b5773a5e3\
     9ad679114f096f3d4767853209bdb8b5fb265f6a0da054aef34f1b9452f1a19487898b8799fc2c9989779ca3eba1a75cb2eb706f83456298efbcc378\
     f8a12e9a6b0a693ef4fcc5a56aff3d5f9542586bca004cbb2471a2c2495bec55036092da5457a096bd8a3650b6a8062040714677afcd6bb2686a107b\
     1221224ad629ab313b74f51f5f9a64ad02d1b3073b8ebe2aae6a78d3a9199e4e984358a8fa687a63126bb6ada8798a3257bc4ace21783eef75b083a0\
     6c54fc1de4963f9990cf21100389c0a02398d7f904a29c20b21b04dd2ab8acb98e731d84b1306807747cb01a70fbe0413d100b9acd8fa1f218e438c3\
     aff19489c36085a101cb0d07af5e2d059a537856b1ca1f454e37cfbee82c87818cc178d664066ae0705722341d438fdf861f32b8846acbd1e5c2aec0\
     3dcc8378a898e3956739ac62f8b576361900fc43f38440632ab9bd17a89c5298a1b95d3fe9f9b58bd3a24567035f6e8c36a1169b758e24bb56b3e58e\
     5e20bb38ced6b1570be2c4af224d3ab8d221eaefbd7c04c10aec9c5e323bb25b0cc97df65312bb647c6c5ca214760ecede591e4828aae722d6bcaff5\
     7ee2371c153c5fc50c8770fe01e20d1992",
        ),
        (
            "level3",
            "785e95575b929c300cfce714be416c8331fca62a07a06a2e9064963cfec8fd3fd2928c2d31de25a96ced4e30d6a3d56a6982f3f817dce13eedc185e8\
     1ebb7bfc56fff9f3e6e4679ef3f078da93cf0fbeeedd9f1fedc3e1f03887486f6bb35f1e74203f9b4b691abe7efbfe7cdb7ffcfcf5fbe34fc3e660ab\
     7ac27d04f92c71a579ee1a924b081ce9e83877380f3ede381f1a1c887b6fcee93aecc2685cfd00f3ea8c33278f2ad8294e035bd81cfe34ab786dc3d3\
     10fca02ce0151c8815fc86971cfd7000c7a38580f84bd5cebfbb8b23e3bd0b3215aa9d9c1e6e9cc3005be4906354e7a78934e2150b3262e0db6c729d\
     47ca160fea652928b93cdce2131db375bcdd42a4c3b024242975d814060d0dc9384c14a5a0dbce70bfa40b878448b8ab1d602d37502b4a1bbf24f6e4\
     974170d559d4cf57d731ad1438f158b30f0f3488615afb0c64766c1a6d86667713ead1283f54db1b1c21ca4d5fa2664aa9ef40526950991ec6c90943\
     7590f2a21def94c7210912fe550c52ec834c54564ee89eca8f2d25ff1f8d8d18f7c275a65aab0482d7a1f604027da1987129a2e6d99232cac8c0b237\
     2e694b234f7d35185edb4c0852ba623155ec4668e1626e5f919e591f349f5a6435a76b24b811426ec4d1dd52086bb830e61168ed567f0c75844a506d\
     7ce804605a9550a0442668c63f6bb86ac967ad5bc793d2a615f65937a4790df1584e277f2705dc4fb8de6df75ee3ac630252b8617b89d265eecc3957\
     5e30d245b19e36c265ec6b429725cd15090067a6a5181ec050269d38335890c0a635aa8125e51121ae799b741248672aba95692360e1675946f50637\
     4fbbc023f43282f2da6f7b8adb108de255d28418c39488759c2075283d2ad629f569a4d373ea6aac745dd37c37d295e09e9aa359a15cc22ea6763de4\
     a17606d83432c45b8152265e5ad96c5cbca8e43b3213eebc3708184c84e46733b779d7201c79f045e461f26672b5b5a1f01743d5ff3b5f9541658ca7\
     7fafa3a871d232d5aed1c397654486ff866e1e892d9de584e79456af256ab0686b689e5b850828b3712dd81d5e17d697d24817343bebe8edeaabeaaa\
     96374dcdf176c334659166655a9e6c9bd1f3555e14394df1625e65b153f172b3ead658f23b1bb29eb797a5cb4c81c3e5b9bf81a82408ec33362d15a7\
     6e4d53964558a69da98be8fb88e9c343faa2bf6ac3a8c0472c729c78594f19382c56581a94b8f0d32229d42be35dc7aa7c14385a26681337b1672cc6\
     b75f5ff4786f30a9c410f462bec8600889e4e876e15430a5b10fca543c01e7a5464638965fef7b9b819170660c2ed4f53facb5413b4399e5e41c3fe9\
     7eecbeb395966f411c6d422f2a5a97d4842d4f68413bc5ebec5dc6227fcc51830eac3e58e7cdae372376a657db1d392d0e29bcf75552f87911aecb3a\
     42eced4e771d9ad92bceec65ba1cf80e470dcfa398c3a138ff02e20d1992",
        ),
        (
            "level4",
            "785e95575b72db300cfce72978838a2f51faf58c0ea0195da06da2b4f993efff51602191a0cdd4ed2493d0a2b000160b907676a01f670ffb6d77d679\
     bbed76fb541feeefe7ef3866b3bdb53bb70de683bd7fd4c5c18fb3f3fcb6865d36de90dfd5a614cdf71f3fdfdef78f5fbf3fffbe32ab25ace280ec77\
     7e2071a571ec028911bd40e9e8387772ee06dfb551d64ddc7b6b4eb804eae7c110bcda43e6ec51051b7d34405819a8616fa5a7ce0d46212cb01714fa\
     4b5eb21fcc61f9a7bc44f163e9caffddfa00be776146454b88870da33384c50e11a3dabf2052700c507624065803721e0367bb28632928bb3cec3424\
     de063abd5d43e44d37250359a1f29583ba126f2e7294c26edd3b0ad6228cb857b5ab59ad6c803f127b1a2623bcea2ccafad1b54f3307ce3ad6c4d003\
     4da28b73372251c75a5f041417218e3a07535e58c9d1c21c2923f29453ea3b90547a84328f9f85860296f2a41d83f8431264fecfd70f9b7c9f6496b2\
     72c2762a5420a5e13f1a9b62bc0609a456a038781d6a6f651a6554531451eb6c4ad9a013987b1465d3832cc7fe3430cf6d26d867574c4d157bab07ba\
     a0ed47a647cc07ada76a511e3d464216cee52a1cdd2d675d1abf2107c33bcdfc69a42352a2a97dd321771c88fee12286570474c8c4f8bc3e743c95c5\
     6e67c247f8d2bc8df0304ee3f0c2bf413f917941d54ae935ce1c9241899eeb06d2c69c4b2a971e848f26c229f467426fa5ce1a1e00c86c53a3983c90\
     42213a71d678e292a7d92b100947ead4c9953058744d45d7b3fe4216fd4e53506fa079f4c7f5499179eeb73dc7dd088de365a59d762c869858754890\
     3b54e983538f8177af535773a5eb9ac67e13f756e6e9f2c2fd545dd2269dda651387da1560ed5ce75f0e2805519615a0a918f9ccafe0ce9cf9782892\
     4bc3d89cdb0b9fc8cce3c633d07b5d1500a8548b7ee9501dfe5daf6d712fb03b9ffebd8ee2c649532c5db3a9c377e3beba41742b757360c0b2598f71\
     6854634e5e93c5c748ddab043351f539ab9aee0e05fe7971594a17549c390cedd5b758706ee58396667879c36cca22cd8a182fb58d11373ae978c55d\
     533c9f67b9d8a978d1acba35a6fcc50d59a9f2b1b99a53e0b079ecdf401418937d85f03039d0f03166b9082f48afa9cb1df33d384c399e81773d7fd7\
     1a665978bac821f1f3bc037174b17278dc68f21c29dc2be155c7f6c9290be4a255ce5d4b17e31e40438d9e3595269518053d355f640c74b0b47755a4\
     42e9d17d50c6944af43ac2a90186a177335834e950ccad766f727369d08ece314eaee327bd3e761b2d693560fe20da44bda8647da6266a79a3595077\
     efb8aae0241799921ebd265dd74a0f90d23e358231f2d729e8e282475a08c97df55552f4a92bd1806e7c1d61f5768d75688daeaf00a4df0ffa0ec70d\
     0fb1201c8ef30fe20d1992",
        ),
        (
            "level5",
            "785e95574192dd280cddeb14dc20068cb1b75de50350e50bcce487ccf48edc7f11216123f99338a9fed54d1bf3243d490f7d6b26fcb1a6982fd91aeb\
     cc91cdf129fef9f1ad7d9625c2f1d23b1f071d9fcc8fef7d51eae3685d7d5bc2ee47dde04f3221ccf0cfbf5f5fdff2f7fffefffcfd0a9241accb009e\
     cff501fb15966508c487f0050c47fa99d1b89ddc8371507e677d1c7111d46d1320bcd8a3c8ab45e1ecec6620845481147b099f5a3b8140d88f462bff\
     462bd14d504cfdb95e42ff5bd6cebfd9384f7c676646788b88c5f8c502625583e546c60911bc851bc9e8039d26c86df1c00fa4b3948a0aba4ea16e13\
     3abe9d846bc5d835406e79488283be626b76ae5e32bb7daf5c583b33629f72d7a34a86c2c65fec7b9856605e6514d7fa6eda850d287ac13e072849b4\
     f336ae40aa8e24d9266ab29917190388cc96ea4f92876a33853036c0a18c08ad3c7e5e345c6021aea088faa809a6002bffedf562821b930caa86e99c\
     709590c2f4178d8d3e9e4242a5d63381ceaf0f38a02ae3964459676b88909958b2469ef7ed388fd500dedb8cb15b57accb63256aba3e474c2fa40fb2\
     9efa895e62374ff084b51106475abbdef4dc470f7547e98f2a1d2e2554ed8f63e4807ef1c52666ff44c0804c92cff39f81a56b91cd86f8b937af2a3c\
     92d3797a4a4069927aa1ee43a2fb6af3012845ef7923d29618e15e0fcc87f270f5634d183ad98f256aa8fd50228e16b042a9e8d898b254531e36078a\
     1d562809a2c2a945a7329a5afe992cfcacab0769e36632bd5564dcc66d0ffb4da33287719eabc5300738052031a9d72e863e7b200fefe29c545ec3f2\
     74a52bddbb0d2fb59fba49dcc45bfbda2c6d6821077be75af7285002e25a76009531b4199fe05acca991f1e21b6d51f7f67e10c3ede2734e6605da14\
     f256bf78a94e7f5eaf3ab92718ddfea38eaa8d13d61904c1bdb45fe61c9a1276b3877d389c641e34447b394916a8bae80427750bd4aac6d9e1827f5f\
     0875551abdf9498fbe22af438d4cc63f4e982a2ddcacd99c23147e9699263aee78c19d4a9e8b1b0f76c2df7c97bc35fe624296f7edadb9d42d504c5c\
     c61388004b42146eca51b88f230fc27cdba9bcb0be7b4b2a97cc4d7fc584712d1c0e721478bbef88381cac2c3d5635d924a5f68a7fead83139d78262\
     29daf78883f12335526b3a4d2230747a555f64a034c991ed42a16078380fb24c8940cf2b1c1b609a46938192f0d414f004087683f7ec09c3887c5e3f\
     e1f9da3dc65369d31ff236602f8ab26ea1ed6d1e9da7becba34a69d7222da3f330ced5fe3609aace5de689af77a9e4cc2512f7abaf925c9f37e152f2\
     9da87a8787a56baaae4f07b8df0b7e870342fa680c553f7f02e20d1992",
        ),
        (
            "level6",
            "789c95574b929c300cddeb14be41fcc118b653d50770555f20c90c93ccceb9ff22b20458329e21a9a6ba691bebf3243d09672c7e9c29e6dbe68cf3e6\
     b999e787f8f3e76dbfe639c1f355efbc3ce9b8357fdedb4da9cbc9f9fab414fb78d60dbeb2897182ef3f7ebebe6defbf7e7f7c7d07d9a0ac53019edf\
     ea02db15e77928880fe103e88eb47343e5cefa1be5a0ecdef471948b42fd6a01c56f9de755a33076f21390845c0529f432ae3a674148783c7758f91b\
     b5246fa198fa391f42fbf7a81dbf9bf181f0de1819612d4a2c26cc0e505655583a300e113138e840461be834895ce700bc208da55054a18b8d759ba4\
     e3d35998568c5b226c7b1cb2c0a0ddb13637552b19ddb6574e590f46c4ddc5ae79950db98d5f6c7bb40b30aed28bf3be57ede30ae47d51c0e08204d1\
     4deb3803293bb2449ba0d9cc344b1f4044b6547bb23c548b29c6b10276650468c5f1e384e11416d3020aa8971a6072b0e27f9241f4639041e5309d13\
     a692a468ffa3b0d1c6834828d55a24d0f8e52ece2a33ba20ca3c5b62828d81256d6479db4ed3980de05a662c7baf8a65becd440dd7c708e999f841e6\
     533bd152acb3044f38976070642fd78ecf430a507714ffa8d4e15442d67e798e0cd00fbeb28a29dc01300093e8f3f833d024aa6545f95b2b5e957844\
     a793bd4f11a6d461b98f0a670d112844d7b81168734ad0e703e3a12c5cc298136e7a4da6827a3c1589a306cc504a3a56a634d590c7d5834287194a0a\
     51eed4a45311cd7bfc192cbc962580d4d1a9bcb6a0b48ecb1e1e1d476decc671ae26c314e12080cca09ebbe8fa14802cecc939abb8c6f9aea52bdeeb\
     86975a4f4d256e62d7d66dfd30b055aef3b70425445c4ab9e87c469de9beaf659e1b724bb96867d5b769d62847e3f35e4605f629e492bfd854edbfe7\
     ab0eee218cbaffa8a26ae1c4650201b0e4ea6368ca58cd011ec3e164e341439497976081ca8b0670565da06635ce0e57a2b98486aba0c95983d5a3af\
     88eb9023b309b71366df86697a3b4628bce689263aae78819d0a9e4f2b0f76c2deada7bc257d3221cb7efb7a69073282691e4f206adc6ea4d03147e1\
     3a4e3c0873b7ebdf3070353862b96c3afecd8350791ce4c8f172be0bd4bbc9d1b2cac99d526aad84bb8a1d83238baba82caf558b83f12d34926b1a4c\
     c231347a512f325076ca91e542aea07b380f324d09478f168e0560ed683250149e77063cc77fb7c2174d99e8e4683ff1beed7e3295eefc43d646ac45\
     91d6bb6b8f7d1e9d6cdbe551a5ec6d916e930f308ed5751254953b4f96dbbb6472c61281fbec5592f3b323ae6e1ca9d9fb751360cfaf44c5f55ef01d\
     0e48d2cb8e50b5f32fe20d1992",
        ),
        (
            "level7",
            "78da95574b72db300cdde314bc41f915a56d667c00cef8026d13a5cd8eb9ffa220a00f40d3513ad6d83229e2f3003c40ce58fc3853cd8fd519e7cd7d\
     35f70ff1e7f36dbba629c3fd55efbcdce9b8359fefe74d6dcbd9f9f6b4147bbbb70dbe8a4929c2cf5fbf5fdfd6f73f7f3fbebe836250d6a100cfaf6d\
     81ed4ad304cf0fe103e88eb47345e5cefa0be5a0ec5ef571948b42fd6201c5af9de74da33036fa0824a134410abd82abce5910126ef70d56fe462dd9\
     5ba8a67d8e87d0fe2d6afbef6a7c20bc574646588b12ab09930394d514d60e8c5d440a0e3a90d1063a4d229729002f486329144de86c53db26e9f874\
     11a655e3e604eb1687223038ef589b8bcd4a46f7dcab87ac1b23e2ae62777a550cb98d5f6c7bb23330aed28be3be57edd302e47d55c0e08204d1c565\
     9c81941d45a24dd0ac264ed2071091adcd9e220fb5624a69ac805d1901da70fc38603884a53c8302eaa505981c6cf81f6490fc186450394ce78acc7f\
     5c49f63f0a1b6ddc898452ed8c041a3f5fc55965461744996773cab032b0a48d2c3fb7731cb3013c9619cbdeaa629e2e3351c3f531427a227e90f974\
     9e3853acb3044f38976170642bd78ecf430ed07614ffa8d4e15442d67eb98f0cd00fbeb28a18ae00188049f4b9ff196812d5b2a0fcf52c5e957844a7\
     d15ea70853eab0dc4785b3840414a2c7b8116853ced0e703e3a12c9cc3f27d68ce63850aea7657248e1a304329e95899d2d4429e160f0a1d66282944\
     b9d3924e45b46cf167b0f09ae7005247a7f2b105e5253e650c95682bbbb19f6bc91013ec045018d463175d8f01c8c29e9c8b8a6b9aae5abae2bd6e78\
     69f574aac44decdabaadef069e95ebfc254109110fa55c753ea3ce7cddd70acf0de54cb96427d5b769d6a87be3f33e422740b87ae42f3655fbfd7cd5\
     c1dd8551f71f55542b9c344710004baede87a682d51ce0361c4e561e344479790916a8bc38012eaa0bb4acc6d9e191681e42c35570ca5982d5a3af88\
     eb90238b09971366df86697adb4728bca648131d57bcc04e05cfe785073b61efda53de9c9f4cc85505a26f073282794a57c959042974cc51b98e330f\
     c2dcedfa370c5c0d8e58ae988e7fcb20541e073972bc1eef02ed2e3a5a5639b9514aab957055b1637064715595e5ad6a7130be8446724d11d3a9e4f8\
     59bdc840dd2847960bb982eee13cc834251cdd5b381680b5a3c9405178d918f018ffdd025f3465a293bdfda4ebb6fb642addf887ac4d588b22ad37d7\
     6edb3c1aedb9cba34addda22dd661f601cabc7495055ee142db777c9e48c2502f7ec5592f3b323ae6e1c69d9fb751360cf1f898aebbde23b1c90a497\
     0da166e73fe20d1992",
        ),
        (
            "level8",
            "78da95574b92e3360cdde314bc41f815a56d57f900acf20526e9e124bde3dc7f1110d00790e896a7acb26552c4e70178809cb1f871a699bfaa33ce9b\
     6735cf2ff1e7f7cff59aa60ccf4fbdf3f1a4e3d6fcfe75dcb4be9c9def4f4bb18f67dfe0ab989422fcf8fb9fcf9ff5d7bfff7d7d7f07c5a0ac5d019e\
     af7d81ed4ad304af0fe103e88eb4b3a27267fd8d725076577d1ce5a250bf5840f1f5e479d7288c8d3e0249285d9042afe0aa73168484c7738595bf51\
     4bf6169ae99ffd21b47f8ddaf65b8d0f8477656484b528b199303940595d613b81b18948c1c10964b4814e93c8650ac00bd2580a45173adbd4b7493a\
     3e5d8469cdb839415de3500406c71d6b73b15bc9e81e7b6d97f56044dc5dec0eaf8a21b7f18b6d4f7606c6557ab1df9f55fbb40079df1430b8204174\
     71196720654791681334d5c449fa0022b2addb53e4a15e4c298d15b02b23403b8e5f3b0cbbb0946750407df40093831dff9d0c921f830c2a87e95c91\
     f98f2bc9fe4161a38d1b9150aa1d9140e3e7bb38abcc380551e6d99c32540696b491e5c7768e6336806b99b1ecb52ae6e93613355c5f23a427e20799\
     4fc78923c54e96e009e7320c8eace57ae2f39003f41dc53f2a75389590b53f9e2303f4839fac2206f77ea845497eee7e0c34896a59507e3d8a57251e\
     d169b4f729c2943a2cf751e12c210185e81a37026dca19cef9c078280be7b0bc0fcd71ac50413d9e8ac451036628251d2b539a7ac8d3e241a1c30c25\
     8528777ad2a9889635fe0c165ef31c40ea38a9bcb6a0bcc4978ca112adb21bdbb99e0c31c146008541dd77d1f518802c3c937351714d937f1ff0cbf0\
     d2ebe950899bd8b5755bdf0c3c2ad7f95b8212222ea5dc743ea3ce7cdfd70acf0de548b96427d5b769d6685be3f33ec249807075cf5f6caaf6fd7cd5\
     c1dd8451f71f55542f9c344710004baede86a682d51ce0311c4e2a0f1aa2bcbc040b545e1c0017d5057a56e3ec70259a4b68b80a0e394bb07af41571\
     1d726431c1fe513a72b156b38d50784d91263aae78819d0a9ecf0b0f76c2de7aa6bc39bf9890dbebc947758166f294e076462f035a5f0750aae3cc83\
     3077bbf31b06ae06472c57cc897fcb20541e073972bcedef02fd2e3a5a5639b9524aaf9530bf1f9436d04abe346d7bc6c1f8161ac935454ca792e367\
     f522036da51c592ee40aba87f320d39470746be15800d68e260345e16565c07dfc770b7cd394894eb6f693eedbee8ba974e51fb236612d8ab45e5d7b\
     acf368b4c72e8f2a6d6d8b749b7d8071acae93a0aadc295a6eef92c9194b04eed5ab24e7e789b84ee348cfdeef9b007b7e252aaef786ef7040923e56\
     84ba9dff03e20d1992",
        ),
        (
            "level9",
            "78da95574b92e3360cdde314bc41f815a56d57f900acf20526e9e124bde3dc7f1110d00790e896a7acb26552c4e70178809cb1f871a699bfaa33ce9b\
     6735cf2ff1e7f7cff59aa60ccf4fbdf3f1a4e3d6fcfe75dcb4be9c9def4f4bb18f67dfe0ab989422fcf8fb9fcf9ff5d7bfff7d7d7f07c5a0ac5d019e\
     af7d81ed4ad304af0fe103e88eb4b3a27267fd8d725076577d1ce5a250bf5840f1f5e479d7288c8d3e0249285d9042afe0aa73168484c7738595bf51\
     4bf6169ae99ffd21b47f8ddaf65b8d0f8477656484b528b199303940595d613b81b18948c1c10964b4814e93c8650ac00bd2580a45173adbd4b7493a\
     3e5d8469cdb839415de3500406c71d6b73b15bc9e81e7b6d97f56044dc5dec0eaf8a21b7f18b6d4f7606c6557ab1df9f55fbb40079df1430b8204174\
     71196720654791681334d5c449fa0022b2addb53e4a15e4c298d15b02b23403b8e5f3b0cbbb0946750407df40093831dff9d0c921f830c2a87e95c91\
     f98f2bc9fe4161a38d1b9150aa1d9140e3e7bb38abcc380551e6d99c32540696b491e5c7768e6336806b99b1ecb52ae6e93613355c5f23a427e20799\
     4fc78923c54e96e009e7320c8eace57ae2f39003f41dc53f2a75389590b53f9e2303f4839fac2206f77ea845497eee7e0c34896a59507e3d8a57251e\
     d169b4f729c2943a2cf751e12c210185e81a37026dca19cef9c078280be7b0bc0fcd71ac50413d9e8ac451036628251d2b539a7ac8d3e241a1c30c25\
     8528777ad2a9889635fe0c165ef31c40ea38a9bcb6a0bcc4978ca112adb21bdbb99e0c31c146008541dd77d1f518802c3c937351714d937f1ff0cbf0\
     d2ebe950899bd8b5755bdf0c3c2ad7f95b8212222ea5dc743ea3ce7cdfd70acf0de548b96427d5b769d6685be3f33ec249807075cf5f6caaf6fd7cd5\
     c1dd8451f71f55542f9c344710004baede86a682d51ce0311c4e2a0f1aa2bcbc040b545e1c0017d5057a56e3ec70259a4b68b80a0e394bb07af41571\
     1d726431c1fe513a72b156b38d50784d91263aae78819d0a9ecf0b0f76c2de7aa6bc39bf9890dbebc947758166f294e076462f035a5f0750aae3cc83\
     3077bbf31b06ae06472c57cc897fcb20541e073972bcedef02fd2e3a5a5639b9524aaf9530bf1f9436d04abe346d7bc6c1f8161ac935454ca792e367\
     f522036da51c592ee40aba87f320d39470746be15800d68e260345e16565c07dfc770b7cd394894eb6f693eedbee8ba974e51fb236612d8ab45e5d7b\
     acf368b4c72e8f2a6d6d8b749b7d8071acae93a0aadc295a6eef92c9194b04eed5ab24e7e789b84ee348cfdeef9b007b7e252aaef786ef7040923e56\
     84ba9dff03e20d1992",
        ),
        (
            "strategy0",
            "789c95574b929c300cddeb14be41fcc118b653d50770555f20c90c93ccceb9ff22b20458329e21a9a6ba691bebf3243d09672c7e9c29e6dbe68cf3e6\
     b999e787f8f3e76dbfe639c1f355efbc3ce9b8357fdedb4da9cbc9f9fab414fb78d60dbeb2897182ef3f7ebebe6defbf7e7f7c7d07d9a0ac53019edf\
     ea02db15e77928880fe103e88eb47343e5cefa1be5a0ecdef471948b42fd6a01c56f9de755a33076f21390845c0529f432ae3a674148783c7758f91b\
     b5246fa198fa391f42fbf7a81dbf9bf181f0de1819612d4a2c26cc0e505655583a300e113138e840461be834895ce700bc208da55054a18b8d759ba4\
     e3d35998568c5b226c7b1cb2c0a0ddb13637552b19ddb6574e590f46c4ddc5ae79950db98d5f6c7bb40b30aed28bf3be57ede30ae47d51c0e08204d1\
     4deb3803293bb2449ba0d9cc344b1f4044b6547bb23c548b29c6b10276650468c5f1e384e11416d3020aa8971a6072b0e27f9241f4639041e5309d13\
     a692a468ffa3b0d1c6834828d55a24d0f8e52ece2a33ba20ca3c5b62828d81256d6479db4ed3980de05a662c7baf8a65becd440dd7c708e999f841e6\
     533bd152acb3044f38976070642fd78ecf430a507714ffa8d4e15442d67e798e0cd00fbeb28a29dc01300093e8f3f833d024aa6545f95b2b5e957844\
     a793bd4f11a6d461b98f0a670d112844d7b81168734ad0e703e3a12c5cc298136e7a4da6827a3c1589a306cc504a3a56a634d590c7d5834287194a0a\
     51eed4a45311cd7bfc192cbc962580d4d1a9bcb6a0b48ecb1e1e1d476decc671ae26c314e12080cca09ebbe8fa14802cecc939abb8c6f9aea52bdeeb\
     86975a4f4d256e62d7d66dfd30b055aef3b70425445c4ab9e87c469de9beaf659e1b724bb96867d5b769d62847e3f35e4605f629e492bfd854edbfe7\
     ab0eee218cbaffa8a26ae1c4650201b0e4ea6368ca58cd011ec3e164e341439497976081ca8b0670565da06635ce0e57a2b98486aba0c95983d5a3af\
     88eb9023b309b71366df86697a3b4628bce689263aae78819d0a9e4f2b0f76c2deada7bc257d3221cb7efb7a69073282691e4f206adc6ea4d03147e1\
     3a4e3c0873b7ebdf3070353862b96c3afecd8350791ce4c8f172be0bd4bbc9d1b2cac99d526aad84bb8a1d83238baba82caf558b83f12d34926b1a4c\
     c231347a512f325076ca91e542aea07b380f324d09478f168e0560ed683250149e77063cc77fb7c2174d99e8e4683ff1beed7e3295eefc43d646ac45\
     91d6bb6b8f7d1e9d6cdbe551a5ec6d916e930f308ed5751254953b4f96dbbb6472c61281fbec5592f3b323ae6e1ca9d9fb751360cfaf44c5f55ef01d\
     0e48d2cb8e50b5f32fe20d1992",
        ),
        (
            "strategy1",
            "789c95574db2f4260cdceb147d830006636fa7ca07a04a17486248e21dbeff220bf94778789f93aaa979ccc320a925b5da1606061615bf150bebc005\
     bca91f7b3e3ee31889d776e7c3303030d8ffba17151f46b48e786dae5d189ff3931082a7dffff873cde5afbfffd97ebda2045e6f031f4601af875f61\
     1cbb17c9a13d83b7c6cf82046bdc8b716afc2eed715ec11bdc6c68cf7aafe2c3d873e3ac779e164641c2c22d7a0905d61a52372c7cc02adfbc213a43\
     1515f57e28c11e593bff16b8c111af28828cf27661540ca325de9050c447b57f5e11064b0f90f72ca70b78c53c0e24ffd0ce7e180505159309b467b9\
     9d57e56241859d0295230f496170afc49af5c4db81eebd57afbb1641c4bee5ee8e2a8137f912df83994870d5515ceba76917662ae055a32f016a10ad\
     9ffb15b86714248d36af4828f0a38e8154662b1646d2873e8c1842df8084d2039437f076c1705d16e2440d501f469500f77c3d5e115c1f646a6a9857\
     54ed6a05af08e67f34366f388964618d326fb0d35b9e9bca782451d7d914221501b660cf92877b3bfa3e1bd0779bc9dd47574ce36b25b6706d3da447\
     4fd2485700f789bbc41e9e2c0c6b23758e1cedfae0f3210e54515afe694a474ac93afa70cf81f6c1554cf8e10d800e9809bc5e71742ca96e99072bbc\
     21cddb145ec2c2f0e6bd448452bbedde6b9c790854b1e74ede0af68c31467ad683e0d178380d7d4e789935095522d354cc1bbca385510f638da5828a\
     303b6ad01186d29734e184d15393d174e45fc0da33a669206de361f27b04c5b9dff6b43c38aa4818e7395e617da0930092807aed6ef07ea00f5f5357\
     63a5f31ac6b791def0de43bc2cac4dee19cedfcd550fd1b2b09a4515d6bd1294bae2ab956b5bcf7b467c9f6b497443ba4b2e98b199db0ba3a09e83cf\
     399d153a54c857fd6e88e6bfd76b9bdcf3b23d3721b58c14264f0a60cdd5a7684af066a0a52b4e8a080dd55e4e83454d5ddc00a7660aec1953b4774e\
     be178a5d1b8e9e07d34a5f95d72e47260caf0af3398679158239ab6df48e2e7a51d835c973711661a7fc2d4fca9be20f0a59cfdbf56b1ce80cc6b1af\
     401ab97d93c28339aaf47114212cd3eef986b13006eb6861243cf8377552e5cc2481d7eb5da0a2c0db8914467bbe29656184e1ad63fbe0e8e6aa4d95\
     ef19711cdea1d15c73c3a402e30d53f32243f5a01cdd2e0905bcc1864042532ad073841758637acaa0a1f07430e025ffed4cbf18ca09bc5de327bc8f\
     dd1f54e9c13f7b4641885653c211da72e8516fee5d912af5188bbca122ba81fab9fa56824de78edec878d74c2e5816d89f5e25a53e1fc4f5902383fd\
     41456ad79aba3e1d907eaf7003f12aa378cf28a8d8f3bfe20d1992",
        ),
        (
            "strategy2",
            "780105c1b9ade5300c40d15c55dc0e4cea6d7f52032ec0001bd0462d99d57f30e72882a03c1cae68c41c5b1cae68c49cddd88dddf87e7fc12a872b1a\
     3167374e431084dd110461771e4ee3a73158e5e1704523e65cc6699cc669dc7c3eef9072a9cdfb982be5529bf73157caa536ef63ae944b6ddec75ce1\
     c62a8220ecce693856d98dddf87cbf21e5529bf73157caa536ef63ae706395ddb0c5690882b03bce8d4a0c2997dabc8fb9522eb5791f73a55c6af33e\
     e60a872b1a31e7321c411076c7b9b18a2de23f09bbe10882b03b0fa7b11b5611046177def11d2ec3b9b98cc3158d98b31b378eaa04471084ddb98cdd\
     388ddd380d5bfca284878707411076e7461104451104c589af18ace23856110461779ccb78787d35d8e2c679380d411076c7510441f9bc3458451084\
     dd398dddb88c07c72affbeafb01b972108c2ee5cc66938cec39f7cc26e3c9c86556e1441509c07fdfb04c716a77173b8a211730e573462ce69ec86be\
     832dac628bc3158d98f3a008827219b6f86948b9d4e67dcc9572a9cdfb982be5529bf73157701441506e6c71638bddb88c8ffc85d3b0852008bb7319\
     8220ec8e556c71b8a21173e2e75f70acf22008c2ee9c86554e431084ddd1f7bf9072a9cdfb982be5529bf73157d80de7461084dd71ac72e3bcbf1a52\
     2eb5791f7305411076e7e6e1326e6e0441d89dd3f87d3e21e5529bf73157caa536ef63ae701ab6385cd18839872b1a31c716b6500441110461773ebf\
     bf9072a9cdfb982b38a7f1609587dd50044179f8440d2997dabc8fb9522eb5791f7385cb385cd188395679b8110461771eacf2917748b9d4e67dcc95\
     72a9cdfb982be5529bf73157caa536ef63ae600b67374ee3321e0441d81d5be85f48b9d4e67dcc9572a9cdfb982be5529bf7315778500441b90c4110\
     76c72ab6b8395cd188397f9f5f702ee3c6d90dc72a872b1a31e7f78e21e5529bf73157caa536ef63aea00882a20882e258c51697f1e0fc7d35a45c6a\
     f33ee64ab9d4e67dcc9572a9cdfb982b5cc6e18a46ccb185551e76431104e5e1f37d87cb380d411076e7704523e60882b03b8a20288a202897a1fa0b\
     8220eccee18a46cc7970acf270b8a211736cf1fabdc28373b8a2117376c316872b1a31e7346ca1319cc6e18a46cc110461770e573462ce6958c52a0f\
     ef9786944b6ddec75c2997dabc8fb9522eb5791f73a55c6af33ee60a8a20283756510441395cd188398220ec8e2008bbe3fc7b69706cb11b9771b8a2\
     1173ac7273196f092997dabc8fb9522eb5791f73a55c6af33ee60a0f97b11b8220ecce650882b03b872b1a31e7704523e6fc7b7dc2c36e1cae68c41c\
     5b58e5c1d98defef171441501cabd8c22a56b98cc3158d98f3f7fa17522eb5791f73a55c6af33ee64ab9d4e67dcc9572a9cdfb982b1cae68c49c9b87\
     9bcbb08a2008bb638b770c97f1600bab5cc6e18a46cc711e3eff62385cd1883956b1ca6958451084dd395cd18839b6f87cdfe1704523e69cc6cd69d8\
     e232766337fefe5ee1704523e6389771b8a211739c1b451014451094dfbf7748b9d4e67dcc9572a9cdfb982b5c862d0e5734628ef3600b451014abe8\
     fb134ee3321e6e1cab2882a0d8e2fd7e85d3b8b18a2d0e573462cecd6e0882b03b9f6f0c2997dabc8fb9522eb5791f73a55c6af33ee64ab9d4e67dcc\
     159cdd380d411076e7321441506cb11bf11d0441d89d87d3388dcb7850044179d0f817522eb5791f73a55c6af33ee64ab9d4e67dcc150441d89d0741\
     1076471104e5e1704523e65865377e21e5529bf73157caa536ef63ae944b6ddec75cc1b9d98d9b1bab58e5323ef20d56110461772ec379b8b1c54d8c\
     ef9072a9cdfb982b383797a10882e258c516b6f8c9bf9072a9cdfb982be5529bf73157caa536ef63ae944b6ddec75c2997dabc8fb9c2652882a0ecc6\
     c3e18a46cc395cd188390fcee7ef1d1441506c2108c2ee58e5e13476e3e62daf70198220ec8ea30882e29c8673b8a21173fee22fa45c6af33ee60ab6\
     385cd188398a20280f3737872b1a316737fe7e1a0441d81d411076471084dd510441b98cdd50044179f8f7926095c3158d982308c2ee3c388220ecce\
     e18a46ccb979490c2997dabc8fb9522eb5791f73a55c6af33ee64ab9d4e67dcc159cd3b08ab31b0fa7711adf770c56b185551441506ca10882e25825\
     fefe055bdcec8622088a7319bb2108c2eefcfdbe21e5529bf73157caa536ef63aef02008c2ee58c516872b1a31e7340e573462cec3effb092997dabc\
     8fb9522eb5791f73a55c6af33ee60a37378a2028872b1a31c7b98c075bbcdfbf7019ce659cc6e18a46ccd98dddb88c97c67019370fbb71b8a211736e\
     0441d81d41107627ca5fb0c5cd836395dd7870defa176ca10882b21b0f378e552ee3f3fa0b2997dabc8fb9522eb5791f73a55c6af33ee64ab9d4e67d\
     cc151e0441d81d411076e7321e1e0e573462ce6efcbeaf9072a9cdfb982be5529bf73157caa536ef63ae70731a8220ecce8d2208ca8d2008bb638bbf\
     ef37a45c6af33ee60a0fa77119b6100461776e1c5be8e7136cb11b8a2028bbe19c862d1c15098220eccee18a46ccb98cc3158d9873b31ba7a10882f2\
     d17f411104e5704523e60882b03b37b678b085553e6f092997dabc8fb9522eb5791f73a55c6af33ee60ab6385cd18839872b1a31c7b9b98cdd703e3f\
     0d8a2028b6b8716c71190f56798b06451094ddb0c5c36558c5160fbff80a2997dabc8fb9c2832008bb73198220ec8e556c6195c3158d98f37d4b78d8\
     8d07451094075bec86a3df6f48b9d4e67dcc9572a9cdfb982becc665d8421084ddb1cae18a46ccb1cacd4b6348b9d4e67dcc9572a9cdfb982b0882b0\
     3b97b11b872b1a31471104e5344ee321be82556e4e63379c87ddfe03e20d1992",
        ),
        (
            "strategy3",
            "780105c1b9ade5300c40d15c55dc0e4cea6d7f52032ec0001bd0462d99d57f30e72882a03c1cae68c41c5b1cae68c49cddd88dddf87e7fc12a872b1a\
     3167374e431084dd110461771e4ee3a73158e5e1704523e65cc6699cc669dc7c3eef9072a9cdfb982be5529bf73157caa536ef63ae944b6ddec75ce1\
     c62a8220ecce693856d98dddf87cbf21e5529bf73157caa536ef63ae706395ddb0c5690882b03bce8d4a0c2997dabc8fb9522eb5791f73a55c6af33e\
     e60a872b1a31e7321c411076c7b9b18a2de23f09bbe10882b03b0fa7b11b5611046177def11d2ec3b9b98cc3158d98b31b378eaa04471084ddb98cdd\
     388ddd380d5bfca284878707411076e7461104451104c589af18ace23856110461779ccb78787d35d8e2c679380d411076c7510441f9bc3458451084\
     dd398dddb88c07c72affbeafb01b972108c2ee5cc66938cec39f7cc26e3c9c86556e1441509c07fdfb04c716a77173b8a211730e573462ce69ec86be\
     832dac628bc3158d98f3a008827219b6f86948b9d4e67dcc9572a9cdfb982be5529bf73157701441506e6c71638bddb88c8ffc85d3b0852008bb7319\
     8220ec8e556c71b8a21173e2e75f70acf22008c2ee9c86554e431084ddd1f7bf9072a9cdfb982be5529bf73157d80de7461084dd71ac72e3bcbf1a52\
     2eb5791f7305411076e7e6e1326e6e0441d89dd3f87d3e21e5529bf73157caa536ef63ae701ab6385cd18839872b1a31c716b6500441110461773ebf\
     bf9072a9cdfb982b38a7f1609587dd50044179f8440d2997dabc8fb9522eb5791f7385cb385cd188395679b8110461771eacf2917748b9d4e67dcc95\
     72a9cdfb982be5529bf73157caa536ef63ae600b67374ee3321e0441d81d5be85f48b9d4e67dcc9572a9cdfb982be5529bf7315778500441b90c4110\
     76c72ab6b8395cd188397f9f5f702ee3c6d90dc72a872b1a31e7f78e21e5529bf73157caa536ef63aea00882a20882e258c51697f1e0fc7d35a45c6a\
     f33ee64ab9d4e67dcc9572a9cdfb982b5cc6e18a46ccb185551e76431104e5e1f37d87cb380d411076e7704523e60882b03b8a20288a202897a1fa0b\
     8220eccee18a46cc7970acf270b8a211736cf1fabdc28373b8a2117376c316872b1a31e7346ca1319cc6e18a46cc110461770e573462ce6958c52a0f\
     ef9786944b6ddec75c2997dabc8fb9522eb5791f73a55c6af33ee60a8a20283756510441395cd188398220ec8e2008bbe3fc7b69706cb11b9771b8a2\
     1173ac7273196f092997dabc8fb9522eb5791f73a55c6af33ee60a0f97b11b8220ecce650882b03b872b1a31e7704523e6fc7b7dc2c36e1cae68c41c\
     5b58e5c1d98defef171441501cabd8c22a56b98cc3158d98f3f7fa17522eb5791f73a55c6af33ee64ab9d4e67dcc9572a9cdfb982b1cae68c49c9b87\
     9bcbb08a2008bb638b770c97f1600bab5cc6e18a46cc711e3eff62385cd1883956b1ca6958451084dd395cd18839b6f87cdfe1704523e69cc6cd69d8\
     e232766337fefe5ee1704523e6389771b8a211739c1b451014451094dfbf7748b9d4e67dcc9572a9cdfb982b5c862d0e5734628ef3600b451014abe8\
     fb134ee3321e6e1cab2882a0d8e2fd7e85d3b8b18a2d0e573462cecd6e0882b03b9f6f0c2997dabc8fb9522eb5791f73a55c6af33ee64ab9d4e67dcc\
     159cdd380d411076e7321441506cb11bf11d0441d89d87d3388dcb7850044179d0f817522eb5791f73a55c6af33ee64ab9d4e67dcc150441d89d0741\
     1076471104e5e1704523e65865377e21e5529bf73157caa536ef63ae944b6ddec75cc1b9d98d9b1bab58e5323ef20d56110461772ec379b8b1c54d8c\
     ef9072a9cdfb982b383797a10882e258c516b6f8c9bf9072a9cdfb982be5529bf73157caa536ef63ae944b6ddec75c2997dabc8fb9c2652882a0ecc6\
     c3e18a46cc395cd188390fcee7ef1d1441506c2108c2ee58e5e13476e3e62daf70198220ec8ea30882e29c8673b8a21173fee22fa45c6af33ee60ab6\
     385cd188398a20280f3737872b1a316737fe7e1a0441d81d411076471084dd510441b98cdd50044179f8f7926095c3158d982308c2ee3c388220ecce\
     e18a46ccb979490c2997dabc8fb9522eb5791f73a55c6af33ee64ab9d4e67dcc159cd3b08ab31b0fa7711adf770c56b185551441506ca10882e25825\
     fefe055bdcec8622088a7319bb2108c2eefcfdbe21e5529bf73157caa536ef63aef02008c2ee58c516872b1a31e7340e573462cec3effb092997dabc\
     8fb9522eb5791f73a55c6af33ee60a37378a2028872b1a31c7b98c075bbcdfbf7019ce659cc6e18a46ccd98dddb88c97c67019370fbb71b8a211736e\
     0441d81d41107627ca5fb0c5cd836395dd7870defa176ca10882b21b0f378e552ee3f3fa0b2997dabc8fb9522eb5791f73a55c6af33ee64ab9d4e67d\
     cc151e0441d81d411076e7321e1e0e573462ce6efcbeaf9072a9cdfb982be5529bf73157caa536ef63ae70731a8220ecce8d2208ca8d2008bb638bbf\
     ef37a45c6af33ee60a0fa77119b6100461776e1c5be8e7136cb11b8a2028bbe19c862d1c15098220eccee18a46ccb98cc3158d9873b31ba7a10882f2\
     d17f411104e5704523e60882b03b37b678b085553e6f092997dabc8fb9522eb5791f73a55c6af33ee60ab6385cd18839872b1a31c7b9b98cdd703e3f\
     0d8a2028b6b8716c71190f56798b06451094ddb0c5c36558c5160fbff80a2997dabc8fb9c2832008bb73198220ec8e556c6195c3158d98f37d4b78d8\
     8d07451094075bec86a3df6f48b9d4e67dcc9572a9cdfb982becc665d8421084ddb1cae18a46ccb1cacd4b6348b9d4e67dcc9572a9cdfb982b0882b0\
     3b97b11b872b1a31471104e5344ee321be82556e4e63379c87ddfe03e20d1992",
        ),
        (
            "strategy4",
            "7801335430004243854205fd344305432385903485902c244e512a149999997385a4a0ca388580b51b2814a52318852061734323906a64635d434012\
     1014a8606a6ac29598949c929a969e9199859fc515a800340b6e01507f1a4800e22e533333ac064134011500bd83ecce34a0e5860646042ce7427177\
     1aaa76a0b940438d2c0db880c6a7a1f91c642392634d8c4cb8c02604820c4209bd40a0a8a1a101179209ae21d0608590405bcc8d0cb80a154010ae08\
     e87e68acc1e8340523637078a7414206c9b540130b158ccd0cb98066812c2c440b0c9811a6c6865c68810c74035837d8484b33632e8800b263c15101\
     32d4c2c014240d361da83a10c969850a8616a65c69d07808440a03040b629ba109c89590d045c815c2cd7285848821a1b843f82a5001ec6d200171bb\
     a9810517245c917d0167a35b6d646ac905f67d214ac000059003d1d0c4127b0a04a78e40e4d006074d9a828919b21fb89062b610e49e40644da0cc64\
     6a8add028857b00528281cb3e0c10037ccd4dc820b25a09c40110cf62028fce18581a911f640e64249c3607d484e059b646a4042c606ba1156908093\
     1a2226808eb72014cf2829032d1291d39985a939571a2460c1b6815d8e903637c15e1a7061663388d9d05c6161463025a2065716b6903603970fc8e9\
     09a10391c4d05c02d4616868ce85450b34bba295e7c6e6c65c201994f20725e9409212b0d4760ac1e600548529102b4c8c09050096c004179f300e16\
     9b90728b25d0fc3444e6454978e0e2d4c48070128114a958b33bb68c63696cca058e22cc7803079a99b939177a7a8084078a0b2d8cb1970904ea9a40\
     7086720d4129c4813600532838d1412c43b10914e5a696465c28a10329a1900d41f10e28d1a1c4682034fe218105441616c65cc876a059895905995b\
     62cff65cae6865541ac41b307da0c46062ca052b000221810a97057addc4980bec42f4c23910255e4dcd0855e928e51e5ae305949f1056022581b536\
     6ab50e732022e71a1a112ca0908cc0c8ca85a8e91968a739e17a2d10d26e08442439530333947a1bdcd62884557c4646c8b1c2056d8560a45f60a56a\
     407c7a458d5c9861e0da1f5b8e02651c530b132ea400462eab618da640606e36e672c5da384983343490b29711726071a1a40b440007a2d402a0540d\
     6c3b601634185103c90508732c8d0d509bbe48f18ab58c0c543026d8c244af86c1ad3758130a88cc4cc02d3a488e470a3b94c83332b78434ec90dc9b\
     865ee45998e3682123d7b72918d501720c9a9b616f81a034b71185025ac95108c9c7e6908630a4b643ef6100458d0dc1a55ca0025af91b8825aa8c80\
     0d39b0c70be17d0110cbc4102c8c9226a1450a28af1813cab1d80307397315a2a47250ae05368c09060d7259830826248f011d6d81d291e12a841639\
     c8d905ec15a0f780ed41483185e45158150ecc000606d85a0628457820b4048437ff0d2db9f054cae0e20456fd9812ae7671b44aa1e50fd8b5a6c0bc\
     8894aca15e7385b6474d0c10b290a64a21b45a0433cd8d8cb9b0c715664b1025e79a991840aa77e4921c1296c080c3d59584a44fb4820bad39024abd\
     f82b0188cf310b2a487e2f04f6e1b8c02639414308e44e00e20d1992",
        ),
        (
            "mixed_flush",
            "789c1c907948545114c6cb18dc30c7d14951d31b96a8a9ccbdf7cd5bd44a065c32c4492897c8d0345033544c5b4c51a11424c32c534423117204c70d\
     8272203104972cb5a6c265d4c0648a32192373ebdcf9e3f1ce3de73be7fb9d837935e244351204445404514a11e1101510475488081c141116a12889\
     f0210ee4442d21ac820f9e1c22842082a1458d30a120404464190151150c8171a284786a35c14c077a4ab07520cb5116c25049020050030e841843c8\
     7ae149a11f200084f908901578c4039d441056039ac8238ef9711282941adc25c15aa54440120fa04002e34515a23c2380506478144351c536822c9b\
     2f307228413f660e54b482712c0f6d98eda0a6b028dc47c533370a009401c3d538b60a6755102026f0e7d8f904d89261c3fd3007728c45c38f7f9371\
     0685bc4ef219b43d58b5eae190fbc11216b4b73d3314faf741d2b9ebabfecbe3e69f95fae03bd9572db98da5f60e96a5e83fefb1bcebeeaf05d756f3\
     cbe15b4e0bf7d7677aebd35c6dc692b4be8b63cde553134367b51a8d22a96e71b7f7765c47cadbb6802767dcfccbbd0e1435cc7bef9fc8318d164d15\
     36bbec22bb4fc2ea86bbb1d5f8bbc2e01915589976332aa5a0cf7349a6eb33b6cb1dedaa9d9d3521aff8ad86fef13c4d424584aea33fd6f2d0b1267c\
     97d665757774664fe757290bf591b3b189df8b5e24840d67542b945f7d6682bb4e9cff986cab1f91a99327d7ea3b717160df5eea8a203b2e4a592d37\
     76360f3be832caf6b5bb3b6f15cf094366dd9b26bf47a7dfe57b1f59499719aaf4974f69dbe6b25a629499d32503e69e4aa52942ee55fe6df3a99be7\
     d6e3209bf59dc2e280e92b2e1ecf6b7d4b504c4ac1b1e5b24627bf2f8983533d3afe9afda1d0f94baad9daf8e6e898b01ce340bc499b13e755b31d99\
     f7f9c2d1b5916e5971eaf2685366fa4553c8c6de3d45b8e1f533ffa0d293caff000000ffff0226106006300445bd318806a638603600265060723436\
     3054b004c6b931306641e95d0198294009d10818a586c0b46d6c68044ee386e0446eae004a61a09807265b23b09019389d19033388313077189b83d2\
     19303981f20a305d9a9882d30f48a7092871806c35b000276a230303489e3000da067405285d814c300271c139c712a4019884816a812eb530563005\
     2668a0fb8c0d80369881b202289b803d07cacba686906c087612509f31303f806d0599001601a66873880d86a0dc0ef2963928275b80351999182998\
     017318500668ad11304f991a407309d01b462083c072a04c0ab4db18e82048e2071a636c0a5664022a5d4c4df2b842340fd5ebb57c9ef992b5ec4787\
     49f0a9e2cfbc4bb77fae7860dd6e7a7e764cf6be76d5a72e2b367047f2763b97b2be5aebf8864d6b85e821553da376b6d9fe3eabf9ea7f2d329bb664\
     d23da6bb8bca7dc48f7fb6dcf4cd21ff0647d10d2789155b5ba6733e88bdb2b0f9859bcb61adfce77cd1623be71e55ffc461b9e46778478fca922e05\
     9582e3dd0736341c7a9312b2f7f6db454e4e9296416d7fe62418ef3fbfb1e3ca496e59953f4cd98a87ba1ebade6217ff6a38492bfadcd2260fdbe92e\
     7517cd1c26a7a50766ecfd7b6cd9d9d499dc568697758d77fc686ec9faac56d7a7ca16fd555879b7995d36bbdacab0bf318fd4d8db5ebb9cb2fed9ee\
     debbf349459043a413cbf649862a729e1b35535ecde2d0b9f7a5fcb4528467736d91bcd6bf73ecf31fbc7ffa526ee71bfe0f7fcecb5545de7d5df5c5\
     eb42e54fd6e311b1b355e7893058145874fe5093aa99286455a6195e713734da68edb7d230e10b81265bb5faab175e38345fc5ddf24fe9ecaa676795\
     ade6649f50bb6e2250cb6079745f95b3fbc1173b276a2ee7bb261071b378eb99ff714b96bce6da22eadbbdfa2a000000ffff3206c6a19921b8783704\
     15cc06d0a2d20294ba80e91b98f04d4c4d152c0dc1e5bd8901a814052a3507256060b907a4802a4d40c9d1cc125c9118199b4312a905540e98d6cc0d\
     152c80089845805a4d14c0090b68989931380999181a81330928f9025326a8ea300695cd262061603205252220368714e4206c064ab80aa0a2d81262\
     37d0026363480d00740628f99900739b39d4d1c0ac03ca6860264827a84e0126730b2813682e28f780ac057ad31818028666403ea8b63087543d26c0\
     7c6b062abfc1e104cac88640ff980093bc11303b1883323c28ec8055918919c809a072c214ec111333505d09b1016828a89e016549338b99a69b9b7a\
     af9f64113728b8bf866d4dc124e993c7e66a3cd0db6e736ab6e00e46c6d0da55c7dcf2a79d595e12a926ff4a4ea7c0d456c5ecaa59a57976ed3c3d97\
     653b6313cfc9ddd72fed3b65789effe984e2e00d2e6bd785346c6ad9beee6ebb638161df459796ea4d22c74e68f39d3836f38fa6f42973e947f113f3\
     fba7bce9e6fb1934d73ea2e0a7c104ce276e0fbbcf72453ddf7474e25556c9a0ee9f8d3a670f163bd49fed3f64aac4cefeb2efd0ce9f779fbcbb30e3\
     e5d60f16025cbb2a0a9db3a283672c3837c75259ef27dbbbecc603d7b467ef67966d5e2cc663bcf662d8c62d0bbfba31bf3f53dcdf2ad6f422a5b543\
     d473fdb9e6690955f3d8fe349e3367fb782f2ecdbefae3ff4dd1821f5b4516a63c88617478a0bbdfe8a3dccb96b7af179738b14eb37ef3d8dba63f69\
     5af7934b9f2a3fd65fbf637cd192ebfa5ed389452276d2ca0f76aec8ba305749fec9dfc294cdcbf40a43789f04b4264e12fa7dfdc2eaca8659b6edb3\
     96e7bee5da21b4ee5a91d9d9b6a4d56bfe35f9be63df7022352848deae6df1d34fbc4f8f455ee8546f4d68fef06e61f0f6232b772ed19fc4b6120000\
     00ffff030081021d0c",
        ),
        (
            "window32k",
            "78daad5d5992233972fdc72978034560c72fcd780098e50524e5c448f907ddff438135dc1d0e32c96c9bb6e9aeaa2c32028bafef3dfffab93dbe6e5f\
     dfed9fff38f6db2e6f5fc7edebe7f67fffba056744ca7fb0dfb6f37ffbedb8c5f37fc7edfe75f36e17fff95ffffdfdafe3dffff3bf3fcfff4bf4bf7f\
     7ed451fe73bbfddfbfc7a79e8f70fe737db90fe2fcfe233f01f368e0e7acf9f5238087393f36dd0ef613cf2f424f129cb87e714ceb13d1ef2913c4b9\
     30e3f552f99afaf8e9a6bd1acb307ee4fcf1fa4ff9b0f3dfce2a31fe147ddd717ec6f953e7cfc4f3b3a488e08fc7f2fea007aa9f1b9413e099c6f7f5\
     bf547f43eadfaf255893f1c1e70732cff39d1fe9fc7f17b6f1f2f4dff5fbcf1fcaabe9bc1779dde0e796d74fe0e3f3eb9757cd1ffed38ec9f919e722\
     072f986377877b0a17eea8dfebcdf851f873e321ea97944771fb7ead66f9cbf0a7ce7fe0872bb58bba068fbc6dedc48cbf60769bdf63fc3a7f27fa84\
     f317f1b66faf7646d4f5abe72d9d7f25dd4c5e46f82ee088f4ff8cf9a9ec8ed71b7df9f58b473932d64a319d9ff33fc11b805dd21bdc8be9d697935c\
     76b6bc66905ee0cd4107f9805fe2d41bb6a7d89cd48ccc3029fabcdae0b5633d0adc327cdffca645ac4f19dbe7806ddf8311e577c64e03839957d8db\
     57fb574d1d38ccd7d7e755df7651ff102c5d59b8f10cd79152c07e306f13eb29ae2b61ce0f9e4c1258666035ceaf3bbf349cd7b83ee3510f73aad7ce\
     f9b602f89ed6a51af75d5ac1dcfd628debba9dff04b7895ffa12b0c4d09e96cfbb9ec1c87a05bffbd32243755a0ca5053a68f77e4eea965c2b6bf827\
     13e53d8f7a01cb993eedc92ea7c73cc0f9288be94e77412cd16525b2ddb6ee43ef066f24d843f4e679639c7ceb1615935b1fbfaed023bf8415c3895d\
     8b30bed57bfe3b04b49bdff5e1c6fa48bd0b78641f6d5713343bc1edb34dc13ee5fe057f23042bea9e1ef5042353373e2a9c36ee4047a47a5d70dcf2\
     e678786cc01eff4c76f3b8c9d3a9bf5ade7ef3a137019727decac347f01bf505810553c1bc1f91aded7df5dce7176faedad06200199b723d920bea93\
     239be0fac2bd4066f0fc03ab3eba12c053a1374cc4e8ebcd0b684aaadd28160efe5890125ddc6bf753ff5403220af062e0f8f261a57b7950e0f940a6\
     a59ed2ebe29d979b9ca588e3a07addce40011d01740aa021812ba0a416f8f08e3fea7ea0dab8f3ffdd797c1ee47b6333c4e51bf6f3c31ee820971547\
     61d577f1a2d752a7b631304c3c7fa935b009652bd0eb742be534d8e7a33fea377a89ec7783afc61dfc6c2277ce6d9cbfeda706ad37d8e5a045b5f6e3\
     9a95c5e86fa7cec8a97b4f7437267ba7a1bb07b60ee737f9b19df2a218da6332966c98b09fdee9d1c272b834f7768e82d1228da8b8fe1badb4392d7f\
     bdb575d9a145051732d8b2fb689fe0971d75af77fd46c457968d9e6a7854ce1f5067ec1daba32d76753667e797ab0d866ea21e0b66b97aaa9a4ed765\
     7fff9c073a71f0e3ca8b8f7d7246acc3c6a36e5062dec0872be5ecb7e18ea3a5eb4a3bc7e64023893dfd8b41f794e6ca3d3036d0460b707acb8f4ce9\
     830a7bd908d621a14375fe5a874d1cd807e2f423a74bbb407f0da72a3556fb39dff78d0385b3d1725e72c270da79bb0b2ed4aa89db3056e7df506a13\
     9f38ac743b86198016c4c0d353f61fded29c041a554206709c9928a95e71e71df31a20fc688e6d981d58a5281621b5bdcd5f1c4ef3dad3f611331613\
     678dc4c1360a78bed115002124bf53026743ac6f0527c35fb94e1c19073dbdfe0c67c1df41afffc0f196ddaca0c77355b9c97ed61a81be0d39c472df\
     d1efd85ce1a167bbdf09ed7a1ef668c1098806ceff94672e4d379bcdf1b1df0d3e08a63c77f4cc2e2f90156964ee38c43e73a945c6c244cad0c4f48f\
     cb1f7f9abaea10714cf8cded69be52f1868a1bcdeff65f636b2c50ed03bc77ac7549695c4d63234d98cbdb3b29a86dba77f70dd7119da108bfa9ec72\
     79dbe0b31debf9e8f8ff9c15062d56795d5b2cf0b62d3559848d82b8bd624e163189f70a9fcf58ff0f4711bb2a05a0399803162b574df55bcebad98d\
     8403087068deb09d386505fb508d5131fff906ed01967f860921818a3cc3bb72c5485923d68be7e48e5c22b2db24d5d8b582dfd86d3a761a4a7ef2a2\
     b3e96e35d59f290a52bed7921e283986db7c2eb894bfadc2541f5223b829a0cc9ff45146589f0fec5eaae6e7f46ad6621772991f9cb5c79b6cc6e467\
     14d84161eefa51ab3cf00c34923daaffda37ff6131a65ffa54cf5e3a1dd18e9c27b0dbd08a83c3bb3baed8407c27fb6e4a6ea26e4fb36475a38e9b96\
     bf7f1f786ccb7d6ff632d7b747a306575ea8f351b2641fe8a081bfc446a4f6fcf4ee1c6b780dc34418b1b4b22c2aa6658bbd7b85ae27b86bd7a9b9bc\
     5c3eab8964b2afdcbb0d129bcd3bce3dd86dd3a6d44baf6f3ea61ce9fa2f69a518b6a9ad3c38275a995fd496aa97629c5ff55de7f9ba7f2d6aefa008\
     b26b2dea199a6c225a03538dccf5752459478baa72a0837e94145ecfff7eabd7186fa821864b9e978176eea35a52bf40e02cf171950c41fce2b3be9b\
     058511077aeaf306636b0483c21e9b185436af8961c2770d1daff101ce7c649fb98d8f5c7e716d45d04e3ca938d41876f2a4b1142e22b6dd8fafc992\
     9c11421a613ad86554c1df9c8823da2ef6e4ba82b9a8d79a30df93d72c9edae88fbacdc7155c907ee2b509cb1a39344fc8eb656f67cdf6eb6a613b38\
     2d60ad15b5cf820dbe4b0653abea424d50ad2f39d2cc586345637d2ba5d4eedf3775659af74d228d261b30a6f5a3ed6485e3483cb33f92ae5f8a341d\
     d3fa20bbd95a53f9bb850c8fbe58ae9428c677213c443a432ad112fe6a1b512c114c10c7f0bad4ca8f27f1ba35a9fae71c75876b6b1117de7b085b6c\
     180c0cba99e6fc5d3e2d41e0cf38aea64b2ead38df7a475c63172fb8d1bbc07dce7b2bfe946552d2b6adaf711c6a30e71c47adf31574ab47bd08bc89\
     f6b4be54b675651bcecc06f5d9ee5fbd82832bc0dad84f6ec3b8dba47b53d6c1195cd96eb59c47ebdeca7a43e25485e867c59fd9c768585f114bbb63\
     6e0bb52b3d877da8e8968a3f667b82380788b87b80c3d8baf1892f168fdf944efca6363b3fc974d0b0fbf7efb8ffdeb8baafcab536e45ec230840959\
     2ff3b2ed2ad0194547af1b596f9de0604ee86f1ef3cb06d9abe1d0c5b33d98f3fc78ffa101271571144e1423a2bc45dda36257701f34dec2a6dfedd5\
     c33b87a060b968653f28c872c9101fe9e4b7d2a6fa909f29f040917a45b9b0d7ea5ead596e80d8022c009126ea6bd47534b540d0723fb60f999dc4e8\
     4cc3cdbe4f198d951e57e07139bf17e0bdd2f3022582b6abf679d71641d6b0a7412983fba80683ea6cc0e91f67c8eac5b5a0c708ca4e5f7b3c754168\
     3f72f282e21871742f448b75e7bd971b82cd81bbd433b733a7f52f6b1f1197c699c37dc59c6e172422fd7ef64a57f68b12f4161dd01e1b76c05269c1\
     1496d3a8764be5049fa7477a8a74906238e08300f240721204aebd967546f997af68ceb4421ab00ecc5b2526f4e3b2c06e9d849d0e520a78f079f57e\
     75e8413917bb41abb5a88d9eea293aa4d29e7fb901c2b814bf7805afd59f6a7911f7730732c9893ba98cf51eed69911102e46a115c2f8aab1bce07f1\
     56eb0bfe8aeca8df37f1acee812a20608d5f7b111c3d1cd4fef5ad51dbc6a15adaaec113719ac86d13bd13f8b8d0b7e7bfbdd6afd17a91ebaa5c7769\
     54bd5cb1ae8c85486353ad71181d9d4611249de76f02a454b85c6de43b8cec1dfd007017cec4d6dab51b061d881cb79fa62fdd4616dc7b78e375bce2\
     c0b5f0481148465954b9bf154fcd5b989e4487aa14091fd485f5b255060cd13e353a86c5aa6470c1dc2e4bb7448a0e262c12f57e03c147a7ba9b3953\
     ea613d5c28f8b857f4bc793157a0fba667036e7616523b322df0b0f485cc0299c05e5a0292c4e55f69213c2fe1474db77ac3c2194176dc5e3395a8b1\
     b2870febe97539b814a6fe89f6dbd88f453f293f9ff501c10e7a840bf7c39ff102ba4b3341e0cc4781d941cbc621b56a21c9854fa0f6e04ba66b809e\
     5201a601c91e70afa1e06d2d875ffab9d0c8d5eb58e351fb3c92ea490187ebbf80f3c0d11d6860b8194ea3302fd2e038b6271d0d02bf283210cc5887\
     dba26d35616ffd8ac8a449d8ebe7ec3436e3c7a0eceba90c21085201848dabba8252febe245d2b07142ddead87f69e87a5a55e5ecaae4749c18775f7\
     0eef2defc540cc703f814fb8ccc2b1e3c0ee8e77b97b6423e528edd058be1e0cbd2bf1b240c9c10d90b9ba8ed7eec428908e26476d396a86b973dc96\
     e08fbc936f005545ac31f602839683f1ad15112998ab1a58e99cb8d0e7605f3027473bd1a273ec2be0737bbbd5609de0043ae120a302e999234df4cb\
     0e596904fd94071b0e01c2d56605df1d8853ce9e638b207f51709a4fc1f023f5da6a6f04bf97e9b668205e109cf4ac1e0e76c318391fa3d8dc253ca0\
     caba412889b75ecfcaadb242d6c1dc890e003aff9acf3d90deedc588f53356dcace05af4b422931fd8ea56be3da62e7c3e23053ad12d2e6d989cb1b5\
     435e33f566718bc87c40358c8ebf4cd0b6a89a334ef865b0fe8067548be44f1d656355388fcbe50c36aed5decd2626f60b7b3d0bc1cef26d665c7181\
     6f934def020d86768d3959dae8cf1115ec2291d65b064d6138d931b295dc9c91883835a7779d60941d70cfbee20c51dce52ffad6a9e744ec52e496cd\
     0cf1bedad339237ca34f97282d8469d4f4aebb5682e2947171b62c806dd52862c81ad2c3fb5662a1d1079b1c5854ed153c7278d158ad81b1fdb0df8d\
     5b2bfd3c1c051d3d284f8301f473a6a581360f7e265f52ed4669066941a0529cbdad87cf2c4ade3c2488204aeb325b7925dcabde3d57bd50106a5f1f\
     bd571e0049476f225eb133ee2357a88537d8865f10f48b87e27731734fc77f0018b0831f76502a5c762eea74c2a4c37affe2cdffcfe9fea548b8a4bd\
     e64667f8e59d0380936c2b87bed70ad1ea2481ae07c553719740e1519c50bbc001088117c3b7367b109198c09efde5eecd1ba03581f3160c88a877db\
     e9028789bd7ddc9cd9699fac7d8b80c7e29a8f8bd9aa105d3dc157822be1831108fd803c3c388799bac3659b901f99ed83442549d879a4177fdf6b41\
     75a07cea9dbc1e4d2bc11145125ddbf3a4ecb599c303e2d0310b6af892a50f3c7db23534374cb7c198cd60422edd6ebc6b78388d719fb1e0d2959783\
     737c95df9cc02056802cedb11bce95be5121684523e9892ec6a396050f46890383a591e98a255864569d146017020eba870813dd9febdafaed756366\
     7d1bd139b4ca8a38400b5cc9b1c050740da879b983b9de6b82150322f2e06b0725042e9daf0607ed8084bce3aae1f086cfa6f74719093b040dd0c2e7\
     dfc1ec6260568e5e3506841ffbdbeeed784c54c6529b5cd192bae6057af67cc06c25e724d2655c385fa9b53826b81d724f39d64059712361c2fbb3ff\
     26475c78c48eddc1683eb124e435b8d1dc56cbb5e3c7d7e50296bbf68eef2168f5848f657eecf3fe460a68a6d5e5b1504dc7007ab0388c4c4526a04f\
     276cb061a8362398f8b3a5a93930d68e32c93a50081d06bd62feb4cbf1cd435eca77e93700db62706bbabc43befdbb15b8dd35d1a6aed8dc3841aae0\
     bdd15d0ebe7c8d29a1e916858a65bf82419ed04ac61106d4870b3bd616787c11ef89756b9420cc73bc9a75ad7d49fc46d84b010ffe25a27ccd8ac1bd\
     5d853a89896b6af47cd4bf53316ddd89660d81f9de1add160811f457de04d540011b15911e01c0b7a2e3924694afdf405c721a3b8f2f82c101dfa776\
     0fbfbe55145952a5b29aca2ba073c67cf3551cf0127bd98b819aabb6f88426b64dc321a77315735384f1566d29ee76e7ea07ef8e5190525780958820\
     cc332e4048a5694a253e885e11e6bcebcf9a1fb8347f5cc09c1c26ecbb48b4a9ca061485cebc75574942eafab8b6428c98bee063a21eeec189c8d34c\
     7e6e8d20e4d4c4da3e6ea02511164e577078e6c130be364b79083aece606cabab442358e0e28a5d3a10ad0548d6e61d754c2526720b6220bf69c75a7\
     b0230c91c57df99c3f48d10bd7b30e45b6eebbc4f8d7d8712f79797ccd6190f1992f8a975429e8a0edf9dc45deb57827b088d8d673410b68a05fa023\
     724443a3fa11819a5106d0defea57fd87af98d9c9dd3eea0c40025dd81f453663fe915c21c40d23b80215745fe318e042e5094db9ac35cb81cc765e8\
     db65724a70390aad1b9607ce60c2c402e846da0e5dffaccb36ce68cb2f8c960295b912093acf9f0ec6919aff0fe98882ab6bc31314c5c08d23eef5be\
     6124f56370ce71e3445d56e30e12b12bb480dc5c22e7d013ea785e232388a8cbfd8b8445fbee2e246d2b886211c32e90c1c6a8f4df20e8fd8c96012c\
     03eab1f5aa87d999ee13b1edd85f7bed87c54ae35ca6d2a53e58b91e149da59bf77ab9d1188b40aa0557b411b0cec0fdca9ecae134c6bf835fc3a104\
     5b65f72a88ae1241000800d765f75f7f6d621182149baaab9800ae5d23ab9b4a0abac0eaa05e59137959a8065638322879c2f5cde9f931d04607a526\
     38fb51fc8a4d5ec21284fbc2ea8b565f1af7193ea75782c8033d7ab12e9ea18112085dbf829b3692d228b8313b8df01a25f48d9743611152453d2c5d\
     5e8d20e254b10a133073e6cec9b7f103437bb08a8fbcc3c14fb43f399f5870a0bd6e56f622ae965f78a53e23c8f1880c120c9520374c80f2d4f5a272\
     31bdc7660701e0e45e9512c43ce1982e161fc6b48e59e20cfc4da9bc5833ff22568f6a3217d689063f2425b27270b3eb38887a1dafa01b16453c222b\
     dad3f64abf437f47cc7cb8f2157cfae957fdb77eb1d30b81b3ddec6200173add8ee9b3ee8eb41031b38af1a499eebdbd590c48ac7403eababa9720a6\
     834a95a14a5176821dc8d41d0b2ee9a24c89650d71c4028896d815cec9270130086cdb0436810c640dfcae3796d0105ef59b51d9e3b59004656eb56a\
     09c6aec8f7c4bf50fe133bf8c4ec9fb2a5be71a1ad17982b46906bb855f3984bbef1826de3101f03b346c01f27dacf77d6dd22d0c1cbf09686b6c030\
     65be0f569fc386add08a8ff17d25e27d43485b5c8916552dfa39b35c2d30cc833c395c2deb71304e5ade641508c31765c21da99845aca95af09274e5\
     ac8894248f0530f35536f2177c00a64219af0c4eee7f4a6c17da2a54343d2b94b0e1258b392bb87c98e59005278ec9efa25186e7f64126ba568dc701\
     1b3ef89a950c5ac4a94b19e91931ca08969e78f010ac0206ddffa914bdf19d223ac2b97c16690ab16215f8b02d9d245444c4082f25116a7bb0fca99f\
     cba462240a46551e8aab91d60bb2c4b1331ef245f141245cbfee32a705ecad04bd8303095e7ece5ad2176eeeb4c6dd3ea0efc60f7949f39e07b6187c\
     36c29a23e2bd683c2ca92cddf7662ba4ccdf4e03e0050df9935c61c5fcf9ba911d4cfab94210d20944ad83a9905a2b0addfe76b4a79456c4395d7b52\
     b033af89da096925acb47fb511f7af5913bd3f99779f82ce12adf862c2a246a24d7c2b150be06b23b0ae25a75cd234d89469910e3c9ae902177a0a70\
     3b302314d329f51bc751d00a36ae9217682a52f6fdbe8dfe5eb9be4a59f184f61d0797b1d1dd76cb427c108e1c8ad92bc95090711dbde07c8258603e\
     06371a4bec7f26ae72c75d64963e866515cdc4464d179209684e0a5e24f1b1d4693a4a810693c0689d205604a012933a53070d46f46dbb798f104202\
     4d9e5a23ff566024d329704916a04b8ce06d075385ce82a1e952091de5d6a22f8ff2955926172a3a85f756eb18a8047286c2f6b7460493b68fb679d6\
     b62755e7aefa9fea45c0f2f30b6380c1e9416de2c024b038ec15214e1d2b2276bc10a6d67ca8e33ec086e9e2d0c8cab565300d88999cd5ebd164125a\
     174665b48a3d4d046f993a10f29dc9061405763d04144409d4e4e3cd25610834248d36113b571bc077a57f325282865fd01d67704acfde0851a2eea0\
     ac215c3dcf238ca97ba265c3a3f2bd6f246f64d5fed94978127cc44e44d39b14f182af46aab7e7364f535b8ce96b45d4add8883b0fe51b74e61c15de\
     2753de09aae79f5b7b7528790b5f49f3767b03ccf35cfab6b3988c00e93fc6c694d4f7f77ad163c71b0e2937f34bdc3f320f9ae34aff4678328f27e2\
     21b7204294e655052d4e236fba27d467644b84f90fdc3f28c9991443aeab173a9b0899d5826ad8b64436de829d10fd35e88d88dde9aa2c18aa48751d\
     32632cac482fc4daeae5c3203031ae230bf752b201256150493ae739e3e8921b1c69a22901183dd5c4702da9acb39a8b216974a2352a718be34a0531\
     fce2327b560b5c43a73ceaf376db7d60701371e580f5620517d2e0c0bcca7c6defdafc0be48dd4f3a5feddbc2d208ad4f413648330d580ee9b96b072\
     a33f4dbdbfaeca7c15f5bd13e94ab889a9cef6e26d9e70073ee08b6441f79f38586a05ab5ecf31612e91d07d91515b4e493a564cf4d9446ab9094c4c\
     24630bc007f89528439ab1340b13e5372906deba0da2ab10671d964dd43844c6fa39d0da5f3a3d08280bab1ace0a0602f432e0cb2a7609db3d2a1171\
     147384e37006f0550b7ac17faa7e3ad802cfd48b36a247dae103c3ea65761e15f2c3592d175d75dd06dc109a2667f831a78e88660ebe9d0f5660be7e\
     bd89180bf953ee62afb890565d35806aab5d610ac469dc5da5c25b0d906f1c8b12f88ef907153b3139a41e0abf8959d68a6c0c1254b3e62d2419ee4a\
     7608de6e379a95241ad89ed9b50a6251291c747030ac4d8a74e98de13657361ed2f53e06eeee6012fffe21d3369289238d8671bae07d88d9b286af5a\
     7cffa9d2ec4aea6a55338d459d2b713dc0414b2d48542f166c0932e96cc0bec27bd45b5405bd4ffa5d79d90e5c8d84f431a3fc4a139ef2a1a034531a\
     54618ad24ab7d062136a635b09cd7c8655bc94ba3072b9c8cf1af12454e9d53b1c723b3c9f285217d7abfe47b163f8901d43aead006aea18505c7d46\
     3a08c106928c1dbca268c611eddb4a783d51a90c27bb43e4c45106cfd082821245fd72ecd24c8a8b377e0823a794ef82651a004c25276b0328118963\
     5fca9b7b8503588ee53d8382431504ee95e567971af4f69d7e02ac441bd7b12659a724d1761c6d142ac9df2e5683a96a097b89c5f570748fc9995e89\
     4fd8e8ec13630a90f1821adac7e5b9fbcfdac24925b9d51c37781dc48522fe79a249560a505674b65387117794732bbef0fc371cd81465a1e3e90003\
     94ab7af9eedc957291e2ba64ecdd5b76fc60a6ed358f1b46c16ad178c910717f59e5b26cd8cab88d8e8f5a8f5cba002ca417c9ef72ab1b4a273a8096\
     556dcf25fe570018aed529f7594861408a33c45aac01c18b4e464d3900fd119392fbf2c57582342ab491b76305c2d294cf3908d2e08169b3976e7257\
     0067153db567c611f1908eac4b6b286f110fb205f50e1d48af290ea2e101d2b203d10cab62d90bc94a4c98adf3fd8264c811e35f79a6ef5b8a231c81\
     14f7902caa9f752f4d10d345524f3b71f1b859505f5616429ef5c28c7e7392b9a1e84ba08270ec5ee1ad991c3c7a11ebe380b312c65819e6d1a04aac\
     f9b0e5be82c7517c1b125438a6f58984471904d6aa4fb78b0bad3da322760703118b9370b0263929e0f622b12e5064e6c0fe500b5ce489904ae83480\
     b1fe867c23e75830f0d80b548d840b33cf84f0e96ad9c5798fe7d1774100a4f8e4a5e873f506daae18528dca1a8215a88bb42c176f9e171d99db2ae7\
     03c2e94d3894a7d3738f224a02143fda89013224960075e36d2eb0af90fc533d32b5526651b1f7824738a0e2796ee8ef78bdd7f3a08bc463afab2c00\
     d248dc416f4f81adf73131bebc66905e1c8ba61446f465e1dbfd2da4ef71035145bd903a2019ab48049c303861d35dee39ce2e730f66d403873d8590\
     8997b9a2185daa9f89d79e577da3acbe2ec73707864671f3880912ac6fa7d976f14c106e52400ba18bde1d5db5ad5c3be7c563ec2615041af75dce42\
     c443e2b12b7e06b789f7054349cb031345f756948d43ed18c9b722f9a901cc1b792728296d4f9ab5c7ed52603ced09205be1d4f3e76a53398339fabd\
     f6d79977c1ba0fbd1b5b264b73bcf54e97bc8f4918f2ac357a74c68ae1c4ae4500fdefe56c231c588dbcaac0787731cb28117d0b96dc8d7d0a6ed15f\
     53160e2af406f739580cc0a0732feac3e4049d5309a33ea01c0d69d52fb4eec86c005c8088b7f2f011cf3ec6a571158cf81b9c07b7865b2fc46e4ef4\
     a973f1f9eca74cb9fd082d804bf1cc77b42290727f41e6ccbc6b6cf4b36608e932f5c002fe581e15062f2ea18a96e11620a2c045cbe7f418a77e4d2c\
     440ddd813543137c26fd4c5ad0cc1d6c2fe8b433be1a015740a116a9205a081dcb56bd54c386cf2363bb1769ca32988e95689a698b98222aec126a5d\
     d671d5bbc0135669dba658290765f50f4621ad453bc1136df98358b73c1545f142cbf7aff5acdd3ce3b75afb71cd106151e96d88c627b6e276c16095\
     e0e9b707413de4317a9d1aba6a07a078d104d1a7b691ae4fd9a0d0e9cd7d1b690dddf83e508f76e2103b3d583d2949605dcd9a80eaf72840699ae147\
     10776ab72202f145b617a3707dfdb11a28750c42ad7c436553ac842b0eacb6b5146e3b80fa4a62de208b4650c968d24807804dc7e640e952e75086aa\
     363d38f94743dbba489f724a1f542931c525351afd5a874d1cd807d219e97b951863674a74c04d26cdbd53bec0d96883aa155084dd05176aa11e60ea\
     88c54f1c56eab47b74855c30e2201114d69f3df74121683753131aad2507a7e97265fd844505b4c5bcfc082628c502e7ed69fb8819bf2bae94167057\
     b29e070c2177f16a04f5cab78293e1772a15c29c5e34bbfdc0af4f94786ca5ecbf1a10dceb14c69a95e2739f488a81ea92c01c8646592e690ef17120\
     8f03e20c293d33d0842f7b0367167c100787668ba327ef87e4ef30ecd717e845c6229e8320fbc715be88119dc8b312f205b35fb6467ba1da338344af\
     2d895358499fd62395a6e9ae479a3057a94129a86d1aa86ec41d8067882a9db5d65bf09b38e0f49d0123cbb1c12aaf6b8b35110c76a75eb3c001d28c\
     ada57a25e63619c54e66d1a33b17cc21e65a70fadd3e549ac9f0e0d0a8edafb89778c3d2a9ba88d893d105b3ac4316259b665df7c5498598fcf85ab4\
     1f49aa911bd258602591c9a67518f65f54c4a856cacf140529bf5f22b26c79b464342f69db044cb0e0a8d699ea1fabd5235de2d4a20b6b57580f9cb5\
     c722d93b32910e85980d904554321ac97604cac7ecbe7ee9532769795841bed3d63987c7dc1d576c20be937d372537d1274244a8baa0a57f471e0457\
     bc636f3a29351a35fc5cc111e4492f28eb8ba39d21075b467b0da65afbe6ab318d8dec639a96990521d40a8632c3dcea594d24937de5de33f69c4e9e\
     4eb7174dc50c4c40d8bb79323410c1b5520cdbd4561e9c93d7e44231d4f619e7d744e9351d444c19ded5ad6a7d358dd3e23d331eab1a190081fd5e03\
     641414948c17cc0a0f00dedf41512ea47ff01c4ee7dca708582248ccc7555831f8399af6317594c1fe6f025b23c21e2b279d086f1ed40351cf76412a\
     3e637af1da764c7e71b0faa88b31153f1ca42b172e22b6dd948499d3ab4da411a62fb45ccce6441cd13602451da5a83700e0d46bd6b16d9fa2325924\
     09fca55bd6c8d38a52921a7cffb791c131143f8635b0ea1f4413c3d4aa516fea74f371c09bfdce0b69bd00a38089c24ac148ad10fd91e63a5ddfdc4e\
     56388ec4b300709c984874f898ec95690a864b0d450bd75130032b014bbecaf7714854d32b97b74c1bdd05749d19606e85fb75906763f464ef624467\
     8060ea465d638702836ea6397f7714e633fe8ce36abae4d28af302f37438de4d1313d4bb78d0f1c31dfd9379305d8aabe36d70a8edd43a5fa1e43ed2\
     e5c8380a5a5fa243d84938eb519fadf37e23117ad7c67e4840bf06b47c1350ba33b8b29d864a7739f8b2de90385521fa59f15bd7b3042b9dfa1d735b\
     100bb0152abaa5e28fd99e20ce0122ee1e4c6337f16c1e1628f15a566231e0678da62ceedfbfa922057a0c6cd066c57119c284ac9779add54e587208\
     595b8d6c1678e3604ee86f32e27a41f66a382fa0844a7cd2fb4f15ad70451c851355ec044a33759422ee83c65f4c6e5e0f1ea64a9fb968653f28c872\
     c9101fe9143a571d194399e50436b557940b7bad1a47343740ec2e308f2d918942d9d5d50241cbfd965254a3334df43849469367c2cfe21b44112ade\
     bcd2f3022582b66b243a6dc59d0e4fe6687ab9d3f5c961a3728ddde9573ee1b5a0c708cac22e8ea72e880e7b7354883b52f26587ac58b921d81c96ab\
     6951957a09a2ae9cf5796139e48c7108f94bbcc433061d4ad02f5e212d9f03fb2d95164c61398d6a7746fbf3797aa4a748072986033e08200f242781\
     e87eb709a3e056783f29aeac045921b2538909fdb82cb05b2761a7e331f187d87cdc608ac2a8c082b5b0ba8eab3ac6a8b7fa8a76371d1076f0f3a452\
     1965f5975a5e9c865db4e32eeea43276b18a024280884966f620d50de78378abf58507a260a2cb0b303519bc7eb9bcedbd62f141ed5fdf1a05067113\
     78f434fddb574d12a0f3d5c305af7fa1f717b9aecaacff9259207776e06d1a9b6a81ea6c432ac63130c7ea0990d275625281412264efe80720ae7d1e\
     65b174c3a00391e3762f45ba68d0bd87770d20534f67209106595fd497e29d82ad09b2eacad377aa52247c501736a6cd2a275653df1a2430bf20185f\
     706d6cc25a2839ed593129fa0d44c481b29b39533ae80058f2b857f4bc793157a0fba667038e344cc53c408911a21cc3c916c88495a638bbfee545a5\
     ddd17c1e424b69e21ade8ac725af82350cced8750f1fd6d389c6d583f6c3b4dfc67e2cfa49c7e09113234b0a4679fc0fd5adf8a6a26c1a981d9eb082\
     86191401e6f009d49ee1f970e3e88e724fb9000a47abf5c064155406bff473a1919bc8acf1a87d1e49f5a480c3f55fc07958e56724c257910ccb5845\
     1a1c772991d12058f00ac52c731127e6bfa9dabe777e861ff6fabeb0f430a71097a84a881fc482e29a46fcf1beae07458b77eba1bde76169a99797ee\
     55cb8f0feb864277955d179cea348e3d398dc9eda574f670e0b81653940ee428edd058fed1245f957859a0e4e006bca898db9d1805d2d1e4a82d47cd\
     30778edb12fcd178b5efeaf7c7a51e80de021e41d5c15cd5c04ae7c4853e07fb823939da89169d635f019fdbdb3656294de21935c13541d033479ae8\
     403b4c9a69e2d2830d8700e16ab382ef0ec429672fca59bf99edc88b8201ad418d58a298f7be68205e109cf4ac1e0e76236b52b05acc07019c6496de\
     2530132f9ea52a641dcc9de800a0f3aff96d90670f82583f8a5400d7a2a71599fcc0568b3ed38176e18b6468e805ef117dc3c7cf94613c0be8bbbbce\
     82e30da886d1f197487640d59c71c22fb3d2aeba16c99f3acac6aa705eb06a1014c09239fe6262bfb0d7b310ec2cdf66c61517f8365649f162e2384e\
     75a0e2aefe1c51c1cf3ec6adb70c9ac270b263642bb9392311716a4eef3ac1c8f7e1bedd2c6188e2eba9acd7dca1c42f456ed9cc10efab3dadde1321\
     499416b25650d15a098a53c6c5d9b200b655a388216b480fefc5d023e249e5681205aaf60a1e39bc68acd6c0f8532966dc5ab9c65d6574f4a03c01b6\
     bf53542b936ed128bd97669016042ac5d9db7af8cc6afe08dbfb2088d2bacc563af10a13c9552f949ad4027be5019074f426e2153be33e72855a7883\
     6df80541bf78287e1733f774fc0780013bf86107a5c265e7a2a4a1332ceecb69c759378b0c585e73a39b06eb0c0027d9560e7d39b58a3122097e4950\
     3c15770914be4636ee020720045e8ce4a1ca20216c02d3a590e9df99c1bc5627ed056fa79be4c703f444631b59f44edb86c5351f17b35521ba7a82af\
     84346983c19230c8c3237921c78a83437e64b60f12952461e7915efc7daf05d581f221c34a73d194238a24bab6e749d96b338707c4618919357cc9d2\
     079e3ed91a9a1ba6db60cc663021976ed33942d94819f7190b2e5d79399c5f3eca6f4e60102b40960e818befa5c4db92467229fa9156d0b9c886cc79\
     88d874c5122c3e1541e94fc6fd99ee21c244f7e7bab62fc73be12948e4c4a07368951ddaa3912d3916188a1669e15f516c3922fc60c5038c9d8cfcb8\
     deecc9bb0657ba46489c3bae3494eb641ca73252e031c7693d49deec6260568e5e3506849f5fcb0a8fc74465acac7cb888a4bae605514c4c85cade4a\
     82bc3947ab9df5528f096e87dc930302388faee54aeecffe9b1c71e1113b7607a3f9c4929087679381b7ccb5e30790725beeda3bbe87a0d5d3243c9a\
     65c0230534d3eaf258a8a663003d581c46a62213d0a71336d830549b114cfc99862c8faf13afe6f235a9f5e815f3670c6867c3be2afef506605b0c6e\
     4d9777c8b77fb702b7bb26dad4159b1b276671a66b9a997c8d29a1e916858a65bf82419e5857f6b8fafab9acbb636d013276ee20ba354a10e6395ecd\
     bad6be247e23eca580072f7f3f8b95b262706f57a14e62e29a1a3d1ff5ef544cfb68c86a0d81f9de1add160811f457de04d54041532da01e817698b7\
     878c65ac6a5df24f1a3b43b29a4130aaddc3af6f15459654a9aca6f20a0b616466849797d8cb5e0cd45cb5c52734b16d1a0e399dab989b228cb731d6\
     1c9c9b5cfde0dd310a52ea0ab012118479c6cf40082832c7c5d7c1ad41337e3e6b7ed0a9bd706eb5dd77916853950d281e753ad531b42d481e98039e\
     0a3162fa828f897a984706449e66f2d366c065c619656d5faa92d3d82a36a6c0938d302860571e820ebbb981b22ead508da3034ae97458879a56a3f1\
     dc22984cea2559b0e7ac3b851d61882ceecbe7fc418e69dab30e45194f29c53c8fe568e8285f73187ea4ceb8285e52a5a083b6e7731779d76fa936c7\
     d560d72b68010df40b74448e68b8a66bccb7bc84dbf66f6377d250658b751c901203947407d24f99fda4c57a824dba629658c19cf29fe348e00245b9\
     ad39ccc5d2e70ffcccc129c1e528b46e581e388309d34a409c1690949975d9c6196df985d152a032572241679649378ed4fc7f4847145c5d1b9ea028\
     066e1c71aff70d23a91f83738e1b27eab21a7790885da185c123470997a6713bbd348288ba0cb14e38a17820695b419408f637810c36465dcb7deabf\
     8de7ea81346abf64d7bc33dd2762dbb1bfce8a9dc730bdfd5ca6d2a53e58b91e32603b8f3e7e3253971fcf8eaa0119214f39aded79cae134c6bf835f\
     c3a1045b65f75565fef135323fa6f491fb70bffdda747b2edadc08fd554c00d7ae91d54d25055d0dd4fbb9d14862a51a28bae0790f76e1fae6f4fc18\
     68a369a0a4b31fc5afd8e4252c41b82facbe68f5a5719fe1737a25883cd0a317ebe2191a2881d0f52bb86923298d821bb3d308afe1eba487e1505884\
     54510f4b975723883855acc204cc9cb973f26dfcc0a5e55ac447dee1e027da9f9c4f2c38d05e372b7b1157cb2fbc529f11e478440609864a901b2640\
     79ea7a51b998de63b383007072af4a09629e704c178b0f635ac72c7106fea654cb296e183f740cbf98e9210d7e484a64e5e066d77110f53a5e413738\
     fb5af9e1186ad6957e87fe0e335297cc27473e61d57fbb8f89adcf05ce76b38b015ce8743ba6cfba3bd242c4cc2ac69366baf7f6663120b1d20da8eb\
     ea5e82988e790631d8b7ec043b90a93b165cd2c5037e39f000472c8068895de19c7c120083c036344f13d73398dff5c6121ac2ab7e332a7bbc1692a0\
     ccad84e7f855ec8a7c4ffc0be53fb1834fccfe295bea1b17da7a81b96204b9865b358fb9e41b6ff3585672bff65a0d050300892aa832143a7819ded2\
     d0a64312bf17730c7251216c85567c8cef2b11ef1b42dae24ab4a86ad1cf99e56a91e82c31dea2a722e9b7c2449392f5ccf0459970472a66116baa16\
     bc245d393b8fbca3b311cfec47fe820fc05428e395c1c9fd4f89ed425b858aa667851236bc64316705970fb31cb2e0c431f95d34caf0dc3ec844d7aa\
     f13860c3075fb392418b387529233d234619c1d2130f1e8255c0a0fb3f95a237be131ed193cb6791a6102b56815fcc0f16a3e234ee2e54b39208b53d\
     58fed4cf6552311205a32a0fc5d548eb0559e2d8190ff9a294b14f9108b7f45cd1d6e1b1f4c68ca18fe7d5b5a42fdcdc698dbb7d203337223b1463f3\
     b584b798ea35a5ca45e3614965e9beb74cb8367f3b0d801734e44f7285759a433a9ab7df7f5008423a817802132da48a34f4b27b969677535a11e774\
     ed49c1cebc266a27a495b0d2fed546dcbf664df4fe64de7d0a3a4bb4e28b098b1a8936dd17a3b1e129d478104c5a8da1299034d3221d3c6674bca9a7\
     00b7033342319d52bf711c05ad60e32a7981a62265dfefdbe8ef95ebab94154f68df7170191bdd6db72cc407e1c8a198bd920c0519d7d10bce87cc64\
     a1d06bdadbfc70e41d1957c3d2c7b0aca299d8a8e94232c1b1ddbc48e263a9d37494020d2681d13a41ac0840252675a60e1a8ce8db76f31e2184049a\
     3cb546feadc0b81aff8c0d8002e3daa69fa355e82c189ad074d07b27013983f2955926172a3a85f756eb18a8047286c2f6b7460493b68fb679d6b627\
     55e7aefa9fea45c0f2f30b6380c1e9416d7888e2d1e15c45dc8b34aa1644ec78214cadf950c77d800dd3c5a191956bcb601a103339abd7a3c924b42e\
     8cca68157b9a08deb28ffc54ef4c36a028b0eb21a0204aa0261f6f2e0943a02169b489d8b9da00be2bfd93911234fc82ee3883537af6468812750765\
     0de1c634f8d1d12ac3be1b1e95ef7d237923fbd90cd4a7ddc2d88968baccce05e3de88de9edb3c4d6d31a6af1551b76223ee3c946fd0997354789f4c\
     7927a8e6f9ecf6ea50f216be92e6edf60698e7b9f46d67311901d2ff48475dff1aa837b02b1546594a51a1951a47e641735ce9df084fe6f1443ce416\
     4488d2bcaaa0c569e44df7845a5a4184f90fdc3f28c9991443aeab173a9b0899d5826ad8b64436de829d10fd35e84533159d1368a0606b8cb4e909c6\
     8ac8419f69dda59c2f27260c5be76a51d3a864034ac2a09274ce73c6d1253738d2445302307aaa89e15a525967351743d2e8446b54e216c7950a62f8\
     c565f6ac16b8864e79d4e7edb6fbc0e026e2ca01eb058f4fe57ea606c6de6cefdafc0be48dd4f3a5feddbc2d208ad4f413648330d580ee9b96b072a3\
     3f4dbdbfaeca7c15f5bd13e94ab889a9cef6e26d9e70073ee08b6441f79f38586a05ab5ecf31612e91d07d91515b4e493a564cf4d9446ab9094c4c24\
     630bc0072cc75ba6194bb330517e9362e0addb20ba0a71d661d9448d4364ac9f83366812e7219176169d150c04e865c09755ec12b67b5422e228e608\
     c7e10ce0ab16f482ff54fd74b0059ea9176d448fb4c30786d5cbec3c2ae487b35a2ebaeaba0db821344dcef0634edd3cc7b7de7b1facc07cfd7a131f\
     645c7dbe8bbde2425a75d500aaad76852910a77177950a6f3540be712c4ae03be61f54ecc4e4907a28fc2666592bb2314850cd9ab79064b82bd92178\
     bbdd68569268607b66d72a8845a570d0c1c1b03629d2a53786db5cd97848d7fb18b8bb8349fcfb874cdb48268e341ac64f19641fc713aff8fefe53a5\
     d917a3c2992a8ff70133fe30b4b789abee5e2cd81264d2d9807d85f7a8b7a80a7a9ff4bbf2b21db81a09e96346f995263ce5434169a634a8c214a595\
     6ea1c526d4c6b6129af90cab78297561e472919f35e249a8d2ab7738e476783e51a42eae57fd8f62c7f0213b865c5b01d4ec7db27062a15d19121d48\
     3276f08aa21947b46f2be1f544a5329cec0e911347193c430b0a4a14f5cbb14b33292edef8218c9c52be0b96690030959cac0da044248e7d296fee15\
     0e603996f70c0a0e5510b857969f5d6ad0db77fa09b0126d5cc79a649d9244db71b451a8247fbb580da6aa25ec2516d7c3d13d26677a253e61a3b34f\
     8c2940c60b6a681f97e7ee3f6b0b2795e45673dce07510178af8e7892659294059d1d94e1d46dc51ceadf8c2f3df70605394858ea7030c50aeeae5bb\
     7357daf0f265c9d8bbb7ecf8c14cdb6b1e378c82d5a2f19221e2feb2ca7d803d14abdfe8f8a8f5c8a50bc0427a91fc2eb7baa174a2036859d5f65ce2\
     7f0580e15a9d729f851406a43843acc51a10bce864d49403d01f3129b92f5f5c2748a3421b793b56202c4df99c83200d1e98367be92677057056d153\
     7b661c110fe9c8bab486f216f1205b50efd081f49ae2201a1e202d3b10cdb02a96bd90acc484d93adf2f48861c31fe9567fabea538c21148710fc9a2\
     fa59f7d204315d24f5b413178f9b05f5656521e45951b1f29bf3a914665295798eaba6bc68f3796b3e6c87afa06b147b86c40e8ea9ac1209c73108ac\
     239f6e174f597b46e1eb0e86151603ee60bd7052a7ed055c5d60c2cc61faa1d6b148072105cf693862fd0df9463eb060c7b187bb5e6017660e08e1ba\
     d59288f31ecf8aef647da4c6e4a5e833ef0612ae18398d4a0e82158f8bb464166f9e1704995b1ee703c2c94a38cca6936d8f221802d438da89011221\
     968068e36d2e7eaf50f653ad30b532635198f782471fa0c2766eb6ef78bdd7b39a8bfc62af792cc0cb4878416f4f41a7f731cdbdbc66905e1c8b8611\
     46db6551dafd2d14ee71031ebf5e481d90c45424e24a1838b0e92ec51c6777b607336a75031f0fe10c2ff338313a483f13e73caffa4619775d2a6f0e\
     da8ce26605139456df4eb3ede29958dba44e164217a43bbaa25ab976ce8bc7d84d2ad633eebb9c458287fc6257e30c6e13ef8b799276042671eead60\
     1a871231925645d250033437724250eed99e3452afb1f4f98c784084c269e1cfd5427206f3e77b5daeb3e282751f7a37b68495e658e89d0e761f6130\
     a4536b64e78c15c3895d8b007ad3cbb94338e819394f81d8ee62963822da132cf11afb14dc3ebf26201c54840dee73b0181c416752d487c9c933a7e0\
     457d40391ad2aa5fe8d011dd7e5c1c88b7f2f011cf25c6656b158cf81bd406b76d5b9fc26e4ef48970f1f95ca64c87fda8938fcbe4cc77b4028d727f\
     41cdcc9c686cf4b39e07e900f5c002fe581ee3052f2ea17196c11320a2c005c5e7d415a77e4dfa43cdd6810343d375266d4b5a6cccdd652fe82432be\
     52005740a1f6a5203a051d6756bd54c36dcfe35cbb1769aa2f982a95680a688bd0212aba12da5bd658d5bbc0d34f694ba558290725ef0f46bdac453b\
     c113ddf78358b73cb144f122c8f7aff51cdc3c7fb75afb71cd109950e96d08ba27b61a76415495e0a9b1074124e411779db6b92ad5a378d104d127aa\
     918e4cd9a0d0a9c77d1b697ddbf83eec8e76c910733c583da93c60cdcb8a16d2efd173d2345f8fa0e1d46e4504c2886c9f44e1daf76335ece9186457\
     f98602a658894a1c58096b29aa76006594c4bc411674a072cea4c90dc0948ecd81d2a59ca10c55547a70d28c86b65c9176e4943ea852fe894bda32fa\
     b50e9b38b00fa4f3cbf72affc5ce7be860984c687b67dc27ce461b8cac0016ec2eb8500bf5e75247137ee2b052a7c4a32be482110789a0b036ecb90f\
     0ac1ae997acd68fb3838e9962bb9274cf8d71673e623986e140bd4b6a7ed2366fcae984f5a5c5d496e1e3084dcc5abf1d02bdf0a4e86dfa98c07737a\
     d15cf503bf3e51c9b1954eff6a786faf53186b566acc7d5a2806914b024118fa61b9dc3884c181740d8833a4f4ccb011be240d9c59f0411c1cd22c8e\
     7eb91f72bcc3b05f5fa017198b780e50ec1f57b81c467492cd4a6417cc65d91a2585eac20c82bbb6244e61e5765aff529aa6891e69c25c6500a5a0b6\
     6920ae11ae1f9e21aa42d6da62c16fe280937106c42bc706abbcae2dd604fedf9d7acdd0062830b696ea95985b5814d7980589ee5c30875865c1e977\
     7b446926aa8343a3b6bf6252e20dcb9aea22304fc60acc920b59306c9a43dd172715d2f0e36bd11a24a9466e1663f19344a68ed641d57f51f8a23a26\
     3f5314a4fc7e09bcb2e5d192d1bca4549346ff823f5ae79d7fac248f3483538b2eac5de13070d61e8b9ceec8443a4c61364016d1bc6824dbd1211f33\
     effaa54f9d40e56105f94edbda1c5672775cb181f84ef6dd94dc449fd610a1228296fe1de90e5cf18ebd21a4d468d4f033ff469027bda08c2c8e1286\
     1c6c19bb355864ed9bafa63136b28f699265166b502b88c80c41ab6735914cf6957bcfb8703a15fabcfa9c8c15cdac1b0da6ca745012ec429edeed52\
     90601fd25eceebf1c6e406316576c705ed370bdd70112f94d2fd8b86def2f763d81ea4a6dfebe7326c02cf014cd709b84a35b5687030a8c822d75da4\
     0a6751cbe1b39ddc1afbf4091bf8283cb66bb40878da8a2eb50d6741eb02d72535b503440ad457ed295439b199fe57fdaddf8ce85e9b0c93cfc7db88\
     5ebd58f64df22dd362b4d1179aa77945f6df6b10c401146be0b8ca12207520023e029acb656039ee7ccf4a46fb0a18dd22210cdece9ba02d3fba2e76\
     e7816331f7040e879e973ad1c96c19377317d2a86b0354d74264642a90254c74ce288977465876a3dc890f58624afc9a58356f22820219278e3e8ea1\
     b381408eaa5fc873329d912243f95af98c22a89995ae65251e32f78cbc9a558198bf927a7303abdcbaec3166a1340a20da49d4bc944ea9488177ba9b\
     e04a7e3f4b80c16d096a17c7757949305f668189df887911e0f85398529eb991b871254d26c682f2d371e106688dc9ab8fc61ad6991344b6269793e4\
     9001a0df5458f0c8b98f6ec0a24ffc530e1d01f0df41bb2c03fc509675d0af9c5dd0321d9c957113091ff7a19b907a7b1b9268ce74e4fec5c0c471d5\
     c1bc23c77730ea25b8fb21f50c45215292fb1b1adf0cb6294de864f79b59bbada6378e9cd91852e098322a71ffa34521d3f9cdcd8ff0c781482495c4\
     16c9782db8be59af9f94b7d21b8e820f4cc8404500e9c48a880949824410c63bae0acac1bc908dce8c72beb2b398c51597f320d6da78257aeb215486\
     8d57a5593c5c92f6d2a40b826aaf1fd4e4ad744748ba44dd01dc41f79adbc297c68f51cfd755d9eb98542306d7288bbf352d5b647fb9c921b2eae5c4\
     eeef5a015aef9e28ba0d93d2a8119fe492b8164288a1ee75cf3c925e1c53db2bf3a68814e1fd6bd6e23c3a3d0217923b75a1a27db74dbc1ae5150958\
     200f817ace52ff19eec7bc76bb8ba8f4c2486480fe8e45310e38f74203c44faf6b8271210e556b48324c0e35bab9792659a223093a52685fa592a31e\
     c1f7006ad36925f24e923bb67f57c270a9046a39e7e7fc7fba260f81",
        ),
        (
            "false_start_stored",
            "7801010502fafd78da9d554b6ec4200cddfb14dca0010224db487300a45ca06dc2b4b363eebfa8f9249884f9a84a948f31e6f9d93cee2bf3ec32b3f9\
     c638ebf0e2fbdbb26966b2d7e0d98743b360b30bae0e67e04817affb75f737a28393717bcf4b9853e26c76c78651542bec218a09c1e17c1b1ea69770\
     1cd867e02fe2c37582a350050d857b5ff7c593e73e62148ded6bc03eb8e28d0b0c50d04f810fea85e11d1b11e5e7d7f7b2baebcfefade0885950ef23\
     4d9e19a9618af570e85b3cd0e0995424ecf32fc0b54ad40814a15bfcd25d0f55412920fcc50c282ba2935017dc67961b95127c788110aa05312b1b1e\
     c512910a0daeaad82556aad9265acbf749c90d8c8fd2e5a4f54d3702fe4e313dc2fcf659954e715ae3036bb15c89f330bfefa119c6d5c937d2ebb578\
     3bbd56cbf93a539f5a542a43c1c76e3beffff376c514073336010506ee6becb5e626de4228cdd37a65282a4d40b64f5388cfc51d40bd7ce24b2b3833\
     59be128e2936b245c1e8ffc35f2edd9277c325e1539d810cf5201496548c6b2a514b4aee19e2a0b3d8c521e184fcc1f68cda1339dea2b554adf2d783\
     8147f280f703342db365e3482b0f1bc32e13446b257afe1fd66da62b907e3b2ab0923c2b6312049fe4144d7a34f0ba9e1b3f17a25c295e5d097a706c\
     82e8ab59451bf92bedd97785cf7d793a21a534b526129c2e1f51f13c2bc78ead6b9ce363af2bfe0712910078e09501ca",
        ),
    ];

    fn from_hex(text: &str) -> Vec<u8> {
        let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        assert!(clean.len().is_multiple_of(2));
        (0..clean.len())
            .step_by(2)
            .map(|i| {
                let s = std::str::from_utf8(&clean[i..i + 2]).unwrap();
                u8::from_str_radix(s, 16).unwrap()
            })
            .collect()
    }

    fn config(threads: usize, chunk_bytes: usize) -> Config {
        Config {
            chunk_bytes,
            threads,
        }
    }

    fn require_ok<T>(result: Result<T, Error>, what: &str) -> T {
        match result {
            Ok(value) => value,
            Err(e) => panic!("{what}: {e}"),
        }
    }

    fn parallel_with(input: &[u8], threads: usize, chunk_bytes: usize) -> Vec<u8> {
        require_ok(
            inflate_parallel_with_config(input, None, config(threads, chunk_bytes)),
            "inflate_parallel",
        )
    }

    fn chunks_with(input: &[u8], threads: usize, chunk_bytes: usize) -> Vec<u8> {
        let pieces = Mutex::new(Vec::new());
        let total = require_ok(
            inflate_chunks_with_config(input, config(threads, chunk_bytes), |offset, bytes| {
                pieces.lock().unwrap().push((offset, bytes.to_vec()));
            }),
            "inflate_chunks",
        );
        let mut pieces = pieces.into_inner().unwrap();
        pieces.sort_by_key(|(offset, _)| *offset);
        let mut out = Vec::with_capacity(total as usize);
        for (offset, bytes) in pieces {
            assert_eq!(offset, out.len() as u64, "hueco o solape en los trozos");
            out.extend_from_slice(&bytes);
        }
        assert_eq!(out.len() as u64, total);
        out
    }

    /// Flujo zlib con `count` bloques guardados de un byte, con cabeceras a
    /// posiciones de bit arbitrarias y longitudes falsas en los datos.
    fn stored_blocks_stream(count: usize) -> (Vec<u8>, Vec<u8>) {
        struct BitWriter {
            value: u64,
            bits: u32,
            bytes: Vec<u8>,
        }
        impl BitWriter {
            fn write_bits(&mut self, value: u32, n: u32) {
                self.value |= (value as u64) << self.bits;
                self.bits += n;
                while self.bits >= 8 {
                    self.bytes.push(self.value as u8);
                    self.value >>= 8;
                    self.bits -= 8;
                }
            }
            fn align(&mut self) {
                if self.bits > 0 {
                    self.bytes.push(self.value as u8);
                    self.value = 0;
                    self.bits = 0;
                }
            }
        }
        let mut writer = BitWriter {
            value: 0,
            bits: 0,
            bytes: Vec::new(),
        };
        let mut expected = Vec::with_capacity(count);
        for i in 0..count {
            let last = i + 1 == count;
            writer.write_bits(if last { 1 } else { 0 }, 1);
            writer.write_bits(0, 2);
            writer.align();
            let byte = ((i * 37 + 11) & 0xFF) as u8;
            writer.bytes.push(1);
            writer.bytes.push(0);
            writer.bytes.push(0xFE);
            writer.bytes.push(0xFF);
            writer.bytes.push(byte);
            expected.push(byte);
        }
        writer.align();
        let mut s1 = 1u32;
        let mut s2 = 0u32;
        for &b in &expected {
            s1 = (s1 + b as u32) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        let adler = (s2 << 16) | s1;
        let mut zlib = vec![0x78, 0x01];
        zlib.extend_from_slice(&writer.bytes);
        zlib.extend_from_slice(&adler.to_be_bytes());
        (zlib, expected)
    }

    #[test]
    fn real_zlib_vectors_match_serial_with_tiny_chunks() {
        let configs = [(1usize, 97usize), (3, 64), (10, 53)];
        for &(name, hex) in VECTORS {
            let input = from_hex(hex);
            let expected = require_ok(super::super::inflate(&input, None), name);
            for &(threads, chunk) in &configs {
                let got = parallel_with(&input, threads, chunk);
                assert_eq!(got, expected, "{name} con {threads} hilos y trozo {chunk}");
                let got_chunks = chunks_with(&input, threads, chunk);
                assert_eq!(
                    got_chunks, expected,
                    "{name} por trozos con {threads} hilos y trozo {chunk}"
                );
            }
        }
    }

    #[test]
    fn window_and_false_starts_with_very_small_chunks() {
        for &(name, hex) in VECTORS {
            if name != "window32k" && name != "false_start_stored" && name != "mixed_flush" {
                continue;
            }
            let input = from_hex(hex);
            let expected = require_ok(super::super::inflate(&input, None), name);
            for &(threads, chunk) in &[(1usize, 17usize), (3, 16), (10, 13)] {
                assert_eq!(
                    parallel_with(&input, threads, chunk),
                    expected,
                    "{name} {threads} {chunk}"
                );
                assert_eq!(
                    chunks_with(&input, threads, chunk),
                    expected,
                    "{name} trozos {threads} {chunk}"
                );
            }
        }
    }

    #[test]
    fn many_stored_blocks_force_thousands_of_unions() {
        let (stream, expected) = stored_blocks_stream(3000);
        assert_eq!(stream.len(), 2 + 3000 * 6 + 4);
        let serial = require_ok(super::super::inflate(&stream, None), "serial");
        assert_eq!(serial, expected);
        for &(threads, chunk) in &[(1usize, 11usize), (3, 7), (10, 5)] {
            assert_eq!(
                parallel_with(&stream, threads, chunk),
                expected,
                "guardados {threads} {chunk}"
            );
            assert_eq!(
                chunks_with(&stream, threads, chunk),
                expected,
                "guardados trozos {threads} {chunk}"
            );
        }
    }

    #[test]
    fn public_api_small_inputs_use_serial_path() {
        for &(name, hex) in VECTORS {
            if name != "strategy0" && name != "level9" && name != "false_start_stored" {
                continue;
            }
            let input = from_hex(hex);
            assert!(input.len() < SERIAL_THRESHOLD);
            let expected = require_ok(super::super::inflate(&input, None), name);
            assert_eq!(require_ok(inflate_parallel(&input, None), name), expected);
            let pieces = Mutex::new(Vec::new());
            let total = require_ok(
                inflate_chunks(&input, |offset, bytes| {
                    pieces.lock().unwrap().push((offset, bytes.to_vec()));
                }),
                name,
            );
            assert_eq!(total as usize, expected.len());
            let mut pieces = pieces.into_inner().unwrap();
            pieces.sort_by_key(|(offset, _)| *offset);
            let mut out = Vec::new();
            for (offset, bytes) in pieces.iter() {
                assert_eq!(*offset, out.len() as u64);
                out.extend_from_slice(bytes);
            }
            assert_eq!(out, expected);
        }
    }

    #[test]
    fn mutations_match_serial_and_never_hang() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
        }
        let mut rng = Rng(0x1234_5678_9ABC_DEF1);
        let base = from_hex(VECTORS.iter().find(|(n, _)| *n == "mixed_flush").unwrap().1);
        for case in 0..40 {
            let mut data = base.clone();
            match rng.next() % 4 {
                0 => {
                    let n = (rng.next() as usize) % data.len();
                    data.truncate(n);
                }
                1 => {
                    let index = (rng.next() as usize) % data.len();
                    data[index] ^= 1 << (rng.next() % 8);
                }
                2 => {
                    let index = (rng.next() as usize) % data.len();
                    data[index] = rng.next() as u8;
                }
                _ => {
                    let n = (rng.next() as usize) % data.len();
                    data.truncate(n);
                    if !data.is_empty() {
                        let index = (rng.next() as usize) % data.len();
                        data[index] ^= 0x55;
                    }
                }
            }
            let expected = match super::super::inflate(&data, None) {
                Ok(out) => Ok(out),
                Err(_) => Err(()),
            };
            let got = match inflate_parallel_with_config(&data, None, config(3, 67)) {
                Ok(out) => Ok(out),
                Err(_) => Err(()),
            };
            match (expected, got) {
                (Ok(a), Ok(b)) => assert_eq!(a, b, "mutación {case}"),
                (Err(()), Err(())) => {}
                (expected, got) => panic!(
                    "mutación {case}: serial={} paralelo={}",
                    expected.is_ok(),
                    got.is_ok()
                ),
            }
        }
    }

    #[test]
    fn panic_in_callback_propagates_without_hanging() {
        let input = from_hex(VECTORS.iter().find(|(n, _)| *n == "window32k").unwrap().1);
        let result = std::panic::catch_unwind(|| {
            let _ = inflate_chunks_with_config(&input, config(3, 97), |_, _| {
                panic!("fallo de quien recibe");
            });
        });
        assert!(result.is_err());
    }

    #[test]
    fn adler_combine_matches_whole() {
        fn scalar(adler: u32, data: &[u8]) -> u32 {
            let mut s1 = adler & 0xFFFF;
            let mut s2 = adler >> 16;
            for &b in data {
                s1 = (s1 + b as u32) % 65521;
                s2 = (s2 + s1) % 65521;
            }
            (s2 << 16) | s1
        }
        let data: Vec<u8> = (0..20_000).map(|i| ((i * 91 + 7) % 256) as u8).collect();
        for split in [0usize, 1, 7, 4096, 19_999, 20_000] {
            let a = super::super::adler32_update(1, &data[..split]);
            let b = super::super::adler32_update(1, &data[split..]);
            let combined = adler32_combine(a, b, (data.len() - split) as u64);
            assert_eq!(combined, scalar(1, &data), "corte {split}");
        }
        let big = 65521u64 * 2 + 17;
        let a = scalar(1, &data);
        let b = scalar(1, &data);
        assert_eq!(
            adler32_combine(a, b, big),
            adler32_combine(a, b, big % 65521)
        );
    }
}
