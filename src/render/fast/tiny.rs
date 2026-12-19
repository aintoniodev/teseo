//! Marcas más pequeñas que el píxel: cobertura analítica en rejillas pequeñas.
//!
//! Los polígonos diminutos y los rectángulos trazados se cubren píxel a píxel
//! en la pila, sin aplanar ni llamar al rasterizador general.

use super::flatten::Region;
use crate::geom::{Matrix, Point};
use crate::scene::{FillRule, PathRef, Segment};

/// Indica si una matriz tiene inversa sin calcularla.
#[inline]
pub(super) fn invertible(m: &Matrix) -> bool {
    let det = m.determinant();
    det != 0.0 && det.is_finite()
}

/// Rejilla de cobertura de un polígono diminuto, como mucho N×N celdas.
pub(super) struct TinyPoly<const N: usize> {
    pub width: usize,
    pub height: usize,
    /// Área con signo acumulada de cada celda.
    cells: [[f64; N]; N],
}

impl<const N: usize> TinyPoly<N> {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            cells: [[0.0; N]; N],
        }
    }

    /// Añade una arista en coordenadas locales de la región (píxeles).
    #[inline]
    pub fn add_edge(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) {
        if y0 == y1 || !x0.is_finite() || !x1.is_finite() || !y0.is_finite() || !y1.is_finite() {
            return;
        }
        let orient = if y1 < y0 { 1.0 } else { -1.0 };
        let ymin = y0.min(y1);
        let ymax = y0.max(y1);
        let row0 = ymin.floor() as i64;
        let row1 = (ymax.ceil() as i64) - 1;
        let row_start = row0.max(0);
        let row_end = row1.min(self.height as i64 - 1);
        if row_start > row_end {
            return;
        }
        let slope = (x1 - x0) / (y1 - y0);
        for row in row_start..=row_end {
            let ya = ymin.max(row as f64);
            let yb = ymax.min(row as f64 + 1.0);
            if yb <= ya {
                continue;
            }
            let xa = x0 + (ya - y0) * slope;
            let xb = x0 + (yb - y0) * slope;
            let dy = yb - ya;
            let lo = xa.min(xb);
            let hi = xa.max(xb);
            // La misma integral que `integral_at`, sin ramas: la parte
            // inclinada se satura en el ancho del tramo y el resto es recto.
            // Todas las columnas pasan por ella: a la izquierda del tramo da
            // cero y a su derecha, la altura entera.
            let span = hi - lo;
            let half = if span > 0.0 { 0.5 / span } else { 0.0 };
            let area = |x: f64| {
                let d = (x - lo).max(0.0).min(span);
                dy * (d * d * half + (x - hi).max(0.0))
            };
            let mut left = area(0.0);
            let used = if N > 4 { self.width } else { N };
            for (cx, cell) in self.cells[row as usize].iter_mut().take(used).enumerate() {
                let right = area((cx + 1) as f64);
                *cell += orient * (right - left);
                left = right;
            }
        }
    }

    /// Área con signo de cada píxel, ya normalizada a cobertura.
    ///
    /// Devuelve `None` si la orientación se mezcla o alguna celda supera el
    /// píxel: en ese caso el llamador vuelve al camino general.
    pub fn finish(&self) -> Option<[[f32; N]; N]> {
        let mut total = 0.0;
        for row in &self.cells[..self.height] {
            for &value in &row[..self.width] {
                if !value.is_finite() || value.abs() > 1.0 + 1e-6 {
                    return None;
                }
                total += value;
            }
        }
        let sign = if total < 0.0 { -1.0 } else { 1.0 };
        let mut out = [[0.0f32; N]; N];
        for (out_row, cell_row) in out.iter_mut().zip(&self.cells).take(self.height) {
            for (slot, &value) in out_row.iter_mut().zip(cell_row).take(self.width) {
                let v = value * sign;
                if v < -1e-9 {
                    return None;
                }
                *slot = v.clamp(0.0, 1.0) as f32;
            }
        }
        Some(out)
    }
}

/// Integral `∫ (X - x(y))₊ dy` de un tramo de fila con `x` lineal de `xa` a `xb`.
#[inline]
pub(super) fn integral_at(x: f64, xa: f64, xb: f64, dy: f64) -> f64 {
    if xa == xb {
        if x > xa { dy * (x - xa) } else { 0.0 }
    } else if xa < xb {
        if x <= xa {
            0.0
        } else if x >= xb {
            dy * (x - 0.5 * (xa + xb))
        } else {
            let d = x - xa;
            dy * d * d / (2.0 * (xb - xa))
        }
    } else if x <= xb {
        0.0
    } else if x >= xa {
        dy * (x - 0.5 * (xa + xb))
    } else {
        let d = x - xb;
        dy * d * d / (2.0 * (xa - xb))
    }
}

