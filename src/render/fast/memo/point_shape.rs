//! Consulta puntual acelerada de relleno con la geometría exacta del modo exacto.
//!
//! El aplanado copia el del modo exacto (misma tolerancia y misma subdivisión) para
//! que los vértices coincidan. Sobre esas aristas se añade una rejilla de celdas
//! con las aristas locales y el número de vueltas de las aristas que quedan a la
//! izquierda, para responder «¿está este punto dentro?» con la misma aritmética.

use crate::geom::{Point, Rect};
use crate::scene::{FillRule, Segment};

const FLATTEN_FRACTION: f64 = 2e-6;
const MAX_FLATTEN_DEPTH: u32 = 40;
#[derive(Clone, Copy)]
struct Edge {
    a: Point,
    b: Point,
}

#[derive(Clone, Copy)]
struct FastEdge {
    ax: f64,
    ay: f64,
    dx: f64,
    dy: f64,
    o1: f64,
    acx: f64,
    acy: f64,
    bcx: f64,
    bcy: f64,
    adxdy: f64,
}

#[derive(Clone, Copy)]
struct Cell {
    base: i32,
    len: u32,
}

fn path_bbox(segments: &[Segment]) -> Option<Rect> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    let mut include = |p: Point| {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
        any = true;
    };
    for segment in segments {
        match *segment {
            Segment::Move(p) | Segment::Line(p) => include(p),
            Segment::Cubic(c1, c2, p) => {
                include(c1);
                include(c2);
                include(p);
            }
            Segment::Close => {}
        }
    }
    any.then(|| Rect::new(min_x, min_y, max_x, max_y))
}

fn flatten_tolerance(bbox: Option<Rect>) -> f64 {
    match bbox {
        Some(r) => FLATTEN_FRACTION * r.width().hypot(r.height()),
        None => 0.0,
    }
}

#[inline]
fn point_segment_distance_sq(p: Point, a: Point, b: Point) -> f64 {
    let ex = b.x - a.x;
    let ey = b.y - a.y;
    let len_sq = ex * ex + ey * ey;
    if len_sq == 0.0 {
        let dx = p.x - a.x;
        let dy = p.y - a.y;
        return dx * dx + dy * dy;
    }
    let t = (((p.x - a.x) * ex + (p.y - a.y) * ey) / len_sq).clamp(0.0, 1.0);
    let dx = p.x - (a.x + ex * t);
    let dy = p.y - (a.y + ey * t);
    dx * dx + dy * dy
}

#[inline]
fn midpoint(a: Point, b: Point) -> Point {
    Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5)
}

fn flatten_cubic_rec(
    p0: Point,
    c1: Point,
    c2: Point,
    p3: Point,
    tol_sq: f64,
    depth: u32,
    out: &mut Vec<Point>,
) {
    let flat = point_segment_distance_sq(c1, p0, p3) <= tol_sq
        && point_segment_distance_sq(c2, p0, p3) <= tol_sq;
    if depth >= MAX_FLATTEN_DEPTH || flat {
        out.push(p3);
        return;
    }
    let p01 = midpoint(p0, c1);
    let p12 = midpoint(c1, c2);
    let p23 = midpoint(c2, p3);
    let p012 = midpoint(p01, p12);
    let p123 = midpoint(p12, p23);
    let mid = midpoint(p012, p123);
    flatten_cubic_rec(p0, p01, p012, mid, tol_sq, depth + 1, out);
    flatten_cubic_rec(mid, p123, p23, p3, tol_sq, depth + 1, out);
}

fn flatten_cubic_points(
    p0: Point,
    c1: Point,
    c2: Point,
    p3: Point,
    tolerance: f64,
    out: &mut Vec<Point>,
) {
    let tol_sq = tolerance * tolerance;
    flatten_cubic_rec(p0, c1, c2, p3, tol_sq, 0, out);
}

#[inline(always)]
fn edge_contribution(edge: Edge, p: Point) -> i32 {
    let sa = edge.a.y - p.y;
    let sb = edge.b.y - p.y;
    let sa_positive = sa >= 0.0;
    if sa_positive == (sb >= 0.0) {
        return 0;
    }
    let sign = if sa_positive { 1 } else { -1 };
    let s = sa / (sa - sb);
    let crossing = edge.a.x + s * (edge.b.x - edge.a.x);
    if crossing < p.x { sign } else { 0 }
}

