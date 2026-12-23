//! Bits y códigos de prefijo de Brotli (RFC 7932, 3): los bits se leen del
//! menos significativo al más y los códigos canónicos van invertidos.

use super::Stop;

/// Longitud máxima de un código.
const MAX_BITS: usize = 15;
/// Bits que se resuelven de un solo golpe.
const ROOT_BITS: u32 = 9;

pub(super) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    hold: u64,
    held: u32,
}

impl<'a> Bits<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            hold: 0,
            held: 0,
        }
    }

    fn refill(&mut self) {
        while self.held <= 56 {
            let Some(&byte) = self.data.get(self.pos) else {
                return;
            };
            self.hold |= u64::from(byte) << self.held;
            self.held += 8;
            self.pos += 1;
        }
    }

    /// Los `n` ≤ 32 bits siguientes, con ceros tras el final.
    pub(super) fn peek(&mut self, n: u32) -> u32 {
        if self.held < n {
            self.refill();
        }
        (self.hold & ((1u64 << n) - 1)) as u32
    }

    pub(super) fn drop_bits(&mut self, n: u32) -> Result<(), Stop> {
        if self.held < n {
            self.refill();
            if self.held < n {
                return Err(Stop::Truncated);
            }
        }
        self.hold >>= n;
        self.held -= n;
        Ok(())
    }

    pub(super) fn read(&mut self, n: u32) -> Result<u32, Stop> {
        let value = self.peek(n);
        self.drop_bits(n)?;
        Ok(value)
    }

    /// Descarta hasta la frontera de byte; los bits de relleno han de ser 0.
    pub(super) fn align(&mut self) -> Result<(), Stop> {
        if self.read(self.held % 8)? != 0 {
            return Err(Stop::Corrupt);
        }
        Ok(())
    }

    /// Hasta `n` bytes enteros desde una frontera de byte.
    pub(super) fn bytes(&mut self, n: usize, out: &mut Vec<u8>) -> Result<(), Stop> {
        let mut left = n;
        while left > 0 && self.held >= 8 {
            out.push(self.hold as u8);
            self.hold >>= 8;
            self.held -= 8;
            left -= 1;
        }
        let take = left.min(self.data.len() - self.pos);
        out.extend_from_slice(&self.data[self.pos..self.pos + take]);
        self.pos += take;
        if take < left {
            return Err(Stop::Truncated);
        }
        Ok(())
    }
}

/// Un código de prefijo listo para decodificar: una tabla de `ROOT_BITS` bits y,
/// para los códigos más largos, la lista canónica.
pub(super) struct Code {
    /// `(símbolo, longitud)`; longitud 0 manda al camino largo.
    root: Vec<(u16, u8)>,
    count: [u16; MAX_BITS + 1],
    sorted: Vec<u16>,
    /// Código de un solo símbolo: no consume bits.
    single: Option<u16>,
}

impl Code {
    pub(super) fn single(symbol: u16) -> Self {
        Self {
            root: Vec::new(),
            count: [0; MAX_BITS + 1],
            sorted: Vec::new(),
            single: Some(symbol),
        }
    }

