//! Lo mucho menor que una subcelda suma su área sin rasterizarse: los trazos
//! finísimos, largo por ancho a lo largo de su eje; las figuras diminutas,
//! entera en la subcelda de su centro. La tinta total es la misma.

use super::Worker;
use crate::geom::Point;
use crate::render::fast::flatten::Region;

/// Ancho, en subceldas, hasta el que un lado se pinta como su eje.
pub(super) const HAIR_WIDTH: f64 = 0.25;
/// Caja, en subceldas, hasta la que una figura va entera a una subcelda.
pub(super) const SPECK_SIZE: f64 = 1.0;

impl Worker {
    /// Suma `area` (en subceldas) a la subcelda `(x, y)` de la banda.
    #[inline]
    pub(super) fn add_subcell(&mut self, x: i32, y: i32, area: f32) {
        let (px, py) = (x >> 2, y >> 2);
        let band = self.band.band_region;
        if px < band.x0 || px >= band.x1 || py < band.y0 || py >= band.y1 {
            return;
        }
        self.add_batch_ready(px, py, ((y & 3) * 4 + (x & 3)) as usize, area);
    }

    /// El segmento de `a` a `b`, en subceldas, con `width` de ancho.
    pub(super) fn add_hairline(&mut self, a: Point, b: Point, width: f64) {
        let Some((start, end)) = clip_to_band(a, b, &self.band.band_region) else {
            return;
        };
        let (dx, dy) = (end.x - start.x, end.y - start.y);
        let ink = dx.hypot(dy) * width;
        if !(ink.is_finite() && ink > 0.0) {
            return;
        }
        let (mut x, mut y) = (start.x.floor() as i32, start.y.floor() as i32);
        // Parámetro del siguiente borde de columna y de fila.
        let next = |p: f64, cell: i32, d: f64| {
            if d == 0.0 {
                return (f64::INFINITY, f64::INFINITY, 0);
            }
            let edge = f64::from(cell) + if d > 0.0 { 1.0 } else { 0.0 };
            ((edge - p) / d, 1.0 / d.abs(), d.signum() as i32)
        };
        let (mut tx, step_x, ix) = next(start.x, x, dx);
        let (mut ty, step_y, iy) = next(start.y, y, dy);
        let mut t = 0.0f64;
        // Ya recortado, cruza como mucho estas subceldas: el tope no depende
        // del redondeo de `t`.
        let cells = dx.abs() as usize + dy.abs() as usize + 4;
        for _ in 0..cells {
            let until = tx.min(ty).min(1.0);
            self.add_subcell(x, y, (ink * (until - t)) as f32);
            t = until;
            if t >= 1.0 {
                return;
            }
            if tx <= ty {
                (x, tx) = (x + ix, tx + step_x);
            } else {
                (y, ty) = (y + iy, ty + step_y);
            }
        }
    }
}

/// El tramo de `a`-`b` que cae en la banda, en subceldas, con sus extremos
/// dentro de ella. `None` si no la cruza o algún extremo no es un número.
fn clip_to_band(a: Point, b: Point, band: &Region) -> Option<(Point, Point)> {
    if ![a.x, a.y, b.x, b.y].iter().all(|v| v.is_finite()) {
        return None;
    }
    let (left, top) = (f64::from(band.x0) * 4.0, f64::from(band.y0) * 4.0);
    let (right, bottom) = (f64::from(band.x1) * 4.0, f64::from(band.y1) * 4.0);
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (start, delta, lo, hi) in [(a.x, dx, left, right), (a.y, dy, top, bottom)] {
        if delta == 0.0 {
            if start < lo || start >= hi {
                return None;
            }
            continue;
        }
        let (u, v) = ((lo - start) / delta, (hi - start) / delta);
        (t0, t1) = (t0.max(u.min(v)), t1.min(u.max(v)));
    }
    // Con extremos enormes el punto recortado cae a varias subceldas del
    // borde: se sujeta a la banda.
    let at = |t: f64| {
        Point::new(
            (a.x + dx * t).max(left).min(right),
            (a.y + dy * t).max(top).min(bottom),
        )
    };
    (t1 > t0).then(|| (at(t0), at(t1)))
}
