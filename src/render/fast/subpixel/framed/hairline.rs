//! Lo mucho menor que una subcelda suma su área sin rasterizarse: los trazos
//! finísimos, largo por ancho a lo largo de su eje; las figuras diminutas,
//! entera en la subcelda de su centro. La tinta total es la misma.

use super::super::SUB;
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

    /// El segmento de `a` a `b`, en subceldas, con `width` de ancho: un lado
    /// solo, con el que las pruebas comparan la figura entera.
    #[cfg(test)]
    pub(super) fn add_hairline(&mut self, a: Point, b: Point, width: f64) {
        let Some((start, end)) = clip_to_band(a, b, &self.band.band_region) else {
            return;
        };
        Side::new(start, end, width).walk(|x, y, area| self.add_subcell(x, y, area));
    }

    /// Los cuatro lados de `corners`, con el ancho de cada par. Lo mismo que
    /// cuatro `add_hairline`; con la figura entera bien dentro de la banda, sin
    /// recortar cada lado ni comprobar cada subcelda.
    #[inline]
    pub(super) fn add_hair_quad(&mut self, corners: &[Point; 4], widths: [f64; 2]) {
        let band = self.band.band_region;
        // Una rejilla girada reparte filas enteras a cada banda que cruzan:
        // muchos de sus anillos caen fuera.
        if wholly_outside(corners, &band) {
            return;
        }
        let inside = well_inside(corners, &band);
        // Los cuatro lados se preparan antes de recorrer ninguno: sus
        // divisiones y raíces no esperan a que acabe el lado anterior.
        let sides: [Side; 4] = std::array::from_fn(|i| {
            let (a, b) = (corners[i], corners[(i + 1) % 4]);
            let ends = if inside {
                // El extremo tal como lo deja el recorte, redondeo incluido.
                Some((a, Point::new(a.x + (b.x - a.x), a.y + (b.y - a.y))))
            } else {
                clip_to_band(a, b, &band)
            };
            ends.map_or(Side::EMPTY, |(a, b)| Side::new(a, b, widths[i % 2]))
        });
        if inside {
            let mut lot = Lot::new(self);
            for side in sides {
                side.walk(|x, y, area| lot.add(x, y, area));
            }
        } else {
            for side in sides {
                side.walk(|x, y, area| self.add_subcell(x, y, area));
            }
        }
    }
}

/// El lote a mano mientras se recorre una figura que no se sale de la banda.
struct Lot<'a> {
    cov: &'a mut [[f32; SUB]],
    marked: &'a mut [bool],
    touched: &'a mut Vec<usize>,
    top: i32,
    width: usize,
    /// El último píxel apuntado: casi siempre es el siguiente.
    last: usize,
}

impl<'a> Lot<'a> {
    #[inline]
    fn new(worker: &'a mut Worker) -> Self {
        Self {
            cov: worker.batch_cov.as_chunks_mut::<SUB>().0,
            marked: &mut worker.batch_marked,
            touched: &mut worker.batch_touched,
            top: worker.band.band_top,
            width: worker.band.width,
            last: usize::MAX,
        }
    }

    /// `add_batch_ready` para la subcelda `(x, y)`, que está en la banda.
    #[inline(always)]
    fn add(&mut self, x: i32, y: i32, area: f32) {
        if area <= 0.0 {
            return;
        }
        let pixel = ((y >> 2) - self.top) as usize * self.width + (x >> 2) as usize;
        if pixel != self.last {
            if !self.marked[pixel] {
                self.marked[pixel] = true;
                self.touched.push(pixel);
            }
            self.last = pixel;
        }
        self.cov[pixel][((y & 3) * 4 + (x & 3)) as usize] += area.clamp(0.0, 1.0);
    }
}

/// Si todos los puntos quedan al mismo lado de la banda: no dejan tinta.
#[inline]
pub(super) fn wholly_outside(points: &[Point; 4], band: &Region) -> bool {
    let (left, top) = (f64::from(band.x0) * 4.0, f64::from(band.y0) * 4.0);
    let (right, bottom) = (f64::from(band.x1) * 4.0, f64::from(band.y1) * 4.0);
    points.iter().all(|p| p.y < top)
        || points.iter().all(|p| p.y >= bottom)
        || points.iter().all(|p| p.x < left)
        || points.iter().all(|p| p.x >= right)
}

