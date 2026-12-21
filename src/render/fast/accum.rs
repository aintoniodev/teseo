//! Cobertura por acumulación de áreas con signo, para rellenos corrientes.
//!
//! Cada tramo deposita en una rejilla la parte de área que cubre en cada
//! píxel; la suma acumulada por fila da la cobertura. Es exacta para figuras
//! cuyos bordes no se cruzan dentro de un mismo píxel y cuesta unos
//! nanosegundos por píxel de borde, sin recorrer el interior. Una máscara de
//! bits por fila marca las celdas tocadas, de modo que los tramos llenos se
//! emiten de una vez. Lo que no cabe en la rejilla vuelve al rasterizador
//! exacto de `coverage.rs`.

use super::coverage::Coverage;
use super::flatten::{Line, Region};
use crate::scene::FillRule;

/// Tope de celdas de la rejilla (16 MB de `f32`).
const MAX_CELLS: usize = 1 << 22;

/// Por debajo de esto, un tramo se resuelve en el rasterizador exacto.
pub(super) const MIN_LINES: usize = 12;

/// Margen de ruido de la suma acumulada en `f32`: cerca de 0 o de 1 se ajusta.
const SNAP: f32 = 1.0e-4;

/// Rejilla reutilizable entre figuras.
#[derive(Default)]
pub(super) struct Accum {
    cells: Vec<f32>,
    touched: Vec<u64>,
    stride: usize,
    words: usize,
    height: usize,
}

impl Accum {
    #[inline]
    fn add(&mut self, row: usize, col: usize, value: f32) {
        self.cells[row * self.stride + col] += value;
        self.touched[row * self.words + (col >> 6)] |= 1u64 << (col & 63);
    }

    #[inline]
    fn mark_range(&mut self, row: usize, lo: usize, hi: usize) {
        for col in lo..hi {
            self.touched[row * self.words + (col >> 6)] |= 1u64 << (col & 63);
        }
    }

    /// Deposita un tramo, con coordenadas relativas a la esquina de la rejilla.
    fn line(&mut self, line: &Line, dx: f32, dy: f32) {
        if line.y0 == line.y1 {
            return;
        }
        let (dir, p0, p1) = if line.y0 < line.y1 {
            (
                1.0f32,
                (line.x0 - dx, line.y0 - dy),
                (line.x1 - dx, line.y1 - dy),
            )
        } else {
            (
                -1.0f32,
                (line.x1 - dx, line.y1 - dy),
                (line.x0 - dx, line.y0 - dy),
            )
        };
        let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
        let mut x = p0.0;
        let first = p0.1.max(0.0) as usize;
        let last = (p1.1.ceil() as usize).min(self.height);
        for row in first..last {
            let top = row as f32;
            let y_top = p0.1.max(top);
            let dyr = (top + 1.0).min(p1.1) - y_top;
            if dyr <= 0.0 {
                continue;
            }
            if row == first && p0.1 < 0.0 {
                x = p0.0 - p0.1 * dxdy;
            }
            let xn = x + dxdy * dyr;
            self.row_span(row, x, xn, dyr * dir);
            x = xn;
        }
    }

    /// Reparte el área de un trozo de tramo dentro de una fila.
    fn row_span(&mut self, row: usize, x: f32, xn: f32, d: f32) {
        let max_col = (self.stride - 2) as f32;
        let (a, b) = if x < xn { (x, xn) } else { (xn, x) };
        let a = a.clamp(0.0, max_col);
        let b = b.clamp(0.0, max_col);
        let a_floor = a.floor();
        let ai = a_floor as usize;
        let bi = b.ceil() as usize;
        if bi <= ai + 1 {
            let mid = 0.5 * (a + b) - a_floor;
            self.add(row, ai, d - d * mid);
            self.add(row, ai + 1, d * mid);
            return;
        }
        let s = 1.0 / (b - a);
        let af = a - a_floor;
        let a0 = 0.5 * s * (1.0 - af) * (1.0 - af);
        let bf = b - bi as f32 + 1.0;
        let am = 0.5 * s * bf * bf;
        self.add(row, ai, d * a0);
        if bi == ai + 2 {
            self.add(row, ai + 1, d * (1.0 - a0 - am));
        } else {
            let a1 = s * (1.5 - af);
            self.add(row, ai + 1, d * (a1 - a0));
            let base = row * self.stride;
            for col in ai + 2..bi - 1 {
                self.cells[base + col] += d * s;
            }
            self.mark_range(row, ai + 2, bi - 1);
            let a2 = a1 + (bi - ai - 3) as f32 * s;
            self.add(row, bi - 1, d * (1.0 - a2 - am));
        }
        self.add(row, bi, d * am);
    }

