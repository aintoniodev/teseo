//! El reparto pesado de una fila: cada columna de salida se suma en registros y
//! se escribe una sola vez, que con 16 millones de píxeles por máscara se nota.

use crate::content::image_mask::WeightRow;

/// Lo que lleva sumado una columna de salida: `[c·w…, w, c…]`.
struct Column<const N: usize> {
    at: usize,
    weight: u64,
    weighted: [u64; N],
    plain: [u64; N],
}

impl<const N: usize> Column<N> {
    fn new(at: usize) -> Self {
        Self {
            at,
            weight: 0,
            weighted: [0; N],
            plain: [0; N],
        }
    }

    fn add(&mut self, pixel: &[u8; N], part: u64, weight: u64) {
        let both = part * weight;
        self.weight += both;
        for (c, &v) in pixel.iter().enumerate() {
            self.weighted[c] += both * u64::from(v);
            self.plain[c] += part * u64::from(v);
        }
    }

    fn write(&self, line: &mut [u64]) {
        let stride = 2 * N + 1;
        // La columna que sigue a la última no existe y no lleva nada.
        let Some(cell) = line.get_mut(self.at * stride..(self.at + 1) * stride) else {
            return;
        };
        for c in 0..N {
            cell[c] += self.weighted[c];
            cell[N + 1 + c] += self.plain[c];
        }
        cell[N] += self.weight;
    }
}

/// Suma en `line` la fila `samples`; `columns` dice, por píxel, la primera
/// columna de salida que toca y el peso en ella y en la siguiente.
pub(super) fn spread<const N: usize>(
    line: &mut [u64],
    samples: &[u8],
    columns: &[(u32, u32, u32)],
    row: &WeightRow<'_>,
) {
    let mut column = Column::<N>::new(0);
    let pixels = samples.as_chunks::<N>().0;
    for (x, (pixel, &(j, first, second))) in pixels.iter().zip(columns).enumerate() {
        let j = j as usize;
        if j != column.at {
            column.write(line);
            column = Column::new(j);
        }
        let weight = u64::from(row.at(x));
        column.add(pixel, u64::from(first), weight);
        if second != 0 {
            column.write(line);
            column = Column::new(j + 1);
            column.add(pixel, u64::from(second), weight);
        }
    }
    column.write(line);
}
