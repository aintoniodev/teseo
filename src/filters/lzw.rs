//! `LZWDecode` (ISO 32000-1, 7.4.4): códigos de 9 a 12 bits, el de mayor peso
//! primero.

use crate::error::Error;

const CLEAR: usize = 256;
const END: usize = 257;
const FIRST: usize = 258;
const TABLE: usize = 4096;

/// Cada entrada es la de `prefix` seguida de `last`; `first` y `len` evitan
/// recorrer la cadena para saberlos.
struct Table {
    prefix: [u16; TABLE],
    last: [u8; TABLE],
    first: [u8; TABLE],
    len: [u16; TABLE],
    next: usize,
}

impl Table {
    fn new() -> Box<Self> {
        let mut table = Box::new(Self {
            prefix: [0; TABLE],
            last: [0; TABLE],
            first: [0; TABLE],
            len: [1; TABLE],
            next: FIRST,
        });
        for byte in 0..=255u8 {
            table.last[usize::from(byte)] = byte;
            table.first[usize::from(byte)] = byte;
        }
        table
    }

    fn add(&mut self, previous: usize, byte: u8) {
        if self.next < TABLE {
            self.prefix[self.next] = previous as u16;
            self.last[self.next] = byte;
            self.first[self.next] = self.first[previous];
            self.len[self.next] = self.len[previous].saturating_add(1);
            self.next += 1;
        }
    }

    fn append(&self, mut code: usize, out: &mut Vec<u8>) {
        let start = out.len();
        out.resize(start + usize::from(self.len[code]), 0);
        for slot in out[start..].iter_mut().rev() {
            *slot = self.last[code];
            code = usize::from(self.prefix[code]);
        }
    }
}

/// Con `early` el ancho del código crece una entrada antes (`EarlyChange` 1,
/// el valor por omisión). Sin marca de fin, acaba con los datos.
pub(super) fn decode(input: &[u8], early: bool, limit: usize) -> Result<Vec<u8>, Error> {
    let mut table = Table::new();
    let mut out = Vec::new();
    let mut bytes = input.iter();
    let (mut bits, mut count, mut width) = (0u32, 0u32, 9u32);
    let mut previous = None;
    loop {
        while count < width {
            let Some(&b) = bytes.next() else {
                return Ok(out);
            };
            bits = (bits << 8) | u32::from(b);
            count += 8;
        }
        count -= width;
        let code = ((bits >> count) & ((1 << width) - 1)) as usize;
        match code {
            CLEAR => {
                table.next = FIRST;
                width = 9;
                previous = None;
                continue;
            }
            END => return Ok(out),
            _ => {}
        }
        match previous {
            None if code < CLEAR => {}
            Some(prev) if code < table.next => table.add(prev, table.first[code]),
            Some(prev) if code == table.next && code < TABLE => table.add(prev, table.first[prev]),
            _ => return Err(Error::Invalid("LZWDecode: código fuera de la tabla".into())),
        }
        table.append(code, &mut out);
        previous = Some(code);
        if out.len() > limit {
            return Ok(out);
        }
        if table.next + usize::from(early) >= (1 << width) && width < 12 {
            width += 1;
        }
    }
}
