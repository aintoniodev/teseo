//! Media exacta de un mosaico anidado sobre la huella de un píxel.
//!
//! La huella es un polígono convexo en las coordenadas de la celda. Se recorta
//! contra cada pieza (rectángulo de un solo color o de un solo hijo) de las
//! baldosas que toca: el color sale del área de cada trozo, sin muestrear. Los
//! trozos sobre un hijo pasan a sus coordenadas y bajan mientras el píxel no
//! pase del umbral; al pasar, pesan el color medio. Una baldosa entera dentro
//! de la huella pesa la media de la celda.

use super::model::{Cell, Slot};
use super::pieces::{Piece, SCANNED};
use super::raster::MIN_SPAN;
use super::shapes::Trapezoid;

/// Lado de huella, en celdas, a partir del cual se usa el color medio: acota
/// las baldosas que toca un píxel.
const MAX_SIDE: f64 = 64.0;
/// Producto máximo de los cuadrados de los lados de una huella, en celdas: su
/// raíz.
const MAX_SKEW: f64 = 144.0;
/// Trabajo de un recorte, en unidades: una baldosa (más una por cada 16 piezas
/// que se miran en ella), una bajada a un hijo o, `RASTER_WORK` de golpe, una consulta a
/// una textura. Gastado, lo que queda pesa su color medio. Sin este tope, hijos
/// desplazados que parten cada trozo en cuatro dan `4^niveles` trozos. El
/// recorrido es siempre el mismo, así que el color no depende de los hilos.
pub(super) const PIXEL_WORK: u32 = 4096;
/// El de un píxel de una celda con figuras, que la parten en muchos más trozos:
/// con tres niveles la mediana ya pide 15.000 unidades, y con 16.384 el p99 del
/// error era 14 niveles de 255; con 32.768 es 3.
pub(super) const FIGURE_WORK: u32 = 8 * PIXEL_WORK;
/// Ancho de los tramos de fila que comparten presupuesto en las celdas con
/// figuras. Se calculan siempre enteros, así que el color no depende de cómo se
/// repartan los hilos.
pub(super) const SEGMENT: i32 = 64;
/// Trabajo de una página entera en celdas con figuras, que se reparte a partes
/// iguales entre sus píxeles: unos 60 s de CPU en el peor caso previsto. Gastado
/// el de un tramo, lo que queda de él pesa su color medio.
pub(super) const PAGE_WORK: usize = 3 << 27;
/// Un tramo no baja de esto, cuatro veces lo que más gasta `babel` (7.840), ni
/// pasa de 12.288 por píxel.
pub(super) const SEGMENT_FLOOR: u32 = 1 << 15;
pub(super) const SEGMENT_WORK: u32 = 3 << 18;
/// Lo mismo para una textura entera, sumados sus téxeles. Agotado, la celda se
/// queda sin textura: no se guarda un téxel a medias. Construir texturas va
/// aparte de `PIXEL_WORK`: cada una se intenta una vez, pero un modelo hostil
/// puede pedir cientos, y eso son segundos.
pub(super) const TEXTURE_WORK: u32 = 1 << 19;
/// La de una celda con figuras: se han medido 915.000 unidades, y sin textura
/// cada píxel tiene que recortar todos sus niveles.
pub(super) const FIGURE_TEXTURE_WORK: u32 = 4 * TEXTURE_WORK;
/// Una textura recorre como mucho 1024 filas.
const RASTER_WORK: u32 = 16;
/// Celdas de distancia al origen a partir de las cuales las coordenadas ya no
/// distinguen una baldosa de la siguiente.
const MAX_TILES: f64 = 1e12;
/// Vértices de una huella recortada. Cada nivel añade como mucho cuatro, o seis
/// con casillas de rectas; antes de bajar a un hijo se mira que quepan.
pub(super) const MAX_VERTICES: usize = 16;

/// Si desde `from` se puede repartir el lado `side` de una huella sobre `cell`.
/// Un NaN no pasa ninguna de las comparaciones.
pub(super) fn walkable(cell: &Cell, from: (f64, f64), side: (f64, f64)) -> bool {
    let (w, h) = (side.0 * cell.inv_step_x, side.1 * cell.inv_step_y);
    w * w + h * h <= MAX_SIDE * MAX_SIDE
        && (from.0 * cell.inv_step_x).abs() <= MAX_TILES
        && (from.1 * cell.inv_step_y).abs() <= MAX_TILES
}

