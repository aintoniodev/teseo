//! Aplanado de curvas y recorte de tramos a la región de píxeles.
//!
//! Todas las cuentas de posición se hacen en `f64` y en coordenadas de la
//! página (píxeles del dispositivo). Solo al final, ya recortadas y relativas
//! al origen de la región, se convierten a `f32`.

use crate::geom::{Matrix, Point};
use crate::scene::{PathRef, Segment};

/// Error máximo de aplanado de una cúbica, en píxeles. Con 0,08 en vez de 0,02
/// el pergamino hace un 19 % menos de instrucciones; frente al modo exacto queda
/// en media 0,05 y p99 2 (`docs/medidas/aplanado1.md`).
pub const FLATTEN_TOLERANCE: f64 = 0.08;

/// Tramo en píxeles, relativo al origen de la región.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Line {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// Región de píxeles de la imagen: `[x0, x1) × [y0, y1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Region {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Region {
    /// Ancho en píxeles de la región, cero si está vacía.
    #[inline]
    pub fn width(&self) -> i32 {
        (self.x1 - self.x0).max(0)
    }

    /// Alto en píxeles de la región, cero si está vacía.
    #[inline]
    pub fn height(&self) -> i32 {
        (self.y1 - self.y0).max(0)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
}

/// Aplana un trazado, lo cierra y lo recorta a la región.
///
/// Vacía `out` y añade los tramos resultantes en coordenadas relativas al
/// origen de la región.
pub fn flatten(path: PathRef<'_>, to_device: &Matrix, region: &Region, out: &mut Vec<Line>) {
    out.clear();
    if region.is_empty() {
        return;
    }
    let mut active: Option<(Point, Point)> = None;
    let mut pending: Option<Point> = None;

    let close_active = |active: &mut Option<(Point, Point)>, out: &mut Vec<Line>| {
        if let Some((start, current)) = active.take()
            && current != start
        {
            emit_clipped(current, start, region, out);
        }
    };

    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                close_active(&mut active, out);
                pending = None;
                let q = to_device.apply(p);
                active = Some((q, q));
            }
            Segment::Line(p) => {
                if active.is_none() {
                    let start = pending.take().unwrap_or_else(|| to_device.apply(p));
                    active = Some((start, start));
                }
                let q = to_device.apply(p);
                let (_, current) = active.as_mut().expect("subtrazado activo");
                if *current != q {
                    emit_clipped(*current, q, region, out);
                    *current = q;
                }
            }
            Segment::Cubic(c1, c2, p) => {
                if active.is_none() {
                    let start = pending.take().unwrap_or_else(|| to_device.apply(p));
                    active = Some((start, start));
                }
                let c1d = to_device.apply(c1);
                let c2d = to_device.apply(c2);
                let p3d = to_device.apply(p);
                let (_, current) = active.as_mut().expect("subtrazado activo");
                let p0d = *current;
                let top = region.y0 as f64;
                let right = region.x1 as f64;
                let bottom = region.y1 as f64;
                let min_x = p0d.x.min(c1d.x).min(c2d.x).min(p3d.x);
                let max_x = p0d.x.max(c1d.x).max(c2d.x).max(p3d.x);
                let min_y = p0d.y.min(c1d.y).min(c2d.y).min(p3d.y);
                let max_y = p0d.y.max(c1d.y).max(c2d.y).max(p3d.y);
                if max_y < top || min_y > bottom || min_x > right || max_x.is_nan() {
                    *current = p3d;
                    continue;
                }
                let steps = cubic_steps(p0d, c1d, c2d, p3d);
                let mut previous = p0d;
                for step in 1..=steps {
                    let t = step as f64 / steps as f64;
                    let q = cubic_point(p0d, c1d, c2d, p3d, t);
                    if q != previous {
                        emit_clipped(previous, q, region, out);
                        previous = q;
                    }
                }
                *current = previous;
            }
            Segment::Close => {
                if let Some((start, current)) = active.take() {
                    if current != start {
                        emit_clipped(current, start, region, out);
                    }
                    pending = Some(start);
                }
            }
        }
    }
    close_active(&mut active, out);
}

/// Número de tramos de una cúbica en coordenadas de dispositivo.
///
/// Se obtiene de las segundas diferencias de los puntos de control: el error
/// de la poligonal uniforme de `n` tramos está acotado por
/// `(3/4) * M / n²`, con `M` el mayor de `|p0 - 2p1 + p2|` y
/// `|p1 - 2p2 + p3|`.
#[inline]
pub(crate) fn cubic_steps(p0: Point, c1: Point, c2: Point, p3: Point) -> usize {
    let d0x = p0.x - 2.0 * c1.x + c2.x;
    let d0y = p0.y - 2.0 * c1.y + c2.y;
    let d1x = c1.x - 2.0 * c2.x + p3.x;
    let d1y = c1.y - 2.0 * c2.y + p3.y;
    let m = d0x.hypot(d0y).max(d1x.hypot(d1y));
    if !m.is_finite() || m <= 0.0 {
        return 1;
    }
    let needed = (0.75 * m / FLATTEN_TOLERANCE).sqrt().ceil();
    if !needed.is_finite() || needed <= 1.0 {
        1
    } else if needed > 1_000_000.0 {
        1_000_000
    } else {
        needed as usize
    }
}

