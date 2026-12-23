//! Códigos Huffman de JBIG2 (anexo B): las quince tablas estándar y las que
//! define el fichero. Los bits van del de mayor peso al menor.

use super::bad;
use crate::error::Error;

/// Líneas de una tabla propia como mucho.
const MAX_LINES: usize = 1 << 16;

pub(super) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(super) fn bit(&mut self) -> Result<u32, Error> {
        let byte = *self
            .data
            .get(self.pos / 8)
            .ok_or_else(|| bad("datos Huffman cortados"))?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Ok(u32::from(bit))
    }

    pub(super) fn read(&mut self, n: u32) -> Result<u32, Error> {
        (0..n).try_fold(0, |value, _| Ok((value << 1) | self.bit()?))
    }

    pub(super) fn align(&mut self) {
        self.pos = self.pos.div_ceil(8) * 8;
    }

    /// Los `n` bytes que siguen a una frontera de byte; menos si no los hay.
    pub(super) fn take(&mut self, n: usize) -> &'a [u8] {
        self.align();
        let from = (self.pos / 8).min(self.data.len());
        let to = from.saturating_add(n).min(self.data.len());
        self.pos = to * 8;
        &self.data[from..to]
    }
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Range,
    /// El tramo que baja desde `low` sin fin.
    Lower,
    OutOfBand,
}

#[derive(Debug, Clone, Copy)]
struct Line {
    prefix: u8,
    width: u8,
    low: i64,
    kind: Kind,
}

/// Una tabla lista para decodificar: las líneas ordenadas por su código.
pub(super) struct Table {
    lines: Vec<Line>,
    /// Cuántos códigos hay de cada longitud.
    count: [u32; 33],
}

impl Table {
    /// Asigna códigos canónicos (B.3): por longitud y, a igualdad, por orden.
    fn new(mut lines: Vec<Line>) -> Result<Self, Error> {
        lines.retain(|line| line.prefix > 0);
        lines.sort_by_key(|line| line.prefix);
        let mut count = [0u32; 33];
        for line in &lines {
            let slot = count
                .get_mut(usize::from(line.prefix))
                .ok_or_else(|| bad("código Huffman demasiado largo"))?;
            *slot += 1;
        }
        Ok(Self { lines, count })
    }

    /// Bytes que ocupan sus líneas.
    pub(super) fn weight(&self) -> usize {
        self.lines.len() * std::mem::size_of::<Line>()
    }

    fn line(&self, bits: &mut Bits<'_>) -> Result<Line, Error> {
        let (mut code, mut first, mut index) = (0u64, 0u64, 0u64);
        for len in 1..self.count.len() {
            code |= u64::from(bits.bit()?);
            let count = u64::from(self.count[len]);
            if code >= first && code < first + count {
                return Ok(self.lines[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(bad("código Huffman desconocido"))
    }

    /// El valor siguiente; `None` es fuera de banda.
    pub(super) fn decode(&self, bits: &mut Bits<'_>) -> Result<Option<i64>, Error> {
        let line = self.line(bits)?;
        Ok(match line.kind {
            Kind::OutOfBand => None,
            Kind::Lower => Some(line.low - i64::from(bits.read(32)?)),
            Kind::Range => Some(line.low + i64::from(bits.read(u32::from(line.width))?)),
        })
    }

    /// Un valor donde fuera de banda no cabe.
    pub(super) fn value(&self, bits: &mut Bits<'_>) -> Result<i64, Error> {
        self.decode(bits)?
            .ok_or_else(|| bad("fuera de banda inesperado"))
    }

    /// Los códigos de símbolo, cada uno con su longitud (7.4.3.1.7): el valor
    /// es el índice.
    pub(super) fn from_lengths(lengths: &[u8]) -> Result<Self, Error> {
        Self::new(
            lengths
                .iter()
                .enumerate()
                .map(|(i, &prefix)| Line {
                    prefix,
                    width: 0,
                    low: i as i64,
                    kind: Kind::Range,
                })
                .collect(),
        )
    }

    /// Una tabla definida por el fichero (segmento 53, B.2).
    pub(super) fn parse(data: &[u8]) -> Result<Self, Error> {
        let short = || bad("tabla Huffman cortada");
        let flags = *data.first().ok_or_else(short)?;
        let word = |at: usize| {
            let bytes = data.get(at..at + 4).ok_or_else(short)?;
            let bytes: [u8; 4] = bytes.try_into().map_err(|_| short())?;
            Ok::<_, Error>(i64::from(i32::from_be_bytes(bytes)))
        };
        let (low, high) = (word(1)?, word(5)?);
        let prefix_bits = u32::from((flags >> 1) & 7) + 1;
        let width_bits = u32::from((flags >> 4) & 7) + 1;
        let mut bits = Bits::new(&data[9..]);
        let mut lines = Vec::new();
        let mut at = low;
        while at < high {
            let prefix = bits.read(prefix_bits)? as u8;
            let width = bits.read(width_bits)?;
            if width > 32 || lines.len() >= MAX_LINES {
                return Err(bad("tabla Huffman no válida"));
            }
            lines.push(Line {
                prefix,
                width: width as u8,
                low: at,
                kind: Kind::Range,
            });
            at += 1i64 << width;
        }
        let mut extra = |low, width, kind| {
            let prefix = bits.read(prefix_bits)? as u8;
            lines.push(Line {
                prefix,
                width,
                low,
                kind,
            });
            Ok::<_, Error>(())
        };
        extra(low - 1, 32, Kind::Lower)?;
        extra(high, 32, Kind::Range)?;
        if flags & 1 != 0 {
            extra(0, 0, Kind::OutOfBand)?;
        }
        Self::new(lines)
    }

    /// La tabla estándar B.`number`.
    pub(super) fn standard(number: u8) -> Result<Self, Error> {
        let (ranges, lower, upper, out): Standard = standard::table(number)?;
        let mut lines: Vec<Line> = ranges
            .iter()
            .map(|&(prefix, width, low)| Line {
                prefix,
                width,
                low: i64::from(low),
                kind: Kind::Range,
            })
            .collect();
        let extra = [
            lower.map(|(p, low)| (p, 32, low, Kind::Lower)),
            upper.map(|(p, low)| (p, 32, low, Kind::Range)),
            out.map(|p| (p, 0, 0, Kind::OutOfBand)),
        ];
        lines.extend(
            extra
                .into_iter()
                .flatten()
                .map(|(prefix, width, low, kind)| Line {
                    prefix,
                    width,
                    low: i64::from(low),
                    kind,
                }),
        );
        Self::new(lines)
    }
}

/// `(tramos, tramo inferior, tramo superior, fuera de banda)`.
type Standard = (
    &'static [(u8, u8, i32)],
    Option<(u8, i32)>,
    Option<(u8, i32)>,
    Option<u8>,
);

#[path = "standard.rs"]
mod standard;