#[inline]
fn cell_of(pos: f64, origin: f64, inv_step: f64, cells: usize) -> usize {
    if cells <= 1 || inv_step == 0.0 {
        return 0;
    }
    let scaled = ((pos - origin) * inv_step).floor();
    if scaled <= 0.0 {
        0
    } else if scaled >= (cells - 1) as f64 {
        cells - 1
    } else {
        scaled as usize
    }
}

struct LanesTwo([u64; 2]);

impl Iterator for LanesTwo {
    type Item = usize;

    #[inline(always)]
    fn next(&mut self) -> Option<usize> {
        if self.0[0] != 0 {
            let bit = self.0[0].trailing_zeros() as usize;
            self.0[0] &= self.0[0] - 1;
            return Some(bit);
        }
        if self.0[1] != 0 {
            let bit = self.0[1].trailing_zeros() as usize;
            self.0[1] &= self.0[1] - 1;
            return Some(64 + bit);
        }
        None
    }
}

#[inline(always)]
fn lanes_two(mask: [u64; 2]) -> LanesTwo {
    LanesTwo(mask)
}

/// Relleno puntual con rejilla uniforme: vueltas en el centro de cada celda y
/// aristas locales para corregir el cambio de vueltas hasta el punto.
pub(super) struct FastFill {
    edges: Vec<Edge>,
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
    nx: usize,
    ny: usize,
    dx: f64,
    dy: f64,
    inv_dx: f64,
    inv_dy: f64,
    cells: Vec<Cell>,
    compact: Option<Vec<u32>>,
    starts: Vec<u32>,
    cell_entries: Vec<Edge>,
    fast_edges: Vec<FastEdge>,
    degenerate: bool,
}

impl FastFill {
    pub(super) fn build(segments: &[Segment]) -> Self {
        let tolerance = flatten_tolerance(path_bbox(segments));
        Self::build_with_tolerance(segments, tolerance)
    }

    pub(super) fn build_with_tolerance(segments: &[Segment], tolerance: f64) -> Self {
        Self::build_with_tolerance_cells(segments, tolerance, 4096, 65536)
    }

    pub(super) fn build_glyph(segments: &[Segment]) -> Self {
        let bbox = path_bbox(segments);
        let coarse = bbox
            .map(|r| 0.0001 * r.width().hypot(r.height()))
            .unwrap_or(0.0);
        let tolerance = flatten_tolerance(bbox).max(coarse);
        Self::build_with_tolerance_cells(segments, tolerance, 64, 256)
    }

    fn build_with_tolerance_cells(
        segments: &[Segment],
        tolerance: f64,
        min_target: usize,
        max_target: usize,
    ) -> Self {
        let mut edges: Vec<Edge> = Vec::new();
        let mut active: Option<(Point, Point)> = None;
        let mut pending: Option<Point> = None;
        let mut cubic_points: Vec<Point> = Vec::new();
        for segment in segments {
            match *segment {
                Segment::Move(p) => {
                    if let Some((start, current)) = active.take()
                        && current != start
                    {
                        edges.push(Edge {
                            a: current,
                            b: start,
                        });
                    }
                    pending = None;
                    active = Some((p, p));
                }
                Segment::Line(p) => {
                    if active.is_none() {
                        let start = pending.take().unwrap_or(p);
                        active = Some((start, start));
                    }
                    if let Some((_, current)) = active.as_mut()
                        && *current != p
                    {
                        edges.push(Edge { a: *current, b: p });
                        *current = p;
                    }
                }
                Segment::Cubic(c1, c2, p) => {
                    if active.is_none() {
                        let start = pending.take().unwrap_or(p);
                        active = Some((start, start));
                    }
                    let (_, current) = active.as_mut().expect("subtrazado activo");
                    let from = *current;
                    cubic_points.clear();
                    flatten_cubic_points(from, c1, c2, p, tolerance, &mut cubic_points);
                    for q in cubic_points.drain(..) {
                        if q != *current {
                            edges.push(Edge { a: *current, b: q });
                            *current = q;
                        }
                    }
                }
                Segment::Close => {
                    if let Some((start, current)) = active.take() {
                        if current != start {
                            edges.push(Edge {
                                a: current,
                                b: start,
                            });
                        }
                        pending = Some(start);
                    }
                }
            }
        }
        if let Some((start, current)) = active.take()
            && current != start
        {
            edges.push(Edge {
                a: current,
                b: start,
            });
        }
        Self::from_edges(edges, min_target, max_target)
    }