    /// Código canónico a partir de la longitud de cada símbolo (0: ausente).
    pub(super) fn new(lengths: &[u8]) -> Result<Self, Stop> {
        let mut count = [0u16; MAX_BITS + 1];
        for &len in lengths.iter().filter(|&&l| l > 0) {
            count[usize::from(len)] += 1;
        }
        let used: u32 = count.iter().map(|&c| u32::from(c)).sum();
        if used == 0 {
            return Err(Stop::Corrupt);
        }
        if used == 1 {
            let symbol = lengths.iter().position(|&l| l > 0).unwrap_or(0);
            return Ok(Self::single(symbol as u16));
        }
        let mut offset = [0usize; MAX_BITS + 2];
        for len in 1..=MAX_BITS {
            offset[len + 1] = offset[len] + usize::from(count[len]);
        }
        let mut sorted = vec![0u16; used as usize];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len > 0 {
                sorted[offset[usize::from(len)]] = symbol as u16;
                offset[usize::from(len)] += 1;
            }
        }
        let root = root_table(&count, &sorted);
        Ok(Self {
            root,
            count,
            sorted,
            single: None,
        })
    }

    #[inline]
    pub(super) fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, Stop> {
        if let Some(symbol) = self.single {
            return Ok(symbol);
        }
        let (symbol, len) = self.root[bits.peek(ROOT_BITS) as usize];
        if len > 0 {
            bits.drop_bits(u32::from(len))?;
            return Ok(symbol);
        }
        self.decode_long(bits)
    }

    fn decode_long(&self, bits: &mut Bits<'_>) -> Result<u16, Stop> {
        let word = bits.peek(MAX_BITS as u32);
        let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
        for len in 1..=MAX_BITS {
            code |= (word >> (len - 1)) & 1;
            let count = u32::from(self.count[len]);
            if code < first + count {
                bits.drop_bits(len as u32)?;
                return Ok(self.sorted[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(Stop::Corrupt)
    }
}

fn root_table(count: &[u16; MAX_BITS + 1], sorted: &[u16]) -> Vec<(u16, u8)> {
    let mut table = vec![(0u16, 0u8); 1 << ROOT_BITS];
    let (mut code, mut index) = (0u32, 0usize);
    for len in 1..=ROOT_BITS {
        for _ in 0..count[len as usize] {
            let mut at = (code.reverse_bits() >> (32 - len)) as usize;
            while at < table.len() {
                table[at] = (sorted[index], len as u8);
                at += 1 << len;
            }
            code += 1;
            index += 1;
        }
        code <<= 1;
    }
    table
}

/// Lee la definición de un código de un alfabeto de `size` símbolos (3.4 y
/// 3.5).
pub(super) fn read_code(bits: &mut Bits<'_>, size: usize) -> Result<Code, Stop> {
    let skip = bits.read(2)?;
    if skip == 1 {
        read_simple(bits, size)
    } else {
        read_complex(bits, size, skip as usize)
    }
}

fn read_simple(bits: &mut Bits<'_>, size: usize) -> Result<Code, Stop> {
    let width = usize::BITS - (size - 1).leading_zeros();
    let nsym = bits.read(2)? as usize + 1;
    let mut symbols = [0usize; 4];
    for i in 0..nsym {
        symbols[i] = bits.read(width)? as usize;
        if symbols[i] >= size || symbols[..i].contains(&symbols[i]) {
            return Err(Stop::Corrupt);
        }
    }
    let lengths: &[u8] = match nsym {
        1 => return Ok(Code::single(symbols[0] as u16)),
        2 => &[1, 1],
        3 => &[1, 2, 2],
        _ if bits.read(1)? == 0 => &[2, 2, 2, 2],
        _ => &[1, 2, 3, 3],
    };
    let mut all = vec![0u8; size];
    for (&symbol, &len) in symbols.iter().zip(lengths) {
        all[symbol] = len;
    }
    Code::new(&all)
}

/// Longitudes del código que describe las longitudes (código fijo de 3.5).
fn read_length_code(bits: &mut Bits<'_>, skip: usize) -> Result<Code, Stop> {
    const ORDER: [usize; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut lengths = [0u8; 18];
    let (mut space, mut used) = (32i32, 0);
    for &symbol in &ORDER[skip..] {
        let v = bits.peek(4);
        let (len, n) = match v & 3 {
            0 => (0, 2),
            1 => (4, 2),
            2 => (3, 2),
            _ if v & 4 == 0 => (2, 3),
            _ if v & 8 == 0 => (1, 4),
            _ => (5, 4),
        };
        bits.drop_bits(n)?;
        lengths[symbol] = len;
        if len != 0 {
            space -= 32 >> len;
            used += 1;
            if space <= 0 {
                break;
            }
        }
    }
    if used != 1 && space != 0 {
        return Err(Stop::Corrupt);
    }
    Code::new(&lengths)
}

fn read_complex(bits: &mut Bits<'_>, size: usize, skip: usize) -> Result<Code, Stop> {
    let length_code = read_length_code(bits, skip)?;
    let mut lengths = vec![0u8; size];
    let (mut symbol, mut space) = (0usize, 32768i32);
    let (mut previous, mut repeat, mut repeated) = (8u8, 0usize, 0u8);
    while symbol < size && space > 0 {
        let p = length_code.decode(bits)? as u8;
        if p < 16 {
            repeat = 0;
            lengths[symbol] = p;
            symbol += 1;
            if p != 0 {
                previous = p;
                space -= 32768 >> p;
            }
            continue;
        }
        let extra = u32::from(p) - 14;
        let value = if p == 16 { previous } else { 0 };
        if repeated != value {
            repeat = 0;
            repeated = value;
        }
        let old = repeat;
        if repeat > 0 {
            repeat = (repeat - 2) << extra;
        }
        repeat += bits.read(extra)? as usize + 3;
        let delta = repeat - old;
        if delta > size - symbol {
            return Err(Stop::Corrupt);
        }
        lengths[symbol..symbol + delta].fill(value);
        symbol += delta;
        if value != 0 {
            space -= (delta << (15 - value)) as i32;
        }
    }
    if space != 0 {
        return Err(Stop::Corrupt);
    }
    Code::new(&lengths)
}
