//! Descompresión Flate (formato zlib).
//!
//! Implementación propia, sin dependencias ni `unsafe`. El núcleo es común a
//! `inflate` y a `Decoder`: búfer de bits de 64 bits, tablas de dos niveles y
//! camino rápido mientras haya holgura de entrada y salida. El flate con
//! predictor v1 no se admite (vive en otro módulo).

use crate::error::Error;
use std::io::Read;

mod parallel;
pub(crate) use parallel::clear_pools;
pub use parallel::{
    OrderedReader, inflate_chunks, inflate_chunks_bounded, inflate_ordered,
    inflate_ordered_with_ahead, inflate_parallel, inflate_parallel_limited,
};

/// Ventana de historia que exige DEFLATE.
const HISTORY_SIZE: usize = 1 << 15;
/// Tamaño total del búfer de trabajo: 32 KiB de historia y 96 KiB de salida.
const BUF_SIZE: usize = 1 << 17;
/// Primer trozo de `inflate` sin pista de tamaño; deja sitio a la holgura.
const MIN_FIRST_CHUNK: usize = 4096;
const _: () = assert!(HUFFMAN_SLACK < MIN_FIRST_CHUNK);
/// Primera reserva de `inflate` cuando el `size_hint` es enorme.
const MAX_INITIAL_RESERVE: usize = 8 << 20;
/// Longitud máxima de una coincidencia.
const MAX_MATCH: usize = 258;
/// Bytes de más que puede escribir una copia de 16 en 16.
const COPY_OVERRUN: usize = 16;
/// Holgura de salida del camino Huffman: el bucle rápido procesa dos símbolos
/// entre recargas y una copia larga del camino lento puede escribir `MAX_MATCH`
/// bytes con su exceso.
pub(crate) const HUFFMAN_SLACK: usize = 2 * MAX_MATCH + COPY_OVERRUN;
/// La holgura debe caber en el búfer de trabajo para que `inflate` y `Decoder`
/// avancen siempre en cada vuelta.
const _: () = assert!(HUFFMAN_SLACK < BUF_SIZE);

pub(crate) const LITLEN_PRIMARY_BITS: u32 = 11;
pub(crate) const LITLEN_PRIMARY_SIZE: usize = 1 << LITLEN_PRIMARY_BITS;
pub(crate) const LITLEN_SUB_BITS: u32 = 4;
/// Bits de índice de la tabla combinada.
pub(crate) const COMBINED_BITS: u32 = 12;
pub(crate) const COMBINED_SIZE: usize = 1 << COMBINED_BITS;
pub(crate) const LITLEN_SUB_SIZE: usize = 1 << 13;
pub(crate) const DIST_PRIMARY_BITS: u32 = 8;
pub(crate) const DIST_PRIMARY_SIZE: usize = 1 << DIST_PRIMARY_BITS;
pub(crate) const DIST_SUB_BITS: u32 = 7;
pub(crate) const DIST_SUB_SIZE: usize = 1 << 12;
pub(crate) const CODE_LEN_BITS: u32 = 7;
pub(crate) const CODE_LEN_SIZE: usize = 1 << CODE_LEN_BITS;

// Entrada de tabla de literal/longitud y de distancia:
// - bits 0..7: bits totales que hay que consumir del flujo, código más extra.
// - bit31: entrada inválida.
// - bit30: puntero a subtabla; el desplazamiento va en bits 8.. y no se consume.
// - bit29: fin de bloque (solo literal/longitud).
// - bit28: longitud (solo literal/longitud); si no, literal en bits 8..15.
// - longitud: base en bits 8..16, número de bits extra en bits 17..20.
// - distancia: base en bits 8..22, número de bits extra en bits 23..26.
pub(crate) const INVALID: u32 = 1 << 31;
pub(crate) const SUBTABLE: u32 = 1 << 30;
pub(crate) const EOB: u32 = 1 << 29;
pub(crate) const LENGTH: u32 = 1 << 28;
pub(crate) const ENTRY_SHIFT: u32 = 8;
pub(crate) const CODE_LEN_MASK: u32 = 0xF;
pub(crate) const LENGTH_EXTRA_SHIFT: u32 = 17;
pub(crate) const DIST_EXTRA_SHIFT: u32 = 23;
/// Entrada combinada que remite al camino general (códigos largos, distancias
/// cuya longitud no cabe en los 12 bits de índice o tablas incompletas).
pub(crate) const FALLBACK_ENTRY: u64 = 1 << 63;
/// Reserva que ya trae la longitud: solo falta la distancia.
pub(crate) const LENGTH_ONLY_ENTRY: u64 = FALLBACK_ENTRY | 1 << 62;
/// Desplazamiento de la longitud en la entrada combinada.
pub(crate) const COMBINED_LEN_SHIFT: u32 = 38;
/// Desplazamiento de los literales en la entrada combinada.
pub(crate) const COMBINED_LIT_SHIFT: u32 = 47;
/// Copias de hasta este tamaño sin solape van por la vía corta.
pub(crate) const SHORT_COPY: usize = 32;
/// Límite de la vía corta de una copia de `length` bytes: la vía vale si
/// `dist - 1 >= límite`. Las copias largas llevan uno que ninguna distancia
/// alcanza, y en los literales `dist - 1` desborda y siempre vale.
const fn short_copy_limit(length: usize) -> u64 {
    if length <= SHORT_COPY {
        length as u64 - 1
    } else {
        0x8000
    }
}
// Entrada combinada, con el bit 63 a cero:
// - bits 0..5: bits totales a consumir (longitud y distancia con sus extras);
// - bits 6..9: bits hasta el inicio de los extras de distancia;
// - bits 10..22: máscara de los extras de distancia;
// - bits 23..37: base de distancia, cero en los literales;
// - bits 38..46: bytes que escribe: la longitud de la copia, o 1 o 2 en un
//   literal o una pareja de literales;
// - bits 47..62: el literal, o los dos (el primero abajo); en las copias, `short_copy_limit`, para decidir
//   la vía corta con una sola comparación.
// Con el bit 63 puesto es reserva; si además lleva `LENGTH_ONLY_ENTRY`, trae
// la longitud (bits 0..5 los que gasta, 38..46 su valor) y la distancia se
// lee de la tabla de distancias sin salir del bucle rápido.
// Un literal es una copia de distancia cero que trae su byte en la entrada:
// el bucle rápido trata igual literales y copias cortas, sin la rama entre
// ambos que fallaba en cada cambio de literal a copia. La longitud y la base de
// distancia salen de la misma consulta a tabla y el índice basta para casi
// todas las copias de los flujos de imagen. Con 12 bits en vez de 11 caben más
// copias de texto (códigos de distancia largos).

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
pub(crate) const CODE_LEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn invalid(what: &'static str) -> Error {
    Error::Invalid(what.into())
}