#[inline]
fn cubic_point(p0: Point, c1: Point, c2: Point, p3: Point, t: f64) -> Point {
    let u = 1.0 - t;
    let uu = u * u;
    let tt = t * t;
    let w0 = uu * u;
    let w1 = 3.0 * uu * t;
    let w2 = 3.0 * u * tt;
    let w3 = tt * t;
    Point::new(
        w0 * p0.x + w1 * c1.x + w2 * c2.x + w3 * p3.x,
        w0 * p0.y + w1 * c1.y + w2 * c2.y + w3 * p3.y,
    )
}

/// Recorta un tramo en coordenadas de dispositivo y lo emite relativo a la
/// región.
pub(crate) fn emit_clipped(p0: Point, p1: Point, region: &Region, out: &mut Vec<Line>) {
    let left = region.x0 as f64;
    let top = region.y0 as f64;
    let right = region.x1 as f64;
    let bottom = region.y1 as f64;
    // Tramo entero dentro de la región: no hay nada que recortar.
    if p0.x > left
        && p0.x < right
        && p1.x > left
        && p1.x < right
        && p0.y >= top
        && p0.y <= bottom
        && p1.y >= top
        && p1.y <= bottom
    {
        let line = Line {
            x0: (p0.x - left) as f32,
            y0: (p0.y - top) as f32,
            x1: (p1.x - left) as f32,
            y1: (p1.y - top) as f32,
        };
        if line.x0 != line.x1 || line.y0 != line.y1 {
            out.push(line);
        }
        return;
    }
    if !(p0.x.is_finite() && p0.y.is_finite() && p1.x.is_finite() && p1.y.is_finite()) {
        return;
    }
    clip_line_raw(
        p0.x,
        p0.y,
        p1.x,
        p1.y,
        left,
        top,
        right,
        bottom,
        |x0, y0, x1, y1| {
            let rx0 = (x0 - left).clamp(0.0, right - left) as f32;
            let ry0 = (y0 - top).clamp(0.0, bottom - top) as f32;
            let rx1 = (x1 - left).clamp(0.0, right - left) as f32;
            let ry1 = (y1 - top).clamp(0.0, bottom - top) as f32;
            if rx0 != rx1 || ry0 != ry1 {
                out.push(Line {
                    x0: rx0,
                    y0: ry0,
                    x1: rx1,
                    y1: ry1,
                });
            }
        },
    );
}