    fn from_edges(edges: Vec<Edge>, min_target: usize, max_target: usize) -> Self {
        let empty = |edges: Vec<Edge>| Self {
            edges,
            x_min: 0.0,
            x_max: 0.0,
            y_min: 0.0,
            y_max: 0.0,
            nx: 0,
            ny: 0,
            dx: 0.0,
            dy: 0.0,
            inv_dx: 0.0,
            inv_dy: 0.0,
            cells: Vec::new(),
            compact: None,
            starts: Vec::new(),
            cell_entries: Vec::new(),
            fast_edges: Vec::new(),
            degenerate: true,
        };
        if edges.is_empty() {
            return empty(edges);
        }
        let mut x_min = f64::INFINITY;
        let mut x_max = f64::NEG_INFINITY;
        let mut y_min = f64::INFINITY;
        let mut y_max = f64::NEG_INFINITY;
        for edge in &edges {
            x_min = x_min.min(edge.a.x).min(edge.b.x);
            x_max = x_max.max(edge.a.x).max(edge.b.x);
            y_min = y_min.min(edge.a.y).min(edge.b.y);
            y_max = y_max.max(edge.a.y).max(edge.b.y);
        }
        let width = x_max - x_min;
        let height = y_max - y_min;
        if width <= 0.0 || height <= 0.0 {
            return empty(edges);
        }
        let target = (edges.len() * 4).clamp(min_target, max_target) as f64;
        let nx = ((target * width / height).sqrt().round().clamp(8.0, 512.0)) as usize;
        let ny = ((target * height / width).sqrt().round().clamp(8.0, 512.0)) as usize;
        let dx = width / nx as f64;
        let dy = height / ny as f64;
        let inv_dx = nx as f64 / width;
        let inv_dy = ny as f64 / height;
        let total = nx * ny;
        let mut counts = vec![0u32; total];
        let mut ranges: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(edges.len());
        for edge in &edges {
            let ix0 = cell_of(edge.a.x.min(edge.b.x), x_min, inv_dx, nx);
            let ix1 = cell_of(edge.a.x.max(edge.b.x), x_min, inv_dx, nx);
            let iy0 = cell_of(edge.a.y.min(edge.b.y), y_min, inv_dy, ny);
            let iy1 = cell_of(edge.a.y.max(edge.b.y), y_min, inv_dy, ny);
            let (ix0, ix1) = (ix0.min(ix1), ix0.max(ix1));
            let (iy0, iy1) = (iy0.min(iy1), iy0.max(iy1));
            for iy in iy0..=iy1 {
                for slot in counts
                    .iter_mut()
                    .take(iy * nx + ix1 + 1)
                    .skip(iy * nx + ix0)
                {
                    *slot += 1;
                }
            }
            ranges.push((ix0, ix1, iy0, iy1));
        }
        let cell_offsets = Self::prefix_offsets(&counts);
        let mut cursor = cell_offsets[..total].to_vec();
        let mut cell_entries = vec![
            Edge {
                a: Point::new(0.0, 0.0),
                b: Point::new(0.0, 0.0),
            };
            cell_offsets[total] as usize
        ];
        for (raw, &(ix0, ix1, iy0, iy1)) in ranges.iter().enumerate() {
            let edge = edges[raw];
            for iy in iy0..=iy1 {
                for slot in cursor
                    .iter_mut()
                    .take(iy * nx + ix1 + 1)
                    .skip(iy * nx + ix0)
                {
                    let pos = *slot as usize;
                    cell_entries[pos] = edge;
                    *slot += 1;
                }
            }
        }
        let cell_base = Self::base_winding(&edges, x_min, y_min, nx, ny, dx, dy);
        let cells: Vec<Cell> = counts
            .iter()
            .enumerate()
            .map(|(cell, &len)| Cell {
                base: cell_base[cell],
                len,
            })
            .collect();
        let starts = cell_offsets[..nx * ny].to_vec();
        let mut fast_edges = Vec::with_capacity(cell_entries.len());
        for iy in 0..ny {
            for ix in 0..nx {
                let cell = iy * nx + ix;
                let start = starts[cell] as usize;
                let end = start + cells[cell].len as usize;
                if start == end {
                    continue;
                }
                let center = Point::new(
                    x_min + (ix as f64 + 0.5) * dx,
                    y_min + (iy as f64 + 0.5) * dy,
                );
                for &edge in &cell_entries[start..end] {
                    let edx = edge.b.x - edge.a.x;
                    let edy = edge.b.y - edge.a.y;
                    let o1 = edx * (center.y - edge.a.y) - edy * (center.x - edge.a.x);
                    fast_edges.push(FastEdge {
                        ax: edge.a.x,
                        ay: edge.a.y,
                        dx: edx,
                        dy: edy,
                        o1,
                        acx: edge.a.x - center.x,
                        acy: edge.a.y - center.y,
                        bcx: edge.b.x - center.x,
                        bcy: edge.b.y - center.y,
                        adxdy: edx.abs() + edy.abs(),
                    });
                }
            }
        }
        let fits = cells.iter().all(|c| {
            (i16::MIN as i32..=i16::MAX as i32).contains(&c.base) && c.len <= u16::MAX as u32
        });
        let compact = fits.then(|| {
            cells
                .iter()
                .map(|c| ((c.base as i16 as u16 as u32) << 16) | (c.len & 0xffff))
                .collect()
        });
        Self {
            edges,
            x_min,
            x_max,
            y_min,
            y_max,
            nx,
            ny,
            dx,
            dy,
            inv_dx,
            inv_dy,
            cells,
            compact,
            starts,
            cell_entries,
            fast_edges,
            degenerate: false,
        }
    }

