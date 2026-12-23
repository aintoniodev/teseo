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
/// Cortes de una línea con un triángulo que se marcan como mucho. Un ovillo de
/// un millón de aristas en 4 Mpx gasta la mitad.
const MAX_CUTS: u64 = 1 << 31;
/// Triángulos como mucho: cada uno ocupa 40 bytes, más su sitio en las bandas.
const MAX_TRIANGLES: usize = 1 << 22;

/// Cobertura de cada píxel, de 0 a `FULL`, por la unión de las agujas, escritas
/// con la punta primero. `None` si pasan de los topes de memoria o de tiempo.
pub(super) fn cover<'a>(
    needles: impl Iterator<Item = &'a [f32; 6]>,
    grid: Grid,
) -> Option<Vec<u16>> {
    let (mut steep, mut flat) = (Vec::new(), Vec::new());
    let (mut cuts, mut count) = (0u64, 0usize);
    for n in needles {
        let v = [[n[0], n[1]], [n[2], n[3]], [n[4], n[5]]];
        let (list, slanted) = if is_steep(&v) {
            (&mut steep, Slanted::new(v, grid.height * LINES))
        } else {
            let turned = [[n[1], n[0]], [n[3], n[2]], [n[5], n[4]]];
            (&mut flat, Slanted::new(turned, grid.width * LINES))
        };
        let Some(slanted) = slanted else {
            continue;
        };
        cuts += u64::from(slanted.to - slanted.from);
        count += 1;
        if cuts > MAX_CUTS || count > MAX_TRIANGLES {
            return None;
        }
        list.push(slanted);
    }
    let mut levels = pass(&steep, grid.width, grid.height);
    let turned = pass(&flat, grid.height, grid.width);
    for (y, row) in levels.chunks_exact_mut(grid.width).enumerate() {
        for (x, level) in row.iter_mut().enumerate() {
            let (h, v) = (u32::from(*level), u32::from(turned[x * grid.height + y]));
            *level = (h + v - (h * v + FULL / 2) / FULL) as u16;
        }
    }
    Some(levels)
}

/// Cuánto más vertical que horizontal va el eje de una aguja empinada. No es 1
/// para que una diagonal exacta, tan corriente, no se reparta entre las dos
/// familias según el redondeo de cada aguja.
const STEEPNESS: f32 = 1.02;

/// El eje, de la base a la punta (el primer vértice), va más en vertical que en
/// horizontal.
fn is_steep(v: &[[f32; 2]; 3]) -> bool {
    let dx = v[0][0] - 0.5 * (v[1][0] + v[2][0]);
    let dy = v[0][1] - 0.5 * (v[1][1] + v[2][1]);
    dy.abs() > STEEPNESS * dx.abs()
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
        let lines = &mut bits[(from - top) * stride..(to - top) * stride];
        for (first, run) in (from..).step_by(RUN).zip(lines.chunks_mut(RUN * stride)) {
            let (left, span) = cuts(t, anchor, short, limit, first as u32);
            let cut = left.iter().zip(&span);
            for (line, (&left, &span)) in run.chunks_exact_mut(stride).zip(cut) {
                let bit = left % 64;
                if bit + span < 64 {
                    // Casi siempre: las agujas son estrechas. Un corte vacío
                    // es una máscara a cero, quizá ya fuera de la línea.
                    if let Some(word) = line.get_mut((left / 64) as usize) {
                        *word |= !(u64::MAX << span) << bit;
                    }
                } else {
                    mark(line, left as usize, (left + span) as usize);
                }
            }
        }
    }
}

/// Líneas cuyos cortes se calculan de una vez, para que vayan en vectores.
const RUN: usize = 16;

/// Primera muestra y número de muestras del corte del triángulo con las `RUN`
/// líneas desde `first`, entre el lado largo y el que parte de `anchor` con
/// pendiente `short`.
#[inline]
fn cuts(
    t: &Slanted,
    anchor: [f32; 2],
    short: f32,
    limit: f32,
    first: u32,
) -> ([u32; RUN], [u32; RUN]) {
    let (mut left, mut span) = ([0; RUN], [0; RUN]);
    for (i, (left, span)) in (0..).zip(left.iter_mut().zip(&mut span)) {
        let k = (first + i) as f32;
        let x0 = t.a[0] + (k - t.a[1]) * t.long;
        let x1 = anchor[0] + (k - anchor[1]) * short;
        // La conversión satura: lo que queda a la izquierda es 0.
        *left = x0.min(x1).min(limit).ceil() as u32;
        *span = x0.max(x1).min(limit).ceil() as u32 - *left;
    }
    (left, span)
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

#[cfg(test)]
mod tests {
    use super::*;

    const GRID: Grid = Grid {
        width: 2048,
        height: 2048,
    };

    #[test]
    fn too_many_lines_or_triangles_give_up() {
        let cover_of =
            |needle: [f32; 6], count: usize| cover(std::iter::repeat_n(&needle, count), GRID);
        // De lado a lado: 6144 líneas cada una.
        let long = [1000.0, 2048.0, 1000.0, 0.0, 1000.3, 0.0];
        assert!(cover_of(long, 100).is_some());
        assert!(cover_of(long, (MAX_CUTS / 6144) as usize + 1).is_none());
        let short = [10.0, 14.0, 10.0, 10.0, 10.3, 10.0];
        assert!(cover_of(short, MAX_TRIANGLES + 1).is_none());
    }
}
