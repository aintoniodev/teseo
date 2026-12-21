//! Salida en `u16` con marcas y sustitución de marcas por bytes.
//!
//! Mientras la ventana de 32 KiB anterior sea desconocida, cada byte se guarda
//! en un `u16`: los valores 0..=255 son literales y 256..=33023 marcan una
//! posición de la ventana que se resolverá al encadenar. El bucle rápido
//! replica el del decodificador de bytes y usa la tabla combinada cuando el
//! bloque lo permite.

use super::super::{
    BitReader, COMBINED_LEN_SHIFT, COMBINED_LIT_SHIFT, COMBINED_SIZE, DIST_EXTRA_SHIFT,
    DIST_PRIMARY_BITS, DIST_PRIMARY_SIZE, DIST_SUB_BITS, DIST_SUB_SIZE, DecodeTables, ENTRY_SHIFT,
    EOB, INVALID, LENGTH, LENGTH_EXTRA_SHIFT, LITLEN_PRIMARY_BITS, LITLEN_PRIMARY_SIZE,
    LITLEN_SUB_BITS, LITLEN_SUB_SIZE, SUBTABLE, adler32_update, length_only_dist, refill,
};
use super::invalid;
use crate::error::Error;

/// Ventana de historia que exige DEFLATE.
pub(super) const HISTORY: usize = 1 << 15;
/// Las marcas de la salida en `u16` empiezan aquí; el valor es 256 + posición
/// en la ventana desconocida (0..32768).
pub(super) const MARKER_BASE: u16 = 256;

pub(super) enum ChunkBody {
    /// Salida en `u16` con posibles marcas: `values[start..len]`. Delante
    /// puede ir la historia heredada del trozo anterior, y `values` puede
    /// conservar una longitud inicializada mayor que `len` para reutilizarlo.
    U16 {
        values: Vec<u16>,
        start: usize,
        len: usize,
    },
    /// Prefijo con posibles marcas y resto ya en bytes (tras cambiar de modo).
    Split { old: Vec<u16>, tail: Vec<u8> },
    /// Salida ya resuelta en bytes.
    Plain(Vec<u8>),
}

pub(super) struct U16Buf<'a> {
    values: &'a mut Vec<u16>,
    pub(super) len: usize,
    step: usize,
}

/// Entradas reservadas en cada búfer de salida `u16`, 16 MiB de direcciones:
/// por encima de lo que produce un trozo salvo con expansiones enormes.
const U16_CAPACITY: usize = 8 << 20;

impl<'a> U16Buf<'a> {
    pub(super) fn new(values: &'a mut Vec<u16>, est_entries: usize) -> Result<Self, Error> {
        let initial = est_entries.max(1 << 16);
        // La capacidad se reserva entera desde el principio: solo ocupa lo
        // que se llega a escribir, y un búfer que crece a saltos deja en el
        // asignador de macOS cada bloque soltado (cientos de megas). Si no
        // cabe, se sigue creciendo a saltos.
        if values.capacity() < U16_CAPACITY
            && values
                .try_reserve_exact(U16_CAPACITY - values.len())
                .is_err()
        {
            values.shrink_to_fit();
        }
        if values.len() < initial {
            let delta = initial - values.len();
            values
                .try_reserve_exact(delta)
                .map_err(|_| invalid("flate: sin memoria"))?;
            values.resize(initial, 0);
        }
        let step = (initial / 4).max(1 << 14);
        Ok(Self {
            values,
            len: 0,
            step,
        })
    }