    fn base_winding(
        edges: &[Edge],
        x_min: f64,
        y_min: f64,
        nx: usize,
        ny: usize,
        dx: f64,
        dy: f64,
    ) -> Vec<i32> {
        let mut base = vec![0i32; nx * ny];
        let mut events: Vec<(f64, i32)> = Vec::with_capacity(edges.len());
        for iy in 0..ny {
            let y_ref = y_min + (iy as f64 + 0.5) * dy;
            events.clear();
            for edge in edges {
                let sa = edge.a.y - y_ref;
                let sb = edge.b.y - y_ref;
                let sa_positive = sa >= 0.0;
                if sa_positive == (sb >= 0.0) {
                    continue;
                }
                let sign = if sa_positive { 1 } else { -1 };
                let s = sa / (sa - sb);
                let crossing = edge.a.x + s * (edge.b.x - edge.a.x);
                events.push((crossing, sign));
            }
            events.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut prefix = Vec::with_capacity(events.len() + 1);
            prefix.push(0i32);
            for &(_, sign) in &events {
                let last = *prefix.last().unwrap_or(&0);
                prefix.push(last + sign);
            }
            for ix in 0..nx {
                let x_ref = x_min + (ix as f64 + 0.5) * dx;
                let k = events.partition_point(|&(crossing, _)| crossing < x_ref);
                base[iy * nx + ix] = prefix[k];
            }
        }
        base
    }

    fn prefix_offsets(counts: &[u32]) -> Vec<u32> {
        let mut offsets = Vec::with_capacity(counts.len() + 1);
        let mut total = 0u32;
        for &count in counts {
            offsets.push(total);
            total += count;
        }
        offsets.push(total);
        offsets
    }