/// Lector de bits LSB primero con posición lógica en bits.
#[derive(Clone)]
pub(crate) struct BitReader<'a> {
    pub(crate) input: &'a [u8],
    /// Siguiente byte sin cargar en `bitbuf`.
    pub(crate) pos: usize,
    /// Bits pendientes; los válidos son los `bitcount` de menor peso.
    ///
    /// Invariante: todo bit por encima de `bitcount` vale cero
    /// (`bitbuf >> bitcount == 0`). Así, recargar con `|=` y desplazar al
    /// consumir nunca mezcla bits viejos con bits nuevos. Todas las funciones
    /// que tocan `bitbuf` (incluido el camino rápido) lo mantienen.
    pub(crate) bitbuf: u64,
    pub(crate) bitcount: u32,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            pos: 0,
            bitbuf: 0,
            bitcount: 0,
        }
    }

    /// Posición lógica del siguiente bit sin leer, contada desde el inicio.
    pub(crate) fn bit_position(&self) -> u64 {
        (self.pos as u64) * 8 - self.bitcount as u64
    }

    /// Carga bytes hasta tener al menos `n` bits. La entrada acaba en `Err`.
    pub(crate) fn ensure_bits(&mut self, n: u32) -> Result<(), Error> {
        while self.bitcount < n {
            if self.pos >= self.input.len() {
                return Err(invalid("flate: entrada truncada"));
            }
            self.bitbuf |= (self.input[self.pos] as u64) << self.bitcount;
            self.pos += 1;
            self.bitcount += 8;
        }
        Ok(())
    }

    /// Lee `n` bits (0..=32) en orden LSB primero.
    pub(crate) fn read_bits(&mut self, n: u32) -> Result<u32, Error> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure_bits(n)?;
        let value = (self.bitbuf & ((1u64 << n) - 1)) as u32;
        self.bitbuf >>= n;
        self.bitcount -= n;
        Ok(value)
    }

    pub(crate) fn consume(&mut self, n: u32) {
        self.bitbuf >>= n;
        self.bitcount -= n;
    }

    /// Descarta los bits que faltan para llegar a un límite de byte.
    pub(crate) fn align_to_byte(&mut self) {
        let drop = self.bitcount & 7;
        self.bitbuf >>= drop;
        self.bitcount -= drop;
    }

    /// Copia bytes ya alineados. Falla si la entrada se acaba antes.
    pub(crate) fn read_aligned_exact(&mut self, out: &mut [u8]) -> Result<(), Error> {
        let mut n = 0;
        while self.bitcount >= 8 && n < out.len() {
            out[n] = self.bitbuf as u8;
            self.bitbuf >>= 8;
            self.bitcount -= 8;
            n += 1;
        }
        if n < out.len() {
            let need = out.len() - n;
            if self.input.len() - self.pos < need {
                return Err(invalid("flate: entrada truncada"));
            }
            out[n..].copy_from_slice(&self.input[self.pos..self.pos + need]);
            self.pos += need;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableKind {
    LitLen,
    Dist,
    CodeLen,
}

/// Tablas de decodificación de un bloque. Todo en arrays de potencia de dos
/// para que las máscaras quiten las comprobaciones de límites.
pub(crate) struct DecodeTables {
    pub(crate) cl: [u32; CODE_LEN_SIZE],
    pub(crate) litlen: [u32; LITLEN_PRIMARY_SIZE],
    pub(crate) litlen_sub: [u32; LITLEN_SUB_SIZE],
    pub(crate) dist: [u32; DIST_PRIMARY_SIZE],
    pub(crate) dist_sub: [u32; DIST_SUB_SIZE],
    pub(crate) combined: [u64; COMBINED_SIZE],
    /// Si la tabla combinada está construida y conviene usarla en este bloque.
    pub(crate) use_combined: bool,
    /// Si la tabla combinada trae entradas de dos literales.
    pub(crate) has_pairs: bool,
}

impl Default for DecodeTables {
    fn default() -> Self {
        Self {
            cl: [0; CODE_LEN_SIZE],
            litlen: [INVALID; LITLEN_PRIMARY_SIZE],
            litlen_sub: [INVALID; LITLEN_SUB_SIZE],
            dist: [INVALID; DIST_PRIMARY_SIZE],
            dist_sub: [INVALID; DIST_SUB_SIZE],
            combined: [FALLBACK_ENTRY; COMBINED_SIZE],
            use_combined: false,
            has_pairs: false,
        }
    }
}

fn reverse_bits(code: u32, len: u8) -> u32 {
    if len == 0 {
        return 0;
    }
    code.reverse_bits() >> (32 - len as u32)
}

fn empty_entry(kind: TableKind) -> u32 {
    if kind == TableKind::CodeLen {
        0
    } else {
        INVALID
    }
}

fn make_entry(kind: TableKind, sym: usize, code_len: u8) -> u32 {
    let len = code_len as u32;
    match kind {
        TableKind::LitLen => match sym {
            0..=255 => ((sym as u32) << ENTRY_SHIFT) | len,
            256 => EOB | len,
            257..=285 => {
                let i = sym - 257;
                let extra = LEN_EXTRA[i] as u32;
                LENGTH
                    | ((LEN_BASE[i] as u32) << ENTRY_SHIFT)
                    | (extra << LENGTH_EXTRA_SHIFT)
                    | (len + extra)
            }
            _ => INVALID,
        },
        TableKind::Dist => {
            if sym < 30 {
                let extra = DIST_EXTRA[sym] as u32;
                ((DIST_BASE[sym] as u32) << ENTRY_SHIFT)
                    | (extra << DIST_EXTRA_SHIFT)
                    | (len + extra)
            } else {
                INVALID
            }
        }
        TableKind::CodeLen => {
            if sym < 19 {
                ((sym as u32) << 4) | len
            } else {
                0
            }
        }
    }
}

/// Códigos canónicos invertidos (LSB primero) de cada símbolo con longitud > 0.
fn canonical_reversed(lengths: &[u8], out: &mut [u32]) {
    let mut count = [0u32; 16];
    let mut max_len = 0u8;
    for &len in lengths {
        if len > 0 && len <= 15 {
            count[len as usize] += 1;
            max_len = max_len.max(len);
        }
    }
    let mut next_code = [0u32; 16];
    let mut code = 0u32;
    for bits in 1..=max_len as usize {
        code = (code + count[bits - 1]) << 1;
        next_code[bits] = code;
    }
    for (sym, &len) in lengths.iter().enumerate().take(out.len()) {
        if len > 0 && len <= 15 {
            let c = next_code[len as usize];
            next_code[len as usize] += 1;
            out[sym] = reverse_bits(c, len);
        }
    }
}

/// Construye una tabla de Huffman con tabla primaria  de `primary_bits` y
/// subtablas para los códigos más largos.
pub(crate) fn build_table(
    table: &mut [u32],
    sub: &mut [u32],
    kind: TableKind,
    lengths: &[u8],
    max_bits: u8,
    primary_bits: u32,
) -> Result<(), Error> {
    debug_assert_eq!(table.len(), 1usize << primary_bits);
    debug_assert!(primary_bits <= LITLEN_PRIMARY_BITS);
    debug_assert!(sub.is_empty() || sub.len().is_power_of_two());
    let sub_bits = max_bits - primary_bits as u8;
    let sub_entries = 1usize << sub_bits;
    let empty = empty_entry(kind);

    let mut count = [0u32; 16];
    for &len in lengths {
        if len > max_bits {
            return Err(invalid("flate: longitud de código fuera de rango"));
        }
        if len > 0 {
            count[len as usize] += 1;
        }
    }

    let max_len = (1..=max_bits).rev().find(|&b| count[b as usize] != 0);
    let Some(max_len) = max_len else {
        table.fill(empty);
        return if kind == TableKind::Dist {
            Ok(())
        } else {
            Err(invalid("flate: tabla Huffman vacía"))
        };
    };

    let mut left: i32 = 1;
    for bits in 1..=max_len {
        left = (left << 1) - count[bits as usize] as i32;
        if left < 0 {
            return Err(invalid("flate: códigos Huffman sobrescritos"));
        }
    }
    if left > 0 && !(kind != TableKind::CodeLen && max_len == 1) {
        return Err(invalid("flate: códigos Huffman incompletos"));
    }

    let mut next_code = [0u32; 16];
    let mut code = 0u32;
    for bits in 1..=max_len {
        code = (code + count[(bits - 1) as usize]) << 1;
        next_code[bits as usize] = code;
    }

    // Con un código completo cada entrada primaria se escribe (con un código
    // corto o con el puntero a su subtabla), así que no hace falta vaciarla
    // antes; un mapa de bits local dice qué prefijos ya tienen subtabla.
    if left > 0 {
        table.fill(empty);
    }
    let mut has_sub = [0u64; (1 << LITLEN_PRIMARY_BITS) / 64];
    let mut sub_next = 0usize;
    for (sym, &len) in lengths.iter().enumerate() {
        if len == 0 {
            continue;
        }
        let c = next_code[len as usize];
        next_code[len as usize] += 1;
        let rev = reverse_bits(c, len);
        let entry = make_entry(kind, sym, len);

        if len <= primary_bits as u8 {
            let step = 1usize << len;
            let mut idx = rev as usize;
            while idx < table.len() {
                table[idx] = entry;
                idx += step;
            }
        } else {
            if sub.is_empty() {
                return Err(invalid("flate: tabla Huffman demasiado larga"));
            }
            let prefix_mask = (1u32 << primary_bits) - 1;
            let prefix = (rev & prefix_mask) as usize;
            let (word, bit) = (prefix / 64, 1u64 << (prefix % 64));
            let offset = if has_sub[word] & bit != 0 {
                (table[prefix] >> ENTRY_SHIFT) as usize & (sub.len() - 1)
            } else {
                if sub_next + sub_entries > sub.len() {
                    return Err(invalid("flate: demasiadas subtablas Huffman"));
                }
                let off = sub_next;
                sub[off..off + sub_entries].fill(empty);
                let stride = 1usize << primary_bits;
                let mut idx = prefix;
                while idx < table.len() {
                    table[idx] = SUBTABLE | ((off as u32) << ENTRY_SHIFT);
                    idx += stride;
                }
                has_sub[word] |= bit;
                sub_next += sub_entries;
                off
            };

            let r = len as u32 - primary_bits;
            let suffix = (rev >> primary_bits) & ((1u32 << r) - 1);
            let reps = 1u32 << (sub_bits as u32 - r);
            for j in 0..reps {
                let idx = (suffix | (j << r)) as usize;
                sub[offset + idx] = entry;
            }
        }
    }
    Ok(())
}

/// Una distancia cuyo código cabe junto a uno de longitud en el índice de la
/// tabla combinada.
#[derive(Clone, Copy, Default)]
struct ShortDist {
    /// Parte de la entrada combinada que aporta la distancia: bits que gasta
    /// su código con los extras (bits 0..5) y solo el código (bits 6..9),
    /// máscara de los extras y base. Se suma a la parte de la longitud.
    part: u64,
    /// Bits de su código.
    len: u8,
    /// Código invertido.
    rev: u32,
}

/// Distancias cuyo código cabe junto a uno de longitud en el índice de la
/// tabla combinada, ordenadas por longitud de código.
struct ShortDists {
    items: [ShortDist; 30],
    /// `ends[n]`: cuántas tienen código de `n` bits o menos.
    ends: [usize; COMBINED_BITS as usize],
}

impl ShortDists {
    fn new(dist_lens: &[u8], dl_rev: &[u32; 32]) -> Self {
        let mut out = Self {
            items: [ShortDist::default(); 30],
            ends: [0; COMBINED_BITS as usize],
        };
        let mut count = 0;
        for len in 1..COMBINED_BITS as u8 {
            for (dsym, &dlen) in dist_lens.iter().enumerate().take(30) {
                if dlen == len {
                    let extra = DIST_EXTRA[dsym] as u32;
                    out.items[count] = ShortDist {
                        part: u64::from(len as u32 + extra)
                            | u64::from(len) << 6
                            | ((1u64 << extra) - 1) << 10
                            | u64::from(DIST_BASE[dsym]) << 23,
                        len,
                        rev: dl_rev[dsym],
                    };
                    count += 1;
                }
            }
            out.ends[len as usize] = count;
        }
        out
    }

    /// Las que tienen código de `bits` bits o menos.
    fn fitting(&self, bits: u32) -> &[ShortDist] {
        &self.items[..self.ends[bits as usize]]
    }
}

impl DecodeTables {
    pub(crate) fn build_fixed(&mut self) {
        let mut litlens = [0u8; 288];
        litlens[0..144].fill(8);
        litlens[144..256].fill(9);
        litlens[256..280].fill(7);
        litlens[280..288].fill(8);
        let _ = build_table(
            &mut self.litlen,
            &mut self.litlen_sub,
            TableKind::LitLen,
            &litlens,
            15,
            LITLEN_PRIMARY_BITS,
        );
        let distlens = [5u8; 32];
        let _ = build_table(
            &mut self.dist,
            &mut self.dist_sub,
            TableKind::Dist,
            &distlens,
            15,
            DIST_PRIMARY_BITS,
        );
        self.use_combined = false;
    }

    /// Construye la tabla combinada de 12 bits que decodifica literal o
    /// pareja longitud+distancia en una sola consulta.
    fn build_combined(&mut self, litlen_lens: &[u8], dist_lens: &[u8]) {
        self.combined.fill(FALLBACK_ENTRY);
        let mut ll_rev = [0u32; 288];
        let mut dl_rev = [0u32; 32];
        canonical_reversed(litlen_lens, &mut ll_rev);
        canonical_reversed(dist_lens, &mut dl_rev);
        let dists = ShortDists::new(dist_lens, &dl_rev);
        // Huecos del índice que abre un literal: casi la fracción de consultas
        // que da uno, ya que el código de cada símbolo es proporcional a su
        // frecuencia.
        let mut literal_slots = 0;
        for sym in 0..litlen_lens.len().min(288) {
            let clen = litlen_lens[sym] as u32;
            if clen == 0 || clen > COMBINED_BITS {
                continue;
            }
            if sym < 256 {
                self.fill_literal_entries(sym, clen, ll_rev[sym]);
                literal_slots += COMBINED_SIZE >> clen;
            } else if (257..=285).contains(&sym) {
                self.fill_length_entries(sym, clen, ll_rev[sym], &dists);
            }
        }
        // Una pareja solo se da tras un literal seguido de otro: con menos de
        // la mitad de consultas literales, la tabla de parejas no compensa lo
        // que cuesta construirla en cada bloque.
        self.has_pairs = 2 * literal_slots > COMBINED_SIZE;
        if self.has_pairs {
            self.pair_literals(litlen_lens, &ll_rev);
        }
    }

    /// Une en una sola entrada los literales cuyos dos códigos caben juntos en
    /// el índice. Un fin de bloque o una longitud tras el primer literal no
    /// forman pareja: el primero queda solo y el siguiente símbolo se resuelve
    /// en su consulta. Recorre solo las parejas que caben (a lo sumo una por
    /// hueco de la tabla), no los 4096 índices.
    fn pair_literals(&mut self, litlen_lens: &[u8], ll_rev: &[u32; 288]) {
        const MAX_LEN: usize = COMBINED_BITS as usize;
        // Orden por longitud de código (ordenación por conteo); `ends[n]` es el
        // final del grupo de longitud `n`.
        let mut ends = [0usize; MAX_LEN + 1];
        for &clen in litlen_lens.iter().take(256) {
            ends[(clen as usize).min(MAX_LEN)] += 1;
        }
        let mut starts = [0usize; MAX_LEN + 1];
        let mut count = 0;
        for len in 1..MAX_LEN {
            starts[len] = count;
            count += ends[len];
            ends[len] = count;
        }
        let mut lits = [(0u8, 0u8); 256];
        for (sym, &clen) in litlen_lens.iter().enumerate().take(256) {
            if (1..MAX_LEN as u8).contains(&clen) {
                lits[starts[clen as usize]] = (sym as u8, clen);
                starts[clen as usize] += 1;
            }
        }
        for &(first, first_len) in &lits[..count] {
            let room = MAX_LEN - first_len as usize;
            for &(second, second_len) in &lits[..ends[room]] {
                let total = u32::from(first_len) + u32::from(second_len);
                let rev = ll_rev[first as usize] | ll_rev[second as usize] << first_len;
                let entry = u64::from(total)
                    | (2 << COMBINED_LEN_SHIFT)
                    | (u64::from(first) | u64::from(second) << 8) << COMBINED_LIT_SHIFT;
                let mut idx = rev as usize;
                while idx < COMBINED_SIZE {
                    self.combined[idx] = entry;
                    idx += 1 << total;
                }
            }
        }
    }

    fn fill_literal_entries(&mut self, sym: usize, clen: u32, rev: u32) {
        let entry =
            (clen as u64) | (1 << COMBINED_LEN_SHIFT) | ((sym as u64) << COMBINED_LIT_SHIFT);
        let step = 1usize << clen;
        let mut idx = rev as usize;
        while idx < COMBINED_SIZE {
            self.combined[idx] = entry;
            idx += step;
        }
    }

    fn fill_length_entries(&mut self, sym: usize, clen: u32, rev: u32, dists: &ShortDists) {
        let extra_l = LEN_EXTRA[sym - 257] as u32;
        let total_l = clen + extra_l;
        if total_l > COMBINED_BITS {
            return;
        }
        let base_l = LEN_BASE[sym - 257] as usize;
        // Las distancias van por longitud de código creciente: al pasarse de
        // los 12 bits de índice, las siguientes tampoco caben.
        let fitting = dists.fitting(COMBINED_BITS - total_l);
        for v in 0..(1usize << extra_l) {
            let length = base_l + v;
            let lit_bits = rev | ((v as u32) << clen);
            // Primero la longitud sola en todos sus huecos; las distancias que
            // caben la pisan después con la entrada completa.
            let only = LENGTH_ONLY_ENTRY | total_l as u64 | ((length as u64) << COMBINED_LEN_SHIFT);
            let mut idx = lit_bits as usize;
            while idx < COMBINED_SIZE {
                self.combined[idx] = only;
                idx += 1 << total_l;
            }
            // Los campos de la longitud y de la distancia no se pisan: la
            // entrada completa es la suma de las dos partes.
            let length_part = (u64::from(total_l) * 0x41)
                | ((length as u64) << COMBINED_LEN_SHIFT)
                | (short_copy_limit(length) << COMBINED_LIT_SHIFT);
            for dist in fitting {
                let entry = length_part + dist.part;
                let step = 1usize << (total_l + u32::from(dist.len));
                let mut idx = (lit_bits | (dist.rev << total_l)) as usize;
                while idx < COMBINED_SIZE {
                    self.combined[idx] = entry;
                    idx += step;
                }
            }
        }
    }

    /// Lee la cabecera de un bloque dinámico y construye sus tablas.
    pub(crate) fn build_dynamic(&mut self, bits: &mut BitReader<'_>) -> Result<(), Error> {
        let hlit = bits.read_bits(5)? as usize + 257;
        let hdist = bits.read_bits(5)? as usize + 1;
        let hclen = bits.read_bits(4)? as usize + 4;

        let mut cl_lens = [0u8; 19];
        for &sym in CODE_LEN_ORDER.iter().take(hclen) {
            cl_lens[sym] = bits.read_bits(3)? as u8;
        }
        let mut no_sub: [u32; 0] = [];
        build_table(
            &mut self.cl,
            &mut no_sub,
            TableKind::CodeLen,
            &cl_lens,
            CODE_LEN_BITS as u8,
            CODE_LEN_BITS,
        )?;

        let total = hlit + hdist;
        let mut lens = [0u8; 320];
        let mut i = 0usize;
        while i < total {
            bits.ensure_bits(CODE_LEN_BITS)?;
            let entry = self.cl[(bits.bitbuf & ((1u64 << CODE_LEN_BITS) - 1)) as usize];
            if entry & CODE_LEN_MASK == 0 {
                return Err(invalid("flate: código de longitud no válido"));
            }
            bits.consume(entry & CODE_LEN_MASK);
            let sym = (entry >> 4) as u8;
            match sym {
                0..=15 => {
                    lens[i] = sym;
                    i += 1;
                }
                16 => {
                    if i == 0 {
                        return Err(invalid("flate: repetición sin longitud previa"));
                    }
                    let repeat = bits.read_bits(2)? as usize + 3;
                    if i + repeat > total {
                        return Err(invalid("flate: longitudes de código sobrantes"));
                    }
                    let prev = lens[i - 1];
                    lens[i..i + repeat].fill(prev);
                    i += repeat;
                }
                17 => {
                    let repeat = bits.read_bits(3)? as usize + 3;
                    if i + repeat > total {
                        return Err(invalid("flate: longitudes de código sobrantes"));
                    }
                    lens[i..i + repeat].fill(0);
                    i += repeat;
                }
                18 => {
                    let repeat = bits.read_bits(7)? as usize + 11;
                    if i + repeat > total {
                        return Err(invalid("flate: longitudes de código sobrantes"));
                    }
                    lens[i..i + repeat].fill(0);
                    i += repeat;
                }
                _ => return Err(invalid("flate: símbolo de longitud no válido")),
            }
        }

        build_table(
            &mut self.litlen,
            &mut self.litlen_sub,
            TableKind::LitLen,
            &lens[..hlit],
            15,
            LITLEN_PRIMARY_BITS,
        )?;
        build_table(
            &mut self.dist,
            &mut self.dist_sub,
            TableKind::Dist,
            &lens[hlit..total],
            15,
            DIST_PRIMARY_BITS,
        )?;
        let mut literal_weight = 0u64;
        for &len in &lens[..hlit.min(256)] {
            if len > 0 {
                literal_weight += 1u64 << (15 - len as u32);
            }
        }
        // La tabla combinada solo acelera copias cortas; en bloques de
        // literales o de copias largas se queda el camino general, que ya
        // iba más rápido que pasar cada símbolo por la reserva.
        let mut short_weight = 0u64;
        let copy_end = hlit.min(286);
        let short_end = hlit.min(268);
        for &len in &lens[257.min(short_end)..short_end] {
            if len > 0 {
                short_weight += 1u64 << (15 - len as u32);
            }
        }
        let mut long_weight = 0u64;
        for &len in &lens[short_end.min(copy_end)..copy_end] {
            if len > 0 {
                long_weight += 1u64 << (15 - len as u32);
            }
        }
        let copy_weight = short_weight + long_weight;
        if copy_weight > literal_weight && short_weight > long_weight && !reference_path() {
            self.build_combined(&lens[..hlit], &lens[hlit..total]);
            self.use_combined = true;
        } else {
            self.use_combined = false;
        }
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    /// En pruebas, obliga a este hilo a usar el camino de referencia (sin
    /// tabla combinada) para compararlo con el rápido.
    pub(crate) static REFERENCE_PATH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn reference_path() -> bool {
    REFERENCE_PATH.with(std::cell::Cell::get)
}

#[cfg(not(test))]
#[inline(always)]
fn reference_path() -> bool {
    false
}

/// Resultado de decodificar un bloque Huffman.
pub(crate) struct HuffmanOutcome {
    /// Posición final en el búfer de salida.
    pub(crate) end: usize,
    /// `true` si se llegó al final del bloque.
    pub(crate) eob: bool,
}

#[inline(always)]
fn copy_16(buf: &mut [u8], src: usize, dst: usize) {
    let chunk: [u8; 16] = buf[src..src + 16].try_into().unwrap();
    buf[dst..dst + 16].copy_from_slice(&chunk);
}

#[inline(always)]
fn copy_from_before(buf: &mut [u8], src: usize, dst: usize, len: usize) {
    // Requiere src + len <= dst, dst - src >= 16 y holgura de 16 bytes tras dst.
    let (before, after) = buf.split_at_mut(dst);
    if len <= 16 {
        let (s_chunks, _) = before[src..].as_chunks::<16>();
        let (d_chunks, _) = after[..].as_chunks_mut::<16>();
        if let (Some(s), Some(d)) = (s_chunks.first(), d_chunks.first_mut()) {
            d.copy_from_slice(s);
        }
        return;
    }
    let full = len >> 4;
    let rem = len & 15;
    let (s_chunks, _) = before[src..].as_chunks::<16>();
    let (d_chunks, _) = after[..].as_chunks_mut::<16>();
    for (s, d) in s_chunks.iter().zip(d_chunks.iter_mut()).take(full) {
        d.copy_from_slice(s);
    }
    if rem != 0 {
        let tail: [u8; 16] = before[src + len - 16..src + len].try_into().unwrap();
        after[len - 16..len].copy_from_slice(&tail);
    }
}

const fn repeat_multiplier(dist: usize) -> u128 {
    let step = dist * 8;
    let mut value = 0u128;
    let mut k = 0usize;
    while k * dist < 16 {
        value |= 1u128 << (step * k);
        k += 1;
    }
    value
}

const REPEAT_MULTIPLIER: [u128; 16] = {
    let mut table = [0u128; 16];
    let mut dist = 1usize;
    while dist < 16 {
        table[dist] = repeat_multiplier(dist);
        dist += 1;
    }
    table
};

#[inline(never)]
fn copy_match_pattern(buf: &mut [u8], out_pos: usize, dist: usize, length: usize) {
    // Distancias 1..15: repite el patrón de `dist` bytes con una multiplicación
    // en u128, sin bucle byte a byte ni ramas por distancia. Escribe de 16 en
    // 16 bytes; la holgura HUFFMAN_SLACK absorbe el exceso.
    let end = out_pos + length;
    let mut dst = out_pos;
    let mask = (1u128 << (dist * 8)) - 1;
    let multiplier = REPEAT_MULTIPLIER[dist];
    while dst < end {
        let src = dst - dist;
        let word = u128::from_le_bytes(buf[src..src + 16].try_into().unwrap());
        let chunk = (word & mask).wrapping_mul(multiplier);
        buf[dst..dst + 16].copy_from_slice(&chunk.to_le_bytes());
        dst += 16;
    }
}

#[inline(always)]
fn copy_match(buf: &mut [u8], out_pos: usize, dist: usize, length: usize) {
    if length <= 16 {
        if dist >= length {
            copy_16(buf, out_pos - dist, out_pos);
        } else if dist == 1 {
            let byte = buf[out_pos - 1];
            let chunk = [byte; 16];
            buf[out_pos..out_pos + 16].copy_from_slice(&chunk);
        } else {
            copy_match_pattern(buf, out_pos, dist, length);
        }
        return;
    }
    if dist == 1 {
        let byte = buf[out_pos - 1];
        buf[out_pos..out_pos + length].fill(byte);
        return;
    }
    if dist >= 16 {
        copy_match_slow(buf, out_pos, dist, length);
        return;
    }
    copy_match_pattern(buf, out_pos, dist, length);
}

#[inline(never)]
fn copy_match_slow(buf: &mut [u8], out_pos: usize, dist: usize, length: usize) {
    if dist >= length {
        copy_from_before(buf, out_pos - dist, out_pos, length);
        return;
    }
    let mut written = 0usize;
    while written < length {
        let block = (length - written).min(dist);
        copy_from_before(buf, out_pos + written - dist, out_pos + written, block);
        written += block;
    }
}

#[inline(never)]
fn decode_fast_legacy(
    input: &[u8],
    tables: &DecodeTables,
    buf: &mut [u8],
    mut out_pos: usize,
    pos: usize,
    mut bitbuf: u64,
    mut bitcount: u32,
) -> Result<(usize, usize, u64, u32, Option<usize>), Error> {
    if buf.len() < HUFFMAN_SLACK {
        return Ok((out_pos, pos, bitbuf, bitcount, None));
    }
    let out_limit = buf.len() - HUFFMAN_SLACK;
    let mut inp = &input[pos..];
    while inp.len() >= 8 && out_pos <= out_limit {
        if bitcount < 15 {
            let word = u64::from_le_bytes(inp[..8].try_into().unwrap());
            let advance = ((63 - bitcount) >> 3) as usize;
            let loaded = (advance * 8) as u32;
            bitbuf |= (word & ((1u64 << loaded) - 1)) << bitcount;
            inp = &inp[advance..];
            bitcount += loaded;
        }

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
                buf[out_pos] = (entry >> ENTRY_SHIFT) as u8;
                out_pos += 1;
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
                return Err(invalid("flate: código literal/longitud no válido"));
            }
            if entry & EOB != 0 {
                let nb = entry as u8 as u32;
                bitbuf >>= nb;
                bitcount -= nb;
                let new_pos = input.len() - inp.len();
                return Ok((out_pos, new_pos, bitbuf, bitcount, Some(out_pos)));
            }
            if entry & LENGTH == 0 {
                let nb = entry as u8 as u32;
                bitbuf >>= nb;
                bitcount -= nb;
                buf[out_pos] = (entry >> ENTRY_SHIFT) as u8;
                out_pos += 1;
                continue;
            }
        } else if entry & (INVALID | EOB) != 0 {
            if entry & INVALID != 0 {
                return Err(invalid("flate: código literal/longitud no válido"));
            }
            let nb = entry as u8 as u32;
            bitbuf >>= nb;
            bitcount -= nb;
            let new_pos = input.len() - inp.len();
            return Ok((out_pos, new_pos, bitbuf, bitcount, Some(out_pos)));
        }
        if bitcount < 48 {
            if inp.len() < 8 {
                let new_pos = input.len() - inp.len();
                return Ok((out_pos, new_pos, bitbuf, bitcount, None));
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
        if dist > out_pos {
            return Err(invalid("flate: distancia mayor que lo escrito"));
        }
        copy_match(buf, out_pos, dist, length);
        out_pos += length;
    }
    let new_pos = input.len() - inp.len();
    Ok((out_pos, new_pos, bitbuf, bitcount, None))
}

/// Decodifica un símbolo que la tabla combinada dejó como reserva, tras
/// recargar bits suficientes para el peor caso. Devuelve el final del bloque en
/// `eob` si el símbolo era el fin de bloque.
#[cold]
#[inline(never)]
fn decode_fast_fallback(
    tables: &DecodeTables,
    buf: &mut [u8],
    mut out_pos: usize,
    mut bitbuf: u64,
    mut bitcount: u32,
) -> Result<(usize, u64, u32, Option<usize>), Error> {
    // Quien llama acaba de recargar: hay al menos 56 bits y el peor símbolo
    // con su distancia gasta 48.
    debug_assert!(bitcount >= 56);
    let mut l_entry = tables.litlen[(bitbuf & (LITLEN_PRIMARY_SIZE as u64 - 1)) as usize];
    if l_entry & SUBTABLE != 0 {
        let offset = ((l_entry >> ENTRY_SHIFT) as usize) & (LITLEN_SUB_SIZE - 1);
        let sub_idx = ((bitbuf >> LITLEN_PRIMARY_BITS) & ((1u64 << LITLEN_SUB_BITS) - 1)) as usize;
        l_entry = tables.litlen_sub[(offset + sub_idx) & (LITLEN_SUB_SIZE - 1)];
    }
    if l_entry & INVALID != 0 {
        return Err(invalid("flate: código literal/longitud no válido"));
    }
    if l_entry & LENGTH == 0 {
        if l_entry & EOB != 0 {
            let nb = l_entry as u8 as u32;
            return Ok((out_pos, bitbuf >> nb, bitcount - nb, Some(out_pos)));
        }
        let nb = l_entry as u8 as u32;
        buf[out_pos] = (l_entry >> ENTRY_SHIFT) as u8;
        return Ok((out_pos + 1, bitbuf >> nb, bitcount - nb, None));
    }
    let total_l = l_entry as u8 as u32;
    let extra_l = (l_entry >> LENGTH_EXTRA_SHIFT) & 0xF;
    let code_l = total_l - extra_l;
    let base_l = ((l_entry >> ENTRY_SHIFT) & 0x1FF) as usize;
    let length = base_l + ((bitbuf >> code_l) & ((1u64 << extra_l) - 1)) as usize;
    bitbuf >>= total_l;
    bitcount -= total_l;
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
    bitbuf >>= total_d;
    bitcount -= total_d;
    if dist > out_pos {
        return Err(invalid("flate: distancia mayor que lo escrito"));
    }
    copy_match(buf, out_pos, dist, length);
    out_pos += length;
    Ok((out_pos, bitbuf, bitcount, None))
}

/// Longitud, distancia y bits gastados de una entrada `LENGTH_ONLY_ENTRY`,
/// con la distancia de la tabla primaria; `None` si la entrada es otra
/// reserva o la distancia necesita subtabla o no es válida. Con los 56 bits de
/// una recarga caben los 12 de la longitud y los 21 de la distancia.
#[inline(always)]
pub(crate) fn length_only_dist(
    tables: &DecodeTables,
    bitbuf: u64,
    entry: u64,
) -> Option<(usize, usize, u32)> {
    if entry & LENGTH_ONLY_ENTRY != LENGTH_ONLY_ENTRY {
        return None;
    }
    let total_l = (entry & 0x3F) as u32;
    let length = ((entry >> COMBINED_LEN_SHIFT) & 0x1FF) as usize;
    let rest = bitbuf >> total_l;
    let d_entry = tables.dist[(rest & (DIST_PRIMARY_SIZE as u64 - 1)) as usize];
    if d_entry & (SUBTABLE | INVALID) != 0 {
        return None;
    }
    let total_d = d_entry as u8 as u32;
    let extra_d = (d_entry >> DIST_EXTRA_SHIFT) & 0xF;
    let base_d = ((d_entry >> ENTRY_SHIFT) & 0x7FFF) as usize;
    let dist = base_d + ((rest >> (total_d - extra_d)) & ((1u64 << extra_d) - 1)) as usize;
    Some((length, dist, total_l + total_d))
}

/// Recarga sin ramas: con 8 bytes de entrada deja al menos 56 bits válidos.
/// Los bits por encima de `bitcount` son los siguientes del flujo, así que
/// volver a cargarlos no cambia nada.
#[inline(always)]
pub(crate) fn refill(input: &[u8], in_pos: &mut usize, bitbuf: &mut u64, bitcount: &mut u32) {
    let word = u64::from_le_bytes(input[*in_pos..*in_pos + 8].try_into().unwrap());
    *bitbuf |= word << *bitcount;
    *in_pos += ((63 - *bitcount) >> 3) as usize;
    *bitcount |= 56;
}

#[inline(never)]
fn decode_fast(
    input: &[u8],
    tables: &DecodeTables,
    buf: &mut [u8],
    mut out_pos: usize,
    pos: usize,
    mut bitbuf: u64,
    mut bitcount: u32,
) -> Result<(usize, usize, u64, u32, Option<usize>), Error> {
    if !tables.use_combined {
        return decode_fast_legacy(input, tables, buf, out_pos, pos, bitbuf, bitcount);
    }
    if buf.len() < HUFFMAN_SLACK {
        return Ok((out_pos, pos, bitbuf, bitcount, None));
    }
    let out_limit = buf.len() - HUFFMAN_SLACK;
    let mut in_pos = pos;
    let table = &tables.combined;
    const MASK: u64 = COMBINED_SIZE as u64 - 1;
    // Cada vuelta recarga sin ramas hasta 56 bits y gasta un símbolo de 25
    // bits como mucho: al consultar el siguiente quedan al menos 31 válidos,
    // así que la consulta sale antes de la copia y no espera a la recarga.
    if in_pos + 8 > input.len() {
        return Ok((out_pos, in_pos, bitbuf, bitcount, None));
    }
    refill(input, &mut in_pos, &mut bitbuf, &mut bitcount);
    let mut entry = table[(bitbuf & MASK) as usize];
    while in_pos + 8 <= input.len() && out_pos <= out_limit {
        refill(input, &mut in_pos, &mut bitbuf, &mut bitcount);
        if (entry as i64) < 0 {
            if let Some((length, dist, used)) = length_only_dist(tables, bitbuf, entry) {
                bitbuf >>= used;
                bitcount -= used;
                entry = table[(bitbuf & MASK) as usize];
                if dist > out_pos {
                    return Err(invalid("flate: distancia mayor que lo escrito"));
                }
                copy_match(buf, out_pos, dist, length);
                out_pos += length;
                continue;
            }
            let (new_out, new_buf, new_count, eob) =
                decode_fast_fallback(tables, buf, out_pos, bitbuf, bitcount)?;
            out_pos = new_out;
            bitbuf = new_buf;
            bitcount = new_count;
            if let Some(end) = eob {
                let clean = (1u64 << bitcount) - 1;
                return Ok((end, in_pos, bitbuf & clean, bitcount, Some(end)));
            }
            if in_pos + 8 > input.len() {
                break;
            }
            refill(input, &mut in_pos, &mut bitbuf, &mut bitcount);
            entry = table[(bitbuf & MASK) as usize];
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
        if dist > out_pos {
            return Err(invalid("flate: distancia mayor que lo escrito"));
        }
        // Literales (distancia cero) y copias de hasta 32 bytes que no se
        // solapan con su destino van por el mismo camino sin ramas.
        if dist.wrapping_sub(1) >= literals as usize {
            copy_short_or_literal(buf, out_pos, dist, literals);
        } else if dist >= 16 {
            // Cada bloque de 16 lee bytes ya escritos: la distancia los separa.
            let mut done = 0;
            while done < length {
                copy_16(buf, out_pos + done - dist, out_pos + done);
                done += 16;
            }
        } else {
            copy_match(buf, out_pos, dist, length);
        }
        out_pos += length;
    }
    let clean = (1u64 << bitcount) - 1;
    Ok((out_pos, in_pos, bitbuf & clean, bitcount, None))
}

/// Escribe un literal (`dist == 0`, con sus bytes en `literals`) o copia hasta
/// 32 bytes desde `dist` atrás. Lee los 32 bytes de origen antes de escribir,
/// así que vale si la copia no se solapa con su destino; lo que pasa de la
/// longitud cae en la holgura y lo pisa el símbolo siguiente.
#[inline(always)]
fn copy_short_or_literal(buf: &mut [u8], out_pos: usize, dist: usize, literals: u64) {
    // Un solo tramo con origen y destino: su longitud, `dist + 32`, deja ver
    // al compilador que ambos caben sin más comprobaciones.
    let region = &mut buf[out_pos - dist..out_pos + SHORT_COPY];
    let Some(&src) = region.first_chunk::<SHORT_COPY>() else {
        return;
    };
    let (words, _) = src.as_chunks::<8>();
    let first = if dist == 0 {
        literals
    } else {
        u64::from_le_bytes(words[0])
    };
    let Some(dst) = region[dist..].first_chunk_mut::<SHORT_COPY>() else {
        return;
    };
    let (out, _) = dst.as_chunks_mut::<8>();
    out[0] = first.to_le_bytes();
    out[1] = words[1];
    out[2] = words[2];
    out[3] = words[3];
}

fn copy_match_generic(buf: &mut [u8], out_pos: usize, dist: usize, length: usize) {
    if dist == 1 {
        let byte = buf[out_pos - 1];
        buf[out_pos..out_pos + length].fill(byte);
        return;
    }
    if dist >= length {
        buf.copy_within(out_pos - dist..out_pos - dist + length, out_pos);
        return;
    }
    let mut copied = 0usize;
    while copied < length {
        let n = (length - copied).min(dist);
        let src = out_pos + copied - dist;
        buf.copy_within(src..src + n, out_pos + copied);
        copied += n;
    }
}

/// Decodifica símbolos de un bloque Huffman hasta el fin de bloque o hasta
/// que queden menos de `HUFFMAN_SLACK` bytes libres en `buf[out_pos..]`.
/// El camino rápido se activa cuando hay 8 bytes de entrada y holgura
/// suficiente; el índice de salida es absoluto dentro de `buf`.
pub(crate) fn decode_huffman_block(
    bits: &mut BitReader<'_>,
    tables: &DecodeTables,
    buf: &mut [u8],
    mut out_pos: usize,
) -> Result<HuffmanOutcome, Error> {
    if buf.len() < HUFFMAN_SLACK {
        return Err(invalid("flate: búfer de salida demasiado pequeño"));
    }
    if bits.input.len() >= 8 {
        let (new_out, new_pos, new_buf, new_count, eob) = decode_fast(
            bits.input,
            tables,
            buf,
            out_pos,
            bits.pos,
            bits.bitbuf,
            bits.bitcount,
        )?;
        out_pos = new_out;
        bits.pos = new_pos;
        bits.bitbuf = new_buf;
        bits.bitcount = new_count;
        if let Some(end) = eob {
            return Ok(HuffmanOutcome { end, eob: true });
        }
    }

    let out_limit = buf.len() - HUFFMAN_SLACK;
    loop {
        if out_pos > out_limit {
            return Ok(HuffmanOutcome {
                end: out_pos,
                eob: false,
            });
        }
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
            return Ok(HuffmanOutcome {
                end: out_pos,
                eob: true,
            });
        }
        if entry & LENGTH == 0 {
            bits.consume(entry as u8 as u32);
            buf[out_pos] = (entry >> ENTRY_SHIFT) as u8;
            out_pos += 1;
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
        let base = ((d_entry >> ENTRY_SHIFT) & 0x7FFF) as usize;
        let dist = base
            + if dextra > 0 {
                bits.read_bits(dextra)? as usize
            } else {
                0
            };
        if dist > out_pos {
            return Err(invalid("flate: distancia mayor que lo escrito"));
        }
        copy_match_generic(buf, out_pos, dist, length);
        out_pos += length;
    }
}

pub(crate) fn adler32_update(adler: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        crate::sys::adler32(adler, data)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        adler32_portable(adler, data)
    }
}

/// Adler-32 sin instrucciones vectoriales explícitas: referencia en pruebas y
/// camino de las arquitecturas sin NEON.
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub(crate) fn adler32_portable(adler: u32, data: &[u8]) -> u32 {
    const BASE: u32 = 65521;
    // 32 carriles y 22 vueltas: con bytes 255, w[j] cabe en u16 (64515).
    const LANES: usize = 32;
    const BLOCK: usize = LANES * 22;
    let mut s1 = (adler & 0xFFFF) as u64;
    let mut s2 = (adler >> 16) as u64;
    let mut rest = data;

    let block_acc = |block: &[u8], s1: &mut u64, s2: &mut u64| {
        let mut a = [0u16; LANES];
        let mut w = [0u16; LANES];
        let (chunks, _) = block.as_chunks::<LANES>();
        for bytes in chunks {
            for j in 0..LANES {
                a[j] += bytes[j] as u16;
                w[j] += a[j];
            }
        }
        let mut sum = 0u64;
        let mut wsum = 0u64;
        let mut jsum = 0u64;
        for j in 0..LANES {
            sum += a[j] as u64;
            wsum += w[j] as u64;
            jsum += (j as u64) * a[j] as u64;
        }
        let len = (chunks.len() * LANES) as u64;
        let gw = (LANES as u64) * wsum - jsum;
        *s2 += len * *s1 + gw;
        *s1 += sum;
    };

    while rest.len() >= BLOCK {
        block_acc(&rest[..BLOCK], &mut s1, &mut s2);
        s1 %= BASE as u64;
        s2 %= BASE as u64;
        rest = &rest[BLOCK..];
    }
    let full = rest.len() / LANES * LANES;
    if full > 0 {
        block_acc(&rest[..full], &mut s1, &mut s2);
    }
    for &b in &rest[full..] {
        s1 += b as u64;
        s2 += s1;
    }
    s1 %= BASE as u64;
    s2 %= BASE as u64;
    ((s2 as u32) << 16) | s1 as u32
}

pub(crate) fn parse_zlib_header(input: &[u8]) -> Result<&[u8], Error> {
    if input.len() < 2 {
        return Err(invalid("flate: entrada truncada"));
    }
    let cmf = input[0];
    let flg = input[1];
    if cmf & 0x0F != 8 {
        return Err(invalid("flate: método de compresión no válido"));
    }
    if cmf >> 4 > 7 {
        return Err(invalid("flate: ventana mayor de 32 KiB"));
    }
    if !(((cmf as u16) << 8) | flg as u16).is_multiple_of(31) {
        return Err(invalid("flate: cabecera zlib incorrecta"));
    }
    if flg & 0x20 != 0 {
        return Err(invalid("flate: diccionario predefinido no admitido"));
    }
    Ok(&input[2..])
}

enum BlockState {
    Header,
    Stored { remaining: usize, last: bool },
    Huffman { last: bool },
    Done,
}

struct ChunkResult {
    end: usize,
    finished: bool,
}

struct InflateCore<'a> {
    bits: BitReader<'a>,
    tables: SpareTables,
    state: BlockState,
}

/// Tablas prestadas del hilo; al soltarlas vuelven a él.
struct SpareTables(Option<Box<DecodeTables>>);

impl SpareTables {
    fn take() -> Self {
        let tables = SPARE_TABLES
            .try_with(std::cell::Cell::take)
            .ok()
            .flatten()
            .unwrap_or_default();
        Self(Some(tables))
    }
}

impl std::ops::Deref for SpareTables {
    type Target = DecodeTables;
    fn deref(&self) -> &DecodeTables {
        self.0.as_deref().expect("tablas presentes hasta soltarlas")
    }
}

impl std::ops::DerefMut for SpareTables {
    fn deref_mut(&mut self) -> &mut DecodeTables {
        self.0
            .as_deref_mut()
            .expect("tablas presentes hasta soltarlas")
    }
}

impl Drop for SpareTables {
    fn drop(&mut self) {
        let tables = self.0.take();
        // Al cerrar el hilo ya no hay dónde guardarlas y se liberan sin más.
        SPARE_TABLES
            .try_with(|spare| spare.set(tables))
            .unwrap_or(());
    }
}

thread_local! {
    /// Tablas del último flujo terminado en este hilo. Cada bloque Huffman
    /// reconstruye las suyas antes de leerlas, así que se pueden reutilizar;
    /// rellenar 74 KiB por flujo pesaba más que descomprimir los flujos
    /// pequeños de un patrón.
    static SPARE_TABLES: std::cell::Cell<Option<Box<DecodeTables>>> =
        const { std::cell::Cell::new(None) };
}

impl<'a> InflateCore<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self {
            bits: BitReader::new(input),
            tables: SpareTables::take(),
            state: BlockState::Header,
        }
    }

    fn decode_chunk(&mut self, buf: &mut [u8], start: usize) -> Result<ChunkResult, Error> {
        let mut out_pos = start;
        loop {
            match self.state {
                BlockState::Done => {
                    return Ok(ChunkResult {
                        end: out_pos,
                        finished: true,
                    });
                }
                BlockState::Header => {
                    let last = self.bits.read_bits(1)? != 0;
                    let btype = self.bits.read_bits(2)?;
                    match btype {
                        0 => {
                            self.bits.align_to_byte();
                            let len = self.bits.read_bits(16)? as usize;
                            let nlen = self.bits.read_bits(16)? as usize;
                            if (len ^ nlen) != 0xFFFF {
                                return Err(invalid("flate: LEN y NLEN no coinciden"));
                            }
                            self.state = BlockState::Stored {
                                remaining: len,
                                last,
                            };
                        }
                        1 => {
                            self.tables.build_fixed();
                            self.state = BlockState::Huffman { last };
                        }
                        2 => {
                            self.tables.build_dynamic(&mut self.bits)?;
                            self.state = BlockState::Huffman { last };
                        }
                        _ => return Err(invalid("flate: tipo de bloque 3")),
                    }
                }
                BlockState::Stored { remaining, last } => {
                    if remaining == 0 {
                        self.state = if last {
                            BlockState::Done
                        } else {
                            BlockState::Header
                        };
                        continue;
                    }
                    let space = buf.len() - out_pos;
                    if space == 0 {
                        return Ok(ChunkResult {
                            end: out_pos,
                            finished: false,
                        });
                    }
                    let want = remaining.min(space);
                    self.bits
                        .read_aligned_exact(&mut buf[out_pos..out_pos + want])?;
                    out_pos += want;
                    let rem = remaining - want;
                    self.state = if rem == 0 {
                        if last {
                            BlockState::Done
                        } else {
                            BlockState::Header
                        }
                    } else {
                        BlockState::Stored {
                            remaining: rem,
                            last,
                        }
                    };
                }
                BlockState::Huffman { last } => {
                    let res = decode_huffman_block(&mut self.bits, &self.tables, buf, out_pos)?;
                    out_pos = res.end;
                    if res.eob {
                        self.state = if last {
                            BlockState::Done
                        } else {
                            BlockState::Header
                        };
                    } else {
                        return Ok(ChunkResult {
                            end: out_pos,
                            finished: false,
                        });
                    }
                }
            }
        }
    }

    fn read_adler(&mut self) -> Result<u32, Error> {
        self.bits.align_to_byte();
        let bit_pos = self.bits.bit_position();
        let byte_pos = (bit_pos / 8) as usize;
        let input = self.bits.input;
        let Some(end) = byte_pos.checked_add(4) else {
            return Err(invalid("flate: entrada truncada"));
        };
        if end > input.len() {
            return Err(invalid("flate: entrada truncada"));
        }
        let b = &input[byte_pos..end];
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

fn reserve_output(output: &mut Vec<u8>, needed: usize) -> Result<(), Error> {
    if needed > output.capacity() {
        output
            .try_reserve(needed - output.len())
            .map_err(|_| invalid("flate: sin memoria"))?;
    }
    Ok(())
}

/// Descomprime un flujo zlib completo directamente sobre `output`.
/// `size_hint` reserva capacidad inicial; un valor enorme se recorta a
/// `MAX_INITIAL_RESERVE` para que una pista falsa no infle la memoria.
pub fn inflate(input: &[u8], size_hint: Option<usize>) -> Result<Vec<u8>, Error> {
    inflate_limited(input, size_hint, usize::MAX)
}

/// Como `inflate`, pero deja de descomprimir en cuanto la salida pasa de
/// `limit` y la devuelve así, más larga que el tope y sin comprobar el resto.
pub fn inflate_limited(
    input: &[u8],
    size_hint: Option<usize>,
    limit: usize,
) -> Result<Vec<u8>, Error> {
    let payload = parse_zlib_header(input)?;
    let exact = size_hint.and_then(|hint| {
        hint.checked_add(HUFFMAN_SLACK)
            .filter(|&needed| needed <= MAX_INITIAL_RESERVE)
    });
    let initial = match size_hint {
        Some(hint) => exact.unwrap_or(hint.min(MAX_INITIAL_RESERVE)),
        None => 0,
    };
    let mut output = Vec::new();
    output
        .try_reserve(initial)
        .map_err(|_| invalid("flate: sin memoria"))?;
    let mut core = InflateCore::new(payload);
    let mut adler = 1u32;
    // Sin pista, el primer trozo se ajusta a la entrada y crece al doble hasta
    // `BUF_SIZE`: poner a cero 128 KiB por cada flujo de 200 bytes costaba más
    // que descomprimirlo.
    let mut step = payload
        .len()
        .saturating_mul(4)
        .clamp(MIN_FIRST_CHUNK, BUF_SIZE);
    loop {
        let start = output.len();
        let desired = match exact {
            Some(target) if target > start.saturating_add(HUFFMAN_SLACK) => target,
            _ => start
                .checked_add(step)
                .ok_or_else(|| invalid("flate: sin memoria"))?,
        };
        step = (step * 2).min(BUF_SIZE);
        reserve_output(&mut output, desired)?;
        output.resize(desired, 0);
        let chunk = core.decode_chunk(&mut output, start)?;
        let end = chunk.end;
        if end > start {
            adler = adler32_update(adler, &output[start..end]);
        }
        if chunk.finished {
            let expected = core.read_adler()?;
            if expected != adler {
                return Err(invalid("flate: Adler-32 incorrecto"));
            }
            output.truncate(end);
            return Ok(output);
        }
        output.truncate(end);
        if end > limit {
            return Ok(output);
        }
    }
}

/// Igual que `inflate`, pero escribe sobre `buf`, que se reutiliza entre
/// llamadas sin volver a ponerlo a cero ni reservarlo: así quien descomprime
/// muchos flujos seguidos no paga la reserva, la puesta a cero ni los fallos
/// de página de cada uno. Devuelve la longitud descomprimida; solo
/// `buf[..len]` es válido y el resto conserva restos de llamadas anteriores.
pub fn inflate_reusing(input: &[u8], buf: &mut Vec<u8>) -> Result<usize, Error> {
    let payload = parse_zlib_header(input)?;
    let mut core = InflateCore::new(payload);
    let mut adler = 1u32;
    let mut start = 0usize;
    loop {
        let desired = start
            .checked_add(BUF_SIZE)
            .ok_or_else(|| invalid("flate: sin memoria"))?;
        if buf.len() < desired {
            let grown = desired.max(buf.len().saturating_mul(2));
            reserve_output(buf, grown)?;
            buf.resize(grown, 0);
        }
        // El búfer entero: un trozo más largo solo cambia dónde se pausa la
        // decodificación, no lo que sale, y deja más tramo al camino rápido.
        let chunk = core.decode_chunk(buf, start)?;
        let end = chunk.end;
        if end > start {
            adler = adler32_update(adler, &buf[start..end]);
        }
        if chunk.finished {
            if core.read_adler()? != adler {
                return Err(invalid("flate: Adler-32 incorrecto"));
            }
            return Ok(end);
        }
        start = end;
    }
}

/// Descompresor por trozos para flujos grandes.
pub struct Decoder<'a> {
    core: InflateCore<'a>,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    adler: u32,
    done: bool,
    failed: bool,
}

impl<'a> Decoder<'a> {
    /// Prepara la descompresión de un flujo zlib.
    pub fn new(input: &'a [u8]) -> Result<Self, Error> {
        let payload = parse_zlib_header(input)?;
        Ok(Self {
            core: InflateCore::new(payload),
            buf: vec![0u8; BUF_SIZE],
            start: 0,
            end: 0,
            adler: 1,
            done: false,
            failed: false,
        })
    }
}

fn to_io_error(err: Error) -> std::io::Error {
    match err {
        Error::Io(e) => e,
        other => std::io::Error::new(std::io::ErrorKind::InvalidData, other.to_string()),
    }
}

impl Read for Decoder<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.failed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "flate: error previo",
            ));
        }
        loop {
            if self.start < self.end {
                let n = (self.end - self.start).min(out.len());
                out[..n].copy_from_slice(&self.buf[self.start..self.start + n]);
                self.start += n;
                return Ok(n);
            }
            if self.done {
                return Ok(0);
            }

            let total = self.end;
            let keep = total.min(HISTORY_SIZE);
            if total != keep {
                self.buf.copy_within(total - keep..total, 0);
            }
            self.start = keep;
            self.end = keep;

            let result = self.core.decode_chunk(&mut self.buf, keep);
            match result {
                Ok(chunk) => {
                    let end = chunk.end;
                    if end > keep {
                        self.adler = adler32_update(self.adler, &self.buf[keep..end]);
                    }
                    self.end = end;
                    if chunk.finished {
                        let expected = match self.core.read_adler() {
                            Ok(v) => v,
                            Err(e) => {
                                self.failed = true;
                                return Err(to_io_error(e));
                            }
                        };
                        if expected != self.adler {
                            self.failed = true;
                            return Err(to_io_error(invalid("flate: Adler-32 incorrecto")));
                        }
                        self.done = true;
                    }
                }
                Err(e) => {
                    self.failed = true;
                    return Err(to_io_error(e));
                }
            }
        }
    }
}

