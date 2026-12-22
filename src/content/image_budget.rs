//! Presupuesto de imágenes de una página y reducción por área mientras se leen.
//!
//! Los topes por imagen no bastan: muchas imágenes, cada una válida, se suman.
//! Mientras las muestras ya decodificadas caben en [`BUDGET`] no cambia nada;
//! la imagen que no cabe se promedia por áreas, fila a fila, hasta un tamaño
//! que sigue sobrando para la página y que nunca pasa de [`MOST_PIXELS`].
//!
//! La cuenta solo crece: nada se devuelve, así que no hay forma de devolver
//! dos veces y quedarse sin tope.

use std::collections::HashSet;

use crate::scene::{ImageData, ImageSource};

/// Bytes de muestras decodificadas que una página guarda sin reducir nada.
pub(crate) const BUDGET: usize = 128 << 20;
/// Píxeles de una imagen reducida como mucho: 8192 de lado.
const MOST_PIXELS: usize = 1 << 26;
/// Píxeles que una imagen reducida conserva aunque no quede presupuesto.
const FEWEST_PIXELS: usize = 1 << 20;
/// Lo mismo cuando la página ya ha gastado dos presupuestos.
const LAST_PIXELS: usize = 1 << 14;
/// Píxeles de una imagen que se lee para reducirla, y su mayor lado.
pub(crate) const MOST_SOURCE_PIXELS: u64 = 1 << 30;
const MOST_SOURCE_SIDE: u32 = 1 << 24;

/// Lo que la página lleva gastado en imágenes.
#[derive(Debug, Default)]
pub(crate) struct ImageBudget {
    held: usize,
    /// Máscaras ya contadas: varias imágenes pueden compartir una.
    masks: HashSet<usize>,
}

impl ImageBudget {
    /// Cuenta lo que `image` deja en memoria. Una imagen Flate sin decodificar
    /// no guarda nada todavía.
    pub(crate) fn charge(&mut self, image: &ImageSource) {
        let (rgb, alpha) = match &image.data {
            ImageData::Rgb(rgb) => (rgb.len(), None),
            ImageData::Masked { rgb, alpha } => (rgb.len(), Some(alpha)),
            ImageData::Flate { .. } => return,
        };
        self.held = self.held.saturating_add(rgb);
        if let Some(alpha) = alpha
            && self.masks.insert(alpha.data.as_ptr() as usize)
        {
            self.held = self.held.saturating_add(alpha.data.len());
        }
    }

    pub(crate) fn held(&self) -> usize {
        self.held
    }
}

/// A qué tamaño se lee una imagen de `width` x `height`, de `channels` bytes
/// por píxel, con `held` bytes ya gastados. `None` si se guarda entera.
pub(crate) fn target(held: usize, (width, height): (u32, u32), channels: usize) -> Option<Size> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MOST_SOURCE_PIXELS || width.max(height) > MOST_SOURCE_SIDE {
        return None;
    }
    let full = (pixels as usize).saturating_mul(channels);
    if held.saturating_add(full) <= BUDGET {
        return None;
    }
    let floor = if held < 2 * BUDGET {
        FEWEST_PIXELS
    } else {
        LAST_PIXELS
    };
    // Con medio presupuesto de más, dos tercios de lo que queda: la primera
    // imagen grande apenas se nota y la siguiente aún tiene sitio.
    let left = (BUDGET + BUDGET / 2).saturating_sub(held);
    let allowed = (left / 3 * 2 / channels).clamp(floor, MOST_PIXELS);
    if pixels as usize <= allowed {
        return None;
    }
    let scale = (allowed as f64 / pixels as f64).sqrt();
    let side = |v: u32| ((f64::from(v) * scale + 1e-6) as u32).clamp(1, v);
    Some((side(width), side(height)))
}

/// Ancho y alto en píxeles.
pub(crate) type Size = (u32, u32);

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
    out: Vec<u8>,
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
            out: Vec::with_capacity(target.0 * target.1 * channels),
        }
    }

    /// La fila siguiente del origen: `ancho * canales` bytes.
    pub(crate) fn push(&mut self, samples: &[u8]) {
        let (height, out_h) = (self.source.1, self.target.1);
        if self.row >= height {
            return;
        }
        self.line.fill(0);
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

    fn add(&mut self, weight: u64) {
        for (sum, &v) in self.sums.iter_mut().zip(&self.line) {
            *sum += weight * v;
        }
    }

    fn flush(&mut self) {
        let area = self.source.0 as u64 * self.source.1 as u64;
        self.out
            .extend(self.sums.iter().map(|&v| ((v + area / 2) / area) as u8));
        self.sums.fill(0);
    }

    /// Las filas de salida; las que no hayan llegado quedan a cero.
    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.out
            .resize(self.target.0 * self.target.1 * self.channels, 0);
        self.out
    }
}

#[cfg(test)]
mod tests;