/// Si los puntos distan al menos dos subceldas de los bordes de la banda: ni el
/// redondeo del recorrido se sale de ella. Con `NaN`, no.
#[inline]
pub(super) fn well_inside(points: &[Point; 4], band: &Region) -> bool {
    let (left, top) = (f64::from(band.x0) * 4.0, f64::from(band.y0) * 4.0);
    let (right, bottom) = (f64::from(band.x1) * 4.0, f64::from(band.y1) * 4.0);
    points
        .iter()
        .all(|p| p.x >= left + 2.0 && p.x <= right - 2.0 && p.y >= top + 2.0 && p.y <= bottom - 2.0)
}

/// Un lado ya recortado, listo para recorrer sus subceldas.
#[derive(Clone, Copy)]
struct Side {
    x: i32,
    y: i32,
    /// Paso de columna y de fila: -1, 0 o 1.
    ix: i32,
    iy: i32,
    /// Parámetro del siguiente borde de columna y de fila, y entre dos.
    tx: f64,
    ty: f64,
    step_x: f64,
    step_y: f64,
    /// Tinta del lado entero.
    ink: f64,
    /// Subceldas que cruza como mucho; cero si no deja tinta.
    cells: usize,
}

impl Side {
    const EMPTY: Self = Self {
        x: 0,
        y: 0,
        ix: 0,
        iy: 0,
        tx: 0.0,
        ty: 0.0,
        step_x: 0.0,
        step_y: 0.0,
        ink: 0.0,
        cells: 0,
    };

    /// El segmento ya recortado de `start` a `end`, en subceldas.
    #[inline(always)]
    fn new(start: Point, end: Point, width: f64) -> Self {
        let (dx, dy) = (end.x - start.x, end.y - start.y);
        // Recortado a la banda, el cuadrado no desborda: sobra `hypot`.
        let ink = (dx * dx + dy * dy).sqrt() * width;
        if !(ink.is_finite() && ink > 0.0) {
            return Self::EMPTY;
        }
        let (x, y) = (start.x.floor() as i32, start.y.floor() as i32);
        let next = |p: f64, cell: i32, d: f64| {
            if d == 0.0 {
                return (f64::INFINITY, f64::INFINITY, 0);
            }
            let edge = f64::from(cell) + if d > 0.0 { 1.0 } else { 0.0 };
            ((edge - p) / d, 1.0 / d.abs(), if d > 0.0 { 1 } else { -1 })
        };
        let (tx, step_x, ix) = next(start.x, x, dx);
        let (ty, step_y, iy) = next(start.y, y, dy);
        Self {
            x,
            y,
            ix,
            iy,
            tx,
            ty,
            step_x,
            step_y,
            ink,
            // Ya recortado, cruza como mucho estas subceldas: el tope no
            // depende del redondeo de `t`.
            cells: dx.abs() as usize + dy.abs() as usize + 4,
        }
    }

    /// Reparte la tinta entre las subceldas que cruza, por el largo que pasa
    /// en cada una.
    #[inline(always)]
    fn walk(self, mut deposit: impl FnMut(i32, i32, f32)) {
        let Self {
            mut x,
            mut y,
            mut tx,
            mut ty,
            ..
        } = self;
        let mut t = 0.0f64;
        for _ in 0..self.cells {
            // Sin `NaN` posible, comparar es `min` con menos instrucciones.
            let nearest = if ty < tx { ty } else { tx };
            let until = if nearest > 1.0 { 1.0 } else { nearest };
            deposit(x, y, (self.ink * (until - t)) as f32);
            t = until;
            if t >= 1.0 {
                return;
            }
            if tx <= ty {
                (x, tx) = (x + self.ix, tx + self.step_x);
            } else {
                (y, ty) = (y + self.iy, ty + self.step_y);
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
