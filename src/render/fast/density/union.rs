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

/// Líneas de muestra por píxel. Con una o dos, pocas direcciones repartidas
/// se alejan más de 1 de media en vertical.
const LINES: usize = 3;
/// Muestras de cada píxel a lo largo de cada línea, en palabras de 64.
const WORDS: usize = 6;
const SCALE: usize = 64 * WORDS;
/// Nivel de cobertura plena de un píxel.
pub(super) const FULL: u32 = (LINES * SCALE) as u32;
/// Filas de píxeles de una banda.
const BAND: usize = 32;

/// Cobertura de cada píxel, de 0 a `FULL`.
pub(super) fn cover<'a>(needles: impl Iterator<Item = &'a [f32; 6]>, grid: Grid) -> Vec<u16> {
    let (mut steep, mut flat) = (Vec::new(), Vec::new());
    for n in needles {
        let v = [[n[0], n[1]], [n[2], n[3]], [n[4], n[5]]];
        if is_steep(&v) {
            steep.extend(Slanted::new(v, grid.height * LINES));
        } else {
            let turned = [[n[1], n[0]], [n[3], n[2]], [n[5], n[4]]];
            flat.extend(Slanted::new(turned, grid.width * LINES));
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
fn is_steep(v: &[[f32; 2]; 3]) -> bool {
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

/// Un triángulo listo para cortarlo con las líneas `k`, de centro en
/// `y = k` (en líneas), con `x` en muestras: los dos vértices de los que parten sus lados,
/// las pendientes y las líneas `[from, middle)` y `[middle, to)`.
struct Slanted {
    a: [f32; 2],
    b: [f32; 2],
    long: f32,
    upper: f32,
    lower: f32,
    from: u32,
    middle: u32,
    to: u32,
}

impl Slanted {
    /// `None` si no toca ninguna de las `lines` líneas.
    fn new(v: [[f32; 2]; 3], lines: usize) -> Option<Self> {
        // Media muestra menos: la muestra `i` está en `[x0, x1)` si
        // `ceil(x0) <= i < ceil(x1)`.
        let mut p = v.map(|q| [q[0] * SCALE as f32 - 0.5, q[1] * LINES as f32 - 0.5]);
        if p[1][1] < p[0][1] {
            p.swap(0, 1);
        }
        if p[2][1] < p[1][1] {
            p.swap(1, 2);
        }
        if p[1][1] < p[0][1] {
            p.swap(0, 1);
        }
        let [a, b, c] = p;
        let first = |y: f32| y.ceil().clamp(0.0, lines as f32) as u32;
        let (from, to) = (first(a[1]), first(c[1]));
        if from >= to {
            return None;
        }
        let slope = |s: [f32; 2], e: [f32; 2]| {
            if e[1] > s[1] {
                (e[0] - s[0]) / (e[1] - s[1])
            } else {
                0.0
            }
        };
        Some(Slanted {
            a,
            b,
            long: slope(a, c),
            upper: slope(a, b),
            lower: slope(b, c),
            from,
            middle: first(b[1]).clamp(from, to),
            to,
        })
    }
}

/// Unión de los triángulos con líneas horizontales sobre `width` × `height`.
fn pass(triangles: &[Slanted], width: usize, height: usize) -> Vec<u16> {
    let mut out = vec![0u16; width * height];
    if triangles.is_empty() {
        return out;
    }
    let bands: Vec<Mutex<&mut [u16]>> = out.chunks_mut(width * BAND).map(Mutex::new).collect();
    // Los triángulos de cada banda, por índice.
    let mut lists = vec![Vec::new(); bands.len()];
    for (i, t) in triangles.iter().enumerate() {
        let band = BAND * LINES;
        for list in &mut lists[t.from as usize / band..=(t.to as usize - 1) / band] {
            list.push(i as u32);
        }
    }
    pool::parallel_chunks(bands.len(), 1, |_, range| {
        for band in range {
            let Ok(mut pixels) = bands[band].lock() else {
                continue;
            };
            let stride = width * WORDS;
            let mut bits = vec![0u64; pixels.len() / width * LINES * stride];
            for &i in &lists[band] {
                mark_triangle(
                    &mut bits,
                    stride,
                    band * BAND * LINES,
                    &triangles[i as usize],
                );
            }
            count(&bits, &mut pixels, width);
        }
    });
    drop(bands);
    out
}

/// Cuenta las muestras marcadas de cada píxel en sus `LINES` líneas.
fn count(bits: &[u64], pixels: &mut [u16], width: usize) {
    let rows = bits.chunks_exact(LINES * width * WORDS);
    for (row, lines) in pixels.chunks_exact_mut(width).zip(rows) {
        row.fill(0);
        for line in lines.chunks_exact(width * WORDS) {
            for (level, words) in row.iter_mut().zip(line.as_chunks::<WORDS>().0) {
                *level += words.iter().map(|w| w.count_ones()).sum::<u32>() as u16;
            }
        }
    }
}

/// Marca las muestras de las líneas de la banda que empieza en `top` que caen
/// dentro del triángulo.
fn mark_triangle(bits: &mut [u64], stride: usize, top: usize, t: &Slanted) {
    let limit = (stride * 64) as f32;
    let end = top + bits.len() / stride;
    for (from, to, anchor, short) in [
        (t.from, t.middle, t.a, t.upper),
        (t.middle, t.to, t.b, t.lower),
    ] {
        let (from, to) = ((from as usize).max(top), (to as usize).min(end));
        if from >= to {
            continue;
        }
        let lines = bits[(from - top) * stride..(to - top) * stride].chunks_exact_mut(stride);
        for (k, line) in (from..to).zip(lines) {
            let x0 = t.a[0] + (k as f32 - t.a[1]) * t.long;
            let x1 = anchor[0] + (k as f32 - anchor[1]) * short;
            // La conversión satura: lo que queda a la izquierda es 0.
            let left = x0.min(x1).min(limit).ceil() as u32;
            let right = x0.max(x1).min(limit).ceil() as u32;
            if left < right {
                mark(line, left as usize, right as usize);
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
