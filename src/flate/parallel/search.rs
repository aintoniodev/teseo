//! Búsqueda de comienzos de bloque creíbles en el flujo comprimido.
//!
//! Cada trozo especulativo empieza en el primer bloque que pasa un filtro
//! barato de cabecera (tipo, sumas de Kraft y longitudes). Un candidato falso
//! no rompe el resultado: si no decodifica, se prueba el siguiente.

use super::super::{BitReader, CODE_LEN_BITS, CODE_LEN_MASK, CODE_LEN_ORDER};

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

const fn make_reverse7() -> [u8; 128] {
    let mut table = [0u8; 128];
    let mut value = 0usize;
    while value < 128 {
        let mut in_bits = value as u8;
        let mut out = 0u8;
        let mut i = 0;
        while i < 7 {
            out = (out << 1) | (in_bits & 1);
            in_bits >>= 1;
            i += 1;
        }
        table[value] = out;
        value += 1;
    }
    table
}

static REVERSE7: [u8; 128] = make_reverse7();

/// Construye la tabla de códigos de longitud del bloque; `cl_lens` ya pasó la
/// suma de Kraft en `find_candidate`, así que la tabla queda completa.
fn build_cl_table(cl_lens: &[u8; 19]) -> [u32; 128] {
    let mut count = [0u32; 8];
    for &len in cl_lens {
        if len > 0 {
            count[len as usize] += 1;
        }
    }
    let mut next = [0u32; 8];
    let mut code = 0u32;
    for bits in 1..=7 {
        code = (code + count[bits - 1]) << 1;
        next[bits] = code;
    }
    let mut table = [0u32; 128];
    for (sym, &len) in cl_lens.iter().enumerate() {
        if len == 0 {
            continue;
        }
        let c = next[len as usize];
        next[len as usize] += 1;
        let rev = (REVERSE7[(c & 127) as usize] >> (7 - len)) as usize;
        let entry = ((sym as u32) << 4) | len as u32;
        let step = 1usize << len;
        let mut idx = rev;
        while idx < 128 {
            table[idx] = entry;
            idx += step;
        }
    }
    table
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
    let cl_table = build_cl_table(cl_lens);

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

/// Comprueba un candidato a bloque guardado dentro de la ventana de 32 bits
/// que empieza en `base`. Devuelve el desplazamiento de bits k dentro de ella.
fn stored_candidate_at(bits: u128, stored_mask: u32, base: usize, len: usize) -> Option<u32> {
    // Para cada desplazamiento de byte hay varios bits k que comparten los
    // mismos LEN y NLEN; se comprueba la complementariedad una vez por grupo
    // en vez de una vez por candidato.
    const STORED_GROUPS: [(usize, u32); 5] = [
        (1, 0x0000_003F),
        (2, 0x0000_3FC0),
        (3, 0x003F_C000),
        (4, 0x3FC0_0000),
        (5, 0xC000_0000),
    ];
    for &(off, group_mask) in &STORED_GROUPS {
        let bits_in_group = stored_mask & group_mask;
        if bits_in_group == 0 {
            continue;
        }
        let word32 = (bits >> (off * 8)) as u32;
        let stored_len = (word32 & 0xFFFF) as usize;
        let stored_nlen = (word32 >> 16) as usize;
        if (stored_len ^ stored_nlen) == 0xFFFF && base + off + 4 + stored_len <= len {
            return Some(bits_in_group.trailing_zeros());
        }
    }
    None
}

/// Comprueba un candidato a bloque dinámico en el bit `k` de la ventana.
fn dynamic_candidate_at(payload: &[u8], bits: u128, k: u32, base: usize) -> bool {
    let header = bits >> k;
    let hlit_raw = ((header >> 3) & 31) as usize;
    let hdist_raw = ((header >> 8) & 31) as usize;
    if hlit_raw > 29 || hdist_raw > 29 {
        return false;
    }
    let hclen = ((header >> 13) & 15) as usize + 4;
    let mut sum = 0u32;
    let mut rem = hclen;
    let mut bit = k + 17;
    while rem >= 4 {
        sum += CL4_SUM[((bits >> bit) & 0xFFF) as usize] as u32;
        if sum > 128 {
            return false;
        }
        bit += 12;
        rem -= 4;
    }
    while rem > 0 {
        sum += CL_WEIGHT[((bits >> bit) & 7) as usize];
        if sum > 128 {
            return false;
        }
        bit += 3;
        rem -= 1;
    }
    if sum != 128 {
        return false;
    }
    let mut cl_lens = [0u8; 19];
    for (i, &sym) in CODE_LEN_ORDER.iter().take(hclen).enumerate() {
        cl_lens[sym] = ((bits >> (k + 17 + i as u32 * 3)) & 7) as u8;
    }
    let hlit = hlit_raw + 257;
    let hdist = hdist_raw + 1;
    let code_start_bit = (base as u64 * 8 + k as u64) + 17 + hclen as u64 * 3;
    dynamic_lengths_valid(payload, &cl_lens, code_start_bit, hlit, hdist)
}

/// Busca el primer comienzo de bloque creíble en `[from_bit, to_bit)`.
pub(super) fn find_candidate(payload: &[u8], from_bit: u64, to_bit: u64) -> Option<u64> {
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
        if base + 16 <= len && base + 4 <= end_byte {
            let lo = u64::from_le_bytes(payload[base..base + 8].try_into().unwrap());
            let hi = u64::from_le_bytes(payload[base + 8..base + 16].try_into().unwrap());
            let bits = (lo as u128) | ((hi as u128) << 64);
            let available = ((end_byte - base).min(4) * 8) as u64;
            let remaining = last_bit.saturating_sub(base as u64 * 8);
            let valid_bits = available.min(remaining) as u32;
            if valid_bits == 0 {
                base += 4;
                continue;
            }
            let mut mask = if valid_bits >= 32 {
                u32::MAX
            } else {
                (1u32 << valid_bits) - 1
            };
            if base == start_byte && k_start > 0 {
                mask &= !((1u32 << k_start) - 1);
            }
            let low = !(bits >> 1);
            let high = bits >> 2;
            let stored_mask = (low & !high) as u32 & mask;
            let mut dyn_mask = (low & high) as u32 & mask;
            if let Some(k) = stored_candidate_at(bits, stored_mask, base, len) {
                return Some(base as u64 * 8 + k as u64);
            }
            while dyn_mask != 0 {
                let k = dyn_mask.trailing_zeros();
                dyn_mask &= dyn_mask - 1;
                if dynamic_candidate_at(payload, bits, k, base) {
                    return Some(base as u64 * 8 + k as u64);
                }
            }
            base += 4;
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
            base += 1;
        }
    }
    None
}