    #[inline(always)]
    pub(super) fn ensure(&mut self, need: usize) -> Result<(), Error> {
        let required = self.len.saturating_add(need);
        if required > self.values.len() {
            let current = self.values.len();
            let grown = current
                .saturating_add((current / 3).max(self.step))
                .max(current + 1);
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
    pub(super) fn push(&mut self, value: u16) {
        self.values[self.len] = value;
        self.len += 1;
    }

    /// Empieza con los 32 KiB de historia en `u16` de un trozo anterior: las
    /// copias leen de ella y ya no hacen falta marcas nuevas.
    pub(super) fn with_history(
        values: &'a mut Vec<u16>,
        est_entries: usize,
        history: &[u16],
    ) -> Result<Self, Error> {
        debug_assert_eq!(history.len(), HISTORY);
        let mut out = Self::new(values, est_entries.saturating_add(HISTORY))?;
        out.values[..HISTORY].copy_from_slice(history);
        out.len = HISTORY;
        Ok(out)
    }

    pub(super) fn as_slice(&self) -> &[u16] {
        &self.values[..self.len]
    }

    pub(super) fn into_parts(self) -> (Vec<u16>, usize) {
        let values = std::mem::take(self.values);
        (values, self.len)
    }
}

#[inline(always)]
pub(super) fn copy_chunk_u16(values: &mut [u16], src: usize, dst: usize, len: usize) {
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
fn write_match(values: &mut [u16], start: usize, dist: usize, length: usize) {
    if start < HISTORY && start < dist {
        let marker_len = (dist - start).min(length);
        let base_value = (MARKER_BASE as usize + HISTORY - dist + start) as u16;
        for k in 0..marker_len {
            values[start + k] = base_value + k as u16;
        }
        let written = marker_len;
        if written == length {
            return;
        }
        copy_values(values, start + written, dist, length - written);
    } else {
        copy_values(values, start, dist, length);
    }
}

#[allow(clippy::inline_always)]
#[inline(always)]
fn copy_match_u16_fast(out: &mut U16Buf, dist: usize, length: usize) {
    let start = out.len;
    out.len = start + length;
    write_match(out.values, start, dist, length);
}

#[inline(always)]
fn copy_values(values: &mut [u16], dst: usize, dist: usize, length: usize) {
    // Copia una coincidencia ya dentro de los valores escritos (dst >= dist).
    // Puede escribir hasta 15 u16 de más; la holgura del búfer lo absorbe.
    if dist == 1 {
        let value = values[dst - 1];
        values[dst..dst + length].fill(value);
        return;
    }
    if length <= 16 {
        if dist >= length {
            let chunk: [u16; 16] = values[dst - dist..dst - dist + 16].try_into().unwrap();
            values[dst..dst + 16].copy_from_slice(&chunk);
        } else {
            for i in 0..length {
                values[dst + i] = values[dst + i - dist];
            }
        }
        return;
    }
    if dist >= length {
        copy_chunk_u16(values, dst - dist, dst, length);
        return;
    }
    if dist >= 16 {
        let mut off = 0;
        while off < length {
            let n = (length - off).min(dist);
            copy_chunk_u16(values, dst + off - dist, dst + off, n);
            off += n;
        }
        return;
    }
    let mut pat = [0u16; 31];
    let base = dst - dist;
    pat[..dist].copy_from_slice(&values[base..base + dist]);
    for i in dist..dist + 16 {
        pat[i] = pat[i - dist];
    }
    let step = 16 % dist;
    let mut phase = 0usize;
    let mut off = 0usize;
    while off < length {
        values[dst + off..dst + off + 16].copy_from_slice(&pat[phase..phase + 16]);
        off += 16;
        phase += step;
        if phase >= dist {
            phase -= dist;
        }
    }
}

/// Decodifica un símbolo reserva de la tabla combinada escribiendo en `u16`.
/// Devuelve `true` si el símbolo era el fin de bloque.
#[cold]
#[inline(never)]
fn decode_marker_fallback(
    tables: &DecodeTables,
    values: &mut [u16],
    state: &mut MarkerState,
) -> Result<bool, Error> {
    // La tanda acaba de recargar: hay al menos 56 bits y el peor símbolo con
    // su distancia gasta 48.
    debug_assert!(state.bitcount >= 56);
    let mut bitbuf = state.bitbuf;
    let len = state.len;
    let mut l_entry = tables.litlen[(bitbuf & (LITLEN_PRIMARY_SIZE as u64 - 1)) as usize];
    if l_entry & SUBTABLE != 0 {
        let offset = ((l_entry >> ENTRY_SHIFT) as usize) & (LITLEN_SUB_SIZE - 1);
        let sub_idx = ((bitbuf >> LITLEN_PRIMARY_BITS) & ((1u64 << LITLEN_SUB_BITS) - 1)) as usize;
        l_entry = tables.litlen_sub[(offset + sub_idx) & (LITLEN_SUB_SIZE - 1)];
    }
    if l_entry & INVALID != 0 {
        return Err(invalid("flate: código literal/longitud no válido"));
    }
    if l_entry & (EOB | LENGTH) == 0 || l_entry & EOB != 0 {
        let nb = l_entry as u8 as u32;
        state.bitbuf = bitbuf >> nb;
        state.bitcount -= nb;
        if l_entry & EOB != 0 {
            return Ok(true);
        }
        values[len] = (l_entry >> ENTRY_SHIFT) as u16;
        state.len = len + 1;
        return Ok(false);
    }
    let total_l = l_entry as u8 as u32;
    let extra_l = (l_entry >> LENGTH_EXTRA_SHIFT) & 0xF;
    let code_l = total_l - extra_l;
    let base_l = ((l_entry >> ENTRY_SHIFT) & 0x1FF) as usize;
    let length = base_l + ((bitbuf >> code_l) & ((1u64 << extra_l) - 1)) as usize;
    bitbuf >>= total_l;
    let mut d_entry = tables.dist[(bitbuf & (DIST_PRIMARY_SIZE as u64 - 1)) as usize];
    if d_entry & SUBTABLE != 0 {
        let offset = ((d_entry >> ENTRY_SHIFT) as usize) & (DIST_SUB_SIZE - 1);
        let sub_idx = ((bitbuf >> DIST_PRIMARY_BITS) & ((1u64 << DIST_SUB_BITS) - 1)) as usize;
        d_entry = tables.dist_sub[(offset + sub_idx) & (DIST_SUB_SIZE - 1)];
    }
    if d_entry & INVALID != 0 {
        return Err(invalid("flate: código de distancia no válido"));
    }
    let total_d = d_entry as u8 as u32;
    let extra_d = (d_entry >> DIST_EXTRA_SHIFT) & 0xF;
    let code_d = total_d - extra_d;
    let base_d = ((d_entry >> ENTRY_SHIFT) & 0x7FFF) as usize;
    let dist = base_d + ((bitbuf >> code_d) & ((1u64 << extra_d) - 1)) as usize;
    state.bitbuf = bitbuf >> total_d;
    state.bitcount -= total_l + total_d;
    if dist == 0 || dist > HISTORY {
        return Err(invalid("flate: código de distancia no válido"));
    }
    write_match(values, len, dist, length);
    state.len = len + length;
    Ok(false)
}

#[cold]
#[inline(never)]
fn copy_markers_u16(values: &mut [u16], start: usize, dist: usize, length: usize) {
    let marker_len = (dist - start).min(length);
    let base_value = (MARKER_BASE as usize + HISTORY - dist + start) as u16;
    for k in 0..marker_len {
        values[start + k] = base_value + k as u16;
    }
    let written = marker_len;
    if written < length {
        copy_values(values, start + written, dist, length - written);
    }
}

/// Copia corta que se solapa con su origen (`dist < length <= 16`). Cada
/// bloque lee valores escritos al menos `dist` posiciones antes, así que
/// bloques de 8 o de 4 valores valen si la distancia llega a ese tamaño; el
/// último bloque puede escribir de más dentro de la holgura.
#[inline(never)]
fn copy_overlap_u16(values: &mut [u16], start: usize, dist: usize, length: usize) {
    if dist >= 8 {
        copy_blocks_u16::<8>(values, start, dist, length);
    } else if dist >= 4 {
        copy_blocks_u16::<4>(values, start, dist, length);
    } else {
        for i in 0..length {
            values[start + i] = values[start + i - dist];
        }
    }
}

#[inline(always)]
fn copy_blocks_u16<const N: usize>(values: &mut [u16], start: usize, dist: usize, length: usize) {
    let mut done = 0;
    while done < length {
        let src = start + done - dist;
        let block: [u16; N] = values[src..src + N].try_into().unwrap();
        values[start + done..start + done + N].copy_from_slice(&block);
        done += N;
    }
}

#[inline(never)]
fn copy_long_u16(values: &mut [u16], start: usize, dist: usize, length: usize) {
    copy_values(values, start, dist, length);
}

#[inline(always)]
fn copy_combined_match<const PAIRS: bool>(
    values: &mut [u16],
    start: usize,
    dist: usize,
    length: usize,
    literals: u64,
) {
    // Literales (distancia cero) y copias cortas sin solape son casi todo y
    // van juntos, sin una rama entre ambos que fallaba a menudo.
    if dist > start {
        copy_markers_u16(values, start, dist, length);
    } else if dist.wrapping_sub(1) >= literals as usize && length <= U16_SHORT_COPY {
        copy_short_or_literal_u16::<PAIRS>(values, start, dist, literals);
    } else if length <= 16 {
        copy_overlap_u16(values, start, dist, length);
    } else {
        copy_long_u16(values, start, dist, length);
    }
}

/// Escribe un literal (`dist == 0`) o copia hasta `U16_SHORT_COPY` valores
/// sin solape, siempre todos: lo que pasa de la longitud cae en la
/// holgura y lo pisa el símbolo siguiente.
#[inline(always)]
fn copy_short_or_literal_u16<const PAIRS: bool>(
    values: &mut [u16],
    start: usize,
    dist: usize,
    literals: u64,
) {
    // Origen y destino en un solo tramo de `dist + U16_SHORT_COPY` valores: así
    // el compilador ve que ambos caben sin más comprobaciones.
    let region = &mut values[start - dist..start + U16_SHORT_COPY];
    let Some(&src) = region.first_chunk::<U16_SHORT_COPY>() else {
        return;
    };
    let head = u64::from(src[0])
        | u64::from(src[1]) << 16
        | u64::from(src[2]) << 32
        | u64::from(src[3]) << 48;
    // Un literal ocupa el primer valor y una pareja los dos primeros; los
    // siguientes los pisa el próximo símbolo.
    let pair = if PAIRS {
        (literals | literals << 8) & 0x00FF_00FF
    } else {
        literals & 0xFF
    };
    let head = if dist == 0 { pair } else { head };
    let Some(dst) = region[dist..].first_chunk_mut::<U16_SHORT_COPY>() else {
        return;
    };
    *dst = src;
    dst[0] = head as u16;
    dst[1] = (head >> 16) as u16;
    dst[2] = (head >> 32) as u16;
    dst[3] = (head >> 48) as u16;
}

/// Valores que copia la vía corta en `u16`.
const U16_SHORT_COPY: usize = 16;

/// Bucle con la tabla combinada. Como el de bytes: recarga sin ramas en cada
/// vuelta y consulta el símbolo siguiente antes de hacer la copia. El búfer se
/// agranda por tandas para que el bucle interior no relea el `Vec`.
#[inline(never)]
fn decode_marker_combined<const PAIRS: bool>(
    input: &[u8],
    tables: &DecodeTables,
    out: &mut U16Buf,
    pos: usize,
    bitbuf: u64,
    bitcount: u32,
) -> Result<(usize, u64, u32, bool), Error> {
    const MASK: u64 = COMBINED_SIZE as u64 - 1;
    let mut state = MarkerState {
        in_pos: pos,
        bitbuf,
        bitcount,
        len: out.len,
    };
    if state.in_pos + 8 > input.len() {
        return Ok((state.in_pos, state.bitbuf, state.bitcount, false));
    }
    refill(
        input,
        &mut state.in_pos,
        &mut state.bitbuf,
        &mut state.bitcount,
    );
    let mut entry = tables.combined[(state.bitbuf & MASK) as usize];
    loop {
        out.len = state.len;
        out.ensure(MARKER_BATCH_ROOM)?;
        let step = marker_batch::<PAIRS>(input, tables, out.values, &mut state, entry);
        out.len = state.len;
        match step {
            BatchEnd::Room(next) => entry = next,
            BatchEnd::Fallback => {
                let eob = decode_marker_fallback(tables, out.values, &mut state)?;
                out.len = state.len;
                if eob {
                    let clean = (1u64 << state.bitcount) - 1;
                    return Ok((state.in_pos, state.bitbuf & clean, state.bitcount, true));
                }
                if state.in_pos + 8 > input.len() {
                    break;
                }
                refill(
                    input,
                    &mut state.in_pos,
                    &mut state.bitbuf,
                    &mut state.bitcount,
                );
                entry = tables.combined[(state.bitbuf & MASK) as usize];
            }
            BatchEnd::Input => break,
        }
    }
    let clean = (1u64 << state.bitcount) - 1;
    Ok((state.in_pos, state.bitbuf & clean, state.bitcount, false))
}

/// Holgura que pide cada tanda: un símbolo escribe como mucho 258 valores más
/// 16 de exceso, y la tanda para antes de quedarse sin ella.
const MARKER_BATCH_ROOM: usize = 1 << 13;

/// Estado del lector de bits y de la salida entre tandas.
struct MarkerState {
    in_pos: usize,
    bitbuf: u64,
    bitcount: u32,
    len: usize,
}

enum BatchEnd {
    /// Hace falta más sitio; lleva la consulta ya hecha del símbolo siguiente.
    Room(u64),
    /// El símbolo en curso no está en la tabla combinada.
    Fallback,
    /// Quedan menos de 8 bytes de entrada.
    Input,
}

/// Decodifica símbolos de la tabla combinada mientras quepan en `values`.
#[inline(always)]
fn marker_batch<const PAIRS: bool>(
    input: &[u8],
    tables: &DecodeTables,
    values: &mut [u16],
    state: &mut MarkerState,
    mut entry: u64,
) -> BatchEnd {
    const MASK: u64 = COMBINED_SIZE as u64 - 1;
    let table = &tables.combined;
    let limit = values.len().saturating_sub(300);
    let mut in_pos = state.in_pos;
    let mut bitbuf = state.bitbuf;
    let mut bitcount = state.bitcount;
    let mut len = state.len;
    let end = loop {
        if in_pos + 8 > input.len() {
            break BatchEnd::Input;
        }
        if len > limit {
            break BatchEnd::Room(entry);
        }
        refill(input, &mut in_pos, &mut bitbuf, &mut bitcount);
        if (entry as i64) < 0 {
            let Some((length, dist, used)) = length_only_dist(tables, bitbuf, entry) else {
                break BatchEnd::Fallback;
            };
            bitbuf >>= used;
            bitcount -= used;
            entry = table[(bitbuf & MASK) as usize];
            // La tabla primaria de distancias solo da de 1 a 32768.
            debug_assert!(dist != 0 && dist <= HISTORY);
            write_match(values, len, dist, length);
            len += length;
            continue;
        }
        let total = (entry & 0x3F) as u32;
        let prefix = ((entry >> 6) & 0xF) as u32;
        let mask = (entry >> 10) & 0x1FFF;
        let dbase = ((entry >> 23) & 0x7FFF) as usize;
        let length = ((entry >> COMBINED_LEN_SHIFT) & 0x1FF) as usize;
        let dist = dbase + (((bitbuf >> prefix) & mask) as usize);
        let literals = entry >> COMBINED_LIT_SHIFT;
        bitbuf >>= total;
        bitcount -= total;
        entry = table[(bitbuf & MASK) as usize];
        // La tabla combinada solo guarda distancias de 0 (literales) a 32768.
        debug_assert!(dist <= HISTORY);
        copy_combined_match::<PAIRS>(values, len, dist, length, literals);
        len += length;
    };
    state.in_pos = in_pos;
    state.bitbuf = bitbuf;
    state.bitcount = bitcount;
    state.len = len;
    end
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
        }
        if bitcount < 15 {
            let word = u64::from_le_bytes(inp[..8].try_into().unwrap());
            let advance = ((63 - bitcount) >> 3) as usize;
            let loaded = (advance * 8) as u32;
            bitbuf |= (word & ((1u64 << loaded) - 1)) << bitcount;
            inp = &inp[advance..];
            bitcount += loaded;
        }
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
        if bitcount < 48 {
            if inp.len() < 8 {
                out.len = len;
                let new_pos = input.len() - inp.len();
                return Ok((new_pos, bitbuf, bitcount, false));
            }
            let word = u64::from_le_bytes(inp[..8].try_into().unwrap());
            let advance = ((63 - bitcount) >> 3) as usize;
            let loaded = (advance * 8) as u32;
            bitbuf |= (word & ((1u64 << loaded) - 1)) << bitcount;
            inp = &inp[advance..];
            bitcount += loaded;
        }
        let total = entry as u8 as u32;
        let extra = (entry >> LENGTH_EXTRA_SHIFT) & 0xF;
        let code_len = total - extra;
        let base = ((entry >> ENTRY_SHIFT) & 0x1FF) as usize;
        let mask = (1u64 << extra) - 1;
        let length = base + ((bitbuf >> code_len) & mask) as usize;
        bitbuf >>= total;
        bitcount -= total;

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
        let dmask = (1u64 << dextra) - 1;
        let dist = dbase + ((bitbuf >> dcode_len) & dmask) as usize;
        bitbuf >>= dtotal;
        bitcount -= dtotal;

        write_match(values, len, dist, length);
        len += length;
    }
    out.len = len;
    let new_pos = input.len() - inp.len();
    Ok((new_pos, bitbuf, bitcount, false))
}

pub(super) fn decode_marker_huffman(
    bits: &mut BitReader<'_>,
    tables: &DecodeTables,
    out: &mut U16Buf,
) -> Result<(), Error> {
    if bits.input.len() >= 8 {
        let (new_pos, new_buf, new_count, eob) = if tables.use_combined {
            let decode = if tables.has_pairs {
                decode_marker_combined::<true>
            } else {
                decode_marker_combined::<false>
            };
            decode(
                bits.input,
                tables,
                out,
                bits.pos,
                bits.bitbuf,
                bits.bitcount,
            )?
        } else {
            decode_marker_fast(
                bits.input,
                tables,
                out,
                bits.pos,
                bits.bitbuf,
                bits.bitcount,
            )?
        };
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

pub(super) fn should_switch(out: &U16Buf) -> bool {
    should_switch_slice(out.as_slice())
}

pub(super) fn should_switch_slice(slice: &[u16]) -> bool {
    if slice.len() < HISTORY {
        return false;
    }
    let window = &slice[slice.len() - HISTORY..];
    let (chunks, rem) = window.as_chunks::<16>();
    for chunk in chunks {
        let mut any = 0u16;
        for &value in chunk {
            any |= value;
        }
        if any >= MARKER_BASE {
            return false;
        }
    }
    !rem.iter().any(|&value| value >= MARKER_BASE)
}

pub(super) fn body_len(body: &ChunkBody) -> usize {
    match body {
        ChunkBody::U16 { start, len, .. } => len - start,
        ChunkBody::Split { old, tail } => old.len() + tail.len(),
        ChunkBody::Plain(bytes) => bytes.len(),
    }
}

pub(super) fn needs_window(body: &ChunkBody) -> bool {
    match body {
        ChunkBody::Plain(_) => false,
        ChunkBody::U16 { .. } => true,
        ChunkBody::Split { old, .. } => !old.is_empty(),
    }
}

pub(super) fn update_window_slice(window: &mut Vec<u8>, bytes: &[u8]) {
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

const IDENTITY: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = i as u8;
        i += 1;
    }
    table
};

/// Tabla de sustitución de marcas para una ventana completa de 32 KiB.
pub(super) struct ResolveLut {
    lut: [u8; 65536],
}

impl ResolveLut {
    /// Construye la tabla si la ventana está completa; si no, devuelve `None`
    /// y la resolución usa el camino con comprobaciones.
    pub(super) fn new(window: &[u8]) -> Option<Self> {
        if window.len() != HISTORY {
            return None;
        }
        let mut lut = [0u8; 65536];
        lut[..256].copy_from_slice(&IDENTITY);
        lut[256..256 + HISTORY].copy_from_slice(window);
        Some(Self { lut })
    }

    /// Sustituye las marcas de `values` usando la ventana completa.
    #[inline(always)]
    pub(super) fn resolve(&self, values: &[u16], dest: &mut [u8]) {
        debug_assert_eq!(values.len(), dest.len());
        let lut = &self.lut;
        let (vchunks, vrem) = values.as_chunks::<RESOLVE_BLOCK>();
        let (dchunks, drem) = dest.as_chunks_mut::<RESOLVE_BLOCK>();
        // Los 32 valores se leen como ocho u64. Sin marcas se estrechan con
        // desplazamientos; con alguna, el bloque entero pasa por la tabla sin
        // una rama por valor: con un 30 % de marcas repartidas, la rama por
        // grupo pequeño fallaba mucho.
        for (v, d) in vchunks.iter().zip(dchunks.iter_mut()) {
            let words: [u64; 8] = std::array::from_fn(|j| {
                u64::from(v[4 * j])
                    | u64::from(v[4 * j + 1]) << 16
                    | u64::from(v[4 * j + 2]) << 32
                    | u64::from(v[4 * j + 3]) << 48
            });
            let any = words.iter().fold(0, |acc, &w| acc | w);
            let (pairs, _) = words.as_chunks::<2>();
            let (outs, _) = d.as_chunks_mut::<8>();
            if any & 0xFF00_FF00_FF00_FF00 == 0 {
                for (out, pair) in outs.iter_mut().zip(pairs) {
                    *out = (narrow4(pair[0]) | narrow4(pair[1]) << 32).to_le_bytes();
                }
                continue;
            }
            for (out, pair) in outs.iter_mut().zip(pairs) {
                let mut packed = 0u64;
                for k in 0..4 {
                    let lo = (pair[0] >> (16 * k)) & 0xFFFF;
                    let hi = (pair[1] >> (16 * k)) & 0xFFFF;
                    packed |= u64::from(lut[lo as usize]) << (8 * k);
                    packed |= u64::from(lut[hi as usize]) << (8 * k + 32);
                }
                *out = packed.to_le_bytes();
            }
        }
        for (d, &v) in drem.iter_mut().zip(vrem) {
            *d = lut[v as usize];
        }
    }
}

/// Junta en 32 bits los bytes bajos de los cuatro `u16` de `word`, que ya
/// tienen el byte alto a cero.
#[inline(always)]
fn narrow4(word: u64) -> u64 {
    let word = (word | (word >> 8)) & 0x0000_FFFF_0000_FFFF;
    (word | (word >> 16)) & 0xFFFF_FFFF
}

/// Valores por bloque al sustituir marcas.
const RESOLVE_BLOCK: usize = 32;
/// Tramo que se sustituye y se pasa por Adler-32 seguido, para que la suma
/// lea los bytes aún en la caché L1.
const RESOLVE_SPAN: usize = 16 << 10;

/// Sustituye las marcas de `values` en `dest` y acumula Adler-32 por tramos
/// mientras los bytes siguen en caché. Sin tabla, usa la ventana incompleta
/// con comprobaciones.
pub(super) fn resolve_adler(
    values: &[u16],
    lut: Option<&ResolveLut>,
    window: &[u8],
    dest: &mut [u8],
    mut adler: u32,
) -> Result<u32, Error> {
    debug_assert_eq!(values.len(), dest.len());
    for (v, d) in values
        .chunks(RESOLVE_SPAN)
        .zip(dest.chunks_mut(RESOLVE_SPAN))
    {
        match lut {
            Some(lut) => lut.resolve(v, d),
            None => resolve_values_into(v, window, d)?,
        }
        adler = adler32_update(adler, d);
    }
    Ok(adler)
}

#[inline(always)]
pub(super) fn resolve_values_into(
    values: &[u16],
    window: &[u8],
    dest: &mut [u8],
) -> Result<(), Error> {
    debug_assert_eq!(values.len(), dest.len());
    if let Some(lut) = ResolveLut::new(window) {
        lut.resolve(values, dest);
        return Ok(());
    }
    let base = HISTORY - window.len();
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

/// Ventana de bytes tras `body`. `window` es la ventana real antes del trozo
/// y `marks` la ventana a la que apuntan sus marcas, que en un trozo que
/// hereda la historia de otro es la de antes del primero de la tanda.
pub(super) fn window_after_body(
    body: &ChunkBody,
    marks: &[u8],
    window: &[u8],
) -> Result<Vec<u8>, Error> {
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
                    resolve_values_into(old, marks, &mut prefix)?;
                    update_window_slice(&mut next, &prefix);
                }
                update_window_slice(&mut next, tail);
                Ok(next)
            }
        }
        ChunkBody::U16 { values, start, len } => {
            let values = &values[*start..*len];
            let keep = values.len().min(HISTORY);
            let mut bytes = vec![0u8; keep];
            resolve_values_into(&values[values.len() - keep..], marks, &mut bytes)?;
            if keep == HISTORY {
                return Ok(bytes);
            }
            let mut next = window.to_vec();
            update_window_slice(&mut next, &bytes);
            Ok(next)
        }
    }
}

/// Últimos 32 KiB de `values` como historia de la continuación. Si hay menos,
/// delante van las marcas de la ventana del primer trozo de la tanda, que es
/// lo que ese trozo veía antes de su comienzo.
pub(super) fn history_values(values: &[u16]) -> Vec<u16> {
    if values.len() >= HISTORY {
        return values[values.len() - HISTORY..].to_vec();
    }
    // La posición p < 0 del trozo es la marca 256 + 32768 + p; el índice i
    // de la historia es la posición len - 32768 + i.
    let missing = HISTORY - values.len();
    let first = MARKER_BASE as usize + values.len();
    let mut history: Vec<u16> = (0..missing).map(|i| (first + i) as u16).collect();
    history.extend_from_slice(values);
    history
}