/// Cobertura de un polígono de líneas diminuto en una región de hasta 4×4.
///
/// Devuelve `None` cuando el trazado no es un único contorno polígonal con
/// regla `NonZero` o cuando la cobertura no se puede dar por área con signo.
pub(super) fn polygon_coverage(
    path: PathRef<'_>,
    m: &Matrix,
    rule: FillRule,
    region: Region,
) -> Option<[[f32; 4]; 4]> {
    if rule != FillRule::NonZero {
        return None;
    }
    let width = region.width() as usize;
    let height = region.height() as usize;
    if width == 0 || height == 0 || width > 4 || height > 4 {
        return None;
    }
    let mut grid = TinyPoly::<4>::new(width, height);
    let mut start: Option<Point> = None;
    let mut current: Option<Point> = None;
    let mut moves = 0usize;
    let mut closed = false;
    let ox = region.x0 as f64;
    let oy = region.y0 as f64;
    let local = |p: Point| {
        let q = m.apply(p);
        Point::new(q.x - ox, q.y - oy)
    };
    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                if moves > 0 || closed {
                    return None;
                }
                moves += 1;
                let q = local(p);
                start = Some(q);
                current = Some(q);
            }
            Segment::Line(p) => {
                if closed || current.is_none() {
                    return None;
                }
                let q = local(p);
                let from = current?;
                if from.x != q.x || from.y != q.y {
                    grid.add_edge(from.x, from.y, q.x, q.y);
                }
                current = Some(q);
            }
            Segment::Cubic(..) => return None,
            Segment::Close => {
                if closed || current.is_none() {
                    return None;
                }
                closed = true;
                let from = current?;
                let to = start?;
                if from.x != to.x || from.y != to.y {
                    grid.add_edge(from.x, from.y, to.x, to.y);
                }
            }
        }
    }
    if moves != 1 {
        return None;
    }
    if !closed {
        let from = current?;
        let to = start?;
        if from.x != to.x || from.y != to.y {
            grid.add_edge(from.x, from.y, to.x, to.y);
        }
    }
    grid.finish()
}

/// Rejilla pequeña de hasta 4×4 subceldas para un polígono de una sola vuelta.
pub(super) struct SmallGrid {
    pub ox: i32,
    pub oy: i32,
    pub width: usize,
    pub height: usize,
    pub cells: [[f32; 4]; 4],
}

/// Cobertura de un polígono lineal cerrado en subceldas de cuarto de píxel,
/// con hasta 16 vértices y caja de como mucho 4×4 subceldas.
pub(super) fn polygon_small_grid(
    path: PathRef<'_>,
    m4: &Matrix,
    rule: FillRule,
) -> Option<SmallGrid> {
    if rule != FillRule::NonZero {
        return None;
    }
    let mut points = [Point::new(0.0, 0.0); 16];
    let mut count = 0usize;
    let mut moves = 0usize;
    let mut closed = false;
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                if moves > 0 || closed {
                    return None;
                }
                moves += 1;
                let q = m4.apply(p);
                if !q.x.is_finite() || !q.y.is_finite() || count >= points.len() {
                    return None;
                }
                points[count] = q;
                count += 1;
                min_x = min_x.min(q.x);
                max_x = max_x.max(q.x);
                min_y = min_y.min(q.y);
                max_y = max_y.max(q.y);
            }
            Segment::Line(p) => {
                if closed || moves == 0 {
                    return None;
                }
                let q = m4.apply(p);
                if !q.x.is_finite() || !q.y.is_finite() || count >= points.len() {
                    return None;
                }
                points[count] = q;
                count += 1;
                min_x = min_x.min(q.x);
                max_x = max_x.max(q.x);
                min_y = min_y.min(q.y);
                max_y = max_y.max(q.y);
            }
            Segment::Cubic(..) => return None,
            Segment::Close => {
                if closed {
                    return None;
                }
                closed = true;
            }
        }
    }
    if moves != 1 || count < 3 || !min_x.is_finite() {
        return None;
    }
    let ox = min_x.floor() as i32;
    let oy = min_y.floor() as i32;
    let width = (max_x.ceil() as i32) - ox;
    let height = (max_y.ceil() as i32) - oy;
    if width <= 0 || height <= 0 || width > 4 || height > 4 {
        return None;
    }
    let (bx, by) = (f64::from(ox), f64::from(oy));
    let local = |p: Point| ((p.x - bx) as f32, (p.y - by) as f32);
    let mut cells = [[0.0f32; 4]; 4];
    let mut previous = local(points[count - 1]);
    for &point in &points[..count] {
        let next = local(point);
        add_small_edge(&mut cells, previous, next);
        previous = next;
    }
    finish_small(&mut cells)?;
    Some(SmallGrid {
        ox,
        oy,
        width: width as usize,
        height: height as usize,
        cells,
    })
}

