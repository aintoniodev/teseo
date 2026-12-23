//! Cobertura de la unión de las agujas por líneas de muestreo.
//!
//! Con la regla no nula y todos los lazos del mismo sentido, lo pintado es la
//! unión de sus interiores: una aguja repetida, casi repetida o contenida en
//! otra no añade nada. Cada aguja se muestrea con las líneas que la cruzan
//! (horizontales las empinadas, verticales las tumbadas), `LINES` por píxel.
//! Cada línea es un mapa de bits de `SCALE` muestras por píxel, así que la
//! unión a lo largo de ella es un «o» de bits. Dos agujas tumbada y empinada
//! se cruzan en ángulo, y las dos coberturas se combinan como independientes:
//! `h + v − h·v`.

use super::Grid;
use crate::pool;
use std::sync::Mutex;

/// Líneas de muestra por píxel.
const LINES: usize = 1;
/// Palabras de 64 muestras por píxel y línea.
const WORDS: usize = 16;
/// Muestras por píxel a lo largo de una línea.
const SCALE: usize = 64 * WORDS;
/// Nivel de cobertura plena de un píxel.
pub(super) const FULL: u32 = (LINES * SCALE) as u32;
/// Filas de píxeles de una banda.
const BAND: usize = 8;
/// Líneas cuyos cortes se calculan juntos.
const RUN: usize = 8;

/// Un triángulo en píxeles, ya orientado para su pasada.
type Triangle = [[f32; 2]; 3];

/// Cobertura de cada píxel, de 0 a `FULL`.
pub(super) fn cover<'a>(
    needles: impl Iterator<Item = &'a [f32; 6]>,
    grid: Grid,
) -> Vec<u16> {
    let (mut steep, mut flat) = (Vec::new(), Vec::new());
    for n in needles {
        let v = [[n[0], n[1]], [n[2], n[3]], [n[4], n[5]]];
        if is_steep(&v) {
            steep.push(v);
        } else {
            flat.push(v.map(|p| [p[1], p[0]]));
        }
    }
    let mut levels = pass(&steep, grid.width, grid.height);
    let turned = pass(&flat, grid.height, grid.width);
    for (y, row) in levels.chunks_exact_mut(grid.width).enumerate() {
        for (x, level) in row.iter_mut().enumerate() {
            let (h, v) = (u32::from(*level), u32::from(turned[x * grid.height + y]));
            *level = (h + v - (h * v + FULL / 2) / FULL) as u16;
        }
    }
    levels
}

/// El lado largo va más en vertical que en horizontal.
fn is_steep(v: &Triangle) -> bool {
    let mut best = (0.0f32, false);
    for (a, b) in [(v[0], v[1]), (v[1], v[2]), (v[2], v[0])] {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = dx * dx + dy * dy;
        if length > best.0 {
            best = (length, dy.abs() > dx.abs());
        }
    }
    best.1
}

/// Unión de los triángulos con líneas horizontales sobre `width` × `height`.
fn pass(triangles: &[Triangle], width: usize, height: usize) -> Vec<u16> {
    let mut out = vec![0u16; width * height];
    if triangles.is_empty() {
        return out;
    }
    let bands: Vec<Mutex<&mut [u16]>> = out.chunks_mut(width * BAND).map(Mutex::new).collect();
    // Los triángulos de cada banda, por índice.
    let mut lists = vec![Vec::new(); bands.len()];
    for (i, v) in triangles.iter().enumerate() {
        let low = v[0][1].min(v[1][1]).min(v[2][1]);
        let high = v[0][1].max(v[1][1]).max(v[2][1]);
        if high <= 0.0 || low >= height as f32 {
            continue;
        }
        let last = (high as usize / BAND).min(bands.len() - 1);
        for list in &mut lists[low.max(0.0) as usize / BAND..=last] {
            list.push(i as u32);
        }
    }
    pool::parallel_chunks(bands.len(), 1, |_, range| {
        for band in range {
            let Ok(mut pixels) = bands[band].lock() else {
                continue;
            };
            let mut mask = Mask::new(width, pixels.len() / width, band * BAND);
            for &i in &lists[band] {
                mask.triangle(triangles[i as usize]);
            }
            mask.count(&mut pixels);
        }
    });
    drop(bands);
    out
}