/// Bytes de entrada comprimida que tiene a mano `WindowDecoder`.
const WINDOW_SIZE: usize = 4 << 20;
/// Entrada que debe quedar por delante antes de descomprimir un trozo. Un
/// trozo de salida cabe en mucha menos entrada salvo en flujos patológicos,
/// que fallan como truncados y el llamador sigue por otro camino.
const WINDOW_MARGIN: usize = 2 << 20;

/// Descompresor por trozos que lee la entrada comprimida por ventanas con
/// `fetch(desplazamiento, destino)`, sin tenerla entera en memoria. Así un
/// flujo enorme de un archivo mapeado no ocupa memoria residente.
pub struct WindowDecoder<F> {
    fetch: F,
    /// Longitud total de la entrada comprimida.
    total: usize,
    window: Vec<u8>,
    /// Desplazamiento en la entrada del primer byte de `window`.
    window_start: usize,
    /// Estado del lector de bits, relativo a `window`.
    pos: usize,
    bitbuf: u64,
    bitcount: u32,
    tables: Option<SpareTables>,
    state: BlockState,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    adler: u32,
    done: bool,
    failed: bool,
}

impl<F: FnMut(usize, &mut [u8]) -> Result<usize, Error>> WindowDecoder<F> {
    /// Prepara la descompresión de un flujo zlib de `total` bytes.
    pub fn new(total: usize, fetch: F) -> Result<Self, Error> {
        let mut decoder = Self {
            fetch,
            total,
            window: Vec::with_capacity(WINDOW_SIZE.min(total)),
            window_start: 0,
            pos: 0,
            bitbuf: 0,
            bitcount: 0,
            tables: Some(SpareTables::take()),
            state: BlockState::Header,
            buf: vec![0u8; BUF_SIZE],
            start: 0,
            end: 0,
            adler: 1,
            done: false,
            failed: false,
        };
        decoder.fill_window()?;
        let header = decoder.window.len() - parse_zlib_header(&decoder.window)?.len();
        decoder.pos = header;
        Ok(decoder)
    }