/// `TinyPoly::add_edge` en `f32` y con las cuatro columnas a la vez. Las
/// coordenadas son locales a la rejilla, así que no hay nada a su izquierda.
#[inline]
fn add_small_edge(cells: &mut [[f32; 4]; 4], (x0, y0): (f32, f32), (x1, y1): (f32, f32)) {
    if y0 == y1 {
        return;
    }
    let orient = if y1 < y0 { 1.0f32 } else { -1.0 };
    let (ymin, ymax) = (y0.min(y1), y0.max(y1));
    let slope = (x1 - x0) / (y1 - y0);
    for (row, line) in cells.iter_mut().enumerate() {
        let ya = ymin.max(row as f32);
        let yb = ymax.min(row as f32 + 1.0);
        if yb <= ya {
            continue;
        }
        let xa = x0 + (ya - y0) * slope;
        let xb = x0 + (yb - y0) * slope;
        let lo = xa.min(xb);
        let span = xa.max(xb) - lo;
        let half = if span > 0.0 { 0.5 / span } else { 0.0 };
        let dy = (yb - ya) * orient;
        let area: [f32; 4] = std::array::from_fn(|c| {
            let x = (c + 1) as f32 - lo;
            let d = x.max(0.0).min(span);
            dy * (d * d * half + (x - span).max(0.0))
        });
        let left = [0.0, area[0], area[1], area[2]];
        for ((cell, right), left) in line.iter_mut().zip(area).zip(left) {
            *cell += right - left;
        }
    }
}

/// `TinyPoly::finish` sobre la rejilla en `f32`, con la holgura de su redondeo.
#[inline]
fn finish_small(cells: &mut [[f32; 4]; 4]) -> Option<()> {
    let flat = cells.as_flattened_mut();
    let total: f32 = flat.iter().sum();
    let sign = if total < 0.0 { -1.0 } else { 1.0 };
    let mut sound = total.is_finite();
    for value in flat {
        let v = *value * sign;
        sound &= (-1e-4..=1.0 + 1e-4).contains(&v);
        *value = v.clamp(0.0, 1.0);
    }
    sound.then_some(())
}

/// Rejilla de cobertura de un polígono para subpíxeles de cuarto de píxel.
pub(super) struct SubGrid {
    pub ox: i32,
    pub oy: i32,
    pub width: usize,
    pub height: usize,
    pub cells: [[f32; 8]; 8],
}

