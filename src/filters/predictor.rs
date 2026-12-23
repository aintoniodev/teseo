//! Predictores TIFF 2 y PNG de Flate y LZW (ISO 32000-1, 7.4.4.4).

use crate::error::Error;
use crate::syntax::Dict;

pub(crate) mod parallel;

const MAX_COLORS: i64 = 32;
/// Bytes de una fila como mucho.
const MAX_ROW: usize = 1 << 26;

#[derive(Debug, Clone, Copy)]
pub struct Predictor {
    png: bool,
    colors: usize,
    bits: usize,
    columns: usize,
}

impl Predictor {
    /// `None` si no hay predictor.
    pub(crate) fn parse(parms: &Dict) -> Result<Option<Self>, Error> {
        let kind = super::integer(parms, b"Predictor", 1)?;
        let png = match kind {
            1 => return Ok(None),
            2 => false,
            10..=15 => true,
            other => return Err(Error::Unsupported(format!("Predictor {other}"))),
        };
        let colors = super::integer(parms, b"Colors", 1)?;
        let bits = super::integer(parms, b"BitsPerComponent", 8)?;
        let columns = super::integer(parms, b"Columns", 1)?;
        let invalid = || Error::Invalid("parámetros del predictor fuera de rango".into());
        if !(1..=MAX_COLORS).contains(&colors) || !matches!(bits, 1 | 2 | 4 | 8 | 16) {
            return Err(invalid());
        }
        let columns = usize::try_from(columns).map_err(|_| invalid())?;
        let out = Self {
            png,
            colors: colors as usize,
            bits: bits as usize,
            columns,
        };
        let row = columns
            .checked_mul(out.colors * out.bits)
            .map(|n| n.div_ceil(8));
        match row {
            Some(n) if n > 0 && n <= MAX_ROW => Ok(Some(out)),
            _ => Err(invalid()),
        }
    }

    pub(super) fn is_png(&self) -> bool {
        self.png
    }

    /// Deshace el predictor de una fila suelta; `above` es la anterior.
    pub(super) fn undo_row(
        &self,
        tag: u8,
        row: &mut [u8],
        above: Option<&[u8]>,
    ) -> Result<(), Error> {
        if self.png {
            let pixel = (self.colors * self.bits).div_ceil(8);
            return unfilter(tag, row, above, pixel);
        }
        self.apply_tiff(row);
        Ok(())
    }

    pub(super) fn row_bytes(&self) -> usize {
        (self.columns * self.colors * self.bits).div_ceil(8)
    }

    /// Bytes codificados que pueden dar hasta `decoded` bytes.
    pub(super) fn encoded_limit(&self, decoded: usize) -> usize {
        if !self.png {
            return decoded;
        }
        let rows = decoded / self.row_bytes() + 1;
        decoded.saturating_add(rows)
    }

    /// Deshace el predictor sobre el propio búfer. La última fila puede venir
    /// cortada.
    pub(super) fn apply(&self, data: &mut Vec<u8>) -> Result<(), Error> {
        if self.png {
            return self.apply_png(data);
        }
        for row in data.chunks_mut(self.row_bytes()) {
            self.apply_tiff(row);
        }
        Ok(())
    }

    fn apply_png(&self, data: &mut Vec<u8>) -> Result<(), Error> {
        let row = self.row_bytes();
        let pixel = (self.colors * self.bits).div_ceil(8);
        let (mut read, mut write) = (0, 0);
        while read < data.len() {
            let tag = data[read];
            let len = row.min(data.len() - read - 1);
            // La salida va por detrás de la entrada: cabe en el mismo búfer.
            data.copy_within(read + 1..read + 1 + len, write);
            let (done, current) = data.split_at_mut(write);
            let above = (write >= row).then(|| &done[write - row..]);
            unfilter(tag, &mut current[..len], above, pixel)?;
            read += len + 1;
            write += len;
        }
        data.truncate(write);
        Ok(())
    }

    /// Cada componente es la diferencia con la del píxel de la izquierda.
    fn apply_tiff(&self, row: &mut [u8]) {
        match self.bits {
            8 => {
                for i in self.colors..row.len() {
                    row[i] = row[i].wrapping_add(row[i - self.colors]);
                }
            }
            16 => {
                for i in (self.colors * 2..row.len().saturating_sub(1)).step_by(2) {
                    let left = i - self.colors * 2;
                    let sum = u16::from_be_bytes([row[i], row[i + 1]])
                        .wrapping_add(u16::from_be_bytes([row[left], row[left + 1]]));
                    row[i..i + 2].copy_from_slice(&sum.to_be_bytes());
                }
            }
            bits => {
                let mask = (1u8 << bits) - 1;
                let samples = (row.len() * 8 / bits).min(self.columns * self.colors);
                let shift = |i: usize| 8 - bits - (i * bits) % 8;
                for i in self.colors..samples {
                    let left = i - self.colors;
                    let value = (row[i * bits / 8] >> shift(i))
                        .wrapping_add(row[left * bits / 8] >> shift(left))
                        & mask;
                    let byte = &mut row[i * bits / 8];
                    *byte = (*byte & !(mask << shift(i))) | (value << shift(i));
                }
            }
        }
    }
}

/// Deshace el filtro PNG `tag` de una fila; `above` es la anterior ya deshecha.
fn unfilter(tag: u8, row: &mut [u8], above: Option<&[u8]>, pixel: usize) -> Result<(), Error> {
    let up = |i: usize| above.map_or(0, |a| a[i]);
    match tag {
        0 => {}
        1 => {
            for i in pixel..row.len() {
                row[i] = row[i].wrapping_add(row[i - pixel]);
            }
        }
        2 => {
            for (i, b) in row.iter_mut().enumerate() {
                *b = b.wrapping_add(up(i));
            }
        }
        3 => {
            for i in 0..row.len() {
                let left = if i >= pixel { row[i - pixel] } else { 0 };
                let mean = (u16::from(left) + u16::from(up(i))) / 2;
                row[i] = row[i].wrapping_add(mean as u8);
            }
        }
        4 => {
            for i in 0..row.len() {
                let (left, corner) = if i >= pixel {
                    (row[i - pixel], up(i - pixel))
                } else {
                    (0, 0)
                };
                row[i] = row[i].wrapping_add(paeth(left, up(i), corner));
            }
        }
        _ => return Err(Error::Invalid("tipo de fila PNG desconocido".into())),
    }
    Ok(())
}

fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    let guess = i16::from(left) + i16::from(up) - i16::from(corner);
    let distance = |v: u8| (guess - i16::from(v)).abs();
    if distance(left) <= distance(up) && distance(left) <= distance(corner) {
        left
    } else if distance(up) <= distance(corner) {
        up
    } else {
        corner
    }
}
