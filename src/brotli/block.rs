//! Metabloques y órdenes (RFC 7932, 4 a 10).

use super::prefix::{Bits, Code, read_code};
use super::transforms::TRANSFORMS;
use super::{DICTIONARY, Stop};

/// Las tablas de contexto de 7.1: `Lut0`, `Lut1`, y `Lut2` desplazada y sin
/// desplazar (datos de `libbrotlicommon` 1.2.1, licencia MIT).
static CONTEXT: &[u8; 1024] = include_bytes!("context.bin");

/// Órdenes que no escriben nada como mucho en un metabloque.
const MAX_STALLS: u32 = 1 << 16;

/// Bits del índice de palabra por longitud, de 0 a 24 (apéndice A).
const WORD_BITS: [u32; 25] = [
    0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5,
];

/// `(base, bits de más)` de las longitudes de bloque.
const BLOCK_LENGTHS: [(u32, u32); 26] = [
    (1, 2),
    (5, 2),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 3),
    (41, 3),
    (49, 4),
    (65, 4),
    (81, 4),
    (97, 4),
    (113, 5),
    (145, 5),
    (177, 5),
    (209, 5),
    (241, 6),
    (305, 6),
    (369, 7),
    (497, 8),
    (753, 9),
    (1265, 10),
    (2289, 11),
    (4337, 12),
    (8433, 13),
    (16625, 24),
];

const INSERT_BASE: [u32; 24] = [
    0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130, 194, 322, 578, 1090, 2114, 6210,
    22594,
];
const INSERT_EXTRA: [u32; 24] = [
    0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
];
const COPY_BASE: [u32; 24] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70, 102, 134, 198, 326, 582, 1094, 2118,
];
const COPY_EXTRA: [u32; 24] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
];

/// Estado de los tipos de bloque de una categoría.
struct Blocks {
    types: usize,
    kind: usize,
    previous: usize,
    left: u32,
    codes: Option<(Code, Code)>,
}

impl Blocks {
    fn read(bits: &mut Bits<'_>) -> Result<Self, Stop> {
        let types = var_count(bits)?;
        let mut blocks = Self {
            types,
            kind: 0,
            previous: 1,
            left: 1 << 24,
            codes: None,
        };
        if types >= 2 {
            let kinds = read_code(bits, types + 2)?;
            let lengths = read_code(bits, 26)?;
            blocks.left = block_length(bits, &lengths)?;
            blocks.codes = Some((kinds, lengths));
        }
        Ok(blocks)
    }

    /// Cuenta un elemento, cambiando de tipo si el bloque se acabó.
    #[inline]
    fn step(&mut self, bits: &mut Bits<'_>) -> Result<(), Stop> {
        if self.left == 0 {
            self.switch(bits)?;
        }
        self.left -= 1;
        Ok(())
    }

    fn switch(&mut self, bits: &mut Bits<'_>) -> Result<(), Stop> {
        let Some((kinds, lengths)) = &self.codes else {
            self.left = 1 << 24;
            return Ok(());
        };
        let next = match usize::from(kinds.decode(bits)?) {
            0 => self.previous,
            1 => (self.kind + 1) % self.types,
            n => n - 2,
        };
        self.previous = self.kind;
        self.kind = next;
        self.left = block_length(bits, lengths)?;
        Ok(())
    }
}

fn block_length(bits: &mut Bits<'_>, code: &Code) -> Result<u32, Stop> {
    let (base, extra) = BLOCK_LENGTHS[usize::from(code.decode(bits)?)];
    Ok(base + bits.read(extra)?)
}

/// Un número de 1 a 256 (NBLTYPES y NTREES).
fn var_count(bits: &mut Bits<'_>) -> Result<usize, Stop> {
    if bits.read(1)? == 0 {
        return Ok(1);
    }
    let n = bits.read(3)?;
    Ok((1usize << n) + bits.read(n)? as usize + 1)
}

/// El mapa de contextos a árboles (7.3) y cuántos árboles hay.
fn context_map(bits: &mut Bits<'_>, size: usize) -> Result<(Vec<u8>, usize), Stop> {
    let trees = var_count(bits)?;
    let mut map = vec![0u8; size];
    if trees < 2 {
        return Ok((map, trees));
    }
    let max_run = if bits.read(1)? == 1 {
        bits.read(4)? as usize + 1
    } else {
        0
    };
    let code = read_code(bits, trees + max_run)?;
    let mut at = 0;
    while at < size {
        let symbol = usize::from(code.decode(bits)?);
        if symbol == 0 {
            at += 1;
        } else if symbol <= max_run {
            at += (1usize << symbol) + bits.read(symbol as u32)? as usize;
            if at > size {
                return Err(Stop::Corrupt);
            }
        } else {
            map[at] = (symbol - max_run) as u8;
            at += 1;
        }
    }
    if bits.read(1)? == 1 {
        inverse_move_to_front(&mut map);
    }
    Ok((map, trees))
}