/// Igual que `polygon_coverage`, pero en coordenadas ya escaladas por 4 y con
/// la rejilla ajustada a la caja del polígono. Devuelve `None` si no cabe en
/// 8×8 celdas o si el trazado no es un único contorno lineal cerrado.
pub(super) fn polygon_subgrid(path: PathRef<'_>, m: &Matrix, rule: FillRule) -> Option<SubGrid> {
    if rule != FillRule::NonZero {
        return None;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut moves = 0usize;
    let mut closed = false;
    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                if moves > 0 || closed {
                    return None;
                }
                moves += 1;
                let q = m.apply(p);
                if !q.x.is_finite() || !q.y.is_finite() {
                    return None;
                }
                min_x = min_x.min(q.x);
                max_x = max_x.max(q.x);
                min_y = min_y.min(q.y);
                max_y = max_y.max(q.y);
            }
            Segment::Line(p) => {
                if closed {
                    return None;
                }
                let q = m.apply(p);
                if !q.x.is_finite() || !q.y.is_finite() {
                    return None;
                }
                min_x = min_x.min(q.x);
                max_x = max_x.max(q.x);
                min_y = min_y.min(q.y);
                max_y = max_y.max(q.y);
            }
            Segment::Cubic(..) => return None,
            Segment::Close => {
                if closed {
                    return None;
                }
                closed = true;
            }
        }
    }
    if moves != 1 || !min_x.is_finite() {
        return None;
    }
    let ox = min_x.floor() as i32;
    let oy = min_y.floor() as i32;
    let width = (max_x.ceil() as i32) - ox;
    let height = (max_y.ceil() as i32) - oy;
    if width <= 0 || height <= 0 || width > 8 || height > 8 {
        return None;
    }
    let apply_cells = |grid: [[f32; 8]; 8]| SubGrid {
        ox,
        oy,
        width: width as usize,
        height: height as usize,
        cells: grid,
    };
    let mut start: Option<Point> = None;
    let mut current: Option<Point> = None;
    let local = |p: Point| {
        let q = m.apply(p);
        Point::new(q.x - ox as f64, q.y - oy as f64)
    };
    if width <= 4 && height <= 4 {
        let mut grid = TinyPoly::<4>::new(width as usize, height as usize);
        let mut moves = 0usize;
        let mut closed = false;
        for segment in path.segments() {
            match segment {
                Segment::Move(p) => {
                    moves += 1;
                    let q = local(p);
                    start = Some(q);
                    current = Some(q);
                }
                Segment::Line(p) => {
                    if closed {
                        return None;
                    }
                    let q = local(p);
                    let from = current?;
                    if from.x != q.x || from.y != q.y {
                        grid.add_edge(from.x, from.y, q.x, q.y);
                    }
                    current = Some(q);
                }
                Segment::Close => {
                    closed = true;
                    let from = current?;
                    let to = start?;
                    if from.x != to.x || from.y != to.y {
                        grid.add_edge(from.x, from.y, to.x, to.y);
                    }
                }
                Segment::Cubic(..) => return None,
            }
        }
        if moves != 1 {
            return None;
        }
        if !closed {
            let from = current?;
            let to = start?;
            if from.x != to.x || from.y != to.y {
                grid.add_edge(from.x, from.y, to.x, to.y);
            }
        }
        let small = grid.finish()?;
        let mut cells = [[0.0f32; 8]; 8];
        for r in 0..height as usize {
            for c in 0..width as usize {
                cells[r][c] = small[r][c];
            }
        }
        return Some(apply_cells(cells));
    }
    let mut grid = TinyPoly::<8>::new(width as usize, height as usize);
    let mut moves = 0usize;
    let mut closed = false;
    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                moves += 1;
                let q = local(p);
                start = Some(q);
                current = Some(q);
            }
            Segment::Line(p) => {
                if closed {
                    return None;
                }
                let q = local(p);
                let from = current?;
                if from.x != q.x || from.y != q.y {
                    grid.add_edge(from.x, from.y, q.x, q.y);
                }
                current = Some(q);
            }
            Segment::Close => {
                closed = true;
                let from = current?;
                let to = start?;
                if from.x != to.x || from.y != to.y {
                    grid.add_edge(from.x, from.y, to.x, to.y);
                }
            }
            Segment::Cubic(..) => return None,
        }
    }
    if moves != 1 {
        return None;
    }
    if !closed {
        let from = current?;
        let to = start?;
        if from.x != to.x || from.y != to.y {
            grid.add_edge(from.x, from.y, to.x, to.y);
        }
    }
    let cells = grid.finish()?;
    Some(apply_cells(cells))
}

/// Solape de un intervalo `[a, b]` con la columna de píxel `p`.
#[inline]
pub(super) fn overlap(p: i32, a: f64, b: f64) -> f64 {
    let lo = a.max(p as f64);
    let hi = b.min(p as f64 + 1.0);
    if hi > lo { hi - lo } else { 0.0 }
}

/// Área de la intersección del cuarto de disco `x² + y² ≤ r²` con un
/// rectángulo `[u0, u1] × [v0, v1]` en el primer cuadrante.
pub(super) fn quarter_disk_rect(r: f64, u0: f64, u1: f64, v0: f64, v1: f64) -> f64 {
    let u0 = u0.max(0.0).min(r);
    let u1 = u1.max(0.0).min(r);
    let v0 = v0.max(0.0).min(r);
    let v1 = v1.max(0.0).min(r);
    if u1 <= u0 || v1 <= v0 || r <= 0.0 {
        return 0.0;
    }
    let h0 = (r * r - v0 * v0).max(0.0).sqrt();
    let h1 = (r * r - v1 * v1).max(0.0).sqrt();
    let u_end = u1.min(h0);
    if u_end <= u0 {
        return 0.0;
    }
    let u_sat = u0.max(h1.min(u_end));
    let height = v1 - v0;
    let mut area = 0.0;
    if u_sat > u0 {
        area += height * (u_sat - u0);
    }
    let a = u_sat.max(u0);
    if u_end > a {
        area += antiderivative(r, u_end) - antiderivative(r, a) - v0 * (u_end - a);
    }
    area
}