/// Recorta un tramo al rectángulo `[left, right] × [top, bottom]`.
///
/// Lo que queda por encima, por debajo o a la derecha se descarta. Lo que
/// queda a la izquierda se proyecta sobre el borde izquierdo conservando la
/// `y`, para que el número de vueltas que entra por la izquierda no cambie.
/// Las llamadas emitidas conservan la dirección del tramo original.
#[allow(clippy::too_many_arguments)]
pub(crate) fn clip_line_raw(
    ax: f64,
    ay: f64,
    bx: f64,
    by: f64,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
    mut emit: impl FnMut(f64, f64, f64, f64),
) {
    let (mut ax, mut ay, mut bx, mut by) = (ax, ay, bx, by);

    // Recorte vertical a [top, bottom]. Se fijan las `y` en el borde y se
    // interpola solo la `x`, para no perder las cifras pequeñas al restar
    // coordenadas enormes.
    if by == ay {
        if ay < top || ay > bottom {
            return;
        }
    } else {
        if (ay < top && by < top) || (ay > bottom && by > bottom) {
            return;
        }
        let x0 = ax;
        let x1 = bx;
        let y0 = ay;
        let y1 = by;
        let ny0 = y0.clamp(top, bottom);
        let ny1 = y1.clamp(top, bottom);
        if ny0 == ny1 {
            return;
        }
        let dy = y1 - y0;
        ax = if ny0 == y0 {
            x0
        } else {
            x0 + (x1 - x0) * ((ny0 - y0) / dy)
        };
        bx = if ny1 == y1 {
            x1
        } else {
            x0 + (x1 - x0) * ((ny1 - y0) / dy)
        };
        ay = ny0;
        by = ny1;
    }

    // Recorte por la derecha: se descarta.
    if ax > right && bx > right {
        return;
    }
    if ax > right || bx > right {
        let dx = bx - ax;
        if dx == 0.0 {
            return;
        }
        let x0 = ax;
        let y0 = ay;
        let y1 = by;
        let t = (right - x0) / dx;
        let y = y0 + (y1 - y0) * t;
        if ax > right {
            ax = right;
            ay = y;
        } else {
            bx = right;
            by = y;
        }
    }

    // Recorte por la izquierda: se proyecta sobre el borde.
    if ax < left && bx < left {
        if ay != by {
            emit(left, ay, left, by);
        }
        return;
    }
    if ax < left {
        let dx = bx - ax;
        if dx <= 0.0 {
            return;
        }
        let cross_y = ay + (by - ay) * ((left - ax) / dx);
        if cross_y != ay {
            emit(left, ay, left, cross_y);
        }
        if bx != left || by != cross_y {
            emit(left, cross_y, bx, by);
        }
        return;
    }
    if bx < left {
        let dx = bx - ax;
        if dx >= 0.0 {
            return;
        }
        let cross_y = ay + (by - ay) * ((left - ax) / dx);
        if ax != left || ay != cross_y {
            emit(ax, ay, left, cross_y);
        }
        if by != cross_y {
            emit(left, cross_y, left, by);
        }
        return;
    }

    if ax != bx || ay != by {
        emit(ax, ay, bx, by);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{PathBuilder, PathStore};

    fn flatten_builder(builder: PathBuilder, matrix: &Matrix, region: &Region) -> Vec<Line> {
        let mut store = PathStore::new();
        let id = store.add(builder.finish());
        let path = store.get(id).expect("trazado");
        let mut out = Vec::new();
        flatten(path, matrix, region, &mut out);
        out
    }

    #[test]
    fn clipping_projects_left_and_discards_outside() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 10,
            y1: 10,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(-5.0, 2.0));
        b.line_to(Point::new(5.0, 8.0));
        let lines = flatten_builder(b, &Matrix::identity(), &region);
        // Al cerrarse el subtrazado hay cuatro tramos: la proyección sobre
        // x=0 (de y=2 a y=5), la parte interior y los dos de vuelta.
        assert_eq!(lines.len(), 4);
        assert_eq!(
            (lines[0].x0, lines[0].y0, lines[0].x1, lines[0].y1),
            (0.0, 2.0, 0.0, 5.0)
        );
        assert_eq!(
            (lines[1].x0, lines[1].y0, lines[1].x1, lines[1].y1),
            (0.0, 5.0, 5.0, 8.0)
        );

        let mut above = PathBuilder::new();
        above.move_to(Point::new(1.0, -5.0));
        above.line_to(Point::new(8.0, -2.0));
        assert!(flatten_builder(above, &Matrix::identity(), &region).is_empty());

        let mut below = PathBuilder::new();
        below.move_to(Point::new(1.0, 12.0));
        below.line_to(Point::new(8.0, 15.0));
        assert!(flatten_builder(below, &Matrix::identity(), &region).is_empty());

        let mut right = PathBuilder::new();
        right.move_to(Point::new(12.0, 1.0));
        right.line_to(Point::new(15.0, 8.0));
        assert!(flatten_builder(right, &Matrix::identity(), &region).is_empty());

        let mut crossing_right = PathBuilder::new();
        crossing_right.move_to(Point::new(5.0, 0.0));
        crossing_right.line_to(Point::new(15.0, 10.0));
        let lines = flatten_builder(crossing_right, &Matrix::identity(), &region);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            (lines[0].x0, lines[0].y0, lines[0].x1, lines[0].y1),
            (5.0, 0.0, 10.0, 5.0)
        );
        assert_eq!(
            (lines[1].x0, lines[1].y0, lines[1].x1, lines[1].y1),
            (10.0, 5.0, 5.0, 0.0)
        );
    }

    #[test]
    fn open_subpaths_are_closed() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 10,
            y1: 10,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(1.0, 1.0));
        b.line_to(Point::new(9.0, 1.0));
        b.line_to(Point::new(1.0, 9.0));
        let lines = flatten_builder(b, &Matrix::identity(), &region);
        assert_eq!(lines.len(), 3);
        assert_eq!(
            (lines[2].x0, lines[2].y0, lines[2].x1, lines[2].y1),
            (1.0, 9.0, 1.0, 1.0)
        );
    }

    #[test]
    fn tiny_cubic_is_one_straight_segment() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 10,
            y1: 10,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(1.0, 1.0));
        b.cubic_to(
            Point::new(1.002, 1.002),
            Point::new(1.004, 0.998),
            Point::new(1.006, 1.0),
        );
        b.close();
        let lines = flatten_builder(b, &Matrix::identity(), &region);
        // Una recta de la cúbica más la arista de cierre.
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn huge_segment_clips_without_losing_small_values() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 8,
            y1: 6,
        };
        let mut b = PathBuilder::new();
        let huge = 1e19;
        b.move_to(Point::new(-huge, 1e19));
        b.line_to(Point::new(-huge, -1e19));
        let lines = flatten_builder(b, &Matrix::identity(), &region);
        assert_eq!(lines.len(), 2);
        for line in &lines {
            assert_eq!(line.x0, 0.0);
            assert_eq!(line.x1, 0.0);
            assert!(((line.y0 - line.y1).abs() - 6.0).abs() < 1e-5);
        }
    }
}
