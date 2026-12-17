//! Cobertura exacta por píxel del camino rápido.
//!
//! El relleno acumula el área real de la figura dentro de cada píxel. Los
//! píxeles sencillos usan el área con signo; los que tienen aristas que se
//! solapan en altura o vueltas fuera de `{0, ±1}` se resuelven por franjas
//! horizontales con la regla de relleno aplicada de izquierda a derecha.

use super::flatten::clip_line_raw;
pub use super::flatten::{Line, Region};
use crate::scene::FillRule;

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
    fn push_full(&mut self, y: u32, x: u32, len: u32) {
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
    fn push_alpha(&mut self, y: u32, x: u32, alpha: u16) {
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
    fn push_alpha_repeat(&mut self, y: u32, x: u32, len: u32, alpha: u16) {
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

fn radix_sort_u64(data: &mut [u64], tmp: &mut [u64]) {
    const BUCKETS: usize = 2048;
    const MASK: u64 = (BUCKETS - 1) as u64;
    let mut counts = [0u32; BUCKETS];
    for pass in 0..6 {
        let shift = pass * 11;
        counts.fill(0);
        if pass % 2 == 0 {
            for &v in data.iter() {
                counts[((v >> shift) & MASK) as usize] += 1;
            }
            let mut sum = 0u32;
            for c in &mut counts {
                let k = *c;
                *c = sum;
                sum += k;
            }
            for &v in data.iter() {
                let b = ((v >> shift) & MASK) as usize;
                tmp[counts[b] as usize] = v;
                counts[b] += 1;
            }
        } else {
            for &v in tmp.iter() {
                counts[((v >> shift) & MASK) as usize] += 1;
            }
            let mut sum = 0u32;
            for c in &mut counts {
                let k = *c;
                *c = sum;
                sum += k;
            }
            for &v in tmp.iter() {
                let b = ((v >> shift) & MASK) as usize;
                data[counts[b] as usize] = v;
                counts[b] += 1;
            }
        }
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
            .rasterize(rule, width as usize, height as usize, out);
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

#[derive(Debug, Clone, Copy)]
struct Edge {
    /// Extremo con `y` menor.
    y0: f64,
    y1: f64,
    x0: f64,
    slope: f64,
    /// +1 si va hacia `y` creciente, -1 si va hacia `y` decreciente.
    dir: i32,
    row0: u32,
    row1: u32,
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
    height: f64,
    xmin: f64,
    xmax: f64,
    dir: i32,
    c_min: i64,
    c_max: i64,
    full_start: i64,
}

impl RowEdge {
    #[inline]
    fn x_at(&self, y: f64) -> f64 {
        self.xa + (y - self.ya) * self.slope
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct PixelSeg {
    sy0: f64,
    sy1: f64,
    x0: f64,
    x1: f64,
    dir: i32,
}

#[derive(Debug, Clone, Copy)]
struct StripLine {
    x_mid: f64,
    x0: f64,
    x1: f64,
    dir: i32,
}

#[derive(Default)]
struct WindingTree {
    breaks: Vec<f64>,
    min: Vec<i32>,
    max: Vec<i32>,
    add: Vec<i32>,
    values: Vec<i32>,
    nseg: usize,
    fast: bool,
}

impl WindingTree {
    fn prepare(&mut self) {
        self.breaks.sort_by(|a, b| a.total_cmp(b));
        self.breaks.dedup();
        if self.breaks.len() < 2 {
            self.breaks.clear();
            self.breaks.push(0.0);
            self.breaks.push(1.0);
        }
        self.nseg = self.breaks.len() - 1;
        self.fast = self.nseg <= 24;
        if self.fast {
            self.values.clear();
            self.values.resize(self.nseg, 0);
            self.min.clear();
            self.max.clear();
            self.add.clear();
        } else {
            let size = 4 * self.nseg + 4;
            self.min.clear();
            self.min.resize(size, 0);
            self.max.clear();
            self.max.resize(size, 0);
            self.add.clear();
            self.add.resize(size, 0);
            self.values.clear();
        }
    }

    fn add_range(&mut self, ql: usize, qr: usize, value: i32) {
        if ql < qr && self.nseg > 0 {
            if self.fast {
                for slot in &mut self.values[ql..qr.min(self.nseg)] {
                    *slot += value;
                }
            } else {
                let n = self.nseg;
                self.add_range_rec(1, 0, n, ql, qr, value);
            }
        }
    }

    fn add_range_rec(
        &mut self,
        node: usize,
        left: usize,
        right: usize,
        ql: usize,
        qr: usize,
        value: i32,
    ) {
        if ql <= left && right <= qr {
            self.add[node] += value;
            self.min[node] += value;
            self.max[node] += value;
            return;
        }
        let mid = (left + right) >> 1;
        if ql < mid {
            self.add_range_rec(node << 1, left, mid, ql, qr, value);
        }
        if qr > mid {
            self.add_range_rec(node << 1 | 1, mid, right, ql, qr, value);
        }
        let lazy = self.add[node];
        self.min[node] = lazy + self.min[node << 1].min(self.min[node << 1 | 1]);
        self.max[node] = lazy + self.max[node << 1].max(self.max[node << 1 | 1]);
    }

    fn query_range(&self, ql: usize, qr: usize) -> (i32, i32) {
        if ql >= qr || self.nseg == 0 {
            return (0, 0);
        }
        if self.fast {
            let qr = qr.min(self.nseg);
            if ql >= qr {
                return (0, 0);
            }
            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            for &v in &self.values[ql..qr] {
                lo = lo.min(v);
                hi = hi.max(v);
            }
            return (lo, hi);
        }
        let n = self.nseg;
        self.query_rec(1, 0, n, ql, qr, 0)
    }

    fn query_rec(
        &self,
        node: usize,
        left: usize,
        right: usize,
        ql: usize,
        qr: usize,
        acc: i32,
    ) -> (i32, i32) {
        if ql <= left && right <= qr {
            return (self.min[node] + acc, self.max[node] + acc);
        }
        let mid = (left + right) >> 1;
        let next_acc = acc + self.add[node];
        let mut lo = i32::MAX;
        let mut hi = i32::MIN;
        if ql < mid {
            let (a, b) = self.query_rec(node << 1, left, mid, ql, qr, next_acc);
            lo = lo.min(a);
            hi = hi.max(b);
        }
        if qr > mid {
            let (a, b) = self.query_rec(node << 1 | 1, mid, right, ql, qr, next_acc);
            lo = lo.min(a);
            hi = hi.max(b);
        }
        (lo, hi)
    }

    fn collect_changes(&self, out: &mut Vec<f64>) {
        if self.nseg > 1 {
            let n = self.nseg;
            self.collect_changes_rec(1, 0, n, 0, out);
        }
    }

    fn collect_changes_rec(
        &self,
        node: usize,
        left: usize,
        right: usize,
        acc: i32,
        out: &mut Vec<f64>,
    ) -> (i32, i32) {
        let lo = self.min[node] + acc;
        let hi = self.max[node] + acc;
        if lo == hi || right - left == 1 {
            return (lo, hi);
        }
        let mid = (left + right) >> 1;
        let next = acc + self.add[node];
        let (first_left, last_left) = self.collect_changes_rec(node << 1, left, mid, next, out);
        let (first_right, last_right) =
            self.collect_changes_rec(node << 1 | 1, mid, right, next, out);
        if last_left != first_right {
            out.push(self.breaks[mid]);
        }
        (first_left, last_right)
    }

    fn y_range_indices(&self, y0: f64, y1: f64) -> (usize, usize) {
        if self.nseg == 0 || y1 <= y0 {
            return (0, 0);
        }
        let ql = self
            .breaks
            .partition_point(|&b| b <= y0)
            .saturating_sub(1)
            .min(self.nseg);
        let qr = self.breaks.partition_point(|&b| b < y1).min(self.nseg);
        (ql, qr)
    }

    fn range_min_max(&self, y0: f64, y1: f64) -> (i32, i32) {
        let (ql, qr) = self.y_range_indices(y0, y1);
        self.query_range(ql, qr)
    }

    fn point_value(&self, y: f64) -> i32 {
        if self.nseg == 0 {
            return 0;
        }
        let idx = self
            .breaks
            .partition_point(|&b| b <= y)
            .saturating_sub(1)
            .min(self.nseg - 1);
        if self.fast {
            return self.values[idx];
        }
        let n = self.nseg;
        let mut node = 1usize;
        let mut left = 0usize;
        let mut right = n;
        let mut acc = 0i32;
        loop {
            if right - left == 1 {
                return acc + self.add[node];
            }
            acc += self.add[node];
            let mid = (left + right) >> 1;
            if idx < mid {
                node <<= 1;
                right = mid;
            } else {
                node = node << 1 | 1;
                left = mid;
            }
        }
    }

    fn measure(&self, rule: FillRule) -> f64 {
        if self.nseg == 0 {
            return 0.0;
        }
        if self.fast {
            let mut total = 0.0;
            for i in 0..self.nseg {
                if rule_inside(rule, self.values[i]) {
                    total += self.breaks[i + 1] - self.breaks[i];
                }
            }
            return total;
        }
        let n = self.nseg;
        self.measure_rec(rule, 1, 0, n, 0)
    }

    fn measure_rec(&self, rule: FillRule, node: usize, left: usize, right: usize, acc: i32) -> f64 {
        let lo = self.min[node] + acc;
        let hi = self.max[node] + acc;
        let len = self.breaks[right] - self.breaks[left];
        match rule {
            FillRule::NonZero => {
                if lo > 0 || hi < 0 {
                    return len;
                }
                if lo == 0 && hi == 0 {
                    return 0.0;
                }
            }
            FillRule::EvenOdd => {
                if lo == hi {
                    return if lo & 1 != 0 { len } else { 0.0 };
                }
            }
        }
        if right - left == 1 {
            return if rule_inside(rule, lo) { len } else { 0.0 };
        }
        let mid = (left + right) >> 1;
        let next_acc = acc + self.add[node];
        self.measure_rec(rule, node << 1, left, mid, next_acc)
            + self.measure_rec(rule, node << 1 | 1, mid, right, next_acc)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct SmallEvent {
    col: u32,
    delta: f64,
    point: f64,
}

#[derive(Default)]
struct Work {
    edges: Vec<Edge>,
    row_diff: Vec<i32>,
    row_offsets: Vec<u32>,
    row_cursor: Vec<u32>,
    row_entries: Vec<u32>,
    active_rows: Vec<u32>,
    row_edges: Vec<RowEdge>,
    row_inc: Vec<u64>,
    row_full: Vec<u64>,
    col_edges: Vec<u32>,
    tree: WindingTree,
    crit: Vec<f64>,
    pixel_segs: Vec<PixelSeg>,
    strip_lines: Vec<StripLine>,
    fast_lines: Vec<StripLine>,
    changes: Vec<f64>,
    slab_breaks: Vec<f64>,
    small_events: Vec<SmallEvent>,
    cells: Vec<f64>,
    slab_stack: Vec<(f64, f64, u8)>,
    break_bits: Vec<u64>,
    sort_tmp: Vec<u64>,
    start_masks: Vec<u64>,
    end_masks: Vec<u64>,
}

impl Work {
    fn set_edges(&mut self, lines: &[Line], width: f64, height: f64) {
        self.edges.clear();
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        for line in lines {
            let x0 = f64::from(line.x0);
            let y0 = f64::from(line.y0);
            let x1 = f64::from(line.x1);
            let y1 = f64::from(line.y1);
            if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
                continue;
            }
            if x0 >= 0.0
                && y0 >= 0.0
                && x1 >= 0.0
                && y1 >= 0.0
                && x0 <= width
                && x1 <= width
                && y0 <= height
                && y1 <= height
            {
                push_edge(&mut self.edges, x0, y0, x1, y1, height);
            } else {
                let edges = &mut self.edges;
                clip_line_raw(x0, y0, x1, y1, 0.0, 0.0, width, height, |ax, ay, bx, by| {
                    push_edge(edges, ax, ay, bx, by, height);
                });
            }
        }
    }

    fn rasterize(&mut self, rule: FillRule, width: usize, height: usize, out: &mut Coverage) {
        if self.edges.is_empty() || width == 0 || height == 0 {
            return;
        }
        let mut min_row = self.edges[0].row0;
        let mut max_row = self.edges[0].row1;
        for edge in &self.edges[1..] {
            min_row = min_row.min(edge.row0);
            max_row = max_row.max(edge.row1);
        }
        let _ = height;
        if self.edges.len() <= 12 {
            for row in min_row..=max_row {
                let row_f = row as f64;
                self.row_edges.clear();
                for edge in &self.edges {
                    if row < edge.row0 || row > edge.row1 {
                        continue;
                    }
                    let ya = (edge.y0 - row_f).max(0.0);
                    let yb = (edge.y1 - row_f).min(1.0);
                    if yb <= ya {
                        continue;
                    }
                    let xa = edge.x_at(row_f + ya);
                    let xb = edge.x_at(row_f + yb);
                    let xmin = xa.min(xb);
                    let xmax = xa.max(xb);
                    self.row_edges.push(RowEdge {
                        ya,
                        yb,
                        xa,
                        slope: edge.slope,
                        height: yb - ya,
                        xmin,
                        xmax,
                        dir: edge.dir,
                        c_min: xmin.floor() as i64,
                        c_max: xmax.ceil() as i64 - 1,
                        full_start: xmax.ceil() as i64,
                    });
                }
                if !self.row_edges.is_empty() {
                    self.process_row_small(row, rule, width as i64, out);
                }
            }
            return;
        }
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
        self.active_rows.clear();
        let mut running = 0i32;
        let mut total = 0u32;
        for r in 0..row_count {
            running += self.row_diff[r];
            self.row_offsets[r] = total;
            if running > 0 {
                self.active_rows.push(r as u32);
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

        for ai in 0..self.active_rows.len() {
            let row_rel = self.active_rows[ai];
            let row = min_row + row_rel;
            let start = self.row_offsets[row_rel as usize] as usize;
            let end = self.row_offsets[row_rel as usize + 1] as usize;
            self.row_edges.clear();
            let row_f = row as f64;
            for slot in start..end {
                let global = self.row_entries[slot] as usize;
                let edge = self.edges[global];
                let ya = (edge.y0 - row_f).max(0.0);
                let yb = (edge.y1 - row_f).min(1.0);
                if yb <= ya {
                    continue;
                }
                let xa = edge.x_at(row_f + ya);
                let xb = edge.x_at(row_f + yb);
                let xmin = xa.min(xb);
                let xmax = xa.max(xb);
                let c_min = xmin.floor() as i64;
                let c_max = xmax.ceil() as i64 - 1;
                let full_start = xmax.ceil() as i64;
                self.row_edges.push(RowEdge {
                    ya,
                    yb,
                    xa,
                    slope: edge.slope,
                    height: yb - ya,
                    xmin,
                    xmax,
                    dir: edge.dir,
                    c_min,
                    c_max,
                    full_start,
                });
            }
            if self.row_edges.len() <= 64 {
                self.process_row_small(row, rule, width as i64, out);
            } else {
                self.process_row(row, rule, width as i64, out);
            }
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

    fn process_row(&mut self, y: u32, rule: FillRule, width: i64, out: &mut Coverage) {
        let mut bits = std::mem::take(&mut self.break_bits);
        bits.clear();
        bits.push(0.0f64.to_bits());
        bits.push(1.0f64.to_bits());
        for edge in &self.row_edges {
            bits.push(edge.ya.to_bits());
            bits.push(edge.yb.to_bits());
        }
        if bits.len() < 32 {
            bits.sort_unstable();
        } else {
            let mut tmp = std::mem::take(&mut self.sort_tmp);
            tmp.clear();
            tmp.resize(bits.len(), 0);
            radix_sort_u64(&mut bits, &mut tmp);
            self.sort_tmp = tmp;
        }
        bits.dedup();
        let breaks = &mut self.tree.breaks;
        breaks.clear();
        breaks.extend(bits.iter().map(|&b| f64::from_bits(b)));
        self.break_bits = bits;
        self.tree.prepare();

        self.row_inc.clear();
        self.row_full.clear();
        {
            let row_edges = &self.row_edges;
            let row_inc = &mut self.row_inc;
            let row_full = &mut self.row_full;
            for (idx, edge) in row_edges.iter().enumerate() {
                let c0 = (edge.c_min.max(0)).min(width);
                let c1 = (edge.c_max.min(width - 1)).max(-1);
                if c0 <= c1 {
                    for c in c0..=c1 {
                        row_inc.push(((c as u64) << 32) | idx as u64);
                    }
                }
                if edge.full_start < width {
                    let col = edge.full_start.max(0);
                    row_full.push(((col as u64) << 32) | idx as u64);
                }
            }
        }
        self.row_inc.sort_unstable();
        self.row_full.sort_unstable();

        let mut inc_index = 0usize;
        let mut full_index = 0usize;
        let mut cursor = 0i64;
        let mut base_area = 0.0f64;

        loop {
            let next_inc = if inc_index < self.row_inc.len() {
                (self.row_inc[inc_index] >> 32) as i64
            } else {
                width
            };
            let next_full = if full_index < self.row_full.len() {
                (self.row_full[full_index] >> 32) as i64
            } else {
                width
            };
            let next_col = next_inc.min(next_full);
            if next_col >= width {
                break;
            }
            if cursor < next_col {
                let len = (next_col - cursor) as u32;
                self.emit_gap(cursor as u32, len, y, rule, out);
            }
            cursor = next_col;

            while full_index < self.row_full.len()
                && (self.row_full[full_index] >> 32) as i64 == cursor
            {
                let ei = (self.row_full[full_index] & 0xffff_ffff) as usize;
                let edge = self.row_edges[ei];
                let ia = self
                    .tree
                    .breaks
                    .binary_search_by(|p| p.total_cmp(&edge.ya))
                    .unwrap_or(0);
                let ib = self
                    .tree
                    .breaks
                    .binary_search_by(|p| p.total_cmp(&edge.yb))
                    .unwrap_or(self.tree.nseg);
                self.tree.add_range(ia, ib, edge.dir);
                base_area += f64::from(edge.dir) * edge.height;
                full_index += 1;
            }

            self.col_edges.clear();
            while inc_index < self.row_inc.len() && (self.row_inc[inc_index] >> 32) as i64 == cursor
            {
                self.col_edges
                    .push((self.row_inc[inc_index] & 0xffff_ffff) as u32);
                inc_index += 1;
            }
            if self.col_edges.is_empty() {
                self.emit_gap(cursor as u32, 1, y, rule, out);
            } else {
                let col_edges = std::mem::take(&mut self.col_edges);
                self.process_touched_column(cursor as u32, y, rule, base_area, &col_edges, out);
                self.col_edges = col_edges;
            }
            cursor += 1;
        }
        if cursor < width {
            let len = (width - cursor) as u32;
            self.emit_gap(cursor as u32, len, y, rule, out);
        }
    }

    fn emit_gap(&mut self, x: u32, len: u32, y: u32, rule: FillRule, out: &mut Coverage) {
        if len == 0 {
            return;
        }
        let fraction = self.tree.measure(rule);
        if fraction <= 0.0 {
            return;
        }
        if fraction >= 1.0 {
            out.push_full(y, x, len);
            return;
        }
        let alpha = quantize(fraction);
        if alpha == 0 {
            return;
        }
        if alpha == FULL_ALPHA {
            out.push_full(y, x, len);
        } else {
            out.push_alpha_repeat(y, x, len, alpha);
        }
    }

    fn process_touched_column(
        &mut self,
        col: u32,
        y: u32,
        rule: FillRule,
        base_area: f64,
        col_edges: &[u32],
        out: &mut Coverage,
    ) {
        let cf = f64::from(col);
        let mut signed_area = base_area;
        for &ei in col_edges {
            let edge = &self.row_edges[ei as usize];
            let a = cf + 1.0 - edge.x_at(edge.ya);
            let b = cf + 1.0 - edge.x_at(edge.yb);
            let integral = clamp_integral(a, b, edge.height);
            signed_area += f64::from(edge.dir) * integral;
        }
        let fast = if col_edges.len() == 1 {
            self.try_fast_single(cf, col_edges[0], signed_area)
        } else {
            self.try_fast_column(cf, col_edges, signed_area)
        };
        let coverage = if let Some(area) = fast {
            area.abs()
        } else {
            self.general_column(cf, col_edges, rule)
        };
        let alpha = quantize(coverage);
        if alpha == 0 {
            return;
        }
        if alpha == FULL_ALPHA {
            out.push_full(y, col, 1);
        } else {
            out.push_alpha(y, col, alpha);
        }
    }

    #[inline]
    fn try_fast_single(&mut self, col: f64, edge_index: u32, signed_area: f64) -> Option<f64> {
        let edge = self.row_edges[edge_index as usize];
        let c0 = col;
        let c1 = col + 1.0;
        let ya = edge.ya;
        let yb = edge.yb;
        let mut crit = [0.0f64; 6];
        let mut count = 4usize;
        crit[0] = 0.0;
        crit[1] = 1.0;
        crit[2] = ya;
        crit[3] = yb;
        if edge.slope != 0.0 {
            let y_c = ya + (c0 - edge.xa) / edge.slope;
            let y_c1 = ya + (c1 - edge.xa) / edge.slope;
            if y_c > ya && y_c < yb {
                crit[count] = y_c;
                count += 1;
            }
            if y_c1 > ya && y_c1 < yb {
                crit[count] = y_c1;
                count += 1;
            }
        }
        // Ordenar por inserción: como mucho seis valores.
        for i in 1..count {
            let value = crit[i];
            let mut j = i;
            while j > 0 && crit[j - 1] > value {
                crit[j] = crit[j - 1];
                j -= 1;
            }
            crit[j] = value;
        }
        let mut min_w = i32::MAX;
        let mut max_w = i32::MIN;
        let dir = edge.dir;
        let mut seg_ptr = 0usize;
        for i in 0..count - 1 {
            let v0 = crit[i];
            let v1 = crit[i + 1];
            if v1 <= v0 {
                continue;
            }
            let mid = 0.5 * (v0 + v1);
            let state: i8 = if mid <= ya || mid >= yb {
                0 // inactiva o a la derecha del píxel
            } else {
                let x = edge.x_at(mid);
                if x <= c0 {
                    1 // a la izquierda: suma `dir` en todo el píxel
                } else if x < c1 {
                    2 // dentro del píxel
                } else {
                    0
                }
            };
            let (bmin, bmax) = if self.tree.fast {
                let breaks = &self.tree.breaks;
                let values = &self.tree.values;
                while seg_ptr + 1 < breaks.len() && breaks[seg_ptr + 1] <= v0 {
                    seg_ptr += 1;
                }
                let mut s = seg_ptr;
                let mut lo = i32::MAX;
                let mut hi = i32::MIN;
                let end = self.tree.nseg;
                let mut found = false;
                while s < end && breaks[s] < v1 {
                    let val = values[s];
                    lo = lo.min(val);
                    hi = hi.max(val);
                    found = true;
                    s += 1;
                }
                if found { (lo, hi) } else { (0, 0) }
            } else {
                self.tree.range_min_max(v0, v1)
            };
            let (lo, hi) = match state {
                1 => (bmin + dir, bmax + dir),
                2 => {
                    if dir > 0 {
                        (bmin, bmax + dir)
                    } else {
                        (bmin + dir, bmax)
                    }
                }
                _ => (bmin, bmax),
            };
            if lo < min_w {
                min_w = lo;
            }
            if hi > max_w {
                max_w = hi;
            }
            if min_w < -1 || max_w > 1 || (min_w < 0 && max_w > 0) {
                return None;
            }
        }
        if (min_w >= 0 && max_w <= 1) || (min_w >= -1 && max_w <= 0) {
            Some(signed_area)
        } else {
            None
        }
    }

    /// Comprueba si el píxel cumple las condiciones del camino corto y, si es
    /// así, devuelve su área con signo acumulada.
    fn try_fast_column(&mut self, col: f64, col_edges: &[u32], signed_area: f64) -> Option<f64> {
        let c0 = col;
        let c1 = col + 1.0;

        let mut crit = std::mem::take(&mut self.crit);
        crit.clear();
        crit.push(0.0);
        crit.push(1.0);

        for &ei in col_edges {
            let edge = &self.row_edges[ei as usize];
            let ya = edge.ya;
            let yb = edge.yb;
            crit.push(ya);
            crit.push(yb);
            if edge.slope != 0.0 {
                let y_c = ya + (c0 - edge.xa) / edge.slope;
                let y_c1 = ya + (c1 - edge.xa) / edge.slope;
                if y_c > ya && y_c < yb {
                    crit.push(y_c);
                }
                if y_c1 > ya && y_c1 < yb {
                    crit.push(y_c1);
                }
            }
        }

        insertion_sort(&mut crit);
        crit.dedup();
        let mut min_w = i32::MAX;
        let mut max_w = i32::MIN;
        let mut seg_ptr = 0usize;
        let mut lines = std::mem::take(&mut self.fast_lines);
        let mut ok = true;
        for pair in crit.windows(2) {
            let v0 = pair[0];
            let v1 = pair[1];
            if v1 <= v0 {
                continue;
            }
            let mid = 0.5 * (v0 + v1);
            let mut left_add = 0i32;
            lines.clear();
            for &ei in col_edges {
                let edge = &self.row_edges[ei as usize];
                if mid >= edge.ya && mid <= edge.yb {
                    let x = edge.x_at(mid);
                    if x <= c0 {
                        left_add += edge.dir;
                    } else if x < c1 {
                        lines.push(StripLine {
                            x_mid: x,
                            x0: edge.x_at(v0),
                            x1: edge.x_at(v1),
                            dir: edge.dir,
                        });
                    }
                }
            }
            // Ordenar por inserción; el número de aristas por píxel es pequeño.
            for i in 1..lines.len() {
                let current = lines[i];
                let mut j = i;
                while j > 0 && lines[j - 1].x_mid > current.x_mid {
                    lines[j] = lines[j - 1];
                    j -= 1;
                }
                lines[j] = current;
            }
            let mut offset = 0i32;
            let mut min_off = 0i32;
            let mut max_off = 0i32;
            for i in 0..lines.len() {
                if i > 0
                    && (lines[i - 1].x0 > lines[i].x0 + 1e-12
                        || lines[i - 1].x1 > lines[i].x1 + 1e-12)
                {
                    ok = false;
                    break;
                }
                offset += lines[i].dir;
                if offset < min_off {
                    min_off = offset;
                }
                if offset > max_off {
                    max_off = offset;
                }
            }
            if !ok {
                break;
            }
            let (bmin, bmax) = if self.tree.fast {
                let breaks = &self.tree.breaks;
                let values = &self.tree.values;
                while seg_ptr + 1 < breaks.len() && breaks[seg_ptr + 1] <= v0 {
                    seg_ptr += 1;
                }
                let mut seg = seg_ptr;
                let mut lo = i32::MAX;
                let mut hi = i32::MIN;
                let end = self.tree.nseg;
                let mut found = false;
                while seg < end && breaks[seg] < v1 {
                    let val = values[seg];
                    lo = lo.min(val);
                    hi = hi.max(val);
                    found = true;
                    seg += 1;
                }
                if found { (lo, hi) } else { (0, 0) }
            } else {
                self.tree.range_min_max(v0, v1)
            };
            let lo = bmin + left_add + min_off;
            let hi = bmax + left_add + max_off;
            if lo < min_w {
                min_w = lo;
            }
            if hi > max_w {
                max_w = hi;
            }
            if min_w < -1 || max_w > 1 || (min_w < 0 && max_w > 0) {
                ok = false;
                break;
            }
        }
        self.crit = crit;
        self.fast_lines = lines;
        if !ok {
            return None;
        }
        if (min_w >= 0 && max_w <= 1) || (min_w >= -1 && max_w <= 0) {
            Some(signed_area)
        } else {
            None
        }
    }

    fn general_column(&mut self, col: f64, col_edges: &[u32], rule: FillRule) -> f64 {
        let c0 = col;
        let c1 = col + 1.0;
        let mut crit = std::mem::take(&mut self.crit);
        let mut segs = std::mem::take(&mut self.pixel_segs);
        let mut lines = std::mem::take(&mut self.strip_lines);
        crit.clear();
        segs.clear();
        crit.extend_from_slice(&[0.0, 0.25, 0.5, 0.75, 1.0]);
        if self.tree.fast {
            let nseg = self.tree.nseg;
            for i in 0..nseg.saturating_sub(1) {
                if self.tree.values[i] != self.tree.values[i + 1] {
                    crit.push(self.tree.breaks[i + 1]);
                }
            }
        } else {
            let mut changes = std::mem::take(&mut self.changes);
            changes.clear();
            self.tree.collect_changes(&mut changes);
            crit.extend_from_slice(&changes);
            self.changes = changes;
        }

        for &ei in col_edges {
            let edge = &self.row_edges[ei as usize];
            let ya = edge.ya;
            let yb = edge.yb;
            crit.push(ya);
            crit.push(yb);
            let (lo, hi) = if edge.slope == 0.0 {
                (ya, yb)
            } else {
                let y_c = ya + (c0 - edge.xa) / edge.slope;
                let y_c1 = ya + (c1 - edge.xa) / edge.slope;
                (y_c.min(y_c1).max(ya), y_c.max(y_c1).min(yb))
            };
            if hi > lo {
                let x0 = edge.x_at(lo);
                let x1 = edge.x_at(hi);
                segs.push(PixelSeg {
                    sy0: lo,
                    sy1: hi,
                    x0,
                    x1,
                    dir: edge.dir,
                });
                crit.push(lo);
                crit.push(hi);
            }
        }
        crit.sort_by(|a, b| a.total_cmp(b));
        crit.dedup();

        let mut area = 0.0f64;
        let mut base_lines: Vec<ColumnLine> = Vec::new();
        let mut scratch: Vec<OrderedLine> = Vec::new();
        let mut cuts: Vec<f64> = Vec::new();
        for pair in crit.windows(2) {
            let v0 = pair[0];
            let v1 = pair[1];
            if v1 <= v0 {
                continue;
            }
            let h = v1 - v0;
            let mid = 0.5 * (v0 + v1);
            let mut base_winding = self.tree.point_value(mid);
            for &ei in col_edges {
                let edge = &self.row_edges[ei as usize];
                if mid >= edge.ya && mid <= edge.yb {
                    let x = edge.x_at(mid);
                    if x <= c0 {
                        base_winding += edge.dir;
                    }
                }
            }
            lines.clear();
            for seg in &segs {
                if mid >= seg.sy0 && mid <= seg.sy1 && seg.sy1 > seg.sy0 {
                    let slope = (seg.x1 - seg.x0) / (seg.sy1 - seg.sy0);
                    let xm = seg.x0 + (mid - seg.sy0) * slope;
                    if xm > c0 && xm < c1 {
                        let x_at_v0 = seg.x0 + (v0 - seg.sy0) * slope;
                        let x_at_v1 = seg.x0 + (v1 - seg.sy0) * slope;
                        lines.push(StripLine {
                            x_mid: xm,
                            x0: x_at_v0,
                            x1: x_at_v1,
                            dir: seg.dir,
                        });
                    }
                }
            }
            lines.sort_by(|a, b| a.x_mid.total_cmp(&b.x_mid));
            let mut crossing = false;
            for i in 1..lines.len() {
                if lines[i - 1].x0 > lines[i].x0 + 1e-12 || lines[i - 1].x1 > lines[i].x1 + 1e-12 {
                    crossing = true;
                    break;
                }
            }
            if !crossing {
                let mut winding = base_winding;
                let mut prev0 = c0;
                let mut prev1 = c0;
                for line in &lines {
                    if rule_inside(rule, winding) {
                        area += 0.5 * h * ((line.x0 - prev0) + (line.x1 - prev1));
                    }
                    winding += line.dir;
                    prev0 = line.x0;
                    prev1 = line.x1;
                }
                if rule_inside(rule, winding) {
                    area += 0.5 * h * ((c1 - prev0) + (c1 - prev1));
                }
                continue;
            }
            // Con cruces, si hay pocas aristas se corta por todos sus cruces
            // exactos; si hay muchísimas, se parte por la mitad mientras la
            // cobertura cambie más de 1/255, hasta 1/256 de subdivisión.
            if lines.len() <= 96 {
                area += column_exact_area(
                    &lines,
                    base_winding,
                    rule,
                    c0,
                    c1,
                    v0,
                    v1,
                    &mut cuts,
                    &mut scratch,
                );
            } else {
                base_lines.clear();
                for line in &lines {
                    base_lines.push(ColumnLine {
                        x0: line.x0,
                        slope: (line.x1 - line.x0) / h,
                        dir: line.dir,
                    });
                }
                area += column_slab_area(
                    &base_lines,
                    v0,
                    base_winding,
                    rule,
                    c0,
                    c1,
                    v0,
                    v1,
                    0,
                    &mut scratch,
                );
            }
        }

        self.crit = crit;
        self.pixel_segs = segs;
        self.strip_lines = lines;
        area.clamp(0.0, 1.0)
    }
}

#[derive(Debug, Clone, Copy)]
struct ColumnLine {
    x0: f64,
    slope: f64,
    dir: i32,
}

#[derive(Debug, Clone, Copy)]
struct OrderedLine {
    x0: f64,
    x1: f64,
    dir: i32,
}

#[allow(clippy::too_many_arguments)]
fn column_exact_area(
    lines: &[StripLine],
    base_winding: i32,
    rule: FillRule,
    c0: f64,
    c1: f64,
    v0: f64,
    v1: f64,
    cuts: &mut Vec<f64>,
    scratch: &mut Vec<OrderedLine>,
) -> f64 {
    let h = v1 - v0;
    cuts.clear();
    cuts.push(v0);
    cuts.push(v1);
    for i in 0..lines.len() {
        let a = lines[i];
        for b in &lines[i + 1..] {
            let d0 = b.x0 - a.x0;
            let d1 = b.x1 - a.x1;
            if (d0 > 0.0 && d1 < 0.0) || (d0 < 0.0 && d1 > 0.0) {
                let t = d0 / (d0 - d1);
                if t > 0.0 && t < 1.0 {
                    cuts.push(v0 + t * h);
                }
            }
        }
    }
    cuts.sort_by(|a, b| a.total_cmp(b));
    cuts.dedup_by(|a, b| (*a - *b).abs() <= 1e-12);
    let mut area = 0.0;
    for sub in cuts.windows(2) {
        let a = sub[0];
        let b = sub[1];
        let hh = b - a;
        if hh <= 0.0 {
            continue;
        }
        scratch.clear();
        let inv = 1.0 / h;
        for line in lines {
            let xa = line.x0 + (a - v0) * inv * (line.x1 - line.x0);
            let xb = line.x0 + (b - v0) * inv * (line.x1 - line.x0);
            scratch.push(OrderedLine {
                x0: xa,
                x1: xb,
                dir: line.dir,
            });
        }
        scratch.sort_by(|p, q| (p.x0 + p.x1).total_cmp(&(q.x0 + q.x1)));
        let mut winding = base_winding;
        let mut prev0 = c0;
        let mut prev1 = c0;
        for line in scratch.iter() {
            if rule_inside(rule, winding) {
                area += 0.5 * hh * ((line.x0 - prev0) + (line.x1 - prev1));
            }
            winding += line.dir;
            prev0 = line.x0;
            prev1 = line.x1;
        }
        if rule_inside(rule, winding) {
            area += 0.5 * hh * ((c1 - prev0) + (c1 - prev1));
        }
    }
    area
}

#[allow(clippy::too_many_arguments)]
fn column_slab_area(
    base: &[ColumnLine],
    base_v0: f64,
    base_winding: i32,
    rule: FillRule,
    c0: f64,
    c1: f64,
    v0: f64,
    v1: f64,
    depth: u8,
    scratch: &mut Vec<OrderedLine>,
) -> f64 {
    let h = v1 - v0;
    if h <= 0.0 {
        return 0.0;
    }
    let (area, crossing) =
        column_base_area(base, base_v0, base_winding, rule, c0, c1, v0, v1, scratch);
    if !crossing || depth >= 8 {
        return area;
    }
    let mid = 0.5 * (v0 + v1);
    let (left_approx, left_cross) =
        column_base_area(base, base_v0, base_winding, rule, c0, c1, v0, mid, scratch);
    let (right_approx, right_cross) =
        column_base_area(base, base_v0, base_winding, rule, c0, c1, mid, v1, scratch);
    if (area - (left_approx + right_approx)).abs() <= h / 255.0 {
        return left_approx + right_approx;
    }
    let left = if left_cross {
        column_slab_area(
            base,
            base_v0,
            base_winding,
            rule,
            c0,
            c1,
            v0,
            mid,
            depth + 1,
            scratch,
        )
    } else {
        left_approx
    };
    let right = if right_cross {
        column_slab_area(
            base,
            base_v0,
            base_winding,
            rule,
            c0,
            c1,
            mid,
            v1,
            depth + 1,
            scratch,
        )
    } else {
        right_approx
    };
    left + right
}

#[allow(clippy::too_many_arguments)]
fn column_base_area(
    base: &[ColumnLine],
    base_v0: f64,
    base_winding: i32,
    rule: FillRule,
    c0: f64,
    c1: f64,
    v0: f64,
    v1: f64,
    scratch: &mut Vec<OrderedLine>,
) -> (f64, bool) {
    scratch.clear();
    for line in base {
        let x0 = line.x0 + (v0 - base_v0) * line.slope;
        let x1 = line.x0 + (v1 - base_v0) * line.slope;
        scratch.push(OrderedLine {
            x0,
            x1,
            dir: line.dir,
        });
    }
    scratch.sort_by(|a, b| (a.x0 + a.x1).total_cmp(&(b.x0 + b.x1)));
    let mut crossing = false;
    for i in 1..scratch.len() {
        if scratch[i - 1].x0 > scratch[i].x0 + 1e-12 || scratch[i - 1].x1 > scratch[i].x1 + 1e-12 {
            crossing = true;
            break;
        }
    }
    let h = v1 - v0;
    let mut winding = base_winding;
    let mut area = 0.0;
    let mut prev0 = c0;
    let mut prev1 = c0;
    for line in scratch.iter() {
        if rule_inside(rule, winding) {
            area += 0.5 * h * ((line.x0 - prev0) + (line.x1 - prev1));
        }
        winding += line.dir;
        prev0 = line.x0;
        prev1 = line.x1;
    }
    if rule_inside(rule, winding) {
        area += 0.5 * h * ((c1 - prev0) + (c1 - prev1));
    }
    (area, crossing)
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

fn push_edge(edges: &mut Vec<Edge>, x0: f64, y0: f64, x1: f64, y1: f64, height: f64) {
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
    });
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
}