fn inverse_move_to_front(map: &mut [u8]) {
    let mut table: [u8; 256] = std::array::from_fn(|i| i as u8);
    for value in map {
        let at = usize::from(*value);
        let found = table[at];
        table.copy_within(0..at, 1);
        table[0] = found;
        *value = found;
    }
}

/// Lo que declara la cabecera de un metabloque comprimido.
struct Tables {
    literal: Blocks,
    command: Blocks,
    distance: Blocks,
    postfix: u32,
    direct: u32,
    modes: Vec<u8>,
    literal_map: Vec<u8>,
    distance_map: Vec<u8>,
    literals: Vec<Code>,
    commands: Vec<Code>,
    distances: Vec<Code>,
}

impl Tables {
    fn read(bits: &mut Bits<'_>, large: bool) -> Result<Self, Stop> {
        let literal = Blocks::read(bits)?;
        let command = Blocks::read(bits)?;
        let distance = Blocks::read(bits)?;
        let postfix = bits.read(2)?;
        let direct = bits.read(4)? << postfix;
        let modes = (0..literal.types)
            .map(|_| bits.read(2).map(|m| m as u8))
            .collect::<Result<Vec<_>, _>>()?;
        let (literal_map, literal_trees) = context_map(bits, 64 * literal.types)?;
        let (distance_map, distance_trees) = context_map(bits, 4 * distance.types)?;
        let codes = |bits: &mut Bits<'_>, n: usize, size: usize| {
            (0..n)
                .map(|_| read_code(bits, size))
                .collect::<Result<Vec<_>, _>>()
        };
        let literals = codes(bits, literal_trees, 256)?;
        let commands = codes(bits, command.types, 704)?;
        let high = if large { 124 } else { 48 };
        let alphabet = 16 + direct as usize + (high << postfix);
        let distances = codes(bits, distance_trees, alphabet)?;
        Ok(Self {
            literal,
            command,
            distance,
            postfix,
            direct,
            modes,
            literal_map,
            distance_map,
            literals,
            commands,
            distances,
        })
    }
}

/// Una orden de insertar y copiar ya desplegada.
struct Command {
    insert: usize,
    copy: usize,
    /// Repite la última distancia sin leer ningún símbolo.
    implicit: bool,
}

fn read_command(bits: &mut Bits<'_>, tables: &mut Tables) -> Result<Command, Stop> {
    const CELLS: [(usize, usize); 11] = [
        (0, 0),
        (0, 8),
        (0, 0),
        (0, 8),
        (8, 0),
        (8, 8),
        (0, 16),
        (16, 0),
        (8, 16),
        (16, 8),
        (16, 16),
    ];
    tables.command.step(bits)?;
    let symbol = usize::from(tables.commands[tables.command.kind].decode(bits)?);
    let range = symbol >> 6;
    let (insert_off, copy_off) = CELLS[range];
    let i = insert_off + ((symbol >> 3) & 7);
    let c = copy_off + (symbol & 7);
    let insert = INSERT_BASE[i] + bits.read(INSERT_EXTRA[i])?;
    let copy = COPY_BASE[c] + bits.read(COPY_EXTRA[c])?;
    Ok(Command {
        insert: insert as usize,
        copy: copy as usize,
        implicit: range < 2,
    })
}

pub(super) struct Decoder<'a> {
    bits: Bits<'a>,
    out: Vec<u8>,
    limit: usize,
    window: usize,
    /// Ventana grande, la extensión que admite distancias de más de 24 bits.
    large: bool,
    /// Últimas distancias, la más reciente primero.
    last: [usize; 4],
}

impl<'a> Decoder<'a> {
    pub(super) fn new(input: &'a [u8], limit: usize) -> Self {
        Self {
            bits: Bits::new(input),
            out: Vec::new(),
            limit,
            window: 0,
            large: false,
            last: [4, 11, 15, 16],
        }
    }

    pub(super) fn into_output(mut self) -> Vec<u8> {
        self.out.truncate(self.limit.saturating_add(1));
        self.out
    }