    /// Consulta puntual de los primeros `n` puntos (carriles contiguos).
    pub(super) fn contains_all(&self, points: &[crate::geom::Point], rule: FillRule) -> [u64; 2] {
        let mut out = [0u64; 2];
        if self.edges.is_empty() {
            return out;
        }
        if self.degenerate {
            for (lane, &p) in points.iter().enumerate() {
                if self.direct_contains(p, rule) {
                    out[lane >> 6] |= 1u64 << (lane & 63);
                }
            }
            return out;
        }
        let mut slow_mask = [0u64; 2];
        let n = points.len();
        let mut i = 0usize;
        while i < n {
            let p0 = points[i];
            let p1 = points[(i + 1).min(n - 1)];
            let cells = crate::sys::grid_cells2(
                [(p0.x, p0.y), (p1.x, p1.y)],
                self.x_min,
                self.x_max,
                self.y_min,
                self.y_max,
                self.inv_dx,
                self.inv_dy,
                self.nx,
                self.ny,
                true,
            );
            let count = if i + 1 < n { 2 } else { 1 };
            for (k, &cellu) in cells.iter().enumerate().take(count) {
                if cellu == u64::MAX {
                    continue;
                }
                let lane = i + k;
                let cell = cellu as usize;
                let (base, len) = if let Some(compact) = &self.compact {
                    let m = compact[cell];
                    ((m >> 16) as u16 as i16 as i32, m & 0xffff)
                } else {
                    let info = self.cells[cell];
                    (info.base, info.len)
                };
                if len == 0 {
                    let inside = match rule {
                        FillRule::NonZero => base != 0,
                        FillRule::EvenOdd => base & 1 != 0,
                    };
                    if inside {
                        out[lane >> 6] |= 1u64 << (lane & 63);
                    }
                } else {
                    slow_mask[lane >> 6] |= 1u64 << (lane & 63);
                }
            }
            i += 2;
        }
        if slow_mask == [0, 0] {
            return out;
        }
        for lane in lanes_two(slow_mask) {
            let p = points[lane];
            let ix = (((p.x - self.x_min) * self.inv_dx) as usize).min(self.nx - 1);
            let iy = (((p.y - self.y_min) * self.inv_dy) as usize).min(self.ny - 1);
            let cell = iy * self.nx + ix;
            let info = self.cells[cell];
            let mut winding = info.base;
            let start = self.starts[cell] as usize;
            let end = start + info.len as usize;
            let center = crate::geom::Point::new(
                self.x_min + (ix as f64 + 0.5) * self.dx,
                self.y_min + (iy as f64 + 0.5) * self.dy,
            );
            let vx = p.x - center.x;
            let vy = p.y - center.y;
            let mut fallback = false;
            for edge in &self.fast_edges[start..end] {
                let o2 = edge.dx * (p.y - edge.ay) - edge.dy * (p.x - edge.ax);
                let scale = edge.adxdy * ((p.x - edge.ax).abs() + (p.y - edge.ay).abs() + 1.0);
                if edge.o1 == 0.0 || o2.abs() <= 1e-12 * scale {
                    fallback = true;
                    break;
                }
                if (edge.o1 > 0.0) == (o2 > 0.0) {
                    continue;
                }
                let q1 = vx * edge.acy - vy * edge.acx;
                let q2 = vx * edge.bcy - vy * edge.bcx;
                if (q1 > 0.0) == (q2 > 0.0) || q1 == 0.0 || q2 == 0.0 {
                    continue;
                }
                let cross = vx * edge.dy - vy * edge.dx;
                winding -= if cross > 0.0 { 1 } else { -1 };
            }
            let inside = if fallback {
                self.direct_contains(p, rule)
            } else {
                match rule {
                    FillRule::NonZero => winding != 0,
                    FillRule::EvenOdd => winding & 1 != 0,
                }
            };
            if inside {
                out[lane >> 6] |= 1u64 << (lane & 63);
            }
        }
        out
    }

