//! Lo mucho menor que una subcelda suma su área sin rasterizarse: los trazos
//! finísimos, largo por ancho a lo largo de su eje; las figuras diminutas,
//! entera en la subcelda de su centro. La tinta total es la misma.

use super::Worker;
use crate::geom::Point;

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
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let length = dx.hypot(dy);
        let band = self.band.band_region;
        let (top, bottom) = (f64::from(band.y0) * 4.0, f64::from(band.y1) * 4.0);
        let right = f64::from(band.x1) * 4.0;
        if !length.is_finite() || length <= 0.0 {
            return;
        }
        // Solo el tramo que cae en la banda, para no recorrer lo de fuera.
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        for (start, delta, lo, hi) in [(a.x, dx, 0.0, right), (a.y, dy, top, bottom)] {
            if delta == 0.0 {
                if start < lo || start >= hi {
                    return;
                }
                continue;
            }
            let (u, v) = ((lo - start) / delta, (hi - start) / delta);
            (t0, t1) = (t0.max(u.min(v)), t1.min(u.max(v)));
        }
        if t1 <= t0 {
            return;
        }
        let ink = length * width;
        let (sx, sy) = (a.x + dx * t0, a.y + dy * t0);
        let (mut x, mut y) = (sx.floor() as i32, sy.floor() as i32);
        // Parámetro del siguiente borde de columna y de fila.
        let next = |p: f64, cell: i32, d: f64| {
            if d == 0.0 {
                return (f64::INFINITY, f64::INFINITY, 0);
            }
            let edge = f64::from(cell) + if d > 0.0 { 1.0 } else { 0.0 };
            (t0 + (edge - p) / d, 1.0 / d.abs(), d.signum() as i32)
        };
        let (mut tx, step_x, ix) = next(sx, x, dx);
        let (mut ty, step_y, iy) = next(sy, y, dy);
        let mut t = t0;
        while t < t1 {
            let end = tx.min(ty).min(t1);
            self.add_subcell(x, y, (ink * (end - t)) as f32);
            t = end;
            if tx <= ty {
                (x, tx) = (x + ix, tx + step_x);
            } else {
                (y, ty) = (y + iy, ty + step_y);
            }
        }
    }
}
