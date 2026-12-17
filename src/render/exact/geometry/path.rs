//! Aplanado común de cúbicas y cálculo de la caja de un trazado.

use crate::geom::{Point, Rect};
use crate::scene::Segment;

/// Error máximo de aplanado, relativo a la diagonal de la caja del trazado.
///
/// El criterio de parada exige que los dos puntos de control estén a distancia
/// como mucho `tolerance` del segmento que une los extremos. Como la cúbica
/// está en la envolvente convexa de sus cuatro puntos de control y la distancia
/// a un segmento es una función convexa, la curva entera queda a esa misma
/// distancia o menos de la cuerda. La fracción máxima es `2e-5`.
pub(crate) const FLATTEN_FRACTION: f64 = 2e-5;

/// Profundidad máxima de subdivisión de una cúbica; evita bucles con curvas degeneradas.
const MAX_FLATTEN_DEPTH: u32 = 40;

/// Caja envolvente de todos los puntos de un trazado, incluidos los de control.
pub(crate) fn path_bbox(segments: &[Segment]) -> Option<Rect> {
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
    if any {
        Some(Rect::new(min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

/// Tolerancia de aplanado del trazado: `2e-5` veces la diagonal de su caja.
pub(crate) fn flatten_tolerance(bbox: Option<Rect>) -> f64 {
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
    let t = ((p.x - a.x) * ex + (p.y - a.y) * ey) / len_sq;
    let t = t.clamp(0.0, 1.0);
    let qx = a.x + ex * t;
    let qy = a.y + ey * t;
    let dx = p.x - qx;
    let dy = p.y - qy;
    dx * dx + dy * dy
}

#[inline]
fn is_flat(p0: Point, c1: Point, c2: Point, p3: Point, tol_sq: f64) -> bool {
    let d1 = point_segment_distance_sq(c1, p0, p3);
    let d2 = point_segment_distance_sq(c2, p0, p3);
    d1 <= tol_sq && d2 <= tol_sq
}

#[inline]
fn midpoint(a: Point, b: Point) -> Point {
    Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5)
}

fn flatten_rec(
    p0: Point,
    c1: Point,
    c2: Point,
    p3: Point,
    tol_sq: f64,
    depth: u32,
    out: &mut Vec<Point>,
) {
    if depth >= MAX_FLATTEN_DEPTH || is_flat(p0, c1, c2, p3, tol_sq) {
        out.push(p3);
        return;
    }
    let p01 = midpoint(p0, c1);
    let p12 = midpoint(c1, c2);
    let p23 = midpoint(c2, p3);
    let p012 = midpoint(p01, p12);
    let p123 = midpoint(p12, p23);
    let mid = midpoint(p012, p123);
    flatten_rec(p0, p01, p012, mid, tol_sq, depth + 1, out);
    flatten_rec(mid, p123, p23, p3, tol_sq, depth + 1, out);
}

/// Aplana una cúbica y añade a `out` los puntos intermedios y el final, sin el inicial.
///
/// El error máximo respecto a la curva es `tolerance` (acotado por el criterio
/// de los puntos de control); `max_depth` lo acota en la práctica.
pub(crate) fn flatten_cubic_points(
    p0: Point,
    c1: Point,
    c2: Point,
    p3: Point,
    tolerance: f64,
    out: &mut Vec<Point>,
) {
    let tol_sq = tolerance * tolerance;
    flatten_rec(p0, c1, c2, p3, tol_sq, 0, out);
}