/// `∫ sqrt(r² - u²) du`.
#[inline]
fn antiderivative(r: f64, u: f64) -> f64 {
    let u = u.clamp(-r, r);
    let root = (r * r - u * u).max(0.0).sqrt();
    0.5 * (u * root + r * r * (u / r).asin())
}

/// Área del triángulo `u + v > r` dentro de `[u0, u1] × [v0, v1]` del primer
/// cuadrante (recorte de un chaflán).
pub(super) fn bevel_cut_rect(r: f64, u0: f64, u1: f64, v0: f64, v1: f64) -> f64 {
    let u0 = u0.clamp(0.0, r);
    let u1 = u1.clamp(0.0, r);
    let v0 = v0.clamp(0.0, r);
    let v1 = v1.clamp(0.0, r);
    if u1 <= u0 || v1 <= v0 {
        return 0.0;
    }
    let rect = (u1 - u0) * (v1 - v0);
    let height = v1 - v0;
    // Área con u + v <= r: ∫ clamp(r - u - v0, 0, height) du.
    let sat_end = (r - v1).clamp(u0, u1);
    let mut inside = 0.0;
    if sat_end > u0 {
        inside += height * (sat_end - u0);
    }
    let lin_end = (r - v0).clamp(sat_end, u1);
    if lin_end > sat_end {
        let p0 = (r - v0 - sat_end).max(0.0);
        let p1 = (r - v0 - lin_end).max(0.0);
        inside += 0.5 * (p0 + p1) * (lin_end - sat_end);
    }
    (rect - inside).max(0.0)
}

/// Rejilla de área con signo de tamaño arbitrario (solo para preparar tablas).
pub(super) struct AreaGrid {
    width: usize,
    height: usize,
    partial: Vec<f64>,
    delta: Vec<f64>,
}

impl AreaGrid {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            partial: vec![0.0; width * height],
            delta: vec![0.0; height * (width + 1)],
        }
    }

    pub fn add_edge(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) {
        if y0 == y1 || !x0.is_finite() || !x1.is_finite() || !y0.is_finite() || !y1.is_finite() {
            return;
        }
        let orient = if y1 < y0 { 1.0 } else { -1.0 };
        let ymin = y0.min(y1);
        let ymax = y0.max(y1);
        let row_start = (ymin.floor() as i64).max(0);
        let row_end = ((ymax.ceil() as i64) - 1).min(self.height as i64 - 1);
        if row_start > row_end {
            return;
        }
        let slope = (x1 - x0) / (y1 - y0);
        for row in row_start..=row_end {
            let ya = ymin.max(row as f64);
            let yb = ymax.min(row as f64 + 1.0);
            if yb <= ya {
                continue;
            }
            let xa = x0 + (ya - y0) * slope;
            let xb = x0 + (yb - y0) * slope;
            let dy = yb - ya;
            let lo = xa.min(xb);
            let hi = xa.max(xb);
            let right_start = hi.ceil() as i32;
            if right_start < self.width as i32 {
                let col = right_start.max(0) as usize;
                self.delta[row as usize * (self.width + 1) + col] += orient * dy;
            }
            let c0 = (lo.floor() as i32).max(0);
            let c1 = (right_start - 1).min(self.width as i32 - 1);
            for cx in c0..=c1 {
                let left = integral_at(cx as f64, xa, xb, dy);
                let right = integral_at(cx as f64 + 1.0, xa, xb, dy);
                self.partial[row as usize * self.width + cx as usize] += orient * (right - left);
            }
        }
    }

    /// Celdas con área con signo ya normalizada a la orientación dominante.
    pub fn finish(self) -> Vec<f64> {
        let mut cells = vec![0.0f64; self.width * self.height];
        let mut total = 0.0;
        for row in 0..self.height {
            let mut carry = 0.0;
            for col in 0..self.width {
                carry += self.delta[row * (self.width + 1) + col];
                let value = self.partial[row * self.width + col] + carry;
                cells[row * self.width + col] = value;
                total += value;
            }
        }
        if total < 0.0 {
            for v in &mut cells {
                *v = -*v;
            }
        }
        cells
    }
}

