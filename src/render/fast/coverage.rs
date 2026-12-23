//! Cobertura exacta por píxel del camino rápido.
//!
//! El relleno acumula el área real de la figura dentro de cada píxel. Las
//! filas con pocos bordes se resuelven por franjas exactas con los cortes de
//! cada arista; las filas densas parten la fila en franjas horizontales y
//! acumulan el área con signo de los bordes que delimitan cada intervalo.

use super::flatten::clip_line_raw;
pub use super::flatten::{Line, Region};
use crate::geom::Matrix;
use crate::scene::{FillRule, PathRef};
mod open;
#[cfg(test)]
mod open_tests;
mod sublines;

/// Cobertura total de un píxel.
pub const FULL_ALPHA: u16 = 65_535;

/// Tramo de cobertura de una fila: lleno o con una cobertura por píxel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Fila relativa al origen de la región.
    pub y: u32,
    /// Columna relativa al origen de la región.
    pub x: u32,
    /// Número de píxeles del tramo.
    pub len: u32,
    /// Índice en `Coverage::alphas`, o `Span::FULL` si el tramo está lleno.
    pub alpha: u32,
}

impl Span {
    /// Marca de tramo lleno.
    pub const FULL: u32 = u32::MAX;

    /// Indica si todos los píxeles del tramo están llenos.
    #[inline]
    pub fn is_full(&self) -> bool {
        self.alpha == Self::FULL
    }
}

/// Cobertura dispersa: por fila, tramos llenos o tramos con una cobertura por
/// píxel. Los tramos están ordenados por `y` y después por `x`.
#[derive(Debug, Clone, Default)]
pub struct Coverage {
    /// Tramos en orden de fila y columna.
    pub spans: Vec<Span>,
    /// Coberturas por píxel de los tramos que no están llenos.
    pub alphas: Vec<u16>,
}

impl Coverage {
    pub fn new() -> Self {
        Self::default()
    }

    /// Vacía la cobertura sin liberar la memoria reservada.
    #[inline]
    pub fn clear(&mut self) {
        self.spans.clear();
        self.alphas.clear();
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Posición actual, para deshacer lo emitido después con `rewind`.
    pub(super) fn mark(&self) -> (usize, usize) {
        (self.spans.len(), self.alphas.len())
    }

    /// Descarta lo emitido desde `mark`.
    pub(super) fn rewind(&mut self, mark: (usize, usize)) {
        self.spans.truncate(mark.0);
        self.alphas.truncate(mark.1);
    }

    /// Añade al final la cobertura `other` con sus filas desplazadas `dy`.
    pub(super) fn append_shifted(&mut self, other: &Coverage, dy: u32) {
        let offset = self.alphas.len() as u32;
        for span in &other.spans {
            self.spans.push(Span {
                y: span.y + dy,
                x: span.x,
                len: span.len,
                alpha: if span.is_full() {
                    Span::FULL
                } else {
                    span.alpha + offset
                },
            });
        }
        self.alphas.extend_from_slice(&other.alphas);
    }

    /// Tramos en orden de fila y columna.
    #[inline]
    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    /// Coberturas por píxel de los tramos que no están llenos.
    #[inline]
    pub fn alphas(&self) -> &[u16] {
        &self.alphas
    }

    /// Recorre la cobertura por filas.
    #[inline]
    pub fn rows(&self) -> Rows<'_> {
        Rows {
            spans: &self.spans,
            pos: 0,
        }
    }

    /// Cobertura de un desplazamiento dentro de un tramo.
    #[inline]
    pub fn alpha_of(&self, span: &Span, offset: u32) -> u16 {
        if span.is_full() {
            FULL_ALPHA
        } else {
            self.alphas[(span.alpha + offset) as usize]
        }
    }

    #[inline]
    pub(super) fn push_full(&mut self, y: u32, x: u32, len: u32) {
        if len == 0 {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.y == y
            && last.alpha == Span::FULL
            && last.x + last.len == x
        {
            last.len += len;
            return;
        }
        self.spans.push(Span {
            y,
            x,
            len,
            alpha: Span::FULL,
        });
    }

    #[inline]
    pub(super) fn push_alpha(&mut self, y: u32, x: u32, alpha: u16) {
        if alpha == 0 {
            return;
        }
        if alpha == FULL_ALPHA {
            self.push_full(y, x, 1);
            return;
        }
        let can_extend = match self.spans.last() {
            Some(last) => {
                last.y == y
                    && last.alpha != Span::FULL
                    && last.x + last.len == x
                    && (last.alpha + last.len) as usize == self.alphas.len()
            }
            None => false,
        };
        if can_extend {
            self.alphas.push(alpha);
            if let Some(last) = self.spans.last_mut() {
                last.len += 1;
            }
            return;
        }
        let offset = self.alphas.len() as u32;
        self.alphas.push(alpha);
        self.spans.push(Span {
            y,
            x,
            len: 1,
            alpha: offset,
        });
    }

    #[inline]
    pub(super) fn push_alpha_repeat(&mut self, y: u32, x: u32, len: u32, alpha: u16) {
        if len == 0 || alpha == 0 {
            return;
        }
        if alpha == FULL_ALPHA {
            self.push_full(y, x, len);
            return;
        }
        let can_extend = match self.spans.last() {
            Some(last) => {
                last.y == y
                    && last.alpha != Span::FULL
                    && last.x + last.len == x
                    && (last.alpha + last.len) as usize == self.alphas.len()
            }
            None => false,
        };
        if can_extend {
            self.alphas.resize(self.alphas.len() + len as usize, alpha);
            if let Some(last) = self.spans.last_mut() {
                last.len += len;
            }
            return;
        }
        let offset = self.alphas.len() as u32;
        self.alphas.resize(self.alphas.len() + len as usize, alpha);
        self.spans.push(Span {
            y,
            x,
            len,
            alpha: offset,
        });
    }

    #[inline]
    fn push_dense_row(&mut self, y: u32, x_start: u32, cells: &[f64]) {
        let n = cells.len();
        let mut i = 0usize;
        while i < n {
            let value = cells[i];
            if value <= 0.0 {
                i += 1;
                continue;
            }
            let alpha = quantize(value);
            if alpha == 0 {
                i += 1;
                continue;
            }
            let col = x_start + i as u32;
            if alpha == FULL_ALPHA {
                let start = i;
                i += 1;
                while i < n && cells[i] > 0.0 && quantize(cells[i]) == FULL_ALPHA {
                    i += 1;
                }
                self.spans.push(Span {
                    y,
                    x: col,
                    len: (i - start) as u32,
                    alpha: Span::FULL,
                });
                continue;
            }
            let offset = self.alphas.len() as u32;
            let start = i;
            self.alphas.push(alpha);
            i += 1;
            while i < n && cells[i] > 0.0 {
                let next = quantize(cells[i]);
                if next == 0 || next == FULL_ALPHA {
                    break;
                }
                self.alphas.push(next);
                i += 1;
            }
            self.spans.push(Span {
                y,
                x: col,
                len: (i - start) as u32,
                alpha: offset,
            });
        }
    }
}

/// Fila de cobertura.
#[derive(Debug, Clone, Copy)]
pub struct Row<'a> {
    pub y: u32,
    pub spans: &'a [Span],
}

/// Iterador de filas de cobertura.
#[derive(Debug, Clone)]
pub struct Rows<'a> {
    spans: &'a [Span],
    pos: usize,
}

impl<'a> Iterator for Rows<'a> {
    type Item = Row<'a>;

    fn next(&mut self) -> Option<Row<'a>> {
        if self.pos >= self.spans.len() {
            return None;
        }
        let y = self.spans[self.pos].y;
        let start = self.pos;
        while self.pos < self.spans.len() && self.spans[self.pos].y == y {
            self.pos += 1;
        }
        Some(Row {
            y,
            spans: &self.spans[start..self.pos],
        })
    }
}

#[inline]
fn insertion_sort(values: &mut [f64]) {
    for i in 1..values.len() {
        let v = values[i];
        let mut j = i;
        while j > 0 && values[j - 1] > v {
            values[j] = values[j - 1];
            j -= 1;
        }
        values[j] = v;
    }
}

fn clip_poly_y(src: &[(f64, f64)], top: f64, bottom: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::with_capacity(src.len() + 2);
    for i in 0..src.len() {
        let a = src[i];
        let b = src[(i + 1) % src.len()];
        let ia = a.1 >= top;
        let ib = b.1 >= top;
        if ia {
            out.push(a);
        }
        if ia != ib {
            let t = (top - a.1) / (b.1 - a.1);
            out.push((a.0 + (b.0 - a.0) * t, top));
        }
    }
    let src = std::mem::take(&mut out);
    for i in 0..src.len() {
        let a = src[i];
        let b = src[(i + 1) % src.len()];
        let ia = a.1 <= bottom;
        let ib = b.1 <= bottom;
        if ia {
            out.push(a);
        }
        if ia != ib {
            let t = (bottom - a.1) / (b.1 - a.1);
            out.push((a.0 + (b.0 - a.0) * t, bottom));
        }
    }
    out
}

fn clip_poly_cell_area(src: &[(f64, f64)], left: f64, right: f64) -> f64 {
    if src.len() < 3 {
        return 0.0;
    }
    let mut a = Vec::with_capacity(src.len() + 2);
    let mut b = Vec::with_capacity(src.len() + 2);
    for &p in src {
        a.push(p);
    }
    let mut clipped = true;
    for (bound, keep) in [(left, true), (right, false)] {
        b.clear();
        for i in 0..a.len() {
            let p = a[i];
            let q = a[(i + 1) % a.len()];
            let ip = if keep { p.0 >= bound } else { p.0 <= bound };
            let iq = if keep { q.0 >= bound } else { q.0 <= bound };
            if ip {
                b.push(p);
            }
            if ip != iq {
                let t = (bound - p.0) / (q.0 - p.0);
                b.push((bound, p.1 + (q.1 - p.1) * t));
            }
        }
        std::mem::swap(&mut a, &mut b);
        if a.len() < 3 {
            clipped = false;
            break;
        }
    }
    if !clipped {
        return 0.0;
    }
    let mut area = 0.0;
    for i in 0..a.len() {
        let p = a[i];
        let q = a[(i + 1) % a.len()];
        area += p.0 * q.1 - q.0 * p.1;
    }
    (area * 0.5).abs()
}

fn apply_thin_polys(
    polys: &[ThinPoly],
    selected: &[bool],
    row: u32,
    cells: &mut [f64],
    offset: usize,
) {
    let top = row as f64;
    let bottom = top + 1.0;
    let limit = (offset + cells.len()) as i64;
    for (idx, poly) in polys.iter().enumerate() {
        if !selected.get(idx).copied().unwrap_or(false) {
            continue;
        }
        if poly.ymax <= top || poly.ymin >= bottom {
            continue;
        }
        let clipped = clip_poly_y(&poly.verts, top, bottom);
        if clipped.len() < 3 {
            continue;
        }
        let mut xmin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        for &(x, _) in &clipped {
            xmin = xmin.min(x);
            xmax = xmax.max(x);
        }
        let c0 = (xmin.floor() as i64).max(offset as i64);
        let c1 = (xmax.ceil() as i64).min(limit);
        for col in c0..c1 {
            let p = clip_poly_cell_area(&clipped, col as f64, col as f64 + 1.0);
            if p <= 0.0 {
                continue;
            }
            let cell = &mut cells[col as usize - offset];
            let b = cell.clamp(0.0, 1.0);
            *cell = (b + p * (1.0 - b)).clamp(0.0, 1.0);
        }
    }
}

#[inline]
fn quantize(coverage: f64) -> u16 {
    let c = coverage.clamp(0.0, 1.0);
    (c * f64::from(FULL_ALPHA) + 0.5) as u16
}

#[inline]
fn rule_inside(rule: FillRule, winding: i32) -> bool {
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => winding & 1 != 0,
    }
}

/// Rasterizador con memoria reutilizable entre figuras.
#[derive(Default)]
pub struct Rasterizer {
    work: Work,
    pub(super) accum: super::accum::Accum,
    /// Cobertura de una franja de filas resuelta por el rasterizador exacto.
    strip: Coverage,
}

impl Rasterizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rellena un conjunto de tramos cerrados en coordenadas relativas a la
    /// región.
    pub fn fill(&mut self, lines: &[Line], rule: FillRule, region: &Region, out: &mut Coverage) {
        out.clear();
        if region.is_empty() {
            return;
        }
        let width = region.width();
        let height = region.height();
        if lines.is_empty() {
            return;
        }
        if let Some((x0, y0, x1, y1)) = detect_axis_rect(lines) {
            fill_rect(x0, y0, x1, y1, width as u32, height as u32, out);
            return;
        }
        self.work
            .set_edges(lines, f64::from(width), f64::from(height));
        self.work
            .rasterize(lines, rule, width as usize, height as usize, out);
    }

    /// Como `fill` con la regla de giro no nulo, para el contorno del trazo de
    /// `path`. Si el trazado es corto y pequeño, sus filas densas van por
    /// sublíneas (`sublines::applies`).
    pub fn fill_stroke(
        &mut self,
        path: PathRef<'_>,
        to_device: &Matrix,
        lines: &[Line],
        region: &Region,
        out: &mut Coverage,
    ) {
        self.work.stroke = sublines::applies(path, to_device);
        self.fill(lines, FillRule::NonZero, region, out);
        self.work.stroke = false;
    }

    /// Como `fill`, pero las figuras con bastantes tramos van por la
    /// acumulación de áreas (`accum.rs`), mucho más barata. Solo para rellenos.
    pub fn fill_shape(
        &mut self,
        lines: &[Line],
        rule: FillRule,
        region: &Region,
        out: &mut Coverage,
    ) {
        if lines.len() >= super::accum::MIN_LINES
            && !region.is_empty()
            && detect_axis_rect(lines).is_none()
        {
            out.clear();
            let mut accum = std::mem::take(&mut self.accum);
            let (width, work, strip) = (region.width(), &mut self.work, &mut self.strip);
            let done = accum.fill(lines, rule, region, out, &mut |ls, rule, r0, r1, out| {
                let height = (r1 - r0) as usize;
                work.set_edges(ls, f64::from(width), height as f64);
                strip.clear();
                work.rasterize(ls, rule, width as usize, height, strip);
                out.append_shifted(strip, r0);
            });
            self.accum = accum;
            if done {
                return;
            }
        }
        self.fill(lines, rule, region, out);
    }
}