/// Si los dos lados de una huella se pueden recorrer y su producto, en celdas,
/// no pasa de `MAX_SKEW`: una huella muy sesgada tiene poca área y
/// los dos lados largos, y cruzaría miles de baldosas por píxel.
pub(super) fn affordable(cell: &Cell, one: (f64, f64), other: (f64, f64)) -> bool {
    let square = |(x, y): (f64, f64)| {
        let (w, h) = (x * cell.inv_step_x, y * cell.inv_step_y);
        w * w + h * h
    };
    let limit = MAX_SKEW;
    walkable(cell, (0.0, 0.0), one)
        && walkable(cell, (0.0, 0.0), other)
        && square(one) * square(other) <= limit * limit
}

/// Polígono convexo.
#[derive(Clone, Copy)]
pub(super) struct Polygon {
    points: [(f64, f64); MAX_VERTICES],
    len: usize,
}

/// Caja `[x0, y0, x1, y1]`.
pub(super) type Box4 = [f64; 4];

impl Polygon {
    const EMPTY: Polygon = Polygon {
        points: [(0.0, 0.0); MAX_VERTICES],
        len: 0,
    };

    /// Paralelogramo de lados `(a, b)` y `(c, d)` centrado en `(x, y)`.
    pub fn parallelogram((x, y): (f64, f64), [a, b, c, d]: [f64; 4]) -> Self {
        let mut out = Self::EMPTY;
        let (x0, y0) = (x - 0.5 * (a + c), y - 0.5 * (b + d));
        out.points[0] = (x0, y0);
        out.points[1] = (x0 + a, y0 + b);
        out.points[2] = (x0 + a + c, y0 + b + d);
        out.points[3] = (x0 + c, y0 + d);
        out.len = 4;
        out
    }

    /// Polígono regular de `corners` vértices.
    #[cfg(test)]
    pub fn regular((x, y): (f64, f64), radius: f64, corners: usize) -> Self {
        let mut out = Self::EMPTY;
        for i in 0..corners {
            let (sin, cos) = (i as f64 / corners as f64 * std::f64::consts::TAU).sin_cos();
            out.push((x + radius * cos, y + radius * sin));
        }
        out
    }