    pub(super) fn run(&mut self) -> Result<(), Stop> {
        self.window = (1usize << self.window_bits()?) - 16;
        loop {
            let last = self.bits.read(1)? == 1;
            if last && self.bits.read(1)? == 1 {
                return Ok(());
            }
            self.meta_block(last)?;
            if last {
                return Ok(());
            }
        }
    }

    fn window_bits(&mut self) -> Result<u32, Stop> {
        if self.bits.read(1)? == 0 {
            return Ok(16);
        }
        let n = self.bits.read(3)?;
        if n != 0 {
            return Ok(17 + n);
        }
        match self.bits.read(3)? {
            0 => Ok(17),
            1 => self.large_window_bits(),
            m => Ok(8 + m),
        }
    }

    /// Un bit a cero y seis con el tamaño: lo que escribe `brotli
    /// --large_window`, que no está en RFC 7932.
    fn large_window_bits(&mut self) -> Result<u32, Stop> {
        if self.bits.read(1)? != 0 {
            return Err(Stop::Corrupt);
        }
        self.large = true;
        Some(self.bits.read(6)?)
            .filter(|bits| (10..=30).contains(bits))
            .ok_or(Stop::Corrupt)
    }

    fn meta_block(&mut self, last: bool) -> Result<(), Stop> {
        let code = self.bits.read(2)?;
        if code == 3 {
            return self.skip_metadata();
        }
        let length = self.bits.read(4 * (4 + code))? as usize + 1;
        if !last && self.bits.read(1)? == 1 {
            self.bits.align()?;
            let room = self.limit.saturating_add(1) - self.out.len();
            self.bits.bytes(length.min(room), &mut self.out)?;
            return self.check_full();
        }
        let tables = Tables::read(&mut self.bits, self.large)?;
        self.commands(tables, length)
    }

    fn skip_metadata(&mut self) -> Result<(), Stop> {
        if self.bits.read(1)? != 0 {
            return Err(Stop::Corrupt);
        }
        let count = self.bits.read(2)?;
        let length = if count == 0 {
            0
        } else {
            self.bits.read(8 * count)? as usize + 1
        };
        self.bits.align()?;
        for _ in 0..length {
            self.bits.read(8)?;
        }
        Ok(())
    }

    fn check_full(&self) -> Result<(), Stop> {
        if self.out.len() > self.limit {
            Err(Stop::Full)
        } else {
            Ok(())
        }
    }

    fn commands(&mut self, mut tables: Tables, length: usize) -> Result<(), Stop> {
        let end = self.out.len() + length;
        // Una palabra puede quedar vacía al transformarla: con códigos de un
        // solo símbolo, que no gastan bits, sería un bucle sin fin.
        let mut stalls = 0;
        while self.out.len() < end {
            let before = self.out.len();
            let command = read_command(&mut self.bits, &mut tables)?;
            self.literals(&mut tables, command.insert.min(end - self.out.len()))?;
            if self.out.len() >= end {
                break;
            }
            let (distance, keep) = self.distance(&mut tables, &command)?;
            self.copy(distance, command.copy, keep, end)?;
            self.check_full()?;
            stalls += u32::from(self.out.len() == before);
            if stalls > MAX_STALLS {
                return Err(Stop::Corrupt);
            }
        }
        Ok(())
    }

    fn literals(&mut self, tables: &mut Tables, count: usize) -> Result<(), Stop> {
        for _ in 0..count {
            tables.literal.step(&mut self.bits)?;
            let n = self.out.len();
            let p1 = usize::from(if n >= 1 { self.out[n - 1] } else { 0 });
            let p2 = usize::from(if n >= 2 { self.out[n - 2] } else { 0 });
            let kind = tables.literal.kind;
            let context = match tables.modes[kind] {
                0 => p1 & 0x3f,
                1 => p1 >> 2,
                2 => usize::from(CONTEXT[p1] | CONTEXT[256 + p2]),
                _ => usize::from(CONTEXT[512 + p1] | CONTEXT[768 + p2]),
            };
            let tree = usize::from(tables.literal_map[64 * kind + context]);
            let byte = tables.literals[tree].decode(&mut self.bits)?;
            self.out.push(byte as u8);
            self.check_full()?;
        }
        Ok(())
    }

