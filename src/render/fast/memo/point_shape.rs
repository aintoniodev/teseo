//! Consulta puntual acelerada de relleno con la geometría exacta del modo exacto.
//!
//! El aplanado copia el del modo exacto (misma tolerancia y misma subdivisión) para
//! que los vértices coincidan. Sobre esas aristas se añaden índices que responden
//! «¿está este punto dentro?» en pocos nanosegundos, sin reservar memoria.

use crate::geom::{Point, Rect};
use crate::scene::{FillRule, Segment};

const FLATTEN_FRACTION: f64 = 2e-6;
const MAX_FLATTEN_DEPTH: u32 = 40;
#[derive(Clone, Copy)]
struct Edge {
    a: Point,
    b: Point,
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

/// Relleno puntual con índice por bandas horizontales.
pub(super) struct FastFill {
    edges: Vec<Edge>,
    offsets: Vec<u32>,
    entries: Vec<u32>,
    y_min: f64,
    y_scale: f64,
    bins: usize,
}

impl FastFill {
    pub(super) fn build(segments: &[Segment]) -> Self {
        let tolerance = flatten_tolerance(path_bbox(segments));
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
        Self::from_edges(edges)
    }

    fn from_edges(edges: Vec<Edge>) -> Self {
        if edges.is_empty() {
            return Self {
                edges,
                offsets: vec![0],
                entries: Vec::new(),
                y_min: 0.0,
                y_scale: 0.0,
                bins: 0,
            };
        }
        let mut y_min = f64::INFINITY;
        let mut y_max = f64::NEG_INFINITY;
        for edge in &edges {
            y_min = y_min.min(edge.a.y).min(edge.b.y);
            y_max = y_max.max(edge.a.y).max(edge.b.y);
        }
        let bins = (edges.len() / 4).clamp(32, 16384);
        let span = y_max - y_min;
        let y_scale = if span > 0.0 { bins as f64 / span } else { 0.0 };
        let mut counts = vec![0u32; bins];
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(edges.len());
        for edge in &edges {
            let lo = Self::bin_of(edge.a.y.min(edge.b.y), y_min, y_scale, bins);
            let hi = Self::bin_of(edge.a.y.max(edge.b.y), y_min, y_scale, bins);
            for slot in counts.iter_mut().take(hi + 1).skip(lo) {
                *slot += 1;
            }
            ranges.push((lo, hi));
        }
        let mut offsets = Vec::with_capacity(bins + 1);
        let mut total = 0u32;
        for &count in &counts {
            offsets.push(total);
            total += count;
        }
        offsets.push(total);
        let mut cursor = offsets.clone();
        let mut entries = vec![0u32; total as usize];
        for (index, &(lo, hi)) in ranges.iter().enumerate() {
            for slot in cursor.iter_mut().take(hi + 1).skip(lo) {
                let pos = *slot as usize;
                entries[pos] = index as u32;
                *slot += 1;
            }
        }
        Self {
            edges,
            offsets,
            entries,
            y_min,
            y_scale,
            bins,
        }
    }

    #[inline]
    fn bin_of(y: f64, y_min: f64, y_scale: f64, bins: usize) -> usize {
        if y_scale <= 0.0 {
            return 0;
        }
        let scaled = ((y - y_min) * y_scale).floor();
        if scaled <= 0.0 {
            0
        } else {
            (scaled as usize).min(bins - 1)
        }
    }

    #[inline]
    pub(super) fn contains(&self, p: Point, rule: FillRule) -> bool {
        if self.edges.is_empty() {
            return false;
        }
        let bin = Self::bin_of(p.y, self.y_min, self.y_scale, self.bins);
        let start = self.offsets[bin] as usize;
        let end = self.offsets[bin + 1] as usize;
        let mut winding = 0i32;
        for &raw in &self.entries[start..end] {
            let edge = self.edges[raw as usize];
            let sa = edge.a.y - p.y;
            let sb = edge.b.y - p.y;
            let sa_positive = sa >= 0.0;
            if sa_positive == (sb >= 0.0) {
                continue;
            }
            let sign = if sa_positive { 1 } else { -1 };
            let s = sa / (sa - sb);
            let crossing = edge.a.x + s * (edge.b.x - edge.a.x);
            if crossing < p.x {
                winding += sign;
            }
        }
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => winding & 1 != 0,
        }
    }
}