    pub fn rectangle([x0, y0, x1, y1]: Box4) -> Self {
        let mut out = Self::EMPTY;
        out.points[..4].copy_from_slice(&[(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
        out.len = 4;
        out
    }

    /// Cambia cada vértice por `f(vértice)`; `f` es afín.
    #[inline(always)]
    pub fn map(&mut self, f: impl Fn((f64, f64)) -> (f64, f64)) {
        for point in &mut self.points[..self.len] {
            *point = f(*point);
        }
    }

    #[inline(always)]
    pub fn points(&self) -> &[(f64, f64)] {
        &self.points[..self.len]
    }

    fn push(&mut self, point: (f64, f64)) -> bool {
        let fits = self.len < MAX_VERTICES;
        debug_assert!(fits, "polígono de más de {MAX_VERTICES} vértices");
        if fits {
            self.points[self.len] = point;
            self.len += 1;
        }
        fits
    }

    pub fn bounds(&self) -> Box4 {
        let start = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        self.points().iter().fold(start, |b, &(x, y)| {
            [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
        })
    }

    /// Doble del área, con signo.
    fn twice_area(&self) -> f64 {
        let points = self.points();
        let Some(&first) = points.first() else {
            return 0.0;
        };
        // Relativo al primer vértice: lejos del origen no se pierde precisión.
        let mut previous = (0.0, 0.0);
        let mut sum = 0.0;
        for &(x, y) in &points[1..] {
            let here = (x - first.0, y - first.1);
            sum += previous.0 * here.1 - here.0 * previous.1;
            previous = here;
        }
        sum
    }

    /// Recorta por el semiplano `side * (p[axis] - at) >= 0`.
    fn clip(&self, axis: usize, at: f64, side: f64) -> Polygon {
        self.clip_by(|p| side * (if axis == 0 { p.0 } else { p.1 } - at))
    }

    /// Recorta por el semiplano `depth(p) >= 0`; `depth` es afín.
    #[inline(always)]
    fn clip_by(&self, depth: impl Fn((f64, f64)) -> f64) -> Polygon {
        let mut out = Self::EMPTY;
        let Some(&last) = self.points().last() else {
            return out;
        };
        let (mut from, mut inside) = (last, depth(last));
        for &to in self.points() {
            let next = depth(to);
            if (inside >= 0.0) != (next >= 0.0) {
                let t = inside / (inside - next);
                out.push((from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t));
            }
            if next >= 0.0 {
                out.push(to);
            }
            (from, inside) = (to, next);
        }
        out
    }

    /// Recorta a la caja `to`; `own` es la caja del polígono, para no tocar los
    /// lados que ya cumplen.
    fn clipped(&self, own: Box4, to: Box4) -> Polygon {
        let mut out = *self;
        if own[0] < to[0] {
            out = out.clip(0, to[0], 1.0);
        }
        if own[2] > to[2] {
            out = out.clip(0, to[2], -1.0);
        }
        if own[1] < to[1] {
            out = out.clip(1, to[1], 1.0);
        }
        if own[3] > to[3] {
            out = out.clip(1, to[3], -1.0);
        }
        out
    }

    /// La parte dentro del trapecio `shape`, desplazado a `off`.
    /// `own` es su caja.
    #[inline(always)]
    pub fn within(&self, own: Box4, shape: &Trapezoid, off: (f64, f64)) -> Polygon {
        let [x0, y0, x1, y1] = shape.rect;
        let to = [x0 + off.0, y0 + off.1, x1 + off.0, y1 + off.1];
        if !overlaps(own, to) {
            return Self::EMPTY;
        }
        let mut out = self.clipped(own, to);
        let line = |[at, slope]: [f64; 2], p: (f64, f64)| p.0 - off.0 - at - slope * (p.1 - off.1);
        if let Some(left) = shape.left {
            out = out.clip_by(|p| line(left, p));
        }
        if let Some(right) = shape.right {
            out = out.clip_by(|p| -line(right, p));
        }
        out
    }

    /// Área, sin signo.
    pub fn size(&self) -> f64 {
        0.5 * self.twice_area().abs()
    }

    /// Si la caja entera cae dentro del polígono.
    fn contains(&self, [x0, y0, x1, y1]: Box4) -> bool {
        let sign = self.twice_area().signum();
        let points = self.points();
        let mut from = points[self.len - 1];
        points.iter().all(|&to| {
            let (ex, ey) = (to.0 - from.0, to.1 - from.1);
            let inside = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
                .iter()
                .all(|&(x, y)| sign * (ex * (y - from.1) - ey * (x - from.0)) >= 0.0);
            from = to;
            inside
        })
    }
}

/// Si la caja `a` cubre entera la `b`. Una franja degenerada (un vértice justo
/// en el borde de una baldosa) no encierra nada, pero sus productos cruzados
/// son todos cero y `contains` la daría por buena.
#[inline(always)]
fn covers(a: Box4, b: Box4) -> bool {
    a[0] <= b[0] && a[1] <= b[1] && a[2] >= b[2] && a[3] >= b[3]
}

#[inline(always)]
fn overlaps(a: Box4, b: Box4) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Celdas y acumulador de una huella.
pub(super) struct Coverage<'a> {
    cells: &'a [Cell],
    /// Color por área, en unidades de la celda raíz de la huella.
    sum: [f64; 3],
    /// Trabajo que queda.
    left: u32,
}

impl<'a> Coverage<'a> {
    /// Color medio de la celda `index` sobre `polygon`; `area` es la de un
    /// píxel en unidades de esa celda y `work`, el trabajo que se puede gastar,
    /// del que se descuenta lo gastado.
    pub fn mean(
        cells: &'a [Cell],
        index: u32,
        area: f64,
        polygon: &Polygon,
        work: &mut u32,
    ) -> [f64; 3] {
        let total = 0.5 * polygon.twice_area().abs();
        let mut coverage = Coverage {
            cells,
            sum: [0.0; 3],
            left: *work,
        };
        if total > 0.0 && total.is_finite() {
            coverage.cell(index, area, polygon, 1.0 / total);
            *work = coverage.left;
            coverage.sum
        } else {
            cells[index as usize].mean.map(f64::from)
        }
    }

    /// Gasta `units` si quedan; si no, agota lo que haya.
    #[inline(always)]
    fn spend(&mut self, units: u32) -> bool {
        let left = self.left.checked_sub(units);
        self.left = left.unwrap_or(0);
        left.is_some()
    }

    /// Suma el color de la celda `index` sobre `polygon`, con `weight` por
    /// unidad de área.
    fn cell(&mut self, index: u32, area: f64, polygon: &Polygon, weight: f64) {
        let cells = self.cells;
        let cell = &cells[index as usize];
        // Una huella que la textura resuelve no recorre piezas. Pedirla puede
        // pedir la del nieto y así hasta el fondo (`raster.rs`, `child_color`):
        // los topes son 128 niveles y 384 texturas.
        let size = 0.5 * polygon.twice_area().abs();
        if size > MIN_SPAN * MIN_SPAN * cell.area
            && self.spend(RASTER_WORK)
            && let Some(raster) = cell.rasters.get(cells, cell, area)
            && let Some(color) = raster.color(cell, polygon, (size / cell.area).sqrt())
        {
            return self.add(color.map(|v| v as f32), weight * size);
        }
        let bounds = polygon.bounds();
        let (lo_x, lo_y) = (cell.bbox.x0(), cell.bbox.y0());
        let tile = |p: f64, lo: f64, inv: f64| ((p - lo) * inv).floor();
        let rows = [
            tile(bounds[1], lo_y, cell.inv_step_y),
            tile(bounds[3], lo_y, cell.inv_step_y),
        ];
        let columns = [
            tile(bounds[0], lo_x, cell.inv_step_x),
            tile(bounds[2], lo_x, cell.inv_step_x),
        ];
        let limit = MAX_SIDE * 2.0;
        if !(rows[1] - rows[0] <= limit && columns[1] - columns[0] <= limit) {
            let size = 0.5 * polygon.twice_area().abs();
            return self.add(cell.mean, weight * size);
        }
        // Como mucho 129 × 129.
        let tiles = (rows[1] - rows[0] + 1.0) * (columns[1] - columns[0] + 1.0);
        if !self.spend(tiles as u32) {
            return self.add(cell.mean, weight * size);
        }
        if rows[0] == rows[1] && columns[0] == columns[1] {
            let at = (columns[0] * cell.step_x, rows[0] * cell.step_y);
            return self.tile(cell, area, (polygon, bounds), at, weight);
        }
        for row in 0..=(rows[1] - rows[0]) as usize {
            let off_y = (rows[0] + row as f64) * cell.step_y;
            let band = [
                f64::NEG_INFINITY,
                lo_y + off_y,
                f64::INFINITY,
                lo_y + off_y + cell.step_y,
            ];
            let strip = polygon.clipped(bounds, band);
            if strip.len < 3 {
                continue;
            }
            let inner = strip.bounds();
            let first = tile(inner[0], lo_x, cell.inv_step_x);
            let count = (tile(inner[2], lo_x, cell.inv_step_x) - first) as usize;
            for column in 0..=count {
                let off_x = (first + column as f64) * cell.step_x;
                let frame = [lo_x + off_x, band[1], lo_x + off_x + cell.step_x, band[3]];
                if covers(inner, frame) && strip.contains(frame) {
                    self.add(cell.mean, weight * cell.area);
                    continue;
                }
                let part = strip.clipped(inner, frame);
                if part.len >= 3 {
                    let at = (off_x, off_y);
                    self.tile(cell, area, (&part, part.bounds()), at, weight);
                }
            }
        }
    }

    /// Lo mismo para un polígono contenido en la baldosa de desplazamiento
    /// `off`.
    fn tile(
        &mut self,
        cell: &Cell,
        area: f64,
        (polygon, bounds): (&Polygon, Box4),
        off: (f64, f64),
        weight: f64,
    ) {
        let local = [
            bounds[0] - off.0,
            bounds[1] - off.1,
            bounds[2] - off.0,
            bounds[3] - off.1,
        ];
        // En una celda de muchas piezas, solo las de las casillas que toca.
        let mut near = Vec::new();
        // Las de figuras tienen una pieza por casilla mixta: se buscan antes.
        let scanned = if cell.ranges.is_empty() {
            SCANNED
        } else {
            SCANNED / 8
        };
        let pieces: &[Piece] =
            if cell.pieces.len() > scanned && self.left > 0 && cell.near(local, &mut near) {
                &near
            } else {
                &cell.pieces
            };
        // Se cobran las piezas que se miran: a lo sumo 1 + 65.025 / 16.
        if !self.spend(1 + (pieces.len() / 16) as u32) {
            let size = 0.5 * polygon.twice_area().abs();
            return self.add(cell.mean, weight * size);
        }
        for &Piece { rect, slot } in pieces {
            if !overlaps(local, rect) {
                continue;
            }
            let within = local[0] >= rect[0]
                && local[1] >= rect[1]
                && local[2] <= rect[2]
                && local[3] <= rect[3];
            let to = [
                rect[0] + off.0,
                rect[1] + off.1,
                rect[2] + off.0,
                rect[3] + off.1,
            ];
            let part = if within {
                *polygon
            } else {
                polygon.clipped(bounds, to)
            };
            if part.len >= 3 {
                self.piece(cell, area, (slot, off), &part, weight);
            }
            if within {
                break;
            }
        }
    }

    fn piece(
        &mut self,
        cell: &Cell,
        area: f64,
        (slot, off): (Slot, (f64, f64)),
        part: &Polygon,
        weight: f64,
    ) {
        let index = match slot {
            Slot::Solid(color) => return self.add(color, weight * part.size()),
            Slot::Child(index) => index,
            Slot::Mixed(mixed) => return self.mixed(cell, area, (mixed, off), part, weight),
        };
        let size = part.size();
        let child = &cell.children[index as usize];
        // Un nivel más añade como mucho cuatro vértices, seis si sus casillas
        // tienen rectas: si no caben, el trozo pesa su color medio.
        let grows = if self.cells[child.cell as usize].ranges.is_empty() {
            4
        } else {
            6
        };
        if area > child.stop_area || part.len + grows > MAX_VERTICES || !self.spend(1) {
            return self.add(child.mean, weight * size);
        }
        let inv = &child.inv;
        let mut down = *part;
        down.map(|(x, y)| {
            let (x, y) = (x - off.0, y - off.1);
            (inv.a * x + inv.c * y + inv.e, inv.b * x + inv.d * y + inv.f)
        });
        self.cell(
            child.cell,
            area * child.det_abs,
            &down,
            weight / child.det_abs,
        );
    }

    /// Una casilla atravesada por bordes inclinados: cada uno de sus
    /// trapecios es un contenido más.
    #[inline(never)]
    fn mixed(
        &mut self,
        cell: &Cell,
        area: f64,
        (index, off): (u32, (f64, f64)),
        part: &Polygon,
        weight: f64,
    ) {
        let shapes = cell.shapes(index);
        // Recortar un trapecio cuesta mucho más que mirar una pieza.
        if !self.spend(1 + (shapes.len() / 4) as u32) {
            return self.add(cell.mean, weight * part.size());
        }
        let own = part.bounds();
        let local = [
            own[0] - off.0,
            own[1] - off.1,
            own[2] - off.0,
            own[3] - off.1,
        ];
        for shape in shapes {
            if shape.misses(local) {
                continue;
            }
            // Si cae entera en un trapecio, no toca ningún otro.
            if shape.holds(local) {
                return self.piece(cell, area, (shape.slot, off), part, weight);
            }
            let inside = part.within(own, shape, off);
            if inside.len >= 3 {
                self.piece(cell, area, (shape.slot, off), &inside, weight);
            }
        }
    }

    #[inline(always)]
    fn add(&mut self, color: [f32; 3], weight: f64) {
        for (total, value) in self.sum.iter_mut().zip(color) {
            *total += f64::from(value) * weight;
        }
    }
}
