//! Muestreo de una imagen con máscara propia: el alfa y el color tienen cada
//! uno su rejilla, y el píxel promedia el color ya ponderado por el alfa.

use super::image::{Footprint, ImagePixel, cells, clipped_area, footprint};
use crate::geom::{Matrix, Point};
use crate::scene::ImageAlpha;

mod levels;

/// Recortes de huella contra celda como mucho por píxel; más allá, puntos.
const MAX_PIECES: usize = 4096;
/// Puntos por lado cuando un píxel cubre demasiadas celdas.
const POINTS: u32 = 8;

/// Área cubierta, alfa acumulado y color acumulado con su alfa.
#[derive(Default)]
struct Sum {
    covered: f64,
    alpha: f64,
    color: [f64; 3],
}

impl Sum {
    fn add(&mut self, rgb: &[u8], alpha: u8, weight: f64) {
        let alpha = weight * f64::from(alpha) / 255.0;
        self.covered += weight;
        self.alpha += alpha;
        for (sum, &v) in self.color.iter_mut().zip(rgb) {
            *sum += f64::from(v) * alpha;
        }
    }

    /// El color y la cobertura de un píxel que mide `area` en estas unidades.
    fn pixel(&self, area: f64) -> Option<ImagePixel> {
        if self.alpha <= 0.0 {
            return None;
        }
        Some(ImagePixel {
            color: self.color.map(|v| (v / self.alpha / 255.0) as f32),
            coverage: (self.alpha / area).clamp(0.0, 1.0) as f32,
        })
    }
}

/// Como `sample_pixel`, con el alfa de `mask` dentro de la cobertura.
pub(super) fn sample_masked(
    inv: &Matrix,
    bytes: &[u8],
    (width, height): (usize, usize),
    mask: &ImageAlpha,
    col: i32,
    row_abs: i32,
) -> Option<ImagePixel> {
    let print = footprint(inv, col, row_abs)?;
    let [min_u, max_u, min_y, max_y] = print.bounds;
    let (mw, mh) = (mask.width as usize, mask.height as usize);
    if mw == 0 || mh == 0 {
        return None;
    }
    let span = |(a, b): (usize, usize)| b - a + 1;
    let columns = span(cells(min_u, max_u, width)) + span(cells(min_u, max_u, mw));
    let rows = span(cells(min_y, max_y, height)) + span(cells(min_y, max_y, mh));
    if columns.saturating_mul(rows) > MAX_PIECES {
        // De un solo color, como una plantilla: un nivel promediado de la
        // máscara se integra entero.
        if (width, height) == (1, 1) {
            let mask = levels::level(mask, (max_u - min_u, max_y - min_y));
            return integrate(inv, &print, bytes, (1, 1), mask);
        }
        return sample_points(inv, bytes, (width, height), mask, (col, row_abs));
    }
    integrate(inv, &print, bytes, (width, height), mask)
}

/// Con la imagen derecha las piezas son rectángulos y basta multiplicar. Como
/// en `sample_pixel`, en un borde o en un empate al medio se recorta, para
/// que los bytes no cambien.
fn integrate(
    inv: &Matrix,
    print: &Footprint,
    bytes: &[u8],
    size: (usize, usize),
    mask: &ImageAlpha,
) -> Option<ImagePixel> {
    let straight = inv.b == 0.0 && inv.c == 0.0;
    let mut sum = accumulate(print, bytes, size, mask, straight);
    let tie = |v: f64| (v / sum.alpha - (v / sum.alpha).floor() - 0.5).abs() < 1e-6;
    if straight && (sum.covered < print.area * (1.0 - 1e-6) || sum.color.into_iter().any(tie)) {
        sum = accumulate(print, bytes, size, mask, false);
    }
    sum.pixel(print.area)
}

