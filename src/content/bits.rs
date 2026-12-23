//! La media de área de filas de 1 bit, contando unos por palabra: lo mismo que
//! `AreaReducer` sobre muestras ya expandidas a bytes, sin expandirlas.

use crate::content::image_budget::Size;
use std::sync::Arc;

/// En unidades de `1/origen` de un píxel de salida, como `AreaReducer`: el
/// píxel `i` del origen ocupa `[i*destino, (i+1)*destino)` y el `j` de salida
/// `[j*origen, (j+1)*origen)`.
pub(crate) struct BitReducer {
    source: (usize, usize),
    target: (usize, usize),
    /// El byte de salida de un bloque todo a cero y de uno todo a uno.
    levels: (u8, u8),
    channels: usize,
    /// Lo que cubren los unos de cada columna de salida en la fila en curso.
    line: Vec<u64>,
    sums: Vec<u64>,
    row: usize,
    out: Arc<[u8]>,
    filled: usize,
}

/// Unos en los bits `[from, to)` de `row`, el primero el más alto de su byte.
/// Los que falten del final son ceros.
fn ones(row: &[u8], from: usize, to: usize) -> u64 {
    let mut total = 0;
    let mut at = from;
    while at < to {
        let first = at / 8;
        let bytes = row.get(first..).unwrap_or_default();
        let mut word = [0u8; 8];
        let held = bytes.len().min(8);
        word[..held].copy_from_slice(&bytes[..held]);
        let skip = at % 8;
        let count = (64 - skip).min(to - at);
        let bits = (u64::from_be_bytes(word) << skip) >> (64 - count);
        total += u64::from(bits.count_ones());
        at += count;
    }
    total
}

fn bit(row: &[u8], at: usize) -> u64 {
    row.get(at / 8)
        .map_or(0, |&byte| u64::from((byte >> (7 - at % 8)) & 1))
}

impl BitReducer {
    /// `target` no pasa de `source` en ninguno de los dos lados.
    pub(crate) fn new(source: Size, target: Size, levels: (u8, u8), channels: usize) -> Self {
        let source = (source.0 as usize, source.1 as usize);
        let target = (target.0 as usize, target.1 as usize);
        Self {
            source,
            target,
            levels,
            channels,
            line: vec![0; target.0],
            sums: vec![0; target.0],
            row: 0,
            out: std::iter::repeat_n(0, target.0 * target.1 * channels).collect(),
            filled: 0,
        }
    }

    /// La fila siguiente del origen, empaquetada.
    pub(crate) fn push(&mut self, packed: &[u8]) {
        let (height, out_h) = (self.source.1, self.target.1);
        if self.row >= height {
            return;
        }
        self.spread(packed);
        let (from, to) = (self.row * out_h, (self.row + 1) * out_h);
        let edge = (from / height + 1) * height;
        self.add((to.min(edge) - from) as u64);
        if to >= edge {
            self.flush();
            if to > edge {
                self.add((to - edge) as u64);
            }
        }
        self.row += 1;
    }

    /// Los unos de la fila que caen en cada columna de salida.
    fn spread(&mut self, packed: &[u8]) {
        let (width, out_w) = (self.source.0, self.target.0);
        for (j, sum) in self.line.iter_mut().enumerate() {
            let (from, to) = (j * width, (j + 1) * width);
            // Los píxeles que tocan el bloque: el primero y el último, en parte.
            let (first, last) = (from / out_w, (to - 1) / out_w);
            *sum = if first == last {
                bit(packed, first) * width as u64
            } else {
                bit(packed, first) * ((first + 1) * out_w - from) as u64
                    + ones(packed, first + 1, last) * out_w as u64
                    + bit(packed, last) * (to - last * out_w) as u64
            };
        }
    }

    fn add(&mut self, weight: u64) {
        for (sum, &v) in self.sums.iter_mut().zip(&self.line) {
            *sum += weight * v;
        }
    }

    fn flush(&mut self) {
        let area = self.source.0 as u64 * self.source.1 as u64;
        let (zero, one) = (u64::from(self.levels.0), u64::from(self.levels.1));
        let length = self.target.0 * self.channels;
        let row = Arc::get_mut(&mut self.out)
            .and_then(|out| out.get_mut(self.filled..self.filled + length));
        if let Some(row) = row {
            for (out, &ones) in row.chunks_exact_mut(self.channels).zip(&self.sums) {
                let mean = (zero * (area - ones) + one * ones + area / 2) / area;
                out.fill(mean as u8);
            }
        }
        self.filled += length;
        self.sums.fill(0);
    }

    pub(crate) fn finish(self) -> Arc<[u8]> {
        self.out
    }
}

#[cfg(test)]
mod tests;