    /// Desplaza la ventana hasta la posición de lectura y la rellena.
    fn fill_window(&mut self) -> Result<(), Error> {
        let keep = self.pos.min(self.window.len());
        self.window.drain(..keep);
        self.window_start += keep;
        self.pos -= keep;
        let have = self.window_start + self.window.len();
        let want = (self.total - have).min(WINDOW_SIZE - self.window.len());
        let old = self.window.len();
        self.window.resize(old + want, 0);
        let mut filled = old;
        while filled < self.window.len() {
            let n = (self.fetch)(self.window_start + filled, &mut self.window[filled..])?;
            if n == 0 {
                return Err(invalid("flate: entrada truncada"));
            }
            filled += n;
        }
        Ok(())
    }

    fn decode_step(&mut self, keep: usize) -> Result<ChunkResult, Error> {
        let at_end = self.window_start + self.window.len() >= self.total;
        if !at_end && self.window.len() - self.pos.min(self.window.len()) < WINDOW_MARGIN {
            self.fill_window()?;
        }
        let tables = self
            .tables
            .take()
            .ok_or_else(|| invalid("flate: error previo"))?;
        let mut core = InflateCore {
            bits: BitReader {
                input: &self.window,
                pos: self.pos,
                bitbuf: self.bitbuf,
                bitcount: self.bitcount,
            },
            tables,
            state: std::mem::replace(&mut self.state, BlockState::Done),
        };
        let result = core.decode_chunk(&mut self.buf, keep);
        let adler = match &result {
            Ok(chunk) if chunk.finished => Some(core.read_adler()),
            _ => None,
        };
        self.pos = core.bits.pos;
        self.bitbuf = core.bits.bitbuf;
        self.bitcount = core.bits.bitcount;
        self.state = core.state;
        self.tables = Some(core.tables);
        let chunk = result?;
        let end = chunk.end;
        if end > keep {
            self.adler = adler32_update(self.adler, &self.buf[keep..end]);
        }
        if let Some(expected) = adler {
            if expected? != self.adler {
                return Err(invalid("flate: Adler-32 incorrecto"));
            }
            self.done = true;
        }
        Ok(chunk)
    }
}