/// Suma exacta por áreas: cada pieza es un cruce de una celda de color con una
/// de la máscara.
fn accumulate(
    print: &Footprint,
    bytes: &[u8],
    (width, height): (usize, usize),
    mask: &ImageAlpha,
    straight: bool,
) -> Sum {
    let [min_u, max_u, min_y, max_y] = print.bounds;
    let (mw, mh) = (mask.width as usize, mask.height as usize);
    let (c0, c1) = cells(min_u, max_u, width);
    let (r0, r1) = cells(min_y, max_y, height);
    let edge = |i: usize, n: usize| i as f64 / n as f64;
    let mut sum = Sum::default();
    for r in r0..=r1 {
        let (top, bottom) = (edge(r, height), edge(r + 1, height));
        let (m0, m1) = cells(top.max(min_y), bottom.min(max_y), mh);
        for c in c0..=c1 {
            let (left, right) = (edge(c, width), edge(c + 1, width));
            let (n0, n1) = cells(left.max(min_u), right.min(max_u), mw);
            let Some(rgb) = bytes.get((r * width + c) * 3..).and_then(|b| b.get(..3)) else {
                continue;
            };
            for mr in m0..=m1 {
                for mc in n0..=n1 {
                    let piece = [
                        left.max(edge(mc, mw)),
                        right.min(edge(mc + 1, mw)),
                        top.max(edge(mr, mh)),
                        bottom.min(edge(mr + 1, mh)),
                    ];
                    if piece[0] >= piece[1] || piece[2] >= piece[3] {
                        continue;
                    }
                    let area = if straight {
                        let wide = max_u.min(piece[1]) - min_u.max(piece[0]);
                        let high = max_y.min(piece[3]) - min_y.max(piece[2]);
                        wide.max(0.0) * high.max(0.0)
                    } else {
                        clipped_area(&print.poly, piece)
                    };
                    if area > 0.0 {
                        sum.add(rgb, mask.data.get(mr * mw + mc).copied().unwrap_or(0), area);
                    }
                }
            }
        }
    }
    sum
}

/// Una rejilla de puntos sobre el píxel.
fn sample_points(
    inv: &Matrix,
    bytes: &[u8],
    (width, height): (usize, usize),
    mask: &ImageAlpha,
    (col, row_abs): (i32, i32),
) -> Option<ImagePixel> {
    let mut sum = Sum::default();
    let step = |i: u32| (f64::from(i) + 0.5) / f64::from(POINTS);
    for sy in 0..POINTS {
        for sx in 0..POINTS {
            let p = inv.apply(Point::new(
                f64::from(col) + step(sx),
                f64::from(row_abs) + step(sy),
            ));
            if !(0.0..1.0).contains(&p.x) || !(0.0..1.0).contains(&p.y) {
                continue;
            }
            let c = ((p.x * width as f64) as usize).min(width - 1);
            let r = (((1.0 - p.y) * height as f64) as usize).min(height - 1);
            let Some(rgb) = bytes.get((r * width + c) * 3..).and_then(|b| b.get(..3)) else {
                continue;
            };
            let alpha = (mask.at(p.x, p.y) * 255.0).round() as u8;
            sum.add(rgb, alpha, 1.0);
        }
    }
    sum.pixel(f64::from(POINTS * POINTS))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Multiplicar lados da las mismas sumas que recortar la huella, también
    /// con la imagen volteada y en los bordes.
    #[test]
    fn straight_pieces_add_up_like_clipped_ones() {
        let mask = ImageAlpha {
            width: 7,
            height: 5,
            interpolate: false,
            replaces_soft_mask: false,
            data: (0..35u8).map(|i| i.wrapping_mul(37)).collect(),
            levels: Default::default(),
        };
        let bytes: Vec<u8> = (0..48u8).map(|i| i.wrapping_mul(53)).collect();
        for d in [0.11, -0.11] {
            let inv = Matrix {
                a: 0.17,
                b: 0.0,
                c: 0.0,
                d,
                e: -0.03,
                f: if d < 0.0 { 1.02 } else { -0.02 },
            };
            for (col, row) in (0..8).flat_map(|c| (0..11).map(move |r| (c, r))) {
                let Some(print) = footprint(&inv, col, row) else {
                    continue;
                };
                let fast = accumulate(&print, &bytes, (4, 4), &mask, true);
                let exact = accumulate(&print, &bytes, (4, 4), &mask, false);
                let pairs = [(fast.covered, exact.covered), (fast.alpha, exact.alpha)]
                    .into_iter()
                    .chain(fast.color.into_iter().zip(exact.color));
                for (a, b) in pairs {
                    assert!((a - b).abs() < 1e-9, "píxel {col},{row}: {a} y {b}");
                }
            }
        }
    }
}
