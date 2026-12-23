//! Lectura de bits y códigos de Huffman (T.81 anexos C y F).

use super::bad;
use crate::error::Error;

const FAST_BITS: u32 = 9;

/// Posición natural de cada coeficiente en orden de zigzag.
pub(super) const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone)]
pub(super) struct Huffman {
    /// Por cada prefijo de `FAST_BITS` bits: longitud (byte alto) y símbolo.
    fast: Box<[u16; 1 << FAST_BITS]>,
    /// Primer código de cada longitud que ya no existe.
    limit: [u32; 17],
    /// Índice del símbolo menos el código, por longitud.
    offset: [i32; 17],
    symbols: Vec<u8>,
}

impl Huffman {
    pub(super) fn new(counts: &[u8; 16], symbols: &[u8]) -> Result<Self, Error> {
        let mut table = Huffman {
            fast: Box::new([0; 1 << FAST_BITS]),
            limit: [0; 17],
            offset: [0; 17],
            symbols: symbols.to_vec(),
        };
        let (mut code, mut index) = (0u32, 0usize);
        for length in 1..=16u32 {
            let count = u32::from(counts[length as usize - 1]);
            if code + count > 1 << length {
                return Err(bad("códigos de Huffman de más"));
            }
            table.offset[length as usize] = index as i32 - code as i32;
            for _ in 0..count {
                if length <= FAST_BITS {
                    let symbol = *symbols.get(index).ok_or_else(|| bad("DHT truncado"))?;
                    let shift = FAST_BITS - length;
                    let entry = (length as u16) << 8 | u16::from(symbol);
                    table.fast[(code << shift) as usize..][..1 << shift].fill(entry);
                }
                code += 1;
                index += 1;
            }
            table.limit[length as usize] = code;
            code <<= 1;
        }
        Ok(table)
    }
}

/// Bits de los datos de un barrido, sin el `00` de relleno tras `FF`. Al llegar
/// a un marcador o al final entrega ceros y los cuenta.
pub(super) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buffer: u64,
    bits: u32,
    /// Bits inventados que quedan dentro del búfer.
    padding: u32,
}

impl<'a> BitReader<'a> {
    pub(super) fn new(data: &'a [u8], pos: usize) -> Self {
        BitReader {
            data,
            pos,
            buffer: 0,
            bits: 0,
            padding: 0,
        }
    }

    pub(super) fn fill(&mut self) {
        while self.bits <= 56 {
            let byte = match self.data.get(self.pos..) {
                Some([0xFF, 0x00, ..]) => {
                    self.pos += 2;
                    0xFF
                }
                Some(&[byte, ..]) if byte != 0xFF => {
                    self.pos += 1;
                    byte
                }
                _ => {
                    self.padding += 8;
                    0
                }
            };
            self.buffer |= u64::from(byte) << (56 - self.bits);
            self.bits += 8;
        }
    }

    /// Consume `count` bits (de 0 a 16) ya cargados.
    pub(super) fn take(&mut self, count: u32) -> Result<u32, Error> {
        let value = (self.buffer >> 32) as u32 >> (31 - count) >> 1;
        self.buffer <<= count;
        self.bits -= count;
        if self.bits < self.padding {
            return Err(bad("datos truncados"));
        }
        Ok(value)
    }

    pub(super) fn symbol(&mut self, table: &Huffman) -> Result<u8, Error> {
        let prefix = (self.buffer >> (64 - FAST_BITS)) as usize;
        let entry = table.fast[prefix];
        if entry != 0 {
            self.take(u32::from(entry >> 8))?;
            return Ok(entry as u8);
        }
        for length in FAST_BITS + 1..=16 {
            let code = (self.buffer >> (64 - length)) as u32;
            if code < table.limit[length as usize] {
                let index = table.offset[length as usize] + code as i32;
                let symbol = usize::try_from(index)
                    .ok()
                    .and_then(|i| table.symbols.get(i));
                self.take(length)?;
                return symbol.copied().ok_or_else(|| bad("código de Huffman"));
            }
        }
        Err(bad("código de Huffman"))
    }

    /// Entero con signo de `size` bits (T.81, EXTEND).
    pub(super) fn signed(&mut self, size: u32) -> Result<i32, Error> {
        if size == 0 {
            return Ok(0);
        }
        let value = self.take(size)? as i32;
        Ok(if value < 1 << (size - 1) {
            value - (1 << size) + 1
        } else {
            value
        })
    }

    /// Un bit suelto.
    pub(super) fn bit(&mut self) -> Result<bool, Error> {
        self.fill();
        Ok(self.take(1)? != 0)
    }

    /// Lee un bloque y lo deja descuantizado en orden natural.
    pub(super) fn coefficients(
        &mut self,
        dc: &Huffman,
        ac: &Huffman,
        predictor: &mut i32,
        quant: &[u16; 64],
        block: &mut [i32; 64],
    ) -> Result<(), Error> {
        self.fill();
        let size = u32::from(self.symbol(dc)?);
        if size > 15 {
            return Err(bad("categoría DC"));
        }
        *predictor = predictor
            .saturating_add(self.signed(size)?)
            .clamp(-32768, 32767);
        block[0] = predictor.saturating_mul(i32::from(quant[0]));
        let mut k = 1;
        while k < 64 {
            self.fill();
            let symbol = self.symbol(ac)?;
            let (run, size) = (usize::from(symbol >> 4), u32::from(symbol & 15));
            if size == 0 {
                if run != 15 {
                    break;
                }
                k += 16;
                continue;
            }
            k += run;
            let (Some(&position), Some(&step)) = (ZIGZAG.get(k), quant.get(k)) else {
                return Err(bad("coeficiente fuera del bloque"));
            };
            block[usize::from(position)] = self.signed(size)?.saturating_mul(i32::from(step));
            k += 1;
        }
        Ok(())
    }

    /// Posición del marcador que cierra lo leído: el búfer puede ir adelantado,
    /// así que se busca desde donde está.
    fn marker(&self) -> Option<(u8, usize)> {
        let mut pos = self.pos;
        while let Some(&[first, second]) = self.data.get(pos..pos + 2) {
            if first == 0xFF && second != 0 && second != 0xFF {
                return Some((second, pos));
            }
            pos += 1;
        }
        None
    }

    /// Salta al siguiente intervalo de reinicio.
    pub(super) fn restart(&mut self) -> Result<(), Error> {
        match self.marker() {
            Some((0xD0..=0xD7, pos)) => {
                *self = BitReader::new(self.data, pos + 2);
                Ok(())
            }
            _ => Err(bad("falta un marcador de reinicio")),
        }
    }

    /// Posición donde sigue el fichero tras el barrido.
    pub(super) fn finish(&self) -> Result<usize, Error> {
        Ok(self.marker().map_or(self.data.len(), |(_, pos)| pos))
    }
}