    /// La distancia de la copia y si pasa a las últimas usadas.
    fn distance(&mut self, tables: &mut Tables, command: &Command) -> Result<(usize, bool), Stop> {
        if command.implicit {
            return Ok((self.last[0], false));
        }
        tables.distance.step(&mut self.bits)?;
        let context = command.copy.saturating_sub(2).min(3);
        let tree = usize::from(tables.distance_map[4 * tables.distance.kind + context]);
        let symbol = u32::from(tables.distances[tree].decode(&mut self.bits)?);
        if symbol < 16 {
            return Ok((self.recent(symbol)?, symbol != 0));
        }
        if symbol < 16 + tables.direct {
            return Ok(((symbol - 15) as usize, true));
        }
        let rest = symbol - tables.direct - 16;
        let extra = 1 + (rest >> (tables.postfix + 1));
        if extra > 30 {
            return Err(Stop::Corrupt);
        }
        let high = rest >> tables.postfix;
        let low = rest & ((1 << tables.postfix) - 1);
        let offset = (u64::from(2 + (high & 1)) << extra) - 4;
        let value = offset + u64::from(self.bits.read(extra)?);
        let distance = (value << tables.postfix) + u64::from(low + tables.direct + 1);
        usize::try_from(distance)
            .map(|d| (d, true))
            .map_err(|_| Stop::Corrupt)
    }

    /// Las dieciséis distancias referidas a las cuatro últimas.
    fn recent(&self, symbol: u32) -> Result<usize, Stop> {
        let (index, delta): (usize, i64) = match symbol {
            0..4 => (symbol as usize, 0),
            4..10 => (0, near(symbol - 4)),
            _ => (1, near(symbol - 10)),
        };
        usize::try_from(self.last[index] as i64 + delta)
            .ok()
            .filter(|&d| d > 0)
            .ok_or(Stop::Corrupt)
    }

    fn copy(&mut self, distance: usize, copy: usize, keep: bool, end: usize) -> Result<(), Stop> {
        let reach = self.window.min(self.out.len());
        if distance > reach {
            return self.word(distance - reach - 1, copy);
        }
        if keep {
            self.last = [distance, self.last[0], self.last[1], self.last[2]];
        }
        let room = self.limit.saturating_add(1).saturating_sub(self.out.len());
        let mut left = copy.min(end - self.out.len()).min(room);
        let start = self.out.len() - distance;
        // Las copias solapadas repiten el patrón: por tramos ya escritos.
        while left > 0 {
            let chunk = left.min(self.out.len() - start);
            self.out.extend_from_within(start..start + chunk);
            left -= chunk;
        }
        Ok(())
    }

    /// Una palabra del diccionario estático, transformada (8).
    fn word(&mut self, address: usize, length: usize) -> Result<(), Stop> {
        if !(4..=24).contains(&length) {
            return Err(Stop::Corrupt);
        }
        let bits = WORD_BITS[length];
        let index = address & ((1 << bits) - 1);
        let Some(&(prefix, kind, suffix)) = TRANSFORMS.get(address >> bits) else {
            return Err(Stop::Corrupt);
        };
        let offset: usize = (4..length).map(|l| l << WORD_BITS[l]).sum();
        let at = offset + index * length;
        let word = &DICTIONARY[at..at + length];
        self.out.extend_from_slice(prefix);
        transform(&mut self.out, word, kind);
        self.out.extend_from_slice(suffix);
        Ok(())
    }
}

/// Las variaciones de ±1 a ±3 de los símbolos 4 a 9 y 10 a 15.
fn near(symbol: u32) -> i64 {
    let size = i64::from(symbol / 2 + 1);
    if symbol.is_multiple_of(2) {
        -size
    } else {
        size
    }
}

fn transform(out: &mut Vec<u8>, word: &[u8], kind: u8) {
    let kind = usize::from(kind);
    let (from, to) = match kind {
        1..=9 => (0, word.len().saturating_sub(kind)),
        12.. => ((kind - 11).min(word.len()), word.len()),
        _ => (0, word.len()),
    };
    let start = out.len();
    out.extend_from_slice(&word[from..to]);
    let mut at = start;
    while (kind == 10 || kind == 11) && at < out.len() {
        at += uppercase(&mut out[at..]);
        if kind == 10 {
            break;
        }
    }
}

/// La «mayúscula» de la RFC sobre UTF-8; devuelve cuántos bytes ocupa.
fn uppercase(word: &mut [u8]) -> usize {
    let (at, flip, size) = match word[0] {
        b'a'..=b'z' => (0, 32, 1),
        0..192 => return 1,
        192..224 => (1, 32, 2),
        _ => (2, 5, 3),
    };
    if let Some(byte) = word.get_mut(at) {
        *byte ^= flip;
    }
    size
}