/// Detecta un único rectángulo alineado con los ejes formado por cuatro
/// tramos.
fn detect_axis_rect(lines: &[Line]) -> Option<(f64, f64, f64, f64)> {
    if lines.len() != 4 {
        return None;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for line in lines {
        let pts = [
            (f64::from(line.x0), f64::from(line.y0)),
            (f64::from(line.x1), f64::from(line.y1)),
        ];
        for &(x, y) in &pts {
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        let horizontal = line.y0 == line.y1 && line.x0 != line.x1;
        let vertical = line.x0 == line.x1 && line.y0 != line.y1;
        if !horizontal && !vertical {
            return None;
        }
    }
    if !(min_x < max_x && min_y < max_y) {
        return None;
    }
    let mut horizontal_count = 0;
    let mut vertical_count = 0;
    let mut has_top = false;
    let mut has_bottom = false;
    let mut has_left = false;
    let mut has_right = false;
    for line in lines {
        let (x0, y0) = (f64::from(line.x0), f64::from(line.y0));
        let (x1, y1) = (f64::from(line.x1), f64::from(line.y1));
        if y0 == y1 {
            if y0 != min_y && y0 != max_y {
                return None;
            }
            if x0.min(x1) != min_x || x0.max(x1) != max_x {
                return None;
            }
            horizontal_count += 1;
            if y0 == min_y {
                has_top = true;
            } else {
                has_bottom = true;
            }
        } else if x0 == x1 {
            if x0 != min_x && x0 != max_x {
                return None;
            }
            if y0.min(y1) != min_y || y0.max(y1) != max_y {
                return None;
            }
            vertical_count += 1;
            if x0 == min_x {
                has_left = true;
            } else {
                has_right = true;
            }
        } else {
            return None;
        }
    }
    if horizontal_count == 2
        && vertical_count == 2
        && has_top
        && has_bottom
        && has_left
        && has_right
    {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

/// Relleno exacto de un rectángulo alineado con los ejes.
fn fill_rect(x0: f64, y0: f64, x1: f64, y1: f64, width: u32, height: u32, out: &mut Coverage) {
    let w = f64::from(width);
    let h = f64::from(height);
    let x0 = x0.max(0.0);
    let y0 = y0.max(0.0);
    let x1 = x1.min(w);
    let y1 = y1.min(h);
    if !(x1 > x0 && y1 > y0) {
        return;
    }
    let c_start = (x0.floor() as i64).clamp(0, i64::from(width));
    let c_end = (x1.ceil() as i64).clamp(0, i64::from(width));
    let r_start = (y0.floor() as i64).clamp(0, i64::from(height));
    let r_end = (y1.ceil() as i64).clamp(0, i64::from(height));
    if c_end <= c_start || r_end <= r_start {
        return;
    }
    let multi_col = c_end - c_start >= 2;
    let first_full = if multi_col && x0 > c_start as f64 {
        c_start + 1
    } else {
        c_start
    };
    let last_full = if multi_col && x1 < c_end as f64 {
        c_end - 1
    } else {
        c_end
    };
    let left_fx = if multi_col && first_full > c_start {
        (c_start + 1) as f64 - x0
    } else {
        0.0
    };
    let right_fx = if multi_col && last_full < c_end {
        x1 - (c_end - 1) as f64
    } else {
        0.0
    };
    let single_fx = if multi_col { 0.0 } else { x1 - x0 };

    for row in r_start..r_end {
        let y = row as u32;
        let top = row as f64;
        let fy = y1.min(top + 1.0) - y0.max(top);
        if fy <= 0.0 {
            continue;
        }
        if !multi_col {
            let alpha = quantize(single_fx * fy);
            out.push_alpha(y, c_start as u32, alpha);
            continue;
        }
        if first_full > c_start {
            let alpha = quantize(left_fx * fy);
            out.push_alpha(y, c_start as u32, alpha);
        }
        let full_len = (last_full - first_full).max(0) as u32;
        if full_len > 0 {
            if fy >= 1.0 {
                out.push_full(y, first_full as u32, full_len);
            } else {
                let alpha = quantize(fy);
                out.push_alpha_repeat(y, first_full as u32, full_len, alpha);
            }
        }
        if last_full < c_end {
            let alpha = quantize(right_fx * fy);
            out.push_alpha(y, (c_end - 1) as u32, alpha);
        }
    }
}

#[derive(Debug, Clone, Default)]
struct ThinPoly {
    verts: Vec<(f64, f64)>,
    xmin: f64,
    xmax: f64,
    ymin: f64,
    ymax: f64,
    /// Sentido de enrollado interior en nonzero: +1 o -1.
    orient: i32,
}

#[derive(Debug, Clone, Copy)]
struct Edge {
    y0: f64,
    y1: f64,
    x0: f64,
    slope: f64,
    dir: i32,
    row0: u32,
    row1: u32,
    line: u32,
}

impl Edge {
    #[inline]
    fn x_at(&self, y: f64) -> f64 {
        self.x0 + (y - self.y0) * self.slope
    }
}

#[derive(Debug, Clone, Copy)]
struct RowEdge {
    ya: f64,
    yb: f64,
    xa: f64,
    slope: f64,
    xmin: f64,
    xmax: f64,
    dir: i32,
    line: u32,
}

impl RowEdge {
    #[inline]
    fn x_at(&self, y: f64) -> f64 {
        self.xa + (y - self.ya) * self.slope
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct StripLine {
    x_mid: f64,
    x0: f64,
    x1: f64,
    dir: i32,
}

#[derive(Debug, Clone, Copy, Default)]
struct SmallEvent {
    col: u32,
    delta: f64,
    point: f64,
}

/// Arista activa de una fila, guardada en coordenadas de la fila.
#[derive(Debug, Clone, Copy)]
struct ActiveEdge {
    x_row: f64,
    slope: f64,
    ya: f64,
    yb_rem: f64,
    dir: i32,
    id: u32,
    line: u32,
}

impl ActiveEdge {
    #[inline]
    fn yb(&self) -> f64 {
        self.yb_rem.min(1.0)
    }

    #[inline]
    fn dir(&self) -> i32 {
        self.dir
    }

    #[inline]
    fn x(&self, y: f64) -> f64 {
        self.x_row + y * self.slope
    }
}

/// Segmento ya ordenado por su posición media, con las x en los extremos de
/// la franja. La clave de orden ocupa los 27 bits bajos y el bit alto guarda
/// la dirección.
#[derive(Debug, Clone, Copy, Default)]
struct DenseLine {
    x0: f32,
    x1: f32,
    key_dir: u32,
}

const DIR_BIT: u32 = 1 << 31;

#[derive(Debug, Clone, Copy, Default)]
struct DenseInput {
    x: f32,
    slope: f32,
    ya: f32,
    yb: f32,
    dir: i32,
}

impl DenseLine {
    #[inline]
    fn new(x0: f64, x1: f64, dir: i32, scale: f64, _width: f64) -> Self {
        let mid = 0.5 * (x0 + x1);
        let key = ((mid * scale) as u32) & !DIR_BIT;
        Self {
            x0: x0 as f32,
            x1: x1 as f32,
            key_dir: key | if dir > 0 { DIR_BIT } else { 0 },
        }
    }

    #[inline]
    fn new_f32(x0: f32, x1: f32, dir: i32, scale: f32) -> Self {
        let mid = 0.5 * (x0 + x1);
        let key = ((mid * scale) as u32) & !DIR_BIT;
        Self {
            x0,
            x1,
            key_dir: key | if dir > 0 { DIR_BIT } else { 0 },
        }
    }

    #[inline]
    fn dir(&self) -> i32 {
        if self.key_dir & DIR_BIT != 0 { 1 } else { -1 }
    }
}

/// Presupuesto de pares arista-franja para cortar por todos los extremos.
const MODERATE_INCIDENCES: usize = 8192;
const CUT_MAX_ACTIVE: usize = 4096;
const CUT_MAX_BREAKS: usize = 1024;
const CUT_BUDGET: usize = 600_000;
const FALLBACK_STRIPS: usize = 16;
const FINE_FALLBACK_STRIPS: usize = 128;
const TINY_FALLBACK_STRIPS: usize = 128;
const TINY_EDGE_SPAN: f64 = 1.0 / 32.0;
const TINY_ACTIVE_MIN: usize = 64;
const RADIX_BITS: u32 = 12;
const RADIX_BUCKETS: usize = 1 << RADIX_BITS;
const RADIX_PASSES: u32 = 2;
const KEY_SCALE: f64 = ((1u64 << (RADIX_BITS * RADIX_PASSES)) - 1) as f64;

#[derive(Default)]
struct Work {
    /// El contorno es de un trazo: sus filas densas van por sublíneas.
    stroke: bool,
    sublines: sublines::Sublines,
    /// Alturas donde cambia el giro de una fila densa.
    events: Vec<(f64, i32)>,
    edges: Vec<Edge>,
    active: Vec<ActiveEdge>,
    pos: Vec<u32>,
    start_counts: Vec<u32>,
    end_counts: Vec<u32>,
    start_offsets: Vec<u32>,
    end_offsets: Vec<u32>,
    start_cursor: Vec<u32>,
    end_cursor: Vec<u32>,
    start_order: Vec<u32>,
    end_order: Vec<u32>,
    row_diff: Vec<i32>,
    row_offsets: Vec<u32>,
    row_cursor: Vec<u32>,
    row_entries: Vec<u32>,
    row_edges: Vec<RowEdge>,
    dense_active: Vec<ActiveEdge>,
    fast_lines: Vec<StripLine>,
    slab_breaks: Vec<f64>,
    small_events: Vec<SmallEvent>,
    cells: Vec<f64>,
    slab_stack: Vec<(f64, f64, u8)>,
    start_masks: Vec<u64>,
    end_masks: Vec<u64>,
    diff_a: Vec<f64>,
    diff_b: Vec<f64>,
    dense_lines: Vec<DenseLine>,
    dense_tmp: Vec<DenseLine>,
    dense_edges: Vec<u32>,
    dense_inputs: Vec<DenseInput>,
    thin_polys: Vec<ThinPoly>,
    line_poly: Vec<u32>,
    line_orient: Vec<i32>,
    thin_ready: bool,
    buckets: Vec<Vec<DenseLine>>,
}

impl Work {
    fn set_edges(&mut self, lines: &[Line], width: f64, height: f64) {
        self.edges.clear();
        self.thin_polys.clear();
        self.line_poly.clear();
        self.line_orient.clear();
        self.thin_ready = false;
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        for (index, line) in lines.iter().enumerate() {
            let x0 = f64::from(line.x0);
            let y0 = f64::from(line.y0);
            let x1 = f64::from(line.x1);
            let y1 = f64::from(line.y1);
            if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
                continue;
            }
            let line_id = index as u32;
            if x0 >= 0.0
                && y0 >= 0.0
                && x1 >= 0.0
                && y1 >= 0.0
                && x0 <= width
                && x1 <= width
                && y0 <= height
                && y1 <= height
            {
                push_edge(&mut self.edges, x0, y0, x1, y1, height, line_id);
            } else {
                let edges = &mut self.edges;
                clip_line_raw(x0, y0, x1, y1, 0.0, 0.0, width, height, |ax, ay, bx, by| {
                    push_edge(edges, ax, ay, bx, by, height, line_id);
                });
            }
        }
    }

    /// Detecta, solo cuando hace falta, los contornos cerrados finos (alto
    /// menor o igual que una fila) y anota su polígono por arista de origen.
    fn ensure_thin_polys(&mut self, lines: &[Line]) {
        if self.thin_ready {
            return;
        }
        self.thin_ready = true;
        self.thin_polys.clear();
        self.line_poly.clear();
        self.line_poly.resize(lines.len(), u32::MAX);
        self.line_orient.clear();
        self.line_orient.resize(lines.len(), 0);
        let mut i = 0usize;
        while i < lines.len() {
            let first = lines[i];
            let (sx, sy) = (first.x0, first.y0);
            let (mut cx, mut cy) = (first.x1, first.y1);
            let mut j = i + 1;
            let mut closed = false;
            while j < lines.len() && lines[j].x0 == cx && lines[j].y0 == cy {
                cx = lines[j].x1;
                cy = lines[j].y1;
                j += 1;
                if cx == sx && cy == sy {
                    closed = true;
                    break;
                }
            }
            if j > i + 1 {
                self.push_thin_poly(&lines[i..j], i, closed);
                i = j;
            } else {
                i += 1;
            }
        }
    }

    fn push_thin_poly(&mut self, run: &[Line], start: usize, closed: bool) {
        let mut poly = ThinPoly::default();
        let mut xmin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymin = f64::INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut area = 0.0;
        for (k, line) in run.iter().enumerate() {
            let (x, y) = (f64::from(line.x0), f64::from(line.y0));
            if !(x.is_finite() && y.is_finite()) {
                return;
            }
            let (nx, ny) = if k + 1 < run.len() {
                let next = run[k + 1];
                (f64::from(next.x0), f64::from(next.y0))
            } else {
                (f64::from(run[0].x0), f64::from(run[0].y0))
            };
            area += x * ny - nx * y;
            poly.verts.push((x, y));
            xmin = xmin.min(x);
            xmax = xmax.max(x);
            ymin = ymin.min(y);
            ymax = ymax.max(y);
        }
        if area == 0.0 {
            return;
        }
        // El área positiva en y hacia abajo corresponde a enrollado -1.
        let orient = if area > 0.0 { -1 } else { 1 };
        for slot in &mut self.line_orient[start..start + run.len()] {
            *slot = orient;
        }
        if !closed || run.len() < 3 || ymax - ymin > 1.0 || xmax <= xmin {
            return;
        }
        poly.xmin = xmin;
        poly.xmax = xmax;
        poly.ymin = ymin;
        poly.ymax = ymax;
        poly.orient = orient;
        let id = self.thin_polys.len() as u32;
        self.thin_polys.push(poly);
        for slot in &mut self.line_poly[start..start + run.len()] {
            *slot = id;
        }
    }

    /// Elige las figuras finas de la fila que se pueden apartar del muestreo
    /// por franjas sin cambiar el resultado: solo en nonzero, todas con el
    /// mismo enrollado y sin tinta no fina de sentido contrario que las cruce
    /// o las envuelva.
    fn select_thin_polys(
        &self,
        active: &[ActiveEdge],
        row: u32,
        rule: FillRule,
        selected: &mut Vec<bool>,
    ) {
        selected.clear();
        if rule != FillRule::NonZero || self.thin_polys.is_empty() {
            return;
        }
        selected.resize(self.thin_polys.len(), false);
        let mut orient = 0i32;
        for edge in active {
            let poly = self.line_poly[edge.line as usize];
            if poly != u32::MAX {
                orient = self.thin_polys[poly as usize].orient;
                break;
            }
        }
        if orient == 0 {
            return;
        }
        for (idx, poly) in self.thin_polys.iter().enumerate() {
            if poly.orient == orient && self.thin_poly_is_safe(active, poly, orient, row) {
                selected[idx] = true;
            }
        }
    }

    fn thin_poly_is_safe(
        &self,
        active: &[ActiveEdge],
        poly: &ThinPoly,
        orient: i32,
        row: u32,
    ) -> bool {
        let top = row as f64;
        let bottom = top + 1.0;
        let y_lo = poly.ymin.max(top + 1e-9);
        let y_hi = poly.ymax.min(bottom - 1e-9);
        if y_hi <= y_lo {
            return false;
        }
        let y = 0.5 * (y_lo + y_hi) - top;
        let cx = 0.5 * (poly.xmin + poly.xmax);
        let mut winding = 0i32;
        for edge in active {
            let p = self.line_poly[edge.line as usize];
            let candidate = p != u32::MAX && self.thin_polys[p as usize].orient == orient;
            if candidate {
                continue;
            }
            let shape_orient = self.line_orient[edge.line as usize];
            if shape_orient != 0 && shape_orient != orient {
                let xa = edge.x(edge.ya);
                let xb = edge.x(edge.yb());
                if xa.max(xb) > poly.xmin && xa.min(xb) < poly.xmax {
                    return false;
                }
            }
            if y < edge.ya || y > edge.yb() {
                continue;
            }
            if edge.x(y) <= cx {
                winding += edge.dir();
            }
        }
        winding == 0 || winding.signum() == orient
    }

    fn rasterize(
        &mut self,
        lines: &[Line],
        rule: FillRule,
        width: usize,
        height: usize,
        out: &mut Coverage,
    ) {
        if self.edges.is_empty() || width == 0 || height == 0 {
            return;
        }
        let mut min_row = self.edges[0].row0;
        let mut max_row = self.edges[0].row1;
        for edge in &self.edges[1..] {
            min_row = min_row.min(edge.row0);
            max_row = max_row.max(edge.row1);
        }
        if self.edges.len() <= 12 {
            for row in min_row..=max_row {
                let row_f = row as f64;
                self.row_edges.clear();
                for edge in &self.edges {
                    if row < edge.row0 || row > edge.row1 {
                        continue;
                    }
                    push_row_edge(&mut self.row_edges, edge, row_f);
                }
                if !self.row_edges.is_empty() {
                    self.process_row_small(row, rule, width as i64, out);
                }
            }
            return;
        }
        let incidences: usize = self
            .edges
            .iter()
            .map(|e| (e.row1 - e.row0 + 1) as usize)
            .sum();
        if incidences <= MODERATE_INCIDENCES {
            self.rasterize_entries(lines, rule, width, min_row, max_row, out);
            return;
        }
        let row_count = (max_row - min_row + 1) as usize;
        self.start_counts.clear();
        self.start_counts.resize(row_count + 1, 0);
        self.end_counts.clear();
        self.end_counts.resize(row_count + 1, 0);
        for edge in &self.edges {
            let s = (edge.row0 - min_row) as usize;
            let e = (edge.row1 + 1 - min_row) as usize;
            self.start_counts[s] += 1;
            self.end_counts[e] += 1;
        }
        prefix_counts(
            &self.start_counts,
            &mut self.start_offsets,
            &mut self.start_cursor,
        );
        prefix_counts(
            &self.end_counts,
            &mut self.end_offsets,
            &mut self.end_cursor,
        );
        let total = self.edges.len();
        self.start_order.clear();
        self.start_order.resize(total, 0);
        self.end_order.clear();
        self.end_order.resize(total, 0);
        for (idx, edge) in self.edges.iter().enumerate() {
            let s = (edge.row0 - min_row) as usize;
            let slot = self.start_cursor[s] as usize;
            self.start_order[slot] = idx as u32;
            self.start_cursor[s] += 1;
            let e = (edge.row1 + 1 - min_row) as usize;
            let slot = self.end_cursor[e] as usize;
            self.end_order[slot] = idx as u32;
            self.end_cursor[e] += 1;
        }
        self.pos.clear();
        self.pos.resize(total, u32::MAX);
        let mut active = std::mem::take(&mut self.active);
        active.clear();
        for r in 0..row_count {
            let row = min_row + r as u32;
            let end_begin = self.end_offsets[r] as usize;
            let end_end = self.end_offsets[r + 1] as usize;
            for k in end_begin..end_end {
                let idx = self.end_order[k] as usize;
                let p = self.pos[idx];
                if p != u32::MAX {
                    let last = active.len() - 1;
                    if p as usize != last {
                        let moved = active[last];
                        active[p as usize] = moved;
                        self.pos[moved.id as usize] = p;
                    }
                    active.pop();
                    self.pos[idx] = u32::MAX;
                }
            }
            let start_begin = self.start_offsets[r] as usize;
            let start_end = self.start_offsets[r + 1] as usize;
            let row_f = row as f64;
            for k in start_begin..start_end {
                let idx = self.start_order[k] as usize;
                let edge = &self.edges[idx];
                let ya = (edge.y0 - row_f).clamp(0.0, 1.0);
                let yb_rem = edge.y1 - row_f;
                if yb_rem <= 0.0 {
                    continue;
                }
                self.pos[idx] = active.len() as u32;
                active.push(ActiveEdge {
                    x_row: edge.x_at(row_f),
                    slope: edge.slope,
                    ya,
                    yb_rem,
                    dir: edge.dir,
                    id: idx as u32,
                    line: edge.line,
                });
            }
            if !active.is_empty() {
                if active.len() <= 64 || self.stroke {
                    self.row_edges.clear();
                    for edge in &active {
                        let ya = edge.ya;
                        let yb = edge.yb();
                        let xa = edge.x(ya);
                        let xb = edge.x(yb);
                        let xmin = xa.min(xb);
                        let xmax = xa.max(xb);
                        self.row_edges.push(RowEdge {
                            ya,
                            yb,
                            xa,
                            slope: edge.slope,
                            xmin,
                            xmax,
                            dir: edge.dir(),
                            line: edge.line,
                        });
                    }
                    self.process_stroke_row(row, rule, width, out);
                } else {
                    self.process_row_dense(lines, &active, row, rule, width, out);
                }
            }
            self.advance_active(&mut active, r + 1 < row_count);
        }
        for edge in &active {
            self.pos[edge.id as usize] = u32::MAX;
        }
        active.clear();
        self.active = active;
    }

    /// Fila de `row_edges`: la de muchas aristas de un trazo, por sublíneas.
    fn process_stroke_row(&mut self, row: u32, rule: FillRule, width: usize, out: &mut Coverage) {
        if self.row_edges.len() <= 64 {
            self.process_row_small(row, rule, width as i64, out);
        } else {
            let edges = &self.row_edges;
            self.sublines.row(edges, row, rule, width, out);
        }
    }

    fn advance_active(&mut self, active: &mut [ActiveEdge], more_rows: bool) {
        if !more_rows {
            return;
        }
        for edge in active.iter_mut() {
            edge.x_row += edge.slope;
            if edge.ya > 0.0 {
                edge.ya = (edge.ya - 1.0).max(0.0);
            }
            edge.yb_rem -= 1.0;
        }
    }

    fn rasterize_entries(
        &mut self,
        lines: &[Line],
        rule: FillRule,
        width: usize,
        min_row: u32,
        max_row: u32,
        out: &mut Coverage,
    ) {
        let row_count = (max_row - min_row + 1) as usize;
        self.row_diff.clear();
        self.row_diff.resize(row_count + 1, 0);
        for edge in &self.edges {
            let a = (edge.row0 - min_row) as usize;
            let b = (edge.row1 - min_row) as usize;
            self.row_diff[a] += 1;
            self.row_diff[b + 1] -= 1;
        }
        self.row_offsets.clear();
        self.row_offsets.resize(row_count + 1, 0);
        let mut running = 0i32;
        let mut total = 0u32;
        for r in 0..row_count {
            running += self.row_diff[r];
            self.row_offsets[r] = total;
            if running > 0 {
                total += running as u32;
            }
        }
        self.row_offsets[row_count] = total;
        self.row_cursor.clear();
        self.row_cursor
            .extend_from_slice(&self.row_offsets[..row_count]);
        self.row_entries.clear();
        self.row_entries.resize(total as usize, 0);
        for (idx, edge) in self.edges.iter().enumerate() {
            for row in edge.row0..=edge.row1 {
                let pos = (row - min_row) as usize;
                let slot = self.row_cursor[pos] as usize;
                self.row_entries[slot] = idx as u32;
                self.row_cursor[pos] += 1;
            }
        }
        for r in 0..row_count {
            let start = self.row_offsets[r] as usize;
            let end = self.row_offsets[r + 1] as usize;
            if start == end {
                continue;
            }
            let row = min_row + r as u32;
            let row_f = row as f64;
            self.row_edges.clear();
            for slot in start..end {
                let edge = &self.edges[self.row_entries[slot] as usize];
                push_row_edge(&mut self.row_edges, edge, row_f);
            }
            if self.row_edges.len() <= 64 || self.stroke {
                self.process_stroke_row(row, rule, width, out);
            } else {
                self.dense_active.clear();
                for re in &self.row_edges {
                    self.dense_active.push(ActiveEdge {
                        x_row: re.xa - re.ya * re.slope,
                        slope: re.slope,
                        ya: re.ya,
                        yb_rem: re.yb,
                        dir: re.dir,
                        id: 0,
                        line: re.line,
                    });
                }
                let active = std::mem::take(&mut self.dense_active);
                self.process_row_dense(lines, &active, row, rule, width, out);
                self.dense_active = active;
            }
        }
    }

    fn process_row_dense(
        &mut self,
        lines: &[Line],
        active: &[ActiveEdge],
        row: u32,
        rule: FillRule,
        width: usize,
        out: &mut Coverage,
    ) {
        let mut thin_set_aside: Vec<bool> = Vec::new();
        let mut has_partial = false;
        let mut tiny_count = 0usize;
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let small_active = active.len() <= 8192;
        if small_active {
            for edge in active {
                let ya = edge.ya;
                let yb = edge.yb();
                let xa = edge.x_row;
                let xb = edge.x_row + edge.slope;
                if xa.is_finite() && xb.is_finite() {
                    min_x = min_x.min(xa.min(xb));
                    max_x = max_x.max(xa.max(xb));
                }
                let partial = ya > 1e-7 || yb < 1.0 - 1e-7;
                if partial {
                    has_partial = true;
                    if yb - ya < TINY_EDGE_SPAN {
                        tiny_count += 1;
                    }
                }
            }
        } else {
            has_partial = active.iter().any(|e| e.ya > 1e-5 || e.yb() < 1.0 - 1e-5);
            min_x = 0.0;
            max_x = width as f64;
        }
        let (offset, ncols) = if small_active {
            let lo = (min_x.floor() as i64).clamp(0, width as i64) as usize;
            let mut hi = (max_x.ceil() as i64).clamp(0, width as i64) as usize;
            let spans = active.iter().map(|e| (e.ya, e.yb(), e.dir()));
            if hi < width && open::right_open(&mut self.events, spans) {
                hi = width;
            }
            if hi > lo { (lo, hi - lo) } else { (0, width) }
        } else {
            (0, width)
        };
        self.diff_a.clear();
        self.diff_a.resize(ncols + 1, 0.0);
        self.diff_b.clear();
        self.diff_b.resize(ncols + 1, 0.0);
        let tiny_many = tiny_count * 2 > active.len() && active.len() > TINY_ACTIVE_MIN;
        let mut cut_mode = false;
        if has_partial && active.len() <= CUT_MAX_ACTIVE && !tiny_many {
            let mut cut_breaks = Vec::new();
            cut_breaks.push(0.0);
            cut_breaks.push(1.0);
            for edge in active {
                let ya = edge.ya;
                let yb = edge.yb();
                if ya > 1e-7 && ya < 1.0 - 1e-7 {
                    cut_breaks.push(ya);
                }
                if yb > 1e-7 && yb < 1.0 - 1e-7 {
                    cut_breaks.push(yb);
                }
            }
            cut_breaks.sort_unstable_by(|a, b| a.total_cmp(b));
            cut_breaks.dedup_by(|a, b| (*a - *b).abs() <= 1e-7);
            let strips = cut_breaks.len() - 1;
            if strips <= CUT_MAX_BREAKS && active.len() * strips <= CUT_BUDGET {
                cut_mode = true;
                let min_height = 1.0 / 256.0;
                for pair in cut_breaks.windows(2) {
                    let v0 = pair[0];
                    let v1 = pair[1];
                    if v1 <= v0 {
                        continue;
                    }
                    let mut edges = std::mem::take(&mut self.dense_edges);
                    edges.clear();
                    for (i, edge) in active.iter().enumerate() {
                        let ya = edge.ya;
                        let yb = edge.yb();
                        if ya <= v0 + 1e-6 && yb >= v1 - 1e-6 {
                            edges.push(i as u32);
                        }
                    }
                    if !edges.is_empty() {
                        self.process_cut_strip(
                            active, &edges, v0, v1, 0, min_height, rule, width, offset,
                        );
                    }
                    self.dense_edges = edges;
                }
            }
        }
        if !cut_mode {
            if !has_partial {
                let min_height = 1.0 / 128.0;
                let mut edges = std::mem::take(&mut self.dense_edges);
                edges.clear();
                edges.extend(0..active.len() as u32);
                self.process_cut_strip(
                    active, &edges, 0.0, 1.0, 0, min_height, rule, width, offset,
                );
                self.dense_edges = edges;
            } else {
                let strips = if tiny_many {
                    TINY_FALLBACK_STRIPS
                } else if active.len() <= CUT_MAX_ACTIVE {
                    FINE_FALLBACK_STRIPS
                } else {
                    FALLBACK_STRIPS
                };
                let inv = 1.0 / strips as f64;
                let width_f = width as f64;
                let scale = KEY_SCALE / width.max(1) as f64;
                if tiny_many {
                    let strips_f = strips as f64;
                    if self.buckets.len() < strips {
                        self.buckets.resize_with(strips, Vec::new);
                    }
                    for bucket in &mut self.buckets[..strips] {
                        bucket.clear();
                    }
                    for edge in active {
                        let ya = edge.ya;
                        let yb = edge.yb();
                        if yb < ya {
                            continue;
                        }
                        let slope = edge.slope;
                        let x_row = edge.x_row;
                        let dir = edge.dir();
                        let start = ya * strips_f - 0.5;
                        let end = yb * strips_f - 0.5;
                        let smin = start.ceil() as i64;
                        if smin > end.floor() as i64 || smin < 0 || smin >= strips as i64 {
                            continue;
                        }
                        let step = inv * slope;
                        let smax = (end.floor() as i64).min(strips as i64 - 1);
                        for s in smin..=smax {
                            let xa = x_row + (s as f64 * inv) * slope;
                            let xb = xa + step;
                            self.buckets[s as usize]
                                .push(DenseLine::new(xa, xb, dir, scale, width_f));
                        }
                    }
                    for s in 0..strips {
                        if self.buckets[s].is_empty() {
                            continue;
                        }
                        std::mem::swap(&mut self.dense_lines, &mut self.buckets[s]);
                        self.sort_dense_lines(width);
                        let lines = std::mem::take(&mut self.dense_lines);
                        self.add_sorted_intervals(&lines, rule, inv, width, offset);
                        std::mem::swap(&mut self.dense_lines, &mut self.buckets[s]);
                    }
                } else if active.len() > CUT_MAX_ACTIVE {
                    let normal_len = active.len();
                    let mut breaks: Vec<f64> = Vec::with_capacity(active.len() * 2 + 2);
                    breaks.push(0.0);
                    breaks.push(1.0);
                    for edge in active {
                        let ya = edge.ya;
                        let yb = edge.yb();
                        if ya > 1e-7 && ya < 1.0 - 1e-7 {
                            breaks.push(ya);
                        }
                        if yb > 1e-7 && yb < 1.0 - 1e-7 {
                            breaks.push(yb);
                        }
                    }
                    breaks.sort_unstable_by(|a, b| a.total_cmp(b));
                    breaks.dedup_by(|a, b| (*a - *b).abs() <= 1e-7);
                    let work = normal_len as u128 * breaks.len() as u128;
                    if normal_len <= 32_768 && work <= 120_000_000 {
                        let min_height = 1.0 / 2048.0;
                        let mut edges = std::mem::take(&mut self.dense_edges);
                        for pair in breaks.windows(2) {
                            let v0 = pair[0];
                            let v1 = pair[1];
                            if v1 <= v0 {
                                continue;
                            }
                            edges.clear();
                            let mid = 0.5 * (v0 + v1);
                            for (i, edge) in active.iter().enumerate() {
                                let ya = edge.ya;
                                let yb = edge.yb();
                                if mid < ya || mid > yb {
                                    continue;
                                }
                                edges.push(i as u32);
                            }
                            if edges.is_empty() {
                                continue;
                            }
                            self.process_cut_strip(
                                active, &edges, v0, v1, 0, min_height, rule, width, offset,
                            );
                        }
                        self.dense_edges = edges;
                    } else {
                        self.ensure_thin_polys(lines);
                        self.select_thin_polys(active, row, rule, &mut thin_set_aside);
                        let scale_f = (KEY_SCALE / width.max(1) as f64) as f32;
                        let inv_f = inv as f32;
                        let mut inputs = std::mem::take(&mut self.dense_inputs);
                        inputs.clear();
                        inputs.reserve(normal_len);
                        for edge in active {
                            let poly = self.line_poly[edge.line as usize];
                            if poly != u32::MAX && thin_set_aside.get(poly as usize) == Some(&true)
                            {
                                continue;
                            }
                            let ya = edge.ya as f32;
                            let yb = edge.yb() as f32;
                            if yb <= ya {
                                continue;
                            }
                            inputs.push(DenseInput {
                                x: edge.x_row as f32,
                                slope: edge.slope as f32,
                                ya,
                                yb,
                                dir: edge.dir(),
                            });
                        }
                        for s in 0..strips {
                            let v0 = s as f32 * inv_f;
                            let mid = v0 + 0.5 * inv_f;
                            self.dense_lines.clear();
                            self.dense_lines.reserve(inputs.len());
                            for edge in &inputs {
                                if mid < edge.ya || mid > edge.yb {
                                    continue;
                                }
                                let xa = edge.x + v0 * edge.slope;
                                let xb = xa + inv_f * edge.slope;
                                self.dense_lines
                                    .push(DenseLine::new_f32(xa, xb, edge.dir, scale_f));
                            }
                            if self.dense_lines.is_empty() {
                                continue;
                            }
                            self.sort_dense_lines(width);
                            let lines = std::mem::take(&mut self.dense_lines);
                            self.add_sorted_intervals(&lines, rule, inv, width, offset);
                            self.dense_lines = lines;
                        }
                        self.dense_inputs = inputs;
                    }
                } else {
                    for s in 0..strips {
                        let v0 = s as f64 * inv;
                        let v1 = v0 + inv;
                        let mid = 0.5 * (v0 + v1);
                        let step = inv;
                        self.dense_lines.clear();
                        for edge in active {
                            let ya = edge.ya;
                            let yb = edge.yb();
                            if mid < ya || mid > yb {
                                continue;
                            }
                            let xa = edge.x_row + v0 * edge.slope;
                            let xb = xa + step * edge.slope;
                            self.dense_lines.push(DenseLine::new(
                                xa,
                                xb,
                                edge.dir(),
                                scale,
                                width_f,
                            ));
                        }
                        if self.dense_lines.is_empty() {
                            continue;
                        }
                        self.sort_dense_lines(width);
                        let lines = std::mem::take(&mut self.dense_lines);
                        self.add_sorted_intervals(&lines, rule, inv, width, offset);
                        self.dense_lines = lines;
                    }
                }
            }
        }
        let mut cells = std::mem::take(&mut self.cells);
        cells.clear();
        cells.resize(ncols, 0.0);
        let mut a = 0.0f64;
        let mut b = 0.0f64;
        for (c, cell) in cells.iter_mut().enumerate() {
            a += self.diff_a[c];
            b += self.diff_b[c];
            *cell = a * (offset + c) as f64 + b;
        }
        if thin_set_aside.iter().any(|&v| v) {
            apply_thin_polys(&self.thin_polys, &thin_set_aside, row, &mut cells, offset);
        }
        out.push_dense_row(row, offset as u32, &cells);
        self.cells = cells;
    }

    #[allow(clippy::too_many_arguments)]
    fn process_cut_strip(
        &mut self,
        active: &[ActiveEdge],
        edges: &[u32],
        v0: f64,
        v1: f64,
        depth: u8,
        min_height: f64,
        rule: FillRule,
        width: usize,
        offset: usize,
    ) {
        if v1 <= v0 || edges.is_empty() {
            return;
        }
        self.dense_lines.clear();
        let width_f = width as f64;
        let scale = KEY_SCALE / width.max(1) as f64;
        for &i in edges {
            let edge = &active[i as usize];
            let slope = edge.slope;
            let base = edge.x_row;
            let xa = base + v0 * slope;
            let xb = base + v1 * slope;
            self.dense_lines
                .push(DenseLine::new(xa, xb, edge.dir(), scale, width_f));
        }
        self.sort_dense_lines(width);
        let crossing = self.has_crossing();
        let height = v1 - v0;
        if crossing && height > min_height && depth < 12 {
            let mid = 0.5 * (v0 + v1);
            self.process_cut_strip(
                active,
                edges,
                v0,
                mid,
                depth + 1,
                min_height,
                rule,
                width,
                offset,
            );
            self.process_cut_strip(
                active,
                edges,
                mid,
                v1,
                depth + 1,
                min_height,
                rule,
                width,
                offset,
            );
            return;
        }
        let lines = std::mem::take(&mut self.dense_lines);
        self.add_sorted_intervals(&lines, rule, height, width, offset);
        self.dense_lines = lines;
    }

    fn sort_dense_lines(&mut self, width: usize) {
        let n = self.dense_lines.len();
        if n < 2 {
            return;
        }
        if n <= 16 {
            for i in 1..n {
                let cur = self.dense_lines[i];
                let cur_mid = cur.x0 + cur.x1;
                let mut j = i;
                while j > 0 && self.dense_lines[j - 1].x0 + self.dense_lines[j - 1].x1 > cur_mid {
                    self.dense_lines[j] = self.dense_lines[j - 1];
                    j -= 1;
                }
                self.dense_lines[j] = cur;
            }
            return;
        }
        if n <= 128 {
            self.dense_lines
                .sort_unstable_by_key(|line| line.key_dir & !DIR_BIT);
            return;
        }
        let _ = width;
        self.dense_tmp.clear();
        self.dense_tmp.resize(n, DenseLine::default());
        for pass in 0..RADIX_PASSES {
            let shift = pass * RADIX_BITS;
            let source_is_lines = pass % 2 == 0;
            let mut counts = [0u32; RADIX_BUCKETS];
            {
                let source: &[DenseLine] = if source_is_lines {
                    &self.dense_lines
                } else {
                    &self.dense_tmp
                };
                for line in source {
                    let b = ((line.key_dir >> shift) & (RADIX_BUCKETS as u32 - 1)) as usize;
                    counts[b] += 1;
                }
            }
            let mut sum = 0u32;
            for c in counts.iter_mut() {
                let k = *c;
                *c = sum;
                sum += k;
            }
            if source_is_lines {
                for &line in &self.dense_lines {
                    let b = ((line.key_dir >> shift) & (RADIX_BUCKETS as u32 - 1)) as usize;
                    let dst = counts[b] as usize;
                    counts[b] += 1;
                    self.dense_tmp[dst] = line;
                }
            } else {
                let tmp = std::mem::take(&mut self.dense_tmp);
                for &line in &tmp {
                    let b = ((line.key_dir >> shift) & (RADIX_BUCKETS as u32 - 1)) as usize;
                    let dst = counts[b] as usize;
                    counts[b] += 1;
                    self.dense_lines[dst] = line;
                }
                self.dense_tmp = tmp;
            }
        }
        if RADIX_PASSES % 2 == 1 {
            std::mem::swap(&mut self.dense_lines, &mut self.dense_tmp);
        }
    }

    fn has_crossing(&self) -> bool {
        const EPS: f32 = 1e-4;
        for pair in self.dense_lines.windows(2) {
            if pair[0].x0 > pair[1].x0 + EPS || pair[0].x1 > pair[1].x1 + EPS {
                return true;
            }
        }
        false
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn add_boundary(
        &mut self,
        x0: f64,
        x1: f64,
        height: f64,
        sign: f64,
        width: usize,
        offset: usize,
    ) {
        let c0 = x0.floor();
        let c1 = x1.floor();
        if c0 == c1 && c0 >= offset as f64 && (c0 as usize) < width {
            let c = c0 as usize - offset;
            // Un borde justo tras la última columna de la fila (`c` igual al
            // número de columnas) no tiene celda propia, pero sí cubre las
            // de su izquierda: sin él la fila entera salía vacía.
            if c < self.diff_b.len() {
                if c > 0 {
                    let value = sign * height;
                    self.diff_b[0] += value;
                    self.diff_b[c] -= value;
                }
                if c + 1 < self.diff_b.len() {
                    let frac = 0.5 * (x0 + x1) - c0;
                    let value = sign * height * frac;
                    self.diff_b[c] += value;
                    self.diff_b[c + 1] -= value;
                }
            }
            return;
        }
        add_edge_contribution(
            &mut self.diff_a,
            &mut self.diff_b,
            x0,
            x1,
            height,
            sign,
            width,
            offset,
        );
    }

    fn add_sorted_intervals(
        &mut self,
        lines: &[DenseLine],
        rule: FillRule,
        height: f64,
        width: usize,
        offset: usize,
    ) {
        if height <= 0.0 {
            return;
        }
        let mut winding = 0i32;
        let mut left: Option<DenseLine> = None;
        for &line in lines {
            let was = rule_inside(rule, winding);
            winding += line.dir();
            let now = rule_inside(rule, winding);
            if !was && now {
                left = Some(line);
            } else if was
                && !now
                && let Some(l) = left.take()
            {
                self.add_boundary(
                    f64::from(l.x0),
                    f64::from(l.x1),
                    height,
                    -1.0,
                    width,
                    offset,
                );
                self.add_boundary(
                    f64::from(line.x0),
                    f64::from(line.x1),
                    height,
                    1.0,
                    width,
                    offset,
                );
            }
        }
        if let Some(l) = left {
            let w = width as f64;
            self.add_boundary(
                f64::from(l.x0),
                f64::from(l.x1),
                height,
                -1.0,
                width,
                offset,
            );
            self.add_boundary(w, w, height, 1.0, width, offset);
        }
    }

    fn process_row_small(&mut self, y: u32, rule: FillRule, width: i64, out: &mut Coverage) {
        let edge_count = self.row_edges.len();
        if edge_count == 0 || edge_count > 64 {
            if edge_count > 0 {
                self.process_row_small_slow(y, rule, width, out);
            }
            return;
        }
        let mut breaks = std::mem::take(&mut self.slab_breaks);
        breaks.clear();
        breaks.push(0.0);
        breaks.push(1.0);
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for edge in &self.row_edges {
            breaks.push(edge.ya);
            breaks.push(edge.yb);
            min_x = min_x.min(edge.xmin);
            max_x = max_x.max(edge.xmax);
        }
        insertion_sort(&mut breaks);
        breaks.dedup();
        let n_breaks = breaks.len();
        let single_slab = n_breaks == 2;
        if !single_slab {
            self.start_masks.clear();
            self.start_masks.resize(n_breaks, 0);
            self.end_masks.clear();
            self.end_masks.resize(n_breaks, 0);
            for (idx, edge) in self.row_edges.iter().enumerate() {
                let ya_idx = breaks
                    .binary_search_by(|p| p.total_cmp(&edge.ya))
                    .unwrap_or(0);
                let yb_idx = breaks
                    .binary_search_by(|p| p.total_cmp(&edge.yb))
                    .unwrap_or(n_breaks - 1);
                let bit = 1u64 << idx;
                self.start_masks[ya_idx] |= bit;
                self.end_masks[yb_idx] |= bit;
            }
        }
        let c_min = (min_x.floor() as i64).clamp(0, width);
        let c_max = ((max_x.ceil() as i64) - 1).clamp(-1, width - 1);
        let dense = c_max >= c_min && (c_max - c_min) < 128;

        let mut active = std::mem::take(&mut self.fast_lines);
        let mut events = std::mem::take(&mut self.small_events);
        let mut cells = std::mem::take(&mut self.cells);
        let mut dense_max = c_max;
        events.clear();
        if dense {
            cells.clear();
            cells.resize((c_max - c_min + 1) as usize, 0.0);
        }
        let width_f = width as f64;
        let mut active_mask = 0u64;
        let mut crossing = false;
        let mut dense_overflow = false;
        for slab in 0..n_breaks - 1 {
            let v0 = breaks[slab];
            let v1 = breaks[slab + 1];
            let h = v1 - v0;
            if h <= 0.0 {
                continue;
            }
            let mid = 0.5 * (v0 + v1);
            active.clear();
            let mut bits = if single_slab {
                if edge_count == 64 {
                    u64::MAX
                } else {
                    (1u64 << edge_count) - 1
                }
            } else {
                active_mask &= !self.end_masks[slab];
                active_mask |= self.start_masks[slab];
                active_mask
            };
            while bits != 0 {
                let idx = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let edge = &self.row_edges[idx];
                active.push(StripLine {
                    x_mid: edge.x_at(mid),
                    x0: edge.x_at(v0),
                    x1: edge.x_at(v1),
                    dir: edge.dir,
                });
            }
            for i in 1..active.len() {
                let current = active[i];
                let mut j = i;
                while j > 0 && active[j - 1].x_mid > current.x_mid {
                    active[j] = active[j - 1];
                    j -= 1;
                }
                active[j] = current;
            }
            for i in 1..active.len() {
                if active[i - 1].x0 > active[i].x0 + 1e-12
                    || active[i - 1].x1 > active[i].x1 + 1e-12
                {
                    crossing = true;
                    break;
                }
            }
            if crossing {
                break;
            }
            let mut winding = 0i32;
            let mut inside_line: Option<StripLine> = None;
            for line in &active {
                let was_inside = rule_inside(rule, winding);
                winding += line.dir;
                let now_inside = rule_inside(rule, winding);
                if !was_inside && now_inside {
                    inside_line = Some(*line);
                } else if was_inside
                    && !now_inside
                    && let Some(left) = inside_line.take()
                {
                    if dense {
                        add_dense_interval(&mut cells, c_min, dense_max, &left, line, h, width);
                    } else {
                        add_small_line(&mut events, &left, 1.0, h, width);
                        add_small_line(&mut events, line, -1.0, h, width);
                    }
                }
            }
            if let Some(left) = inside_line {
                let right = StripLine {
                    x_mid: width_f,
                    x0: width_f,
                    x1: width_f,
                    dir: 0,
                };
                if dense {
                    if dense_max < width - 1 {
                        if width - c_min < 128 {
                            let new_len = (width - c_min) as usize;
                            cells.resize(new_len, 0.0);
                            dense_max = width - 1;
                        } else {
                            dense_overflow = true;
                            break;
                        }
                    }
                    add_dense_interval(&mut cells, c_min, dense_max, &left, &right, h, width);
                } else {
                    add_small_line(&mut events, &left, 1.0, h, width);
                    add_small_line(&mut events, &right, -1.0, h, width);
                }
            }
        }
        self.slab_breaks = breaks;
        self.fast_lines = active;
        if crossing || dense_overflow {
            self.small_events = events;
            self.cells = cells;
            self.process_row_small_slow(y, rule, width, out);
            return;
        }
        if dense {
            out.push_dense_row(y, c_min as u32, &cells);
            self.cells = cells;
            self.small_events = events;
            return;
        }
        if events.len() > 1 {
            if events.len() <= 48 {
                for i in 1..events.len() {
                    let current = events[i];
                    let mut j = i;
                    while j > 0 && events[j - 1].col > current.col {
                        events[j] = events[j - 1];
                        j -= 1;
                    }
                    events[j] = current;
                }
            } else {
                events.sort_unstable_by_key(|e| e.col);
            }
        }
        let mut suffix = 0.0f64;
        let mut cursor = 0i64;
        let mut i = 0usize;
        let width_u = width as u32;
        while i < events.len() {
            let col = events[i].col as i64;
            if col >= width {
                break;
            }
            if cursor < col {
                emit_small_gap(out, y, cursor as u32, (col - cursor) as u32, suffix);
            }
            let mut delta = 0.0;
            let mut point = 0.0;
            let this_col = events[i].col;
            while i < events.len() && events[i].col == this_col {
                delta += events[i].delta;
                point += events[i].point;
                i += 1;
            }
            suffix += delta;
            emit_small_gap(out, y, this_col, 1, suffix + point);
            cursor = col + 1;
        }
        if cursor < width {
            emit_small_gap(out, y, cursor as u32, width_u - cursor as u32, suffix);
        }
        self.small_events = events;
        self.cells = cells;
    }

    fn process_row_small_slow(&mut self, y: u32, rule: FillRule, width: i64, out: &mut Coverage) {
        let mut breaks = std::mem::take(&mut self.slab_breaks);
        breaks.clear();
        breaks.push(0.0);
        breaks.push(1.0);
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for edge in &self.row_edges {
            breaks.push(edge.ya);
            breaks.push(edge.yb);
            min_x = min_x.min(edge.xmin);
            max_x = max_x.max(edge.xmax);
        }
        // Los cruces entre aristas dentro de la fila también parten las franjas:
        // así el orden de las aristas no cambia dentro de ninguna franja.
        for i in 0..self.row_edges.len() {
            let a = &self.row_edges[i];
            let ba = a.xa - a.ya * a.slope;
            for b in &self.row_edges[i + 1..] {
                let lo = a.ya.max(b.ya);
                let hi = a.yb.min(b.yb);
                if hi <= lo {
                    continue;
                }
                let denom = a.slope - b.slope;
                if denom == 0.0 || !denom.is_finite() {
                    continue;
                }
                let bb = b.xa - b.ya * b.slope;
                let y = (bb - ba) / denom;
                if y > lo && y < hi && y.is_finite() {
                    breaks.push(y);
                }
            }
        }
        insertion_sort(&mut breaks);
        breaks.dedup();
        let mut right_open = false;
        for pair in breaks.windows(2) {
            if pair[1] > pair[0] {
                let mid = 0.5 * (pair[0] + pair[1]);
                let mut total = 0i32;
                for edge in &self.row_edges {
                    if mid >= edge.ya && mid <= edge.yb {
                        total += edge.dir;
                    }
                }
                if rule_inside(rule, total) {
                    right_open = true;
                    break;
                }
            }
        }
        let c_min = (min_x.floor() as i64).clamp(0, width);
        let max_col = if right_open {
            width - 1
        } else {
            max_x.ceil() as i64 - 1
        };
        let c_max = max_col.clamp(-1, width - 1);
        let dense = c_max >= c_min && (c_max - c_min) < 128;

        let mut active = std::mem::take(&mut self.fast_lines);
        let mut events = std::mem::take(&mut self.small_events);
        let mut cells = std::mem::take(&mut self.cells);
        let mut stack = std::mem::take(&mut self.slab_stack);
        events.clear();
        if dense {
            cells.clear();
            cells.resize((c_max - c_min + 1) as usize, 0.0);
        }
        let width_f = width as f64;

        stack.clear();
        for pair in breaks.windows(2) {
            if pair[1] > pair[0] {
                stack.push((pair[0], pair[1], 0));
            }
        }
        while let Some((v0, v1, depth)) = stack.pop() {
            let h = v1 - v0;
            if h <= 0.0 {
                continue;
            }
            let mid = 0.5 * (v0 + v1);
            active.clear();
            for edge in &self.row_edges {
                if mid >= edge.ya && mid <= edge.yb {
                    active.push(StripLine {
                        x_mid: edge.x_at(mid),
                        x0: edge.x_at(v0),
                        x1: edge.x_at(v1),
                        dir: edge.dir,
                    });
                }
            }
            for i in 1..active.len() {
                let current = active[i];
                let mut j = i;
                while j > 0 && active[j - 1].x_mid > current.x_mid {
                    active[j] = active[j - 1];
                    j -= 1;
                }
                active[j] = current;
            }
            let mut crossing = false;
            for i in 1..active.len() {
                if active[i - 1].x0 > active[i].x0 + 1e-12
                    || active[i - 1].x1 > active[i].x1 + 1e-12
                {
                    crossing = true;
                    break;
                }
            }
            if crossing && depth < 8 {
                let mid = 0.5 * (v0 + v1);
                stack.push((mid, v1, depth + 1));
                stack.push((v0, mid, depth + 1));
                continue;
            }
            let mut winding = 0i32;
            let mut inside_line: Option<StripLine> = None;
            for line in &active {
                let was_inside = rule_inside(rule, winding);
                winding += line.dir;
                let now_inside = rule_inside(rule, winding);
                if !was_inside && now_inside {
                    inside_line = Some(*line);
                } else if was_inside
                    && !now_inside
                    && let Some(left) = inside_line.take()
                {
                    if dense {
                        add_dense_interval(&mut cells, c_min, c_max, &left, line, h, width);
                    } else {
                        add_small_line(&mut events, &left, 1.0, h, width);
                        add_small_line(&mut events, line, -1.0, h, width);
                    }
                }
            }
            if let Some(left) = inside_line {
                let right = StripLine {
                    x_mid: width_f,
                    x0: width_f,
                    x1: width_f,
                    dir: 0,
                };
                if dense {
                    add_dense_interval(&mut cells, c_min, c_max, &left, &right, h, width);
                } else {
                    add_small_line(&mut events, &left, 1.0, h, width);
                    add_small_line(&mut events, &right, -1.0, h, width);
                }
            }
        }
        self.slab_breaks = breaks;
        self.fast_lines = active;
        self.slab_stack = stack;

        if dense {
            out.push_dense_row(y, c_min as u32, &cells);
            self.cells = cells;
            self.small_events = events;
            return;
        }

        if events.len() > 1 {
            if events.len() <= 48 {
                for i in 1..events.len() {
                    let current = events[i];
                    let mut j = i;
                    while j > 0 && events[j - 1].col > current.col {
                        events[j] = events[j - 1];
                        j -= 1;
                    }
                    events[j] = current;
                }
            } else {
                events.sort_unstable_by_key(|e| e.col);
            }
        }
        let mut suffix = 0.0f64;
        let mut cursor = 0i64;
        let mut i = 0usize;
        let width_u = width as u32;
        while i < events.len() {
            let col = events[i].col as i64;
            if col >= width {
                break;
            }
            if cursor < col {
                emit_small_gap(out, y, cursor as u32, (col - cursor) as u32, suffix);
            }
            let mut delta = 0.0;
            let mut point = 0.0;
            let this_col = events[i].col;
            while i < events.len() && events[i].col == this_col {
                delta += events[i].delta;
                point += events[i].point;
                i += 1;
            }
            suffix += delta;
            emit_small_gap(out, y, this_col, 1, suffix + point);
            cursor = col + 1;
        }
        if cursor < width {
            emit_small_gap(out, y, cursor as u32, width_u - cursor as u32, suffix);
        }
        self.small_events = events;
        self.cells = cells;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn add_dense_interval(
    cells: &mut [f64],
    cell_min: i64,
    cell_max: i64,
    left: &StripLine,
    right: &StripLine,
    h: f64,
    width: i64,
) {
    let left_min = left.x0.min(left.x1);
    let left_max = left.x0.max(left.x1);
    let right_min = right.x0.min(right.x1);
    let right_max = right.x0.max(right.x1);
    let min_x = left_min.min(right_min);
    let max_x = left_max.max(right_max);
    let c0 = (min_x.floor() as i64).max(cell_min);
    let c1 = ((max_x.ceil() as i64) - 1).min(cell_max).min(width - 1);
    if c0 > c1 {
        return;
    }
    let full_first = (left_max.ceil() as i64).max(c0);
    let full_last = ((right_min - 1.0).floor() as i64).min(c1);
    if full_first <= full_last {
        for c in full_first..=full_last {
            cells[(c - cell_min) as usize] += h;
        }
        for c in c0..full_first {
            let cp = (c + 1) as f64;
            let il = clamp_integral(cp - left.x0, cp - left.x1, h);
            let ir = clamp_integral(cp - right.x0, cp - right.x1, h);
            let value = il - ir;
            if value != 0.0 {
                cells[(c - cell_min) as usize] += value;
            }
        }
        for c in full_last + 1..=c1 {
            let cp = (c + 1) as f64;
            let il = clamp_integral(cp - left.x0, cp - left.x1, h);
            let ir = clamp_integral(cp - right.x0, cp - right.x1, h);
            let value = il - ir;
            if value != 0.0 {
                cells[(c - cell_min) as usize] += value;
            }
        }
    } else {
        for c in c0..=c1 {
            let cp = (c + 1) as f64;
            let il = clamp_integral(cp - left.x0, cp - left.x1, h);
            let ir = clamp_integral(cp - right.x0, cp - right.x1, h);
            let value = il - ir;
            if value != 0.0 {
                cells[(c - cell_min) as usize] += value;
            }
        }
    }
}

fn add_small_line(events: &mut Vec<SmallEvent>, line: &StripLine, sign: f64, h: f64, width: i64) {
    let xmin = line.x0.min(line.x1);
    let xmax = line.x0.max(line.x1);
    let c_min = (xmin.floor() as i64).max(0);
    let c_max = ((xmax.ceil() as i64) - 1).min(width - 1);
    if c_min <= c_max {
        for c in c_min..=c_max {
            let a = (c + 1) as f64 - line.x0;
            let b = (c + 1) as f64 - line.x1;
            let integral = clamp_integral(a, b, h);
            if integral != 0.0 {
                events.push(SmallEvent {
                    col: c as u32,
                    delta: 0.0,
                    point: sign * integral,
                });
            }
        }
    }
    let suffix_start = (xmax.ceil() as i64).max(0);
    if suffix_start < width && xmax > -1.0 {
        events.push(SmallEvent {
            col: suffix_start as u32,
            delta: sign * h,
            point: 0.0,
        });
    }
}

#[inline]
fn emit_small_gap(out: &mut Coverage, y: u32, x: u32, len: u32, value: f64) {
    if len == 0 {
        return;
    }
    if value <= 0.0 {
        return;
    }
    if value >= 1.0 {
        out.push_full(y, x, len);
        return;
    }
    let alpha = quantize(value);
    if alpha == 0 {
        return;
    }
    if alpha == FULL_ALPHA {
        out.push_full(y, x, len);
    } else {
        out.push_alpha_repeat(y, x, len, alpha);
    }
}

fn push_edge(edges: &mut Vec<Edge>, x0: f64, y0: f64, x1: f64, y1: f64, height: f64, line: u32) {
    if y0 == y1 {
        return;
    }
    if x0 == x1 && y0 == y1 {
        return;
    }
    let (x0, y0, x1, y1, dir) = if y0 < y1 {
        (x0, y0, x1, y1, 1)
    } else {
        (x1, y1, x0, y0, -1)
    };
    let slope = (x1 - x0) / (y1 - y0);
    if !slope.is_finite() {
        return;
    }
    let h_int = height as i64;
    let row0 = (y0.floor() as i64).clamp(0, h_int);
    let row1 = ((y1.ceil() as i64) - 1).clamp(-1, h_int - 1);
    if row0 > row1 || row1 < 0 || row0 >= h_int {
        return;
    }
    edges.push(Edge {
        y0,
        y1,
        x0,
        slope,
        dir,
        row0: row0 as u32,
        row1: row1 as u32,
        line,
    });
}

#[inline]
fn push_row_edge(row_edges: &mut Vec<RowEdge>, edge: &Edge, row_f: f64) {
    let ya = (edge.y0 - row_f).max(0.0);
    let yb = (edge.y1 - row_f).min(1.0);
    if yb <= ya {
        return;
    }
    let xa = edge.x_at(row_f + ya);
    let xb = edge.x_at(row_f + yb);
    let xmin = xa.min(xb);
    let xmax = xa.max(xb);
    row_edges.push(RowEdge {
        ya,
        yb,
        xa,
        slope: edge.slope,
        xmin,
        xmax,
        dir: edge.dir,
        line: edge.line,
    });
}

#[inline]
fn prefix_counts(counts: &[u32], offsets: &mut Vec<u32>, cursor: &mut Vec<u32>) {
    offsets.clear();
    offsets.resize(counts.len(), 0);
    let mut total = 0u32;
    for (i, &c) in counts.iter().enumerate() {
        offsets[i] = total;
        total += c;
    }
    cursor.clear();
    cursor.extend_from_slice(offsets);
}

#[inline]
fn primitive_g(z: f64) -> f64 {
    if z <= 0.0 {
        0.0
    } else if z < 1.0 {
        0.5 * z * z
    } else {
        z - 0.5
    }
}

/// Suma a la fila `sign * P(c)` para la arista que va de `x0` a `x1` a lo
/// largo de una altura `height`, donde `P(c)` es la integral de
/// `clamp(x(y) - c, 0, 1)`. La actualización es O(1) en el número de
/// columnas.
#[inline]
#[allow(clippy::too_many_arguments)]
fn add_edge_contribution(
    diff_a: &mut [f64],
    diff_b: &mut [f64],
    x0: f64,
    x1: f64,
    height: f64,
    sign: f64,
    width: usize,
    offset: usize,
) {
    if height <= 0.0 {
        return;
    }
    let c0 = x0.floor();
    let c1 = x1.floor();
    let max_index = diff_b.len() - 1;
    if c0 == c1 && c0 >= offset as f64 && (c0 as usize) < width {
        let c = c0 as usize - offset;
        if c >= max_index {
            return;
        }
        if c > 0 {
            let value = sign * height;
            diff_b[0] += value;
            diff_b[c] -= value;
        }
        let frac = 0.5 * (x0 + x1) - c0;
        let value = sign * height * frac;
        diff_b[c] += value;
        diff_b[c + 1] -= value;
        return;
    }
    let dx = x1 - x0;
    let xmin = x0.min(x1);
    let xmax = x0.max(x1);
    let full_end = (xmin.floor() as i64).clamp(offset as i64, width as i64) as usize;
    if full_end > offset {
        let end = (full_end - offset).min(max_index);
        let value = sign * height;
        diff_b[0] += value;
        diff_b[end] -= value;
    }
    if dx == 0.0 {
        let c = x0.floor();
        let frac = x0 - c;
        if frac > 0.0 && c >= 0.0 && (c as usize) < width && (c as usize) >= offset {
            let ci = c as usize - offset;
            if ci < max_index {
                let value = sign * height * frac;
                diff_b[ci] += value;
                diff_b[ci + 1] -= value;
            }
        }
        return;
    }
    let c_start = xmin.ceil() as i64;
    let c_end = (xmax - 1.0).floor() as i64;
    let (a, b) = if dx > 0.0 {
        let inv = height / dx;
        (-inv, inv * (x1 - 0.5))
    } else {
        let inv = height / dx;
        (inv, inv * (0.5 - x0))
    };
    let l = c_start.max(offset as i64);
    let r = (c_end.min(width as i64 - 1) + 1).max(0) as usize;
    if l < r as i64 && (l as usize) < width {
        let ll = l as usize - offset;
        let rr = (r.min(width) - offset).min(max_index);
        if ll < rr {
            diff_a[ll] += sign * a;
            diff_a[rr] -= sign * a;
            diff_b[ll] += sign * b;
            diff_b[rr] -= sign * b;
        }
    }
    let b0 = xmin.floor() as i64;
    let b1 = xmax.floor() as i64;
    for (bi, c) in [b0, b1].into_iter().enumerate() {
        if bi == 1 && b1 == b0 {
            continue;
        }
        if c < offset as i64 || c >= width as i64 {
            continue;
        }
        if (c as usize) < full_end {
            continue;
        }
        if c >= c_start && c <= c_end {
            continue;
        }
        let p = (height / dx) * (primitive_g(x1 - c as f64) - primitive_g(x0 - c as f64));
        let value = sign * p;
        let ci = c as usize - offset;
        if ci < max_index {
            diff_b[ci] += value;
            diff_b[ci + 1] -= value;
        }
    }
}

/// Integral de `clamp(valor, 0, 1)` cuando el valor va linealmente de `a` a
/// `b` a lo largo de una altura `height`.
#[inline(always)]
fn clamp_integral(a: f64, b: f64, height: f64) -> f64 {
    if a <= 0.0 && b <= 0.0 {
        return 0.0;
    }
    if a >= 1.0 && b >= 1.0 {
        return height;
    }
    if (0.0..=1.0).contains(&a) && (0.0..=1.0).contains(&b) {
        return height * 0.5 * (a + b);
    }
    let d = b - a;
    let scale = 1.0 + a.abs().max(b.abs());
    if d.abs() <= 1e-12 * scale {
        let m = 0.5 * (a + b);
        height * m.clamp(0.0, 1.0)
    } else {
        height * (primitive_g(b) - primitive_g(a)) / d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{Matrix, Point, Rect};
    use crate::render::exact::geometry::{FillShape, Run, Scratch};
    use crate::render::fast::flatten;
    use crate::scene::PathBuilder;

    fn grid_from_coverage(cov: &Coverage, width: u32, height: u32) -> Vec<u16> {
        let mut grid = vec![0u16; (width * height) as usize];
        for span in cov.spans() {
            for i in 0..span.len {
                let x = span.x + i;
                let y = span.y;
                assert!(x < width && y < height, "span fuera de la región");
                grid[(y * width + x) as usize] = cov.alpha_of(span, i);
            }
        }
        grid
    }

    fn fill_path(
        builder: PathBuilder,
        matrix: &Matrix,
        region: &Region,
        rule: FillRule,
    ) -> Vec<u16> {
        let mut store = crate::scene::PathStore::new();
        let id = store.add(builder.finish());
        let path = store.get(id).expect("trazado");
        let mut lines = Vec::new();
        flatten::flatten(path, matrix, region, &mut lines);
        let mut rasterizer = Rasterizer::new();
        let mut cov = Coverage::new();
        rasterizer.fill(&lines, rule, region, &mut cov);
        grid_from_coverage(&cov, region.width() as u32, region.height() as u32)
    }

    fn rect_path(x0: f64, y0: f64, x1: f64, y1: f64) -> PathBuilder {
        let mut b = PathBuilder::new();
        b.rect(Rect::new(x0, y0, x1, y1));
        b
    }

    #[test]
    fn axis_rect_matches_product() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 8,
            y1: 6,
        };
        let (rx0, ry0, rx1, ry1) = (0.25, 0.5, 4.75, 3.25);
        let grid = fill_path(
            rect_path(rx0, ry0, rx1, ry1),
            &Matrix::identity(),
            &region,
            FillRule::NonZero,
        );
        for y in 0..6 {
            for x in 0..8 {
                let fx = (rx1.min(x as f64 + 1.0) - rx0.max(x as f64)).clamp(0.0, 1.0);
                let fy = (ry1.min(y as f64 + 1.0) - ry0.max(y as f64)).clamp(0.0, 1.0);
                let expected = quantize(fx * fy);
                let got = grid[y * 8 + x];
                assert!(
                    got.abs_diff(expected) <= 1,
                    "({x},{y}): {got} != {expected}"
                );
            }
        }
    }

    #[test]
    fn triangle_manual() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 3,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(0.5, 0.5));
        b.line_to(Point::new(3.5, 0.5));
        b.line_to(Point::new(0.5, 2.5));
        b.close();
        let grid = fill_path(b, &Matrix::identity(), &region, FillRule::NonZero);
        // Píxel (1,1): el borde del triángulo pasa por y = 2/3 * (3.5 - x) + 0.5;
        // a x=1.5 el borde está en y=1.8333 y a x=2 en y=1.5, de modo que
        // aproximadamente la mitad superior del píxel queda fuera.
        assert!(grid[5] < 65000, "píxel (1,1) = {}", grid[5]);
        // Píxel (2,1): la hipotenusa es 2x + 3y = 8.5; el área dentro de
        // [2,3]×[1,2] bajo esa recta es 0.1875.
        let expected = quantize(0.1875);
        assert_eq!(grid[6], expected);
    }

    #[test]
    fn overlapping_rectangles_follow_rule() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 3,
        };
        let mut b = PathBuilder::new();
        b.rect(Rect::new(0.0, 0.0, 4.0, 0.75));
        b.rect(Rect::new(0.0, 0.25, 4.0, 1.0));
        let nz = fill_path(b.clone(), &Matrix::identity(), &region, FillRule::NonZero);
        let eo = fill_path(b, &Matrix::identity(), &region, FillRule::EvenOdd);
        // NonZero: todo [0,1] está cubierto (alturas 1 y solapamiento).
        assert_eq!(nz[0], 65535);
        // EvenOdd: [0,0.25) cubierto, [0.25,0.75) solapado (fuera),
        // [0.75,1) cubierto => 0.5.
        let expected = quantize(0.5);
        assert!(eo[0].abs_diff(expected) <= 1, "{} != {}", eo[0], expected);
    }

    fn sample_fill_exact(
        builder: &PathBuilder,
        matrix: &Matrix,
        region: &Region,
        rule: FillRule,
        samples: usize,
    ) -> Vec<f64> {
        let data = builder.clone().finish();
        let shape = FillShape::new(data.segments()).expect("forma");
        let inv = matrix.invert().expect("matriz invertible");
        let width = region.width() as usize;
        let height = region.height() as usize;
        let mut counts = vec![0u32; width * height];
        let mut scratch = Scratch::default();
        let mut ranges = Vec::new();
        let mut ts = vec![0.0f64; width];
        let n = samples as f64;
        for row in 0..height {
            let row_abs = region.y0 as f64 + row as f64;
            let jitter_y = ((row as f64 + 1.0) * 0.7548776662466927).fract();
            for s in 0..samples {
                let y = row_abs + (((s as f64 + 0.5) / n) + jitter_y).fract();
                let radical = f64::from((s as u32).reverse_bits()) / 4_294_967_296.0;
                for (col, t) in ts.iter_mut().enumerate() {
                    let jitter_x = ((col as f64 + 1.0) * 0.5698402909980532).fract();
                    *t = region.x0 as f64 + col as f64 + (radical + jitter_x).fract();
                }
                let run_device = Run {
                    origin: Point::new(0.0, y),
                    dir: Point::new(1.0, 0.0),
                    t: &ts,
                };
                let run = run_device.transform(&inv);
                shape.cover(&run, rule, &mut scratch, &mut ranges);
                for r in &ranges {
                    for col in r.clone() {
                        counts[row * width + col] += 1;
                    }
                }
            }
        }
        counts
            .into_iter()
            .map(|c| c as f64 / samples as f64)
            .collect()
    }

    fn clip_halfplane(
        poly: &[(f64, f64)],
        inside: impl Fn((f64, f64)) -> bool,
        intersect: impl Fn((f64, f64), (f64, f64)) -> (f64, f64),
    ) -> Vec<(f64, f64)> {
        let mut out = Vec::new();
        let n = poly.len();
        for i in 0..n {
            let a = poly[i];
            let b = poly[(i + 1) % n];
            let ia = inside(a);
            let ib = inside(b);
            if ia {
                out.push(a);
            }
            if ia != ib {
                out.push(intersect(a, b));
            }
        }
        out
    }

    fn clip_polygon_area(poly: &[(f64, f64)], x0: f64, y0: f64, x1: f64, y1: f64) -> f64 {
        let mut p = poly.to_vec();
        p = clip_halfplane(
            &p,
            |q| q.0 >= x0,
            |a, b| {
                let t = (x0 - a.0) / (b.0 - a.0);
                (x0, a.1 + t * (b.1 - a.1))
            },
        );
        p = clip_halfplane(
            &p,
            |q| q.0 <= x1,
            |a, b| {
                let t = (x1 - a.0) / (b.0 - a.0);
                (x1, a.1 + t * (b.1 - a.1))
            },
        );
        p = clip_halfplane(
            &p,
            |q| q.1 >= y0,
            |a, b| {
                let t = (y0 - a.1) / (b.1 - a.1);
                (a.0 + t * (b.0 - a.0), y0)
            },
        );
        p = clip_halfplane(
            &p,
            |q| q.1 <= y1,
            |a, b| {
                let t = (y1 - a.1) / (b.1 - a.1);
                (a.0 + t * (b.0 - a.0), y1)
            },
        );
        if p.len() < 3 {
            return 0.0;
        }
        let mut area = 0.0;
        for i in 0..p.len() {
            let a = p[i];
            let b = p[(i + 1) % p.len()];
            area += a.0 * b.1 - a.1 * b.0;
        }
        0.5 * area.abs()
    }

    #[test]
    fn simple_polygons_match_exact_clipping() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn unit(&mut self) -> f64 {
                (self.next() >> 11) as f64 / ((1u64 << 53) as f64)
            }
        }
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 14,
            y1: 12,
        };
        let mut rng = Rng(0xfedc_ba98_7654_3211);
        for case in 0..120 {
            let count = 3 + (rng.next() as usize % 6);
            let cx = 1.0 + rng.unit() * 12.0;
            let cy = 1.0 + rng.unit() * 10.0;
            let mut points = Vec::with_capacity(count);
            for k in 0..count {
                let angle = std::f64::consts::TAU * (k as f64 + rng.unit() * 0.4) / count as f64;
                let rad = 0.2 + rng.unit() * 6.5;
                points.push((cx + rad * angle.cos(), cy + rad * angle.sin()));
            }
            // Polígono radialmente ordenado: simple, cóncavo o estrella.
            let mut b = PathBuilder::new();
            b.move_to(Point::new(points[0].0, points[0].1));
            for &(x, y) in &points[1..] {
                b.line_to(Point::new(x, y));
            }
            if case % 3 != 0 {
                b.close();
            }
            let rule = if case % 2 == 0 {
                FillRule::NonZero
            } else {
                FillRule::EvenOdd
            };
            let grid = fill_path(b, &Matrix::identity(), &region, rule);
            for y in 0..12 {
                for x in 0..14 {
                    let area = clip_polygon_area(
                        &points,
                        x as f64,
                        y as f64,
                        x as f64 + 1.0,
                        y as f64 + 1.0,
                    );
                    let expected = quantize(area);
                    let got = grid[y * 14 + x];
                    assert!(
                        got.abs_diff(expected) <= 1,
                        "caso {case} ({x},{y}): {got} != {expected} (área {area}) puntos {points:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn overlapping_stars_and_holes_match_exact_sampling() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn unit(&mut self) -> f64 {
                (self.next() >> 11) as f64 / ((1u64 << 53) as f64)
            }
        }
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 12,
            y1: 12,
        };
        let mut rng = Rng(0x0bad_f00d_1234_5678);
        let mut means = Vec::new();
        for case in 0..36 {
            let mut b = PathBuilder::new();
            let contours = 1 + case % 3;
            for c in 0..contours {
                let center_x = 2.0 + rng.unit() * 8.0;
                let center_y = 2.0 + rng.unit() * 8.0;
                let count = 4 + rng.next() as usize % 5;
                let mut pts = Vec::new();
                for k in 0..count {
                    let angle = std::f64::consts::TAU * k as f64 / count as f64;
                    let rad = 1.0 + rng.unit() * 4.5;
                    pts.push(Point::new(
                        center_x + rad * angle.cos(),
                        center_y + rad * angle.sin(),
                    ));
                }
                if c % 2 == 1 {
                    pts.reverse();
                }
                b.move_to(pts[0]);
                // Estrella: unir cada dos vértices para que se cruce.
                let mut idx = 0usize;
                let mut used = vec![false; count];
                for _ in 0..count {
                    b.line_to(pts[idx]);
                    used[idx] = true;
                    idx = (idx + 2) % count;
                    if used[idx] {
                        if let Some(next) = used.iter().position(|&u| !u) {
                            idx = next;
                        } else {
                            break;
                        }
                    }
                }
                b.close();
            }
            let rule = if case % 2 == 0 {
                FillRule::NonZero
            } else {
                FillRule::EvenOdd
            };
            let matrix = if case % 3 == 0 {
                Matrix::identity()
            } else {
                let angle = (case as f64) * 0.37;
                let (s, c) = angle.sin_cos();
                Matrix::new(1.1 * c, 1.1 * s, -0.7 * s, 0.7 * c, 1.5, 1.0)
            };
            let grid = fill_path(b.clone(), &matrix, &region, rule);
            let reference = sample_fill_exact(&b, &matrix, &region, rule, 1024);
            let mut sum = 0.0;
            for (&g, &r) in grid.iter().zip(reference.iter()) {
                sum += (f64::from(g) / 65535.0 - r).abs();
            }
            let mean = sum / reference.len() as f64;
            means.push(mean);
            assert!(mean < 0.03, "caso {case}: media {mean}");
        }
        let overall: f64 = means.iter().sum::<f64>() / means.len() as f64;
        assert!(overall < 0.012, "media global {overall}");
    }

    #[test]
    fn thin_needle_keeps_small_coverage() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 20,
            y1: 6,
        };
        let mut b = PathBuilder::new();
        let (x0, y0): (f64, f64) = (1.0, 0.5);
        let (x1, y1): (f64, f64) = (18.0, 5.2);
        let half: f64 = 0.0005;
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len = dx.hypot(dy);
        let nx = -dy / len * half;
        let ny = dx / len * half;
        b.move_to(Point::new(x0 + nx, y0 + ny));
        b.line_to(Point::new(x1 + nx, y1 + ny));
        b.line_to(Point::new(x1 - nx, y1 - ny));
        b.line_to(Point::new(x0 - nx, y0 - ny));
        b.close();
        let grid = fill_path(b, &Matrix::identity(), &region, FillRule::NonZero);
        let total: u64 = grid.iter().map(|&v| u64::from(v)).sum();
        let expected = 0.001 * len * 65535.0;
        let got = total as f64;
        assert!(
            (got - expected).abs() <= 65535.0 * 0.002 + 3.0,
            "área total {got} contra {expected}"
        );
        // Debe haber píxeles con cobertura pequeña pero distinta de cero.
        assert!(grid.iter().any(|&v| v > 0 && v < 500));
    }

    #[test]
    fn huge_figure_is_clipped_in_f64() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 8,
            y1: 6,
        };
        let mut b = PathBuilder::new();
        let big = 1e19;
        b.move_to(Point::new(-big, -big));
        b.line_to(Point::new(big, -big));
        b.line_to(Point::new(big, big));
        b.line_to(Point::new(-big, big));
        b.close();
        let grid = fill_path(b, &Matrix::identity(), &region, FillRule::NonZero);
        assert!(grid.iter().all(|&v| v == 65535), "grande: {:?}", grid);

        // Figura minúscula ampliada 10^19 veces: un cuadrado unidad pasa a
        // ocupar 10^19 píxeles y cubre toda la región.
        let mut small = PathBuilder::new();
        small.rect(Rect::new(0.0, 0.0, 1.0, 1.0));
        let matrix = Matrix::scale(1e19, 1e19);
        let grid = fill_path(small, &matrix, &region, FillRule::NonZero);
        assert!(grid.iter().all(|&v| v == 65535), "pequeña: {:?}", grid);
    }

    #[test]
    fn bands_match_whole_region() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn unit(&mut self) -> f64 {
                (self.next() >> 11) as f64 / ((1u64 << 53) as f64)
            }
        }
        let mut rng = Rng(0xfeed_face_cafe_beef);
        for case in 0..30 {
            let mut b = PathBuilder::new();
            let count = 3 + rng.next() as usize % 6;
            let cx = 4.0 + rng.unit() * 4.0;
            let cy = 4.0 + rng.unit() * 4.0;
            b.move_to(Point::new(cx + 3.0, cy));
            for k in 1..count {
                let angle = std::f64::consts::TAU * k as f64 / count as f64;
                let rad = 1.0 + rng.unit() * 4.0;
                b.line_to(Point::new(cx + rad * angle.cos(), cy + rad * angle.sin()));
            }
            b.close();
            let matrix = Matrix::new(1.0, 0.2, -0.1, 0.9, 0.5, 0.25);
            let rule = if case % 2 == 0 {
                FillRule::NonZero
            } else {
                FillRule::EvenOdd
            };
            let full_region = Region {
                x0: 0,
                y0: 0,
                x1: 16,
                y1: 16,
            };
            let full = fill_path(b.clone(), &matrix, &full_region, rule);
            let cuts = [0, 3, 4, 9, 11, 16];
            let mut banded = vec![0u16; 16 * 16];
            for pair in cuts.windows(2) {
                let band = Region {
                    x0: 0,
                    y0: pair[0],
                    x1: 16,
                    y1: pair[1],
                };
                let g = fill_path(b.clone(), &matrix, &band, rule);
                let w = band.width() as usize;
                for yy in 0..band.height() as usize {
                    for xx in 0..w {
                        banded[(pair[0] as usize + yy) * 16 + xx] = g[yy * w + xx];
                    }
                }
            }
            for i in 0..16 * 16 {
                assert!(
                    full[i].abs_diff(banded[i]) <= 1,
                    "caso {case} píxel {i}: {} contra {}",
                    full[i],
                    banded[i]
                );
            }
        }
    }

    #[test]
    fn curves_match_exact_sampling() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 12,
            y1: 12,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(1.0, 1.0));
        b.cubic_to(
            Point::new(9.0, 0.5),
            Point::new(11.0, 12.0),
            Point::new(2.0, 11.0),
        );
        b.line_to(Point::new(1.0, 6.0));
        b.cubic_to(
            Point::new(6.0, 6.5),
            Point::new(6.0, 3.5),
            Point::new(1.0, 3.0),
        );
        b.close();
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let grid = fill_path(b.clone(), &Matrix::identity(), &region, rule);
            let reference = sample_fill_exact(&b, &Matrix::identity(), &region, rule, 1024);
            let mut sum = 0.0;
            for (&g, &r) in grid.iter().zip(reference.iter()) {
                sum += (f64::from(g) / 65535.0 - r).abs();
            }
            let mean = sum / reference.len() as f64;
            assert!(mean < 0.02, "curvas: media {mean}");
        }
    }

    #[test]
    fn random_polygons_match_exact_sampling() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn unit(&mut self) -> f64 {
                (self.next() >> 11) as f64 / ((1u64 << 53) as f64)
            }
        }
        let mut rng = Rng(0x1234_5678_9abc_def1);
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 12,
            y1: 12,
        };
        let mut total_diff = 0.0;
        let mut count = 0usize;
        for case in 0..24 {
            let vertices = 3 + (rng.next() as usize % 5);
            let mut b = PathBuilder::new();
            let first = Point::new(rng.unit() * 10.0 + 1.0, rng.unit() * 10.0 + 1.0);
            b.move_to(first);
            let mut debug_pts = vec![first];
            for _ in 1..vertices {
                let p = Point::new(rng.unit() * 10.0 + 1.0, rng.unit() * 10.0 + 1.0);
                debug_pts.push(p);
                b.line_to(p);
            }
            b.close();
            let rule = if case % 2 == 0 {
                FillRule::NonZero
            } else {
                FillRule::EvenOdd
            };
            let grid = fill_path(b.clone(), &Matrix::identity(), &region, rule);
            let reference = sample_fill_exact(&b, &Matrix::identity(), &region, rule, 512);
            let mut case_sum = 0.0;
            let mut case_count = 0;
            for (i, &r) in reference.iter().enumerate() {
                let got = f64::from(grid[i]) / 65535.0;
                let diff = (got - r).abs();
                case_sum += diff;
                case_count += 1;
                assert!(
                    diff < 0.12,
                    "caso {case}, píxel {i} ({}, {}): nuestro {got} contra muestra {r}, puntos {:?}",
                    i % 12,
                    i / 12,
                    debug_pts
                );
            }
            total_diff += case_sum / case_count as f64;
            count += 1;
        }
        let mean = total_diff / count as f64;
        assert!(mean < 0.02, "diferencia media {mean}");
    }
    #[test]
    fn holes_and_orientation_rules() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 4,
        };
        let mut opposite = PathBuilder::new();
        opposite.rect(Rect::new(0.0, 0.0, 4.0, 4.0));
        opposite.move_to(Point::new(1.0, 1.0));
        opposite.line_to(Point::new(1.0, 3.0));
        opposite.line_to(Point::new(3.0, 3.0));
        opposite.line_to(Point::new(3.0, 1.0));
        opposite.close();
        let nz = fill_path(
            opposite.clone(),
            &Matrix::identity(),
            &region,
            FillRule::NonZero,
        );
        let eo = fill_path(
            opposite.clone(),
            &Matrix::identity(),
            &region,
            FillRule::EvenOdd,
        );
        for rule_grid in [&nz, &eo] {
            assert_eq!(rule_grid[0], 65535);
            assert_eq!(rule_grid[5], 0);
            assert_eq!(rule_grid[10], 0);
            assert_eq!(rule_grid[1], 65535);
        }
        let mut same = PathBuilder::new();
        same.rect(Rect::new(0.0, 0.0, 4.0, 4.0));
        same.rect(Rect::new(1.0, 1.0, 3.0, 3.0));
        let nz_same = fill_path(
            same.clone(),
            &Matrix::identity(),
            &region,
            FillRule::NonZero,
        );
        let eo_same = fill_path(same, &Matrix::identity(), &region, FillRule::EvenOdd);
        assert_eq!(nz_same[5], 65535);
        assert_eq!(nz_same[10], 65535);
        assert_eq!(eo_same[5], 0);
        assert_eq!(eo_same[10], 0);
    }

    #[test]
    fn shared_edge_has_no_seam() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 2,
        };
        let mut b = PathBuilder::new();
        b.rect(Rect::new(0.0, 0.0, 2.0, 2.0));
        b.rect(Rect::new(2.0, 0.0, 4.0, 2.0));
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let grid = fill_path(b.clone(), &Matrix::identity(), &region, rule);
            assert!(grid.iter().all(|&v| v == 65535), "regla {rule:?}: {grid:?}");
        }
    }

    #[test]
    fn span_layout_and_reuse() {
        assert!(std::mem::size_of::<Span>() <= 16);
        let region = Region {
            x0: 1,
            y0: 2,
            x1: 9,
            y1: 8,
        };
        let mut b = PathBuilder::new();
        b.rect(Rect::new(2.25, 3.5, 6.75, 6.25));
        let mut store = crate::scene::PathStore::new();
        let id = store.add(b.finish());
        let path = store.get(id).unwrap();
        let mut lines = Vec::new();
        flatten::flatten(path, &Matrix::identity(), &region, &mut lines);
        let mut rasterizer = Rasterizer::new();
        let mut cov = Coverage::new();
        rasterizer.fill(&lines, FillRule::NonZero, &region, &mut cov);
        let mut last_y = 0u32;
        let mut last_x_end = 0u32;
        for span in cov.spans() {
            assert!(span.len > 0);
            if span.y == last_y {
                assert!(span.x >= last_x_end, "tramos solapados o desordenados");
            } else {
                assert!(span.y > last_y, "filas desordenadas");
            }
            last_y = span.y;
            last_x_end = span.x + span.len;
            if span.is_full() {
                assert_eq!(cov.alpha_of(span, 0), FULL_ALPHA);
            }
        }
        // Reutilizar la cobertura no falla y deja los mismos tramos.
        let snapshot: Vec<(u32, u32, u32)> =
            cov.spans().iter().map(|s| (s.y, s.x, s.len)).collect();
        rasterizer.fill(&lines, FillRule::NonZero, &region, &mut cov);
        let again: Vec<(u32, u32, u32)> = cov.spans().iter().map(|s| (s.y, s.x, s.len)).collect();
        assert_eq!(snapshot, again);
        cov.clear();
        assert!(cov.is_empty());
    }

    #[test]
    fn rect_clipped_by_region_matches_product() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 5,
            y1: 4,
        };
        let grid = fill_path(
            rect_path(-1.5, -0.5, 3.25, 2.75),
            &Matrix::identity(),
            &region,
            FillRule::NonZero,
        );
        for y in 0..4 {
            for x in 0..5 {
                let fx = (3.25_f64.min(x as f64 + 1.0) - 0.0_f64.max(x as f64)).clamp(0.0, 1.0);
                let fy = (2.75_f64.min(y as f64 + 1.0) - 0.0_f64.max(y as f64)).clamp(0.0, 1.0);
                let expected = quantize(fx * fy);
                assert!(grid[y * 5 + x].abs_diff(expected) <= 1);
            }
        }
    }

    #[test]
    fn many_edges_big_rows_match_exact_sampling() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn unit(&mut self) -> f64 {
                (self.next() >> 11) as f64 / ((1u64 << 53) as f64)
            }
        }
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 14,
            y1: 12,
        };
        let mut rng = Rng(0x1357_9bdf_2468_ace0);
        let mut b = PathBuilder::new();
        // 90 triángulos largos que se cruzan en las mismas filas: obliga al
        // camino general de filas grandes.
        for k in 0..90 {
            let cx = 1.0 + rng.unit() * 12.0;
            let cy = 1.0 + rng.unit() * 10.0;
            let mut pts = Vec::new();
            for j in 0..3 {
                let angle = j as f64 * std::f64::consts::TAU / 3.0 + k as f64 * 0.17;
                let rad = 6.0 + rng.unit() * 5.0;
                pts.push(Point::new(cx + rad * angle.cos(), cy + rad * angle.sin()));
            }
            if k % 2 == 0 {
                pts.reverse();
            }
            b.move_to(pts[0]);
            b.line_to(pts[1]);
            b.line_to(pts[2]);
            b.close();
        }
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let grid = fill_path(b.clone(), &Matrix::identity(), &region, rule);
            let reference = sample_fill_exact(&b, &Matrix::identity(), &region, rule, 1024);
            let mut sum = 0.0;
            let mut worst = 0.0f64;
            for (&g, &r) in grid.iter().zip(reference.iter()) {
                let diff = (f64::from(g) / 65535.0 - r).abs();
                sum += diff;
                worst = worst.max(diff);
            }
            let mean = sum / reference.len() as f64;
            assert!(mean < 0.03, "regla {rule:?}: media {mean}, peor {worst}");
        }
    }

    fn bowtie_path() -> PathBuilder {
        // Lazo simétrico en área: dos triángulos de área 42/325 cada uno;
        // las dos diagonales se cruzan en y = 5.5/13, no en un cuarto ni en
        // la mitad de la fila.
        let mut b = PathBuilder::new();
        b.move_to(Point::new(0.1, 0.1));
        b.line_to(Point::new(0.9, 0.8));
        b.line_to(Point::new(0.1, 0.7));
        b.line_to(Point::new(0.9, 0.1));
        b.close();
        b
    }

    #[test]
    fn small_row_crossings_are_cut_exactly() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 1,
            y1: 1,
        };
        let grid = fill_path(
            bowtie_path(),
            &Matrix::identity(),
            &region,
            FillRule::EvenOdd,
        );
        let expected = quantize(84.0 / 325.0);
        assert!(
            grid[0].abs_diff(expected) <= 1,
            "cobertura {} contra {}",
            grid[0],
            expected
        );
    }

    #[test]
    fn general_column_crossings_are_cut_exactly() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 120,
            y1: 1,
        };
        let mut b = bowtie_path();
        // 35 triángulos lejanos en la misma fila: fuerzan el camino general
        // de filas grandes sin tocar el píxel (0,0).
        for k in 0..35 {
            let x = 10.0 + k as f64 * 3.0;
            b.move_to(Point::new(x, 0.1));
            b.line_to(Point::new(x + 0.5, 0.1));
            b.line_to(Point::new(x + 0.25, 0.9));
            b.close();
        }
        let grid = fill_path(b, &Matrix::identity(), &region, FillRule::EvenOdd);
        let expected = quantize(84.0 / 325.0);
        assert!(
            grid[0].abs_diff(expected) <= 1,
            "cobertura {} contra {}",
            grid[0],
            expected
        );
    }
    #[test]
    fn dense_figures_match_many_sample_reference() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn unit(&mut self) -> f64 {
                (self.next() >> 11) as f64 / (1u64 << 53) as f64
            }
            fn range(&mut self, lo: f64, hi: f64) -> f64 {
                lo + (hi - lo) * self.unit()
            }
        }
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 16,
            y1: 16,
        };
        let samples = 2048usize;
        let mut rng = Rng(0x51e3_a7c9_2d4b_8f61);
        for case in 0..5 {
            let mut b = PathBuilder::new();
            match case {
                0 => {
                    // Agujas que se cruzan en todas las direcciones.
                    for _ in 0..28 {
                        let (cx, cy) = (rng.range(0.0, 16.0), rng.range(0.0, 16.0));
                        let angle = rng.range(0.0, std::f64::consts::TAU);
                        let len = rng.range(4.0, 15.0);
                        let half = rng.range(0.02, 0.16);
                        let (ux, uy) = (angle.cos(), angle.sin());
                        let (nx, ny) = (-uy * half, ux * half);
                        b.move_to(Point::new(cx + nx, cy + ny));
                        b.line_to(Point::new(cx + ux * len, cy + uy * len));
                        b.line_to(Point::new(cx - nx, cy - ny));
                        b.close();
                    }
                }
                1 => {
                    // Estrellas que se cruzan.
                    for _ in 0..5 {
                        let (cx, cy) = (rng.range(4.0, 12.0), rng.range(4.0, 12.0));
                        let n = 5 + 2 * (rng.next() as usize % 4);
                        let step = 2 + (rng.next() as usize % 2);
                        let radius = rng.range(3.0, 7.5);
                        for i in 0..n {
                            let t = i as f64
                                * rng.range(0.9, 1.1)
                                * std::f64::consts::TAU
                                * step as f64
                                / n as f64;
                            let p = Point::new(cx + radius * t.cos(), cy + radius * t.sin());
                            if i == 0 {
                                b.move_to(p);
                            } else {
                                b.line_to(p);
                            }
                        }
                        b.close();
                    }
                }
                2 => {
                    // Peine casi vertical.
                    for j in 0..42 {
                        let x = 0.2 + j as f64 * 0.37;
                        let lean = rng.range(-0.25, 0.25);
                        let half = rng.range(0.01, 0.08);
                        b.move_to(Point::new(x - half, -1.0));
                        b.line_to(Point::new(x + half, -1.0));
                        b.line_to(Point::new(x + lean, 17.0));
                        b.close();
                    }
                }
                3 => {
                    // Peine casi horizontal.
                    for j in 0..36 {
                        let y = 7.2 + j as f64 * 0.045;
                        let thick = rng.range(0.01, 0.06);
                        let tilt = rng.range(-0.4, 0.4);
                        b.move_to(Point::new(-1.0, y));
                        b.line_to(Point::new(-1.0, y + thick));
                        b.line_to(Point::new(17.0, y + tilt));
                        b.close();
                    }
                }
                _ => {
                    // Bordes repetidos y coincidentes.
                    let mut shapes: Vec<Vec<(f64, f64)>> = Vec::new();
                    for _ in 0..6 {
                        let (cx, cy) = (rng.range(3.0, 13.0), rng.range(3.0, 13.0));
                        let n = 5 + (rng.next() as usize % 4);
                        let radius = rng.range(2.0, 6.0);
                        let pts: Vec<(f64, f64)> = (0..n)
                            .map(|i| {
                                let t = i as f64 * std::f64::consts::TAU / n as f64;
                                (cx + radius * t.cos(), cy + radius * t.sin())
                            })
                            .collect();
                        shapes.push(pts);
                    }
                    for (index, pts) in shapes.iter().enumerate() {
                        let copies = if index % 2 == 0 { 2 } else { 3 };
                        for copy in 0..copies {
                            let reverse = copy == 1 && index % 4 == 1;
                            let iter: Box<dyn Iterator<Item = &(f64, f64)>> = if reverse {
                                Box::new(pts.iter().rev())
                            } else {
                                Box::new(pts.iter())
                            };
                            for (i, &(x, y)) in iter.enumerate() {
                                if i == 0 {
                                    b.move_to(Point::new(x, y));
                                } else {
                                    b.line_to(Point::new(x, y));
                                }
                            }
                            b.close();
                        }
                    }
                }
            }
            for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                let grid = fill_path(b.clone(), &Matrix::identity(), &region, rule);
                let reference = sample_fill_exact(&b, &Matrix::identity(), &region, rule, samples);
                let mut sum = 0.0f64;
                let mut worst = 0.0f64;
                for (&g, &r) in grid.iter().zip(reference.iter()) {
                    let diff = (f64::from(g) / 65535.0 - r).abs();
                    sum += diff;
                    worst = worst.max(diff);
                }
                let mean = sum / reference.len() as f64;
                assert!(
                    worst <= 1.0 / 32.0,
                    "caso {case} regla {rule:?}: peor {worst} > 1/32"
                );
                assert!(
                    mean <= 1.0 / 255.0,
                    "caso {case} regla {rule:?}: media {mean} > 1/255"
                );
            }
        }
    }
    fn clip_tri_cell(pts: &[(f64, f64); 3], x: f64, y: f64) -> f64 {
        let mut poly: Vec<(f64, f64)> = pts.to_vec();
        for (axis, bound, keep_ge) in [
            (0, x, true),
            (0, x + 1.0, false),
            (1, y, true),
            (1, y + 1.0, false),
        ] {
            let mut out = Vec::with_capacity(poly.len() + 2);
            for i in 0..poly.len() {
                let a = poly[i];
                let b = poly[(i + 1) % poly.len()];
                let va = if axis == 0 { a.0 } else { a.1 };
                let vb = if axis == 0 { b.0 } else { b.1 };
                let ia = if keep_ge { va >= bound } else { va <= bound };
                let ib = if keep_ge { vb >= bound } else { vb <= bound };
                if ia {
                    out.push(a);
                }
                if ia != ib {
                    let t = (bound - va) / (vb - va);
                    out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
                }
            }
            poly = out;
            if poly.len() < 3 {
                return 0.0;
            }
        }
        let mut area = 0.0;
        for i in 0..poly.len() {
            let p = poly[i];
            let q = poly[(i + 1) % poly.len()];
            area += p.0 * q.1 - q.0 * p.1;
        }
        (area * 0.5).abs()
    }

    #[test]
    fn dense_fallback_respects_subpath_area_bounds() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn unit(&mut self) -> f64 {
                (self.next() >> 11) as f64 / (1u64 << 53) as f64
            }
            fn range(&mut self, a: f64, b: f64) -> f64 {
                a + (b - a) * self.unit()
            }
        }
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 32,
            y1: 1,
        };
        let eps = 1.0 / 255.0;
        for (config, seed) in [
            (0usize, 0x9e37_79b9_7f4a_7c15u64),
            (1, 0x9e37_79b9_7f4a_7c15),
            (0, 0x1234_5678_9abc_def1),
            (1, 0x1234_5678_9abc_def1),
        ] {
            let mut rng = Rng(seed);
            let mut tris = Vec::new();
            let mut b = PathBuilder::new();
            for _ in 0..2200 {
                let x = rng.range(1.0, 30.0);
                let half = rng.range(0.01, 0.1);
                let (y, thick) = if config == 0 {
                    (rng.range(0.0, 0.75), rng.range(0.06, 0.25))
                } else {
                    (rng.range(-0.1, 0.1), rng.range(0.8, 1.4))
                };
                let mut t = [
                    (x - half, y),
                    (x + half, y),
                    (x + rng.range(-0.2, 0.2), y + thick),
                ];
                let area =
                    (t[1].0 - t[0].0) * (t[2].1 - t[0].1) - (t[1].1 - t[0].1) * (t[2].0 - t[0].0);
                if area < 0.0 {
                    t.swap(1, 2);
                }
                b.move_to(Point::new(t[0].0, t[0].1));
                b.line_to(Point::new(t[1].0, t[1].1));
                b.line_to(Point::new(t[2].0, t[2].1));
                b.close();
                tris.push(t);
            }
            let grid = fill_path(b, &Matrix::identity(), &region, FillRule::NonZero);
            for yy in 0..1 {
                for xx in 0..32 {
                    let mut sum = 0.0;
                    let mut max = 0.0f64;
                    for t in &tris {
                        let a = clip_tri_cell(t, xx as f64, yy as f64);
                        sum += a;
                        max = max.max(a);
                    }
                    let got = f64::from(grid[yy * 32 + xx]) / 65535.0;
                    let lo = (max - eps).max(0.0);
                    let hi = (sum.min(1.0) + eps).min(1.0);
                    assert!(
                        got >= lo && got <= hi,
                        "config {config}, semilla {seed:#x}, píxel ({xx},{yy}): {got:.4} fuera de [{lo:.4},{hi:.4}]"
                    );
                }
            }
        }
    }

    fn add_dense_fillers(b: &mut PathBuilder, count: usize, tris: &mut Vec<[(f64, f64); 3]>) {
        for k in 0..count {
            let x = 100.0 + k as f64 * 0.9;
            let t = [(x - 0.2, 0.9), (x + 0.2, 0.9), (x, 0.1)];
            b.move_to(Point::new(t[0].0, t[0].1));
            b.line_to(Point::new(t[1].0, t[1].1));
            b.line_to(Point::new(t[2].0, t[2].1));
            b.close();
            tris.push(t);
        }
    }

    fn dense_hole_path(
        hole_opposite: bool,
        count: usize,
    ) -> (PathBuilder, Region, Vec<[(f64, f64); 3]>) {
        let mut b = PathBuilder::new();
        b.move_to(Point::new(0.0, 0.0));
        b.line_to(Point::new(20.0, 0.0));
        b.line_to(Point::new(20.0, 3.0));
        b.line_to(Point::new(0.0, 3.0));
        b.close();
        if hole_opposite {
            b.move_to(Point::new(4.0, 0.375));
            b.line_to(Point::new(4.0, 0.6875));
            b.line_to(Point::new(8.0, 0.6875));
            b.line_to(Point::new(8.0, 0.375));
        } else {
            b.move_to(Point::new(4.0, 0.375));
            b.line_to(Point::new(8.0, 0.375));
            b.line_to(Point::new(8.0, 0.6875));
            b.line_to(Point::new(4.0, 0.6875));
        }
        b.close();
        let mut tris = Vec::new();
        add_dense_fillers(&mut b, count, &mut tris);
        let width = (100.0 + count as f64 * 0.9 + 2.0).ceil() as i32;
        let region = Region {
            x0: 0,
            y0: 0,
            x1: width,
            y1: 3,
        };
        (b, region, tris)
    }

    fn dense_hole_reference(region: &Region, tris: &[[(f64, f64); 3]]) -> Vec<f64> {
        let big = [(0.0, 0.0), (20.0, 0.0), (20.0, 3.0), (0.0, 3.0)];
        let hole = [(4.0, 0.375), (8.0, 0.375), (8.0, 0.6875), (4.0, 0.6875)];
        let w = region.width() as usize;
        let h = region.height() as usize;
        let mut area = vec![0.0f64; w * h];
        for row in 0..h {
            for col in 0..w {
                let (x, y) = (col as f64, row as f64);
                let a = clip_polygon_area(&big, x, y, x + 1.0, y + 1.0)
                    - clip_polygon_area(&hole, x, y, x + 1.0, y + 1.0);
                area[row * w + col] += a;
            }
        }
        for t in tris {
            let (mut xmin, mut xmax, mut ymin, mut ymax) = (
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
            );
            for &(x, y) in t {
                xmin = xmin.min(x);
                xmax = xmax.max(x);
                ymin = ymin.min(y);
                ymax = ymax.max(y);
            }
            let c0 = (xmin.floor() as i64).max(0) as usize;
            let c1 = (xmax.ceil() as i64).min(w as i64) as usize;
            let r0 = (ymin.floor() as i64).max(0) as usize;
            let r1 = (ymax.ceil() as i64).min(h as i64) as usize;
            for row in r0..r1 {
                for col in c0..c1 {
                    let (x, y) = (col as f64, row as f64);
                    area[row * w + col] += clip_polygon_area(t, x, y, x + 1.0, y + 1.0);
                }
            }
        }
        area
    }

    fn assert_matches_reference(
        grid: &[u16],
        reference: &[f64],
        width: usize,
        height: usize,
        col_end: usize,
        tolerance: f64,
        label: &str,
    ) {
        let mut worst = 0.0f64;
        for row in 0..height {
            for col in 0..col_end.min(width) {
                let idx = row * width + col;
                let got = f64::from(grid[idx]) / 65535.0;
                let diff = (got - reference[idx].clamp(0.0, 1.0)).abs();
                worst = worst.max(diff);
                assert!(
                    diff <= tolerance,
                    "{label}: ({col},{row}) {got:.5} contra {:.5}, diff {diff:.5} > {tolerance:.5}",
                    reference[idx]
                );
            }
        }
        assert!(worst <= tolerance);
    }

    #[test]
    fn dense_light_even_odd_thin_hole_matches_clip() {
        let (b, region, tris) = dense_hole_path(false, 11_000);
        let grid = fill_path(b, &Matrix::identity(), &region, FillRule::EvenOdd);
        let reference = dense_hole_reference(&region, &tris);
        let (w, h) = (region.width() as usize, region.height() as usize);
        assert_matches_reference(&grid, &reference, w, h, 24, 1.0 / 255.0, "even-odd");
    }

    #[test]
    fn dense_light_nonzero_opposite_thin_hole_matches_clip() {
        let (b, region, tris) = dense_hole_path(true, 11_000);
        let grid = fill_path(b, &Matrix::identity(), &region, FillRule::NonZero);
        let reference = dense_hole_reference(&region, &tris);
        let (w, h) = (region.width() as usize, region.height() as usize);
        assert_matches_reference(&grid, &reference, w, h, 24, 1.0 / 255.0, "nonzero opuesto");
    }

    #[test]
    fn dense_budget_thin_figures_match_clip() {
        let (b, region, tris) = dense_hole_path(true, 1_400);
        let reference = dense_hole_reference(&region, &tris);
        let (w, h) = (region.width() as usize, region.height() as usize);
        for rule in [FillRule::EvenOdd, FillRule::NonZero] {
            let grid = fill_path(b.clone(), &Matrix::identity(), &region, rule);
            assert_matches_reference(
                &grid,
                &reference,
                w,
                h,
                w,
                1.0 / 255.0,
                &format!("presupuesto {rule:?}"),
            );
        }
    }
}
