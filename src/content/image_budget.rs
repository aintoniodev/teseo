//! Cuánto puede guardar una página en imágenes, y la reducción por áreas
//! mientras se leen las que no caben (ISO 32000-1, 8.9).
//!
//! La regla: una imagen nunca baja del doble de los píxeles a los que se
//! dibuja, por eje. Solo pasan por debajo las que, juntas y al doble, piden
//! más de `CEILING`: eso ya no lo enseña ninguna página.

use crate::content::image_mask::Weights;
use std::sync::Arc;

/// Bytes decodificados a partir de los que la página reduce.
pub(crate) const BUDGET: usize = 128 << 20;
/// Bytes que puede llegar a pedir el doble de lo dibujado.
pub(crate) const CEILING: usize = 512 << 20;
/// Píxeles de una imagen que se lee para reducirla, y su mayor lado.
pub(crate) const MOST_SOURCE_PIXELS: u64 = 1 << 30;
const MOST_SOURCE_SIDE: u32 = 1 << 24;

/// Ancho y alto en píxeles.
pub(crate) type Size = (u32, u32);

/// A qué se reduce una imagen que se dibuja a `drawn` píxeles.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Shrink {
    pub drawn: (f64, f64),
    /// Cuánto más que el doble de lo dibujado, o menos si no hay otra.
    pub factor: f64,
    /// A cuánto se dibuja su máscara, si la comparte con imágenes mayores.
    pub shared: Option<(f64, f64)>,
    /// Si la página supera el presupuesto. Si no, nada se reduce.
    pub budgeted: bool,
    /// Ni el tope admite las imágenes enteras: las JPX se leen a menor
    /// resolución, que ya no es exacta.
    pub coarse: bool,
}

impl Shrink {
    pub(crate) fn new(drawn: (f64, f64), factor: f64) -> Self {
        Self {
            drawn,
            factor,
            shared: None,
            budgeted: true,
            coarse: false,
        }
    }

    /// El de una página cuyas imágenes caben enteras.
    pub(crate) fn unbudgeted(drawn: (f64, f64)) -> Self {
        Self {
            budgeted: false,
            ..Self::new(drawn, 1.0)
        }
    }

    /// El tamaño al que se lee una imagen de `size`; `None` si se guarda
    /// entera, también cuando reducirla apenas ahorraría.
    pub(crate) fn target(&self, (width, height): Size) -> Option<Size> {
        let pixels = u64::from(width) * u64::from(height);
        if !self.budgeted || pixels > MOST_SOURCE_PIXELS || width.max(height) > MOST_SOURCE_SIDE {
            return None;
        }
        let (w, h) = self.least((width, height));
        (u64::from(w) * u64::from(h) * 4 <= pixels * 3).then_some((w, h))
    }

    /// Los lados que pide `factor`, sin pasar de los de la imagen.
    pub(crate) fn least(&self, (width, height): Size) -> Size {
        let side = |full: u32, drawn: f64| {
            let wanted = (2.0 * drawn * self.factor - 1e-6).ceil();
            (wanted as u32).clamp(1, full.max(1))
        };
        (side(width, self.drawn.0), side(height, self.drawn.1))
    }
}

/// El `factor` de una página cuyas imágenes, al doble de lo dibujado, suman
/// `least` bytes: si sobra, se reduce menos, hasta llenar presupuesto y medio
/// (con uno justo, rayas finas de 100 Mpx se apartan de la base más de la
/// cuenta).
pub(crate) fn factor(least: usize) -> f64 {
    let room = |most: usize| (most as f64 / least.max(1) as f64).sqrt();
    if least <= BUDGET {
        room(BUDGET + BUDGET / 2)
    } else {
        room(CEILING).min(1.0)
    }
}

/// Promedio exacto por áreas de filas que llegan en orden. En unidades de
/// `1/origen` de un píxel de salida, el píxel `i` del origen ocupa
/// `[i*destino, (i+1)*destino)` y el `j` de salida `[j*origen, (j+1)*origen)`.
pub(crate) struct AreaReducer {
    source: (usize, usize),
    target: (usize, usize),
    channels: usize,
    /// Por columna del origen, la primera de salida que toca y el peso en ella
    /// y en la siguiente.
    columns: Vec<(u32, u32, u32)>,
    /// La fila en curso, ya reducida en horizontal.
    line: Vec<u64>,
    /// La fila de salida que se está llenando.
    sums: Vec<u64>,
    row: usize,
    /// El resultado, ya en el `Arc` donde se quedará: copiarlo al final doblaba
    /// cada imagen reducida.
    out: Arc<[u8]>,
    filled: usize,
    /// Con ellos el color se promedia por el alfa: lo escondido no tiñe. Cada
    /// píxel lleva entonces `[c·w…, w, c…]`, con `c` por si nada pesa.
    weights: Option<Weights>,
}