impl<F: FnMut(usize, &mut [u8]) -> Result<usize, Error>> Read for WindowDecoder<F> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.failed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "flate: error previo",
            ));
        }
        loop {
            if self.start < self.end {
                let n = (self.end - self.start).min(out.len());
                out[..n].copy_from_slice(&self.buf[self.start..self.start + n]);
                self.start += n;
                return Ok(n);
            }
            if self.done {
                return Ok(0);
            }
            let total = self.end;
            let keep = total.min(HISTORY_SIZE);
            if total != keep {
                self.buf.copy_within(total - keep..total, 0);
            }
            self.start = keep;
            self.end = keep;
            match self.decode_step(keep) {
                Ok(chunk) => self.end = chunk.end,
                Err(e) => {
                    self.failed = true;
                    return Err(to_io_error(e));
                }
            }
        }
    }
}

#[cfg(test)]
const EMPTY_ZLIB: &[u8] = &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01];
#[cfg(test)]
const STORED_ZLIB: &[u8] = &[
    0x78, 0x01, 0x01, 0x0a, 0x00, 0xf5, 0xff, 0x68, 0x6f, 0x6c, 0x61, 0x20, 0x6d, 0x75, 0x6e, 0x64,
    0x6f, 0x15, 0x3e, 0x03, 0xe8,
];
#[cfg(test)]
const FIXED_ZLIB: &[u8] = &[
    0x78, 0x01, 0x4b, 0x4c, 0x4a, 0x4e, 0xc4, 0x86, 0x00, 0x72, 0xe0, 0x09, 0x31,
];
#[cfg(test)]
const DYN_ZLIB: &[u8] = &[
    0x78, 0xda, 0xd5, 0x8b, 0xcb, 0x01, 0x83, 0x30, 0x0c, 0xc5, 0x56, 0x79, 0x13, 0xb0, 0x05, 0xb7,
    0x2e, 0xf1, 0xea, 0x18, 0x70, 0x6b, 0xe2, 0x62, 0x48, 0x3f, 0x4c, 0xdf, 0xac, 0xc1, 0x49, 0xd2,
    0x41, 0xa3, 0xe3, 0xad, 0x1e, 0x27, 0xd6, 0x96, 0x62, 0xea, 0x9c, 0x03, 0x8b, 0xd5, 0xd2, 0x20,
    0xb1, 0x1a, 0x31, 0xa9, 0xdb, 0x09, 0x61, 0x16, 0x73, 0x0f, 0xfc, 0xf0, 0xb4, 0x8f, 0x0d, 0x18,
    0xaf, 0xb0, 0xdd, 0x08, 0xb1, 0x99, 0x99, 0xc4, 0x11, 0xc2, 0x3b, 0xa1, 0x8e, 0x9d, 0xdf, 0x98,
    0xa2, 0xa2, 0xe8, 0x91, 0xdc, 0x3b, 0x1c, 0x2f, 0xba, 0xd6, 0xad, 0x69, 0x8f, 0xee, 0x0f, 0x0e,
    0x7f, 0xf3, 0x4e, 0x64, 0xaa,
];
#[cfg(test)]
const DIST1_ZLIB: &[u8] = &[0x78, 0x9c, 0x8b, 0x1a, 0x05, 0x00, 0x40, 0xd1, 0x5b, 0x0f];
#[cfg(test)]
const DIST32768_ZLIB: &[u8] = &[
    0x78, 0x9c, 0x72, 0x1c, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28,
    0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3,
    0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c,
    0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30,
    0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1,
    0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05,
    0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14,
    0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51,
    0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46,
    0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18,
    0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60,
    0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82,
    0x51, 0x30, 0x0a, 0x46, 0xc1, 0x28, 0x18, 0x05, 0xa3, 0x60, 0x14, 0x8c, 0x82, 0x51, 0x30, 0x0a,
    0x46, 0x81, 0x13, 0x60, 0xa3, 0xf7, 0xff, 0x03, 0x00, 0xba, 0xba, 0xc3, 0x64,
];
#[cfg(test)]
const TXT: &[u8] = &[
    0x45, 0x6c, 0x20, 0x76, 0x65, 0x6c, 0x6f, 0x7a, 0x20, 0x6d, 0x75, 0x72, 0x63, 0x69, 0x65, 0x6c,
    0x61, 0x67, 0x6f, 0x20, 0x68, 0x69, 0x6e, 0x64, 0x75, 0x20, 0x63, 0x6f, 0x6d, 0x69, 0x61, 0x20,
    0x66, 0x65, 0x6c, 0x69, 0x7a, 0x20, 0x63, 0x61, 0x72, 0x64, 0x69, 0x6c, 0x6c, 0x6f, 0x20, 0x79,
    0x20, 0x6b, 0x69, 0x77, 0x69, 0x2e, 0x20, 0x45, 0x6c, 0x20, 0x76, 0x65, 0x6c, 0x6f, 0x7a, 0x20,
    0x6d, 0x75, 0x72, 0x63, 0x69, 0x65, 0x6c, 0x61, 0x67, 0x6f, 0x20, 0x68, 0x69, 0x6e, 0x64, 0x75,
    0x20, 0x63, 0x6f, 0x6d, 0x69, 0x61, 0x20, 0x66, 0x65, 0x6c, 0x69, 0x7a, 0x20, 0x63, 0x61, 0x72,
    0x64, 0x69, 0x6c, 0x6c, 0x6f, 0x20, 0x79, 0x20, 0x6b, 0x69, 0x77, 0x69, 0x2e, 0x20, 0x45, 0x6c,
    0x20, 0x76, 0x65, 0x6c, 0x6f, 0x7a, 0x20, 0x6d, 0x75, 0x72, 0x63, 0x69, 0x65, 0x6c, 0x61, 0x67,
    0x6f, 0x20, 0x68, 0x69, 0x6e, 0x64, 0x75, 0x20, 0x63, 0x6f, 0x6d, 0x69, 0x61, 0x20, 0x66, 0x65,
    0x6c, 0x69, 0x7a, 0x20, 0x63, 0x61, 0x72, 0x64, 0x69, 0x6c, 0x6c, 0x6f, 0x20, 0x79, 0x20, 0x6b,
    0x69, 0x77, 0x69, 0x2e, 0x20, 0x45, 0x6c, 0x20, 0x76, 0x65, 0x6c, 0x6f, 0x7a, 0x20, 0x6d, 0x75,
    0x72, 0x63, 0x69, 0x65, 0x6c, 0x61, 0x67, 0x6f, 0x20, 0x68, 0x69, 0x6e, 0x64, 0x75, 0x20, 0x63,
    0x6f, 0x6d, 0x69, 0x61, 0x20, 0x66, 0x65, 0x6c, 0x69, 0x7a, 0x20, 0x63, 0x61, 0x72, 0x64, 0x69,
    0x6c, 0x6c, 0x6f, 0x20, 0x79, 0x20, 0x6b, 0x69, 0x77, 0x69, 0x2e, 0x20, 0x4c, 0x61, 0x20, 0x63,
    0x69, 0x67, 0x61, 0x72, 0x72, 0x61, 0x20, 0x74, 0x6f, 0x63, 0x61, 0x62, 0x61, 0x20, 0x65, 0x6c,
    0x20, 0x73, 0x61, 0x78, 0x6f, 0x66, 0x6f, 0x6e, 0x20, 0x64, 0x65, 0x74, 0x72, 0x61, 0x73, 0x20,
    0x64, 0x65, 0x6c, 0x20, 0x70, 0x61, 0x6c, 0x65, 0x6e, 0x71, 0x75, 0x65, 0x20, 0x64, 0x65, 0x20,
    0x70, 0x61, 0x6a, 0x61, 0x2e,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;

    fn from_hex(s: &str) -> Vec<u8> {
        assert!(s.len().is_multiple_of(2));
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn err_msg(result: Result<Vec<u8>, Error>) -> String {
        match result {
            Err(Error::Invalid(s)) => s,
            Err(other) => panic!("error inesperado: {other:?}"),
            Ok(v) => panic!("se esperaba error y salieron {} bytes", v.len()),
        }
    }

    fn expected_dist32768() -> Vec<u8> {
        let mut out = vec![b'A'; 32767];
        out.push(b'B');
        out.extend(std::iter::repeat_n(b'A', 258));
        out
    }

    fn decode_chunks(input: &[u8], chunk: usize) -> Result<Vec<u8>, Error> {
        let mut decoder = Decoder::new(input)?;
        let mut out = Vec::new();
        let mut buf = vec![0u8; chunk];
        loop {
            match decoder.read(&mut buf) {
                Ok(0) => return Ok(out),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) => {
                    return Err(Error::Invalid(format!("lectura: {e}")));
                }
            }
        }
    }

    /// Escritor de bits LSB primero para construir flujos DEFLATE en pruebas.
    struct BitWriter {
        value: u64,
        count: u32,
        bytes: Vec<u8>,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                value: 0,
                count: 0,
                bytes: Vec::new(),
            }
        }

        fn write_bits(&mut self, value: u32, bits: u32) {
            self.value |= (value as u64) << self.count;
            self.count += bits;
            while self.count >= 8 {
                self.bytes.push(self.value as u8);
                self.value >>= 8;
                self.count -= 8;
            }
        }

        /// Escribe un código Huffman con el bit menos significativo primero.
        fn write_code(&mut self, code: u32, bits: u32) {
            self.write_bits(reverse_bits(code, bits as u8), bits);
        }

        fn finish(mut self) -> Vec<u8> {
            if self.count > 0 {
                self.bytes.push(self.value as u8);
            }
            self.bytes
        }
    }

    /// Códigos canónicos de una tabla Huffman, como `codes` en flate_rachas.py.
    fn canonical_codes(lengths: &[u8]) -> Vec<(u32, u8)> {
        let mut counts = [0u32; 16];
        for &len in lengths {
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for bits in 1..=15 {
            code = (code + counts[bits - 1]) << 1;
            next[bits] = code;
        }
        let mut codes = vec![(0u32, 0u8); lengths.len()];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len > 0 {
                codes[symbol] = (next[len as usize], len);
                next[len as usize] += 1;
            }
        }
        codes
    }

    const LITERAL_RUN_COPIES: usize = 6000;

    /// Flujo zlib con un bloque dinámico de literales `a` (1 bit) y `b` (2 bits),
    /// fin de bloque y 285 (3 bits), dos distancias de 1 bit, rachas aleatorias
    /// de 0 a 60 literales seguidas de copias de 258 bytes.
    /// Sigue el modelo de `.arena/encargos/flate_rachas.py`.
    fn literal_run_stream(seed: u64, distances: (usize, usize)) -> (Vec<u8>, Vec<u8>) {
        let mut writer = BitWriter::new();
        writer.write_bits(1, 1);
        writer.write_bits(2, 2);

        let mut litlen_lengths = [0u8; 286];
        litlen_lengths[b'a' as usize] = 1;
        litlen_lengths[b'b' as usize] = 2;
        litlen_lengths[256] = 3;
        litlen_lengths[285] = 3;

        let max_dist = distances.0.max(distances.1);
        let mut dist_lengths = vec![0u8; max_dist + 1];
        dist_lengths[distances.0] = 1;
        dist_lengths[distances.1] = 1;

        let mut code_len_lengths = [0u8; 19];
        code_len_lengths[..4].fill(2);

        writer.write_bits((litlen_lengths.len() - 257) as u32, 5);
        writer.write_bits((dist_lengths.len() - 1) as u32, 5);
        writer.write_bits((CODE_LEN_ORDER.len() - 4) as u32, 4);
        for &symbol in &CODE_LEN_ORDER {
            writer.write_bits(code_len_lengths[symbol] as u32, 3);
        }

        let code_len_codes = canonical_codes(&code_len_lengths);
        for &len in litlen_lengths.iter().chain(dist_lengths.iter()) {
            let (code, bits) = code_len_codes[len as usize];
            writer.write_code(code, bits as u32);
        }

        let litlen_codes = canonical_codes(&litlen_lengths);
        let dist_codes = canonical_codes(&dist_lengths);
        let write_litlen = |writer: &mut BitWriter, symbol: usize| {
            let (code, bits) = litlen_codes[symbol];
            writer.write_code(code, bits as u32);
        };

        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x517c_c1b7_2722_0a95);
        let mut out = vec![b'a'; 40];
        for _ in 0..40 {
            write_litlen(&mut writer, b'a' as usize);
        }
        for _ in 0..LITERAL_RUN_COPIES {
            for _ in 0..rng.below(61) {
                let literal = if rng.below(100) < 97 { b'a' } else { b'b' };
                write_litlen(&mut writer, literal as usize);
                out.push(literal);
            }
            write_litlen(&mut writer, 285);
            let symbol = if rng.below(2) == 0 {
                distances.0
            } else {
                distances.1
            };
            let (code, bits) = dist_codes[symbol];
            writer.write_code(code, bits as u32);
            let dist = DIST_BASE[symbol] as usize;
            for _ in 0..MAX_MATCH {
                let byte = out[out.len() - dist];
                out.push(byte);
            }
        }
        write_litlen(&mut writer, 256);

        let mut zlib = vec![0x78, 0x9c];
        zlib.extend_from_slice(&writer.finish());
        zlib.extend_from_slice(&adler32_update(1, &out).to_be_bytes());
        (zlib, out)
    }

    #[test]
    fn literal_run_with_match_fits_huffman_slack_in_inflate() {
        let distance_pairs = [(0usize, 1usize), (1, 2), (2, 3)];
        for seed in 0..12usize {
            let (input, expected) = literal_run_stream(seed as u64, distance_pairs[seed % 3]);
            let got = inflate(&input, None).unwrap();
            assert_eq!(got, expected, "semilla {seed}");
        }
    }

    #[test]
    fn literal_run_with_match_fits_huffman_slack_in_decoder() {
        let distance_pairs = [(0usize, 1usize), (1, 2), (2, 3)];
        for seed in 0..12usize {
            let (input, expected) = literal_run_stream(seed as u64, distance_pairs[seed % 3]);
            let got = decode_chunks(&input, 1 << 20).unwrap();
            assert_eq!(got, expected, "semilla {seed}");
        }
    }

    #[test]
    fn small_vectors() {
        assert_eq!(inflate(EMPTY_ZLIB, None).unwrap(), b"");
        assert_eq!(inflate(STORED_ZLIB, None).unwrap(), b"hola mundo");
        assert_eq!(
            inflate(FIXED_ZLIB, None).unwrap(),
            b"abcabcabcabcabcabcabcabc"
        );
        assert_eq!(inflate(DYN_ZLIB, None).unwrap(), TXT);
        let mut z1 = vec![b'Z'; 259];
        assert_eq!(inflate(DIST1_ZLIB, None).unwrap(), z1);
        z1.clear();
        assert_eq!(inflate(DIST32768_ZLIB, None).unwrap(), expected_dist32768());
    }

    #[test]
    fn chunked_decoder_matches() {
        let cases: &[(&[u8], &[u8])] = &[
            (EMPTY_ZLIB, b""),
            (STORED_ZLIB, b"hola mundo"),
            (FIXED_ZLIB, b"abcabcabcabcabcabcabcabc"),
            (DYN_ZLIB, TXT),
            (DIST1_ZLIB, b"Z"),
        ];
        for &(input, expected) in cases {
            for chunk in [1usize, 2, 7, 64, 4096] {
                let got = decode_chunks(input, chunk).unwrap();
                if input == DIST1_ZLIB {
                    assert_eq!(got, vec![b'Z'; 259]);
                } else {
                    assert_eq!(got, expected);
                }
            }
        }
        let expected = expected_dist32768();
        for chunk in [13usize, 4096, 1 << 20] {
            assert_eq!(decode_chunks(DIST32768_ZLIB, chunk).unwrap(), expected);
        }
        assert!(decode_chunks(DYN_ZLIB, 1).unwrap() == TXT);
        let mut decoder = Decoder::new(EMPTY_ZLIB).unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(decoder.read(&mut buf).unwrap(), 0);
        assert_eq!(decoder.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn reusing_buffer_matches_inflate_with_stale_bytes() {
        let mut inputs: Vec<Vec<u8>> = [
            EMPTY_ZLIB,
            STORED_ZLIB,
            FIXED_ZLIB,
            DYN_ZLIB,
            DIST1_ZLIB,
            DIST32768_ZLIB,
        ]
        .iter()
        .map(|input| input.to_vec())
        .collect();
        for seed in 0..6u64 {
            inputs.push(literal_run_stream(seed, (1, 2)).0);
        }
        // Un búfer sucio y de tamaño cambiante: grande, pequeño y grande otra vez.
        let mut buf = vec![0xa5u8; 3];
        for round in 0..2 {
            for input in inputs.iter().rev().chain(inputs.iter()) {
                let expected = inflate(input, None).unwrap();
                let len = inflate_reusing(input, &mut buf).unwrap();
                assert_eq!(&buf[..len], &expected[..], "vuelta {round}");
            }
            buf.iter_mut().for_each(|b| *b = 0x5a);
        }
        let mut corrupt = DYN_ZLIB.to_vec();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 1;
        assert!(inflate_reusing(&corrupt, &mut buf).is_err());
    }

    #[test]
    fn trailing_data_is_ignored() {
        let mut data = FIXED_ZLIB.to_vec();
        data.extend_from_slice(b"\r\nbasura que sobra");
        assert_eq!(inflate(&data, None).unwrap(), b"abcabcabcabcabcabcabcabc");
        assert_eq!(
            decode_chunks(&data, 5).unwrap(),
            b"abcabcabcabcabcabcabcabc"
        );
    }

    #[test]
    fn huge_size_hint_does_not_reserve_absurdly() {
        let out = inflate(DYN_ZLIB, Some(usize::MAX)).unwrap();
        assert_eq!(out, TXT);
        assert!(out.capacity() <= MAX_INITIAL_RESERVE);
        let out = inflate(FIXED_ZLIB, Some(1 << 40)).unwrap();
        assert_eq!(out, b"abcabcabcabcabcabcabcabc");
        assert!(out.capacity() <= MAX_INITIAL_RESERVE);
    }

    #[test]
    fn known_errors() {
        let oversub = from_hex(
            "789c05c0010800000040a0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaabeaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0300000001",
        );
        assert!(err_msg(inflate(&oversub, None)).contains("sobrescritos"));
        let incomplete = from_hex(
            "789c05c0010800000040a0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa5455555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555555950000000001",
        );
        assert!(err_msg(inflate(&incomplete, None)).contains("incompletos"));
        let incomplete_dist = from_hex(
            "789c05c1010800000040a0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaeaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0100000001",
        );
        assert!(err_msg(inflate(&incomplete_dist, None)).contains("incompletos"));
        let single_dist = from_hex(
            "789c05c0010800000040a0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa0700000001",
        );
        assert_eq!(inflate(&single_dist, None).unwrap(), b"");
        assert_eq!(decode_chunks(&single_dist, 3).unwrap(), b"");
        let single_lit = from_hex(
            "789c05c1010800000040a0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1f00000001",
        );
        assert_eq!(inflate(&single_lit, None).unwrap(), b"");
        let distfar = from_hex("789c731c850000420042");
        assert!(err_msg(inflate(&distfar, None)).contains("distancia mayor"));
        let lennlen = from_hex("789c19000800080200000001");
        assert!(err_msg(inflate(&lennlen, None)).contains("LEN y NLEN"));
        let btype3 = from_hex("789c070000000000000001");
        assert!(err_msg(inflate(&btype3, None)).contains("bloque 3"));

        let mut bad_adler = FIXED_ZLIB.to_vec();
        *bad_adler.last_mut().unwrap() ^= 1;
        assert!(err_msg(inflate(&bad_adler, None)).contains("Adler"));

        assert!(err_msg(inflate(&[], None)).contains("truncada"));
        assert!(err_msg(inflate(&FIXED_ZLIB[..1], None)).contains("truncada"));
        assert!(err_msg(inflate(&FIXED_ZLIB[..5], None)).contains("truncada"));
        assert!(err_msg(inflate(&FIXED_ZLIB[..FIXED_ZLIB.len() - 2], None)).contains("truncada"));
        assert!(err_msg(inflate(&[0x78, 0x9d], None)).contains("cabecera"));
        assert!(err_msg(inflate(&[0x77, 0x9c], None)).contains("método"));
        assert!(err_msg(inflate(&[0x88, 0x00], None)).contains("ventana"));
        assert!(err_msg(inflate(&[0x78, 0x20, 0, 0, 0, 0], None)).contains("diccionario"));
        assert!(Decoder::new(&[]).is_err());
        assert!(Decoder::new(&[0x78, 0x20]).is_err());
        let mut dec = Decoder::new(&bad_adler).unwrap();
        let mut buf = [0u8; 64];
        assert!(dec.read(&mut buf).is_err());
        assert!(dec.read(&mut buf).is_err());
    }

    fn expected_mixed() -> Vec<u8> {
        let mut out = b"El veloz murcielago hindu comia feliz cardillo y kiwi. ".repeat(40);
        out.extend((0..137).map(|i: u32| ((i * 73 + 19) % 251) as u8));
        out.extend_from_slice(b"abcabcabcabcabcfin del flujo");
        out
    }

    #[test]
    fn mixed_blocks_decode_in_both_inflaters() {
        // Flujo con Huffman dinámico, bloque almacenado de 137 bytes, Huffman fijo,
        // almacenado vacío (Z_SYNC_FLUSH) y un bloque fijo final.
        let mixed = from_hex(
            "789ceccbc10d80201004c056b602bba01072806e3cbc84048d546f133e77fe931c77f558e87318abe73d70f02a13169d\
             19ad3a172c8f42f7c08b930f372435353535353535b5bfdb07890076ff135ca5ee3c85ce1c65aef7458ed7256eb7054e\
             97e02e77c00e57a0e93780c91760a9f24089d22069b2004992db2972bb09529be4327bc4125ba4ed3b84cd1b64adf644\
             8dd6246db6044d96df2d76bf0d569fe8367fc8165fa8f13f88d11f68b1fa4891da2871ba08519ae3317ac3115aa3ec3a\
             83cc1a63acf5438cd5236cb5034c95de2c75be0c559e4a4c4a4e444200000000ffff4bcbcc534849cd5148cb29cdca07\
             000d516ea1",
        );
        let expected = expected_mixed();
        assert_eq!(inflate(&mixed, None).unwrap(), expected);
        for chunk in [1usize, 7, 65_536] {
            assert_eq!(decode_chunks(&mixed, chunk).unwrap(), expected);
        }
    }

    #[test]
    fn long_stream_crosses_chunks_and_uses_exact_hint_without_growth() {
        let long = from_hex(
            "78daedc1010d000000c2a06cef5fca1e0e28000000000000000000000000000000000000000000000000000000000000\
             000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
             000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
             000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
             000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
             000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\
             0000000000000000000000000000000000000000f8312d479d48",
        );
        let expected = vec![b'A'; 300_000];
        let out = inflate(&long, Some(expected.len())).unwrap();
        assert_eq!(out, expected);
        assert!(out.capacity() >= expected.len());
        assert!(out.capacity() <= expected.len() + HUFFMAN_SLACK);
        assert_eq!(inflate(&long, None).unwrap(), expected);
        assert_eq!(inflate(&long, Some(7)).unwrap(), expected);
        assert_eq!(decode_chunks(&long, 65_536).unwrap(), expected);
    }

    #[test]
    fn adler32_matches_scalar_reference() {
        fn reference(adler: u32, data: &[u8]) -> u32 {
            let mut s1 = adler & 0xFFFF;
            let mut s2 = adler >> 16;
            for &b in data {
                s1 = (s1 + b as u32) % 65521;
                s2 = (s2 + s1) % 65521;
            }
            (s2 << 16) | s1
        }
        let data: Vec<u8> = (0..20_000).map(|i| ((i * 37 + 11) % 256) as u8).collect();
        let lens = [
            0usize, 1, 31, 32, 33, 63, 64, 65, 703, 704, 705, 5_119, 5_120, 5_121, 5_184, 9_999,
            10_000, 20_000,
        ];
        for len in lens {
            for start in [1u32, 0xFFF0_FFF0, 0x1234_5678] {
                let want = reference(start, &data[..len]);
                assert_eq!(adler32_update(start, &data[..len]), want, "len={len}");
                assert_eq!(adler32_portable(start, &data[..len]), want, "len={len}");
            }
        }
        let worst = vec![0xFFu8; 20_000];
        assert_eq!(adler32_update(1, &worst), reference(1, &worst));
        assert_eq!(
            adler32_update(0xFFF0_FFF0, &worst),
            reference(0xFFF0_FFF0, &worst)
        );
        assert_eq!(adler32_update(1, b"Wikipedia"), 0x11E6_0398);
        assert_eq!(
            adler32_update(0x1234_5678, b"Wikipedia"),
            reference(0x1234_5678, b"Wikipedia")
        );
    }

    #[test]
    fn bit_reader_position() {
        let mut br = BitReader::new(&[0xb2, 0x01, 0xff]);
        assert_eq!(br.bit_position(), 0);
        assert_eq!(br.read_bits(3).unwrap(), 0b010);
        assert_eq!(br.bit_position(), 3);
        assert_eq!(br.read_bits(5).unwrap(), 0b10110);
        assert_eq!(br.bit_position(), 8);
        assert_eq!(br.read_bits(1).unwrap(), 1);
        assert_eq!(br.bit_position(), 9);
        br.align_to_byte();
        assert_eq!(br.bit_position(), 16);
        assert_eq!(br.read_bits(8).unwrap(), 0xff);
        assert!(br.read_bits(9).is_err());
    }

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

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn hostile_inputs_no_panic_or_loop() {
        let bases: &[&[u8]] = &[
            EMPTY_ZLIB,
            STORED_ZLIB,
            FIXED_ZLIB,
            DYN_ZLIB,
            DIST1_ZLIB,
            DIST32768_ZLIB,
        ];
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut oks = 0usize;
        for _ in 0..30_000 {
            let base = bases[rng.below(bases.len())];
            let mut data = base.to_vec();
            match rng.below(4) {
                0 => {
                    let n = rng.below(data.len() + 1);
                    data.truncate(n);
                }
                1 => {
                    if !data.is_empty() {
                        let flips = 1 + rng.below(4);
                        for _ in 0..flips {
                            let bit = rng.below(data.len() * 8);
                            data[bit / 8] ^= 1 << (bit % 8);
                        }
                    }
                }
                2 => {
                    if !data.is_empty() {
                        let bit = rng.below(data.len() * 8);
                        data[bit / 8] ^= 1 << (bit % 8);
                    }
                    let n = rng.below(data.len() + 1);
                    data.truncate(n);
                }
                _ => {
                    if !data.is_empty() {
                        let i = rng.below(data.len());
                        data[i] = rng.next() as u8;
                    }
                }
            }

            if inflate(&data, None).is_ok() {
                oks += 1;
            }

            let Ok(mut decoder) = Decoder::new(&data) else {
                continue;
            };
            let mut buf = [0u8; 4096];
            let mut reads = 0usize;
            let mut total = 0usize;
            loop {
                match decoder.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        reads += 1;
                        total += n;
                        assert!(reads < 2000, "demasiadas lecturas: posible bucle");
                        if total > (1 << 22) {
                            break;
                        }
                    }
                }
            }
        }
        assert!(oks > 0, "las mutaciones deberían dejar algún flujo válido");
    }
}