/// Compone `color` con alfa `alpha` en `rgba[idx]` (premultiplicado) con la
/// misma aritmética que `Layer::composite_index` en modo normal.
#[inline]
pub(super) fn composite_normal(rgba: &mut [f32], idx: usize, cs: [f32; 3], alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let base = idx * 4;
    let ab = rgba[base + 3];
    let ar = ab + a - ab * a;
    let inv = 1.0 - a;
    let r = rgba[base] * inv + a * cs[0];
    let g = rgba[base + 1] * inv + a * cs[1];
    let b = rgba[base + 2] * inv + a * cs[2];
    rgba[base] = r.clamp(0.0, ar);
    rgba[base + 1] = g.clamp(0.0, ar);
    rgba[base + 2] = b.clamp(0.0, ar);
    rgba[base + 3] = ar.clamp(0.0, 1.0);
}

#[cfg(test)]
mod tests {
    use super::{TinyPoly, bevel_cut_rect, integral_at, polygon_coverage, quarter_disk_rect};
    use crate::font::{advance, glyph_for_code};
    use crate::geom::{Matrix, Point, Rect};
    use crate::render::{Mode, Options, render};
    use crate::scene::*;
    use crate::view::View;

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }

        fn range(&mut self, a: f64, b: f64) -> f64 {
            a + (b - a) * self.unit()
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn compare_with_exact(name: &str, scene: &Scene, view: &View) {
        let fast = render(scene, view, &Options { mode: Mode::Fast }).expect("camino rápido");
        let exact = render(
            scene,
            view,
            &Options {
                mode: Mode::Exact {
                    samples: 1024,
                    seed: 1,
                },
            },
        )
        .expect("modo exacto");
        assert_eq!(fast.rgb.len(), exact.rgb.len());
        let len = fast.rgb.len();
        let mut diffs: Vec<u32> = fast
            .rgb
            .iter()
            .zip(exact.rgb.iter())
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .collect();
        let mean = diffs.iter().map(|&d| d as f64).sum::<f64>() / len as f64;
        diffs.sort_unstable();
        let p99 = diffs[len * 99 / 100];
        assert!(mean <= 1.0, "{name}: media {mean:.3} > 1 (p99 {p99})");
        assert!(p99 <= 8, "{name}: p99 {p99} > 8 (media {mean:.3})");
    }

    fn text_scene(sizes: &[f64], rotated: bool, seed: u64, view_side: u32) -> Scene {
        let mut rng = Rng(seed);
        let mut scene = Scene::new();
        let state = scene.add_state(State::default());
        let text = "Zg0";
        for &size in sizes {
            for _ in 0..2 {
                let paint = scene.add_paint(Paint::Rgb([
                    rng.range(0.0, 0.3) as f32,
                    rng.range(0.0, 0.3) as f32,
                    rng.range(0.0, 0.3) as f32,
                ]));
                let start = scene.glyphs.len() as u32;
                let mut x = 0.0f32;
                for ch in text.bytes() {
                    let glyph = glyph_for_code(ch);
                    scene.glyphs.push(RunGlyph { glyph, x });
                    x += (advance(glyph) / 1000.0) as f32;
                }
                let theta = if rotated {
                    rng.range(0.0, std::f64::consts::TAU)
                } else {
                    0.0
                };
                let (sin, cos) = theta.sin_cos();
                let k = size;
                let m = Matrix::new(
                    k * cos,
                    k * sin,
                    -k * sin,
                    k * cos,
                    rng.range(3.0, (view_side as f64 - 3.0).max(4.0)),
                    rng.range(3.0, (view_side as f64 - 3.0).max(4.0)),
                );
                let run = scene.add_run(GlyphRun {
                    to_node: m,
                    paint,
                    glyphs: start..scene.glyphs.len() as u32,
                });
                let root = scene.root;
                scene.nodes[root.index()]
                    .ops
                    .push(Op::Glyphs { run, state });
            }
        }
        scene.validate().expect("escena de texto válida");
        scene
    }

    fn tiny_view(side: u32) -> View {
        View {
            width: side,
            height: side,
            page_to_pixel: Matrix::identity(),
        }
    }

    #[test]
    fn tiny_text_matches_exact_across_sizes_and_thresholds() {
        let sizes = [
            0.02, 0.05, 0.10, 0.14, 0.15, 0.16, 0.20, 0.40, 0.80, 1.0, 1.19, 1.2, 1.21, 1.5, 3.0,
            10.0, 20.0,
        ];
        let scene = text_scene(&sizes, false, 11, 64);
        compare_with_exact("texto alineado", &scene, &tiny_view(64));
        let rotated = text_scene(&[0.02, 0.10, 0.15, 0.5, 1.2, 5.0, 20.0], true, 12, 64);
        compare_with_exact("texto girado", &rotated, &tiny_view(64));
    }

    #[test]
    fn tiny_polygons_match_exact() {
        let mut rng = Rng(21);
        let side = 48u32;
        let mut scene = Scene::new();
        let state = scene.add_state(State::default());
        for i in 0..100usize {
            let size = if i % 3 == 0 {
                let t = i as f64 / 100.0;
                0.05 + 4.95 * t * t
            } else {
                10f64.powf(rng.range(-1.3, 0.7)).min(5.0)
            };
            let cx = rng.range(5.0, 43.0);
            let cy = rng.range(5.0, 43.0);
            let theta = rng.range(0.0, std::f64::consts::TAU);
            let (sin, cos) = theta.sin_cos();
            let k = 3 + rng.below(5);
            let mut points = Vec::with_capacity(k);
            for j in 0..k {
                let ang = j as f64 * std::f64::consts::TAU / k as f64 + rng.range(-0.2, 0.2);
                let rad = 0.5 * size * rng.range(0.4, 1.0);
                let px = rad * ang.cos();
                let py = rad * ang.sin();
                points.push(Point::new(
                    cx + px * cos - py * sin,
                    cy + px * sin + py * cos,
                ));
            }
            let mut builder = PathBuilder::new();
            builder.move_to(points[0]);
            for p in &points[1..] {
                builder.line_to(*p);
            }
            builder.close();
            let path = scene.add_path(builder.finish());
            let paint = scene.add_paint(Paint::Rgb([
                rng.range(0.0, 0.5) as f32,
                rng.range(0.0, 0.5) as f32,
                rng.range(0.0, 0.5) as f32,
            ]));
            let rule = if i % 2 == 0 {
                FillRule::NonZero
            } else {
                FillRule::EvenOdd
            };
            let root = scene.root;
            scene.nodes[root.index()].ops.push(Op::Fill {
                path,
                to_node: MatrixId(0),
                rule,
                paint,
                state,
            });
        }
        scene.validate().expect("escena de polígonos válida");
        compare_with_exact("polígonos", &scene, &tiny_view(side));
    }

    fn stroke_scene(seed: u64, rotated: bool) -> Scene {
        let mut rng = Rng(seed);
        let side = 64u32;
        let mut scene = Scene::new();
        let state = scene.add_state(State {
            stroke_alpha: 1.0,
            ..State::default()
        });
        let sizes = [0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0];
        let joins = [LineJoin::Round, LineJoin::Bevel, LineJoin::Miter];
        for i in 0..48usize {
            let size = sizes[i % sizes.len()];
            let width = 10f64.powf(rng.range(-3.0, 0.0));
            let half = size * 0.5;
            let limit = (side as f64 - half - 1.0).max(half + 1.0);
            let cx = if limit <= half {
                side as f64 * 0.5
            } else {
                rng.range(half + 1.0, limit)
            };
            let cy = if limit <= half {
                side as f64 * 0.5
            } else {
                rng.range(half + 1.0, limit)
            };
            let theta = if rotated {
                rng.range(0.0, std::f64::consts::TAU)
            } else {
                0.0
            };
            let (sin, cos) = theta.sin_cos();
            let corners = [(-half, -half), (half, -half), (half, half), (-half, half)];
            let mut builder = PathBuilder::new();
            for (j, &(px, py)) in corners.iter().enumerate() {
                let x = cx + px * cos - py * sin;
                let y = cy + px * sin + py * cos;
                if j == 0 {
                    builder.move_to(Point::new(x, y));
                } else {
                    builder.line_to(Point::new(x, y));
                }
            }
            builder.close();
            let path = scene.add_path(builder.finish());
            let style = scene.add_stroke(StrokeStyle {
                width,
                cap: LineCap::Round,
                join: joins[i % joins.len()],
                miter_limit: 10.0,
                dash: Vec::new(),
                dash_phase: 0.0,
            });
            let paint = scene.add_paint(Paint::Rgb([
                rng.range(0.0, 0.3) as f32,
                rng.range(0.0, 0.3) as f32,
                rng.range(0.0, 0.3) as f32,
            ]));
            let root = scene.root;
            scene.nodes[root.index()].ops.push(Op::Stroke {
                path,
                to_node: MatrixId(0),
                style,
                paint,
                state,
            });
        }
        scene.validate().expect("escena de trazos válida");
        scene
    }

    #[test]
    fn stroked_rectangles_match_exact_across_sizes_and_widths() {
        let axis = stroke_scene(31, false);
        compare_with_exact("rectángulos trazados", &axis, &tiny_view(64));
        let turned = stroke_scene(32, true);
        compare_with_exact("rectángulos girados", &turned, &tiny_view(64));
    }

    #[test]
    fn corner_areas_have_known_values() {
        let r = 0.5f64;
        let disk = quarter_disk_rect(r, 0.0, r, 0.0, r);
        let expected = std::f64::consts::PI * r * r / 4.0;
        assert!((disk - expected).abs() < 1e-6, "{disk} != {expected}");
        let bevel = bevel_cut_rect(r, 0.0, r, 0.0, r);
        assert!((bevel - r * r / 2.0).abs() < 1e-9, "{bevel}");
        let half = quarter_disk_rect(r, 0.0, r * 0.5, 0.0, r);
        assert!(half > 0.0 && half < disk);
        let none = quarter_disk_rect(r, r, r * 2.0, 0.0, r);
        assert_eq!(none, 0.0);
    }

    /// Las celdas sin ramas dan el área de `integral_at`, también con aristas
    /// verticales, fuera de la rejilla o que cruzan varias filas.
    #[test]
    fn edge_cells_match_integral() {
        let mut rng = Rng(7);
        for case in 0..20_000 {
            let x0 = rng.range(-2.0, 6.0);
            let x1 = if case % 7 == 0 {
                x0
            } else {
                rng.range(-2.0, 6.0)
            };
            let (y0, y1) = (rng.range(-2.0, 6.0), rng.range(-2.0, 6.0));
            let mut grid = TinyPoly::<4>::new(4, 4);
            grid.add_edge(x0, y0, x1, y1);
            let orient = if y1 < y0 { 1.0 } else { -1.0 };
            for (row, cells) in grid.cells.iter().enumerate() {
                let ya = y0.min(y1).max(row as f64);
                let yb = y0.max(y1).min(row as f64 + 1.0);
                for (col, &cell) in cells.iter().enumerate() {
                    let expected = if yb > ya {
                        let at = |y: f64| x0 + (x1 - x0) * ((y - y0) / (y1 - y0));
                        let (xa, xb, dy) = (at(ya), at(yb), yb - ya);
                        let area = |x: usize| integral_at(x as f64, xa, xb, dy);
                        orient * (area(col + 1) - area(col))
                    } else {
                        0.0
                    };
                    assert!((cell - expected).abs() < 1e-9, "{case}: {cell} {expected}");
                }
            }
        }
    }

    #[test]
    fn tiny_polygon_coverage_conserves_area() {
        let mut builder = PathBuilder::new();
        builder.rect(Rect::new(0.2, 0.2, 0.8, 0.8));
        let mut store = PathStore::new();
        let id = store.add(builder.finish());
        let path = store.get(id).expect("trazado");
        let region = super::Region {
            x0: 0,
            y0: 0,
            x1: 2,
            y1: 2,
        };
        let cells = polygon_coverage(path, &Matrix::identity(), FillRule::NonZero, region)
            .expect("rejilla");
        let total: f32 = cells.iter().flatten().sum();
        assert!((total - 0.36).abs() < 1e-5, "área {total}");
        assert!(cells[0][0] > 0.0);
        assert_eq!(cells[1][1], 0.0);

        let even = polygon_coverage(path, &Matrix::identity(), FillRule::EvenOdd, region);
        assert!(even.is_none());
    }
}

#[cfg(test)]
mod small_grid_tests {
    use super::*;

    /// La rejilla en `f32` da la misma área que `TinyPoly` en `f64`.
    #[test]
    fn small_edges_match_double_precision() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut unit = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 4001) as f32 / 1000.0
        };
        for _ in 0..5_000 {
            let points: [(f32, f32); 5] = std::array::from_fn(|_| (unit(), unit()));
            let mut small = [[0.0f32; 4]; 4];
            let mut wide = TinyPoly::<4>::new(4, 4);
            let mut a = points[4];
            for b in points {
                add_small_edge(&mut small, a, b);
                wide.add_edge(a.0.into(), a.1.into(), b.0.into(), b.1.into());
                a = b;
            }
            for (got, want) in small.iter().flatten().zip(wide.cells.iter().flatten()) {
                assert!(
                    (f64::from(*got) - want).abs() < 1e-4,
                    "{got} frente a {want}"
                );
            }
        }
    }
}