    /// Consulta puntual de todos los carriles activos de `mask` con la misma aritmética.
    pub(super) fn contains_mask(
        &self,
        points: &[crate::geom::Point],
        mask: [u64; 2],
        rule: FillRule,
    ) -> [u64; 2] {
        let mut out = [0u64; 2];
        if self.edges.is_empty() {
            return out;
        }
        let mut lanes = [(mask[0], 0usize), (mask[1], 64usize)];
        for (bits, base_lane) in &mut lanes {
            let mut m = *bits;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let lane = *base_lane + bit;
                let p = points[lane];
                if self.degenerate {
                    if self.direct_contains(p, rule) {
                        out[lane >> 6] |= 1u64 << (lane & 63);
                    }
                    continue;
                }
                if p.y <= self.y_min || p.y > self.y_max || p.x < self.x_min || p.x > self.x_max {
                    continue;
                }
                let ix = (((p.x - self.x_min) * self.inv_dx) as usize).min(self.nx - 1);
                let iy = (((p.y - self.y_min) * self.inv_dy) as usize).min(self.ny - 1);
                let cell = iy * self.nx + ix;
                let (base, len) = if let Some(compact) = &self.compact {
                    let m = compact[cell];
                    ((m >> 16) as u16 as i16 as i32, m & 0xffff)
                } else {
                    let info = self.cells[cell];
                    (info.base, info.len)
                };
                let mut winding = base;
                if len > 0 {
                    let start = self.starts[cell] as usize;
                    let end = start + len as usize;
                    let center = crate::geom::Point::new(
                        self.x_min + (ix as f64 + 0.5) * self.dx,
                        self.y_min + (iy as f64 + 0.5) * self.dy,
                    );
                    let vx = p.x - center.x;
                    let vy = p.y - center.y;
                    let mut fallback = false;
                    for edge in &self.fast_edges[start..end] {
                        let o2 = edge.dx * (p.y - edge.ay) - edge.dy * (p.x - edge.ax);
                        let scale =
                            edge.adxdy * ((p.x - edge.ax).abs() + (p.y - edge.ay).abs() + 1.0);
                        if edge.o1 == 0.0 || o2.abs() <= 1e-12 * scale {
                            fallback = true;
                            break;
                        }
                        if (edge.o1 > 0.0) == (o2 > 0.0) {
                            continue;
                        }
                        let q1 = vx * edge.acy - vy * edge.acx;
                        let q2 = vx * edge.bcy - vy * edge.bcx;
                        if (q1 > 0.0) == (q2 > 0.0) || q1 == 0.0 || q2 == 0.0 {
                            continue;
                        }
                        let cross = vx * edge.dy - vy * edge.dx;
                        winding -= if cross > 0.0 { 1 } else { -1 };
                    }
                    if fallback {
                        if self.direct_contains(p, rule) {
                            out[lane >> 6] |= 1u64 << (lane & 63);
                        }
                        continue;
                    }
                }
                let inside = match rule {
                    FillRule::NonZero => winding != 0,
                    FillRule::EvenOdd => winding & 1 != 0,
                };
                if inside {
                    out[lane >> 6] |= 1u64 << (lane & 63);
                }
            }
        }
        out
    }

    pub(super) fn bounds(&self) -> Option<Rect> {
        if self.edges.is_empty() || self.degenerate {
            None
        } else {
            Some(Rect::new(self.x_min, self.y_min, self.x_max, self.y_max))
        }
    }

    fn direct_contains(&self, p: Point, rule: FillRule) -> bool {
        let mut winding = 0i32;
        for &edge in &self.edges {
            winding += edge_contribution(edge, p);
        }
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => winding & 1 != 0,
        }
    }

    #[inline(always)]
    pub(super) fn contains(&self, p: Point, rule: FillRule) -> bool {
        if self.edges.is_empty() {
            return false;
        }
        if self.degenerate {
            return self.direct_contains(p, rule);
        }
        if p.y <= self.y_min || p.y > self.y_max || p.x < self.x_min || p.x > self.x_max {
            return false;
        }
        let ix = (((p.x - self.x_min) * self.inv_dx) as usize).min(self.nx - 1);
        let iy = (((p.y - self.y_min) * self.inv_dy) as usize).min(self.ny - 1);
        let cell = iy * self.nx + ix;
        let (base, len) = if let Some(compact) = &self.compact {
            let m = compact[cell];
            ((m >> 16) as u16 as i16 as i32, m & 0xffff)
        } else {
            let info = self.cells[cell];
            (info.base, info.len)
        };
        let mut winding = base;
        if len == 0 {
            return match rule {
                FillRule::NonZero => winding != 0,
                FillRule::EvenOdd => winding & 1 != 0,
            };
        }
        let start = self.starts[cell] as usize;
        let end = start + len as usize;
        let center = Point::new(
            self.x_min + (ix as f64 + 0.5) * self.dx,
            self.y_min + (iy as f64 + 0.5) * self.dy,
        );
        let vx = p.x - center.x;
        let vy = p.y - center.y;
        for &edge in &self.cell_entries[start..end] {
            let dx = edge.b.x - edge.a.x;
            let dy = edge.b.y - edge.a.y;
            let o1 = dx * (center.y - edge.a.y) - dy * (center.x - edge.a.x);
            let o2 = dx * (p.y - edge.a.y) - dy * (p.x - edge.a.x);
            let scale =
                (dx.abs() + dy.abs()) * ((p.x - edge.a.x).abs() + (p.y - edge.a.y).abs() + 1.0);
            if o1 == 0.0 || o2.abs() <= 1e-12 * scale {
                return self.direct_contains(p, rule);
            }
            if (o1 > 0.0) == (o2 > 0.0) {
                continue;
            }
            let q1 = vx * (edge.a.y - center.y) - vy * (edge.a.x - center.x);
            let q2 = vx * (edge.b.y - center.y) - vy * (edge.b.x - center.x);
            if (q1 > 0.0) == (q2 > 0.0) || q1 == 0.0 || q2 == 0.0 {
                continue;
            }
            let cross = vx * dy - vy * dx;
            winding -= if cross > 0.0 { 1 } else { -1 };
        }
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => winding & 1 != 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed.max(1) ^ 0x9E37_79B9_7F4A_7C15)
        }

        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn direct_contains(edges: &[Edge], p: Point, rule: FillRule) -> bool {
        let mut winding = 0i32;
        for edge in edges {
            winding += edge_contribution(*edge, p);
        }
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => winding & 1 != 0,
        }
    }

    fn rosette_path() -> Vec<Segment> {
        let mut path = Vec::new();
        let center = Point::new(500.0, 500.0);
        path.push(Segment::Move(Point::new(500.0, 500.0)));
        for i in 0..60 {
            let a0 = std::f64::consts::TAU * (2.0 * i as f64) / 60.0;
            let a1 = std::f64::consts::TAU * (2.0 * i as f64 + 1.0) / 60.0;
            let p1 = Point::new(center.x + 120.0 * a1.cos(), center.y + 120.0 * a1.sin());
            let c = Point::new(center.x + 300.0 * a0.cos(), center.y + 300.0 * a0.sin());
            let c2 = Point::new(center.x + 220.0 * a1.cos(), center.y + 220.0 * a1.sin());
            path.push(Segment::Cubic(c, c2, p1));
        }
        path.push(Segment::Close);
        path
    }

    #[test]
    fn grid_matches_direct_winding() {
        let fill = FastFill::build(&rosette_path());
        assert!(!fill.edges.is_empty());
        let mut rng = Rng::new(7);
        let mut checked = 0;
        for _ in 0..100_000 {
            let p = if checked < 1000 && !fill.edges.is_empty() {
                let edge = fill.edges[checked % fill.edges.len()];
                let t = if checked % 3 == 0 {
                    0.0
                } else if checked % 3 == 1 {
                    1.0
                } else {
                    rng.unit()
                };
                Point::new(
                    edge.a.x + (edge.b.x - edge.a.x) * t,
                    edge.a.y + (edge.b.y - edge.a.y) * t,
                )
            } else {
                Point::new(
                    fill.x_min - 10.0 + rng.unit() * (fill.x_max - fill.x_min + 20.0),
                    fill.y_min - 10.0 + rng.unit() * (fill.y_max - fill.y_min + 20.0),
                )
            };
            for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                let fast = fill.contains(p, rule);
                let direct = direct_contains(&fill.edges, p, rule);
                assert_eq!(fast, direct, "punto {p:?} regla {rule:?}");
            }
            checked += 1;
        }
        assert_eq!(checked, 100_000);
    }
}