impl AreaReducer {
    /// `target` no pasa de `source` en ninguno de los dos lados.
    pub(crate) fn new(source: Size, target: Size, channels: usize) -> Self {
        let source = (source.0 as usize, source.1 as usize);
        let target = (target.0 as usize, target.1 as usize);
        let columns = (0..source.0)
            .map(|i| {
                let (from, to) = (i * target.0, (i + 1) * target.0);
                let j = from / source.0;
                let edge = (j + 1) * source.0;
                let second = to.saturating_sub(edge);
                (j as u32, (to - from - second) as u32, second as u32)
            })
            .collect();
        Self {
            source,
            target,
            channels,
            columns,
            line: vec![0; target.0 * channels],
            sums: vec![0; target.0 * channels],
            row: 0,
            out: std::iter::repeat_n(0, target.0 * target.1 * channels).collect(),
            filled: 0,
            weights: None,
        }
    }

    /// El mismo, pesando cada píxel por `weights`.
    pub(crate) fn weighted(mut self, weights: Option<Weights>) -> Self {
        if weights.is_some() {
            let cells = self.target.0 * (2 * self.channels + 1);
            self.line = vec![0; cells];
            self.sums = vec![0; cells];
            self.weights = weights;
        }
        self
    }

    /// La fila siguiente del origen: `ancho * canales` bytes.
    pub(crate) fn push(&mut self, samples: &[u8]) {
        let (height, out_h) = (self.source.1, self.target.1);
        if self.row >= height {
            return;
        }
        self.line.fill(0);
        if self.weights.is_some() {
            self.spread_weighted(samples);
        } else {
            self.spread(samples);
        }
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

    /// Reparte la fila entre las columnas de salida.
    fn spread(&mut self, samples: &[u8]) {
        let channels = self.channels;
        for (pixel, &(j, first, second)) in samples.chunks_exact(channels).zip(&self.columns) {
            let at = j as usize * channels;
            for (c, &v) in pixel.iter().enumerate() {
                self.line[at + c] += u64::from(first) * u64::from(v);
                if second != 0 {
                    self.line[at + channels + c] += u64::from(second) * u64::from(v);
                }
            }
        }
    }

    fn spread_weighted(&mut self, samples: &[u8]) {
        let Some(weights) = &self.weights else {
            return;
        };
        let (channels, stride) = (self.channels, 2 * self.channels + 1);
        let row = weights.row(self.row, self.source);
        for (x, (pixel, &(j, first, second))) in samples
            .chunks_exact(channels)
            .zip(&self.columns)
            .enumerate()
        {
            let weight = u64::from(row.at(x));
            let at = j as usize * stride;
            for (part, at) in [(first, at), (second, at + stride)] {
                if part == 0 {
                    continue;
                }
                let part = u64::from(part);
                self.line[at + channels] += part * weight;
                for (c, &v) in pixel.iter().enumerate() {
                    self.line[at + c] += part * weight * u64::from(v);
                    self.line[at + channels + 1 + c] += part * u64::from(v);
                }
            }
        }
    }

    fn add(&mut self, weight: u64) {
        for (sum, &v) in self.sums.iter_mut().zip(&self.line) {
            *sum += weight * v;
        }
    }

    fn flush(&mut self) {
        let area = self.source.0 as u64 * self.source.1 as u64;
        let mean = |sum: u64, of: u64| ((sum + of / 2) / of) as u8;
        let length = self.target.0 * self.channels;
        let row = Arc::get_mut(&mut self.out)
            .and_then(|out| out.get_mut(self.filled..self.filled + length));
        if let Some(row) = row {
            if self.weights.is_none() {
                for (out, &sum) in row.iter_mut().zip(&self.sums) {
                    *out = mean(sum, area);
                }
            } else {
                let channels = self.channels;
                let pixels = self.sums.chunks_exact(2 * channels + 1);
                for (out, pixel) in row.chunks_exact_mut(channels).zip(pixels) {
                    let weight = pixel[channels];
                    for (c, out) in out.iter_mut().enumerate() {
                        *out = match weight {
                            0 => mean(pixel[channels + 1 + c], area),
                            _ => mean(pixel[c], weight),
                        };
                    }
                }
            }
        }
        self.filled += length;
        self.sums.fill(0);
    }

    /// Las filas de salida; las que no hayan llegado quedan a cero.
    pub(crate) fn finish(self) -> Arc<[u8]> {
        self.out
    }
}

#[cfg(test)]
mod tests;