/// Las líneas de muestra de una banda.
struct Mask {
    bits: Vec<u64>,
    /// Palabras de una línea.
    stride: usize,
    top: f32,
}

impl Mask {
    fn new(width: usize, rows: usize, top: usize) -> Self {
        Mask {
            bits: vec![0; rows * LINES * width * WORDS],
            stride: width * WORDS,
            top: top as f32,
        }
    }

    /// Marca las muestras de cada línea que caen dentro del triángulo.
    fn triangle(&mut self, v: Triangle) {
        let mut p = v.map(|q| [q[0] * SCALE as f32, (q[1] - self.top) * LINES as f32]);
        p.sort_unstable_by(|a, b| a[1].total_cmp(&b[1]));
        let [a, b, c] = p;
        let count = self.bits.len() / self.stride;
        let limit = (self.stride * 64) as f32;
        // Primera línea con centro en `[y, …)`.
        let first = |y: f32| (y - 0.5).ceil().clamp(0.0, count as f32) as usize;
        let (from, to) = (first(a[1]), first(c[1]));
        if from >= to {
            return;
        }
        let middle = first(b[1]).clamp(from, to);
        let long = (c[0] - a[0]) / (c[1] - a[1]);
        for (from, to, s, e) in [(from, middle, a, b), (middle, to, b, c)] {
            if from >= to {
                continue;
            }
            let short = (e[0] - s[0]) / (e[1] - s[1]);
            // Los cortes de cada línea, en `x = base + línea · paso`.
            let (long_base, short_base) = (
                a[0] + (0.5 - a[1]) * long - 0.5,
                s[0] + (0.5 - s[1]) * short - 0.5,
            );
            let mut row = from;
            let lines = &mut self.bits[from * self.stride..to * self.stride];
            for block in lines.chunks_mut(RUN * self.stride) {
                // Los extremos de `RUN` líneas a la vez, que el compilador
                // vectoriza; las marcas, después.
                let (mut left, mut right) = ([0u32; RUN], [0u32; RUN]);
                for k in 0..RUN {
                    let y = (row + k) as f32;
                    let x0 = long_base + y * long;
                    let x1 = short_base + y * short;
                    left[k] = x0.min(x1).min(limit).ceil() as u32;
                    right[k] = x0.max(x1).min(limit).ceil() as u32;
                }
                for (bits, (&l, &r)) in block.chunks_exact_mut(self.stride).zip(left.iter().zip(&right)) {
                    if l < r {
                        mark(bits, l as usize, r as usize);
                    }
                }
                row += RUN;
            }
        }
    }

    /// Cuenta las muestras marcadas de cada píxel.
    fn count(&self, pixels: &mut [u16]) {
        let width = self.stride / WORDS;
        for (row, line) in pixels.chunks_exact_mut(width).enumerate() {
            let rows = &self.bits[row * LINES * self.stride..][..LINES * self.stride];
            for (x, level) in line.iter_mut().enumerate() {
                let total: u32 = rows
                    .chunks_exact(self.stride)
                    .flat_map(|l| &l[x * WORDS..][..WORDS])
                    .map(|w| w.count_ones())
                    .sum();
                *level = total as u16;
            }
        }
    }
}

/// Pone a uno los bits `[from, to)`, con `from < to`.
#[inline]
fn mark(bits: &mut [u64], from: usize, to: usize) {
    let (first, last) = (from / 64, (to - 1) / 64);
    let head = !0u64 << (from % 64);
    let tail = !0u64 >> (63 - (to - 1) % 64);
    if first == last {
        bits[first] |= head & tail;
    } else {
        bits[first] |= head;
        bits[first + 1..last].fill(!0);
        bits[last] |= tail;
    }
}