    /// Recorre las filas, emite la cobertura y deja la rejilla a cero.
    fn emit(&mut self, rule: FillRule, origin: (u32, u32), right: u32, out: &mut Coverage) {
        let (x0, y0) = origin;
        for row in 0..self.height {
            let y = y0 + row as u32;
            let base = row * self.stride;
            let mut sum = 0.0f32;
            let mut prev = 0usize;
            for w in 0..self.words {
                let mut bits = std::mem::take(&mut self.touched[row * self.words + w]);
                while bits != 0 {
                    let col = (w << 6) + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if x0 + col as u32 >= right {
                        self.cells[base + col] = 0.0;
                        continue;
                    }
                    if col > prev {
                        out.push_alpha_repeat(
                            y,
                            x0 + prev as u32,
                            (col - prev) as u32,
                            alpha(sum, rule),
                        );
                    }
                    sum += self.cells[base + col];
                    self.cells[base + col] = 0.0;
                    out.push_alpha(y, x0 + col as u32, alpha(sum, rule));
                    prev = col + 1;
                }
            }
            // Los tramos a la derecha de la región se descartaron: lo que quede
            // dentro llega hasta su borde.
            let tail = alpha(sum, rule);
            let start = x0 + prev as u32;
            if tail != 0 && right > start {
                out.push_alpha_repeat(y, start, right - start, tail);
            }
        }
    }
}

#[inline]
fn alpha(sum: f32, rule: FillRule) -> u16 {
    let t = sum.abs();
    let c = match rule {
        FillRule::NonZero => t.min(1.0),
        FillRule::EvenOdd => {
            let f = t - 2.0 * (t * 0.5).floor();
            if f > 1.0 { 2.0 - f } else { f }
        }
    };
    if c >= 1.0 - SNAP {
        super::coverage::FULL_ALPHA
    } else if c <= SNAP {
        0
    } else {
        (c * f32::from(super::coverage::FULL_ALPHA) + 0.5) as u16
    }
}

impl Accum {
    /// Rellena `lines` (relativas a `region`). Devuelve `false` si la figura no
    /// cabe en la rejilla y debe ir al rasterizador exacto.
    pub(super) fn fill(
        &mut self,
        lines: &[Line],
        rule: FillRule,
        region: &Region,
        out: &mut Coverage,
    ) -> bool {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for l in lines {
            min_x = min_x.min(l.x0.min(l.x1));
            max_x = max_x.max(l.x0.max(l.x1));
            min_y = min_y.min(l.y0.min(l.y1));
            max_y = max_y.max(l.y0.max(l.y1));
        }
        let (w, h) = (region.width() as f32, region.height() as f32);
        let x0 = min_x.floor().clamp(0.0, w);
        let y0 = min_y.floor().clamp(0.0, h);
        let x1 = max_x.ceil().clamp(0.0, w);
        let y1 = max_y.ceil().clamp(0.0, h);
        if !(x1 > x0 && y1 > y0) {
            return true;
        }
        self.stride = (x1 - x0) as usize + 2;
        self.words = self.stride.div_ceil(64);
        self.height = (y1 - y0) as usize;
        if self.stride * self.height > MAX_CELLS {
            return false;
        }
        let n = self.stride * self.height;
        self.cells.resize(self.cells.len().max(n), 0.0);
        self.touched
            .resize(self.touched.len().max(self.words * self.height), 0);
        for l in lines {
            self.line(l, x0, y0);
        }
        self.emit(rule, (x0 as u32, y0 as u32), region.width() as u32, out);
        true
    }
}
