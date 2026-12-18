//! Integración exacta por el borde (teorema de Green) sobre las celdas de un
//! mosaico anidado.
//!
//! En una celda plana el color es constante sobre cada casilla de su rejilla.
//! Su primitiva por filas `F(x, y) = ∫ f(t, y) dt` es lineal a trozos en `x`,
//! así que la integral sobre un polígono convexo es la integral de línea de
//! `F dy` por su contorno. Cada lado se parte en los cortes de la rejilla que
//! cruza y cada tramo se integra de forma exacta.

use super::area::Accum;
use super::{Cell, ChildRef, Nest, Slot, StackEntry, TilingGeom};
use crate::geom::{Matrix, Point};

const AREA_EPS: f64 = 1e-14;

const TABLE_RATE: usize = 256;
const TABLE_PERIODS: f64 = 2.5;

const MAX_POINTS: usize = 12;
const MAX_BREAKS: usize = 64;

/// Memoria de trabajo reutilizada por hilo para no inicializar pilas en cada
/// lado de cada celda.
pub(super) struct Scratch {
    pub(super) use_phase: bool,
    tx: [f64; MAX_BREAKS],
    ty: [f64; MAX_BREAKS],
    pa: [(f64, f64); MAX_POINTS],
    pb: [(f64, f64); MAX_POINTS],
    pc: [(f64, f64); MAX_POINTS],
    pub(super) approx: bool,
}

impl Default for Scratch {
    fn default() -> Self {
        Self {
            use_phase: true,
            tx: [0.0; MAX_BREAKS],
            ty: [0.0; MAX_BREAKS],
            pa: [(0.0, 0.0); MAX_POINTS],
            pb: [(0.0, 0.0); MAX_POINTS],
            pc: [(0.0, 0.0); MAX_POINTS],
            approx: false,
        }
    }
}

/// Polígono convexo pequeño en coordenadas locales de una celda.
#[derive(Clone, Copy)]
pub(super) struct GPoly {
    pub(super) pts: [(f64, f64); MAX_POINTS],
    pub(super) len: usize,
}

impl GPoly {
    #[inline(always)]
    pub(super) fn from_quad(pts: [(f64, f64); 4]) -> Self {
        let mut out = Self {
            pts: [(0.0, 0.0); MAX_POINTS],
            len: 4,
        };
        out.pts[..4].copy_from_slice(&pts);
        out
    }

    #[inline(always)]
    fn transform(&self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        let mut out = GPoly {
            pts: [(0.0, 0.0); MAX_POINTS],
            len: self.len,
        };
        for (slot, &(x, y)) in out.pts.iter_mut().zip(self.pts.iter()).take(self.len) {
            *slot = (a * x + c * y + e, b * x + d * y + f);
        }
        out
    }

    #[inline(always)]
    fn translate(&self, dx: f64, dy: f64) -> Self {
        if dx == 0.0 && dy == 0.0 {
            return *self;
        }
        let mut out = GPoly {
            pts: [(0.0, 0.0); MAX_POINTS],
            len: self.len,
        };
        for (slot, &(x, y)) in out.pts.iter_mut().zip(self.pts.iter()).take(self.len) {
            *slot = (x - dx, y - dy);
        }
        out
    }

    #[inline(always)]
    fn bbox(&self) -> (f64, f64, f64, f64) {
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &(x, y) in self.pts.iter().take(self.len) {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        (min_x, min_y, max_x, max_y)
    }

    fn area(&self) -> f64 {
        if self.len < 3 {
            return 0.0;
        }
        let (x0, y0) = self.pts[0];
        let mut sum = 0.0;
        for i in 1..self.len - 1 {
            let (x1, y1) = self.pts[i];
            let (x2, y2) = self.pts[i + 1];
            sum += (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
        }
        0.5 * sum.abs()
    }
}

/// Cuadrilátero convexo pequeño en coordenadas locales de una celda.
/// Sus esquinas son `p`, `p + u`, `p + u + v` y `p + v`.
#[derive(Clone, Copy)]
struct Quad {
    p: (f64, f64),
    u: (f64, f64),
    v: (f64, f64),
}

impl Quad {
    #[inline(always)]
    fn from_points(pts: [(f64, f64); 4]) -> Self {
        Self {
            p: pts[0],
            u: (pts[1].0 - pts[0].0, pts[1].1 - pts[0].1),
            v: (pts[3].0 - pts[0].0, pts[3].1 - pts[0].1),
        }
    }

    #[inline(always)]
    fn corners(&self) -> [(f64, f64); 4] {
        let (px, py) = self.p;
        let (ux, uy) = self.u;
        let (vx, vy) = self.v;
        [
            (px, py),
            (px + ux, py + uy),
            (px + ux + vx, py + uy + vy),
            (px + vx, py + vy),
        ]
    }

    #[inline(always)]
    fn to_gpoly(self) -> GPoly {
        GPoly::from_quad(self.corners())
    }

    #[inline(always)]
    fn transform(&self, m: &Matrix) -> Self {
        let (px, py) = self.p;
        let (ux, uy) = self.u;
        let (vx, vy) = self.v;
        Self {
            p: (m.a * px + m.c * py + m.e, m.b * px + m.d * py + m.f),
            u: (m.a * ux + m.c * uy, m.b * ux + m.d * uy),
            v: (m.a * vx + m.c * vy, m.b * vx + m.d * vy),
        }
    }

    #[inline(always)]
    fn translate(&self, dx: f64, dy: f64) -> Self {
        Self {
            p: (self.p.0 - dx, self.p.1 - dy),
            u: self.u,
            v: self.v,
        }
    }

    #[inline(always)]
    fn bbox(&self) -> (f64, f64, f64, f64) {
        (
            self.p.0 + self.u.0.min(0.0) + self.v.0.min(0.0),
            self.p.1 + self.u.1.min(0.0) + self.v.1.min(0.0),
            self.p.0 + self.u.0.max(0.0) + self.v.0.max(0.0),
            self.p.1 + self.u.1.max(0.0) + self.v.1.max(0.0),
        )
    }
}

#[inline(always)]
fn clip_pass(
    points: &[(f64, f64)],
    len: usize,
    out: &mut [(f64, f64); MAX_POINTS],
    x_axis: bool,
    bound: f64,
    greater: bool,
) -> usize {
    if len == 0 {
        return 0;
    }
    let coord = |p: (f64, f64)| if x_axis { p.0 } else { p.1 };
    let inside = |p: (f64, f64)| {
        let v = coord(p);
        if greater { v >= bound } else { v <= bound }
    };
    let mut prev = points[len - 1];
    let mut prev_in = inside(prev);
    let mut count = 0usize;
    for &cur in &points[..len] {
        let cur_in = inside(cur);
        if cur_in != prev_in && count < MAX_POINTS {
            let a = coord(prev);
            let b = coord(cur);
            let t = (bound - a) / (b - a);
            out[count] = if x_axis {
                (bound, prev.1 + t * (cur.1 - prev.1))
            } else {
                (prev.0 + t * (cur.0 - prev.0), bound)
            };
            count += 1;
        }
        if cur_in && count < MAX_POINTS {
            out[count] = cur;
            count += 1;
        }
        prev = cur;
        prev_in = cur_in;
    }
    count
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn clip_rect_bufs<'a>(
    poly: &GPoly,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    first: &'a mut [(f64, f64); MAX_POINTS],
    second: &'a mut [(f64, f64); MAX_POINTS],
) -> &'a [(f64, f64)] {
    let mut len = poly.len;
    first[..len].copy_from_slice(&poly.pts[..len]);
    let mut src: &mut [(f64, f64); MAX_POINTS] = first;
    let mut dst: &mut [(f64, f64); MAX_POINTS] = second;
    if min_x < x0 {
        len = clip_pass(&src[..len], len, dst, true, x0, true);
        std::mem::swap(&mut src, &mut dst);
        if len < 3 {
            return &src[..0];
        }
    }
    if max_x > x1 {
        len = clip_pass(&src[..len], len, dst, true, x1, false);
        std::mem::swap(&mut src, &mut dst);
        if len < 3 {
            return &src[..0];
        }
    }
    if min_y < y0 {
        len = clip_pass(&src[..len], len, dst, false, y0, true);
        std::mem::swap(&mut src, &mut dst);
        if len < 3 {
            return &src[..0];
        }
    }
    if max_y > y1 {
        len = clip_pass(&src[..len], len, dst, false, y1, false);
        std::mem::swap(&mut src, &mut dst);
        if len < 3 {
            return &src[..0];
        }
    }
    &src[..len]
}

#[inline(always)]
fn poly_from_slice(pts: &[(f64, f64)]) -> GPoly {
    let mut out = GPoly {
        pts: [(0.0, 0.0); MAX_POINTS],
        len: pts.len().min(MAX_POINTS),
    };
    out.pts[..out.len].copy_from_slice(&pts[..out.len]);
    out
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn clip_rect_into(
    poly: &GPoly,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    out: &mut [(f64, f64); MAX_POINTS],
) -> usize {
    let mut first = [(0.0f64, 0.0f64); MAX_POINTS];
    let mut second = [(0.0f64, 0.0f64); MAX_POINTS];
    let pts = clip_rect_bufs(
        poly,
        min_x,
        min_y,
        max_x,
        max_y,
        x0,
        y0,
        x1,
        y1,
        &mut first,
        &mut second,
    );
    out[..pts.len()].copy_from_slice(pts);
    pts.len()
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn clip_rect_bounds(
    poly: &GPoly,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
) -> GPoly {
    let mut out = GPoly {
        pts: [(0.0, 0.0); MAX_POINTS],
        len: 0,
    };
    let mut points = [(0.0f64, 0.0f64); MAX_POINTS];
    let len = clip_rect_into(
        poly,
        min_x,
        min_y,
        max_x,
        max_y,
        x0,
        y0,
        x1,
        y1,
        &mut points,
    );
    out.pts[..len].copy_from_slice(&points[..len]);
    out.len = len;
    out
}

#[inline(always)]
fn polygon_area(pts: &[(f64, f64)]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let (x0, y0) = pts[0];
    let mut sum = 0.0;
    for i in 1..pts.len() - 1 {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[i + 1];
        sum += (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
    }
    0.5 * sum.abs()
}

#[inline(always)]
fn clip_rect(poly: &GPoly, x0: f64, y0: f64, x1: f64, y1: f64) -> GPoly {
    let (min_x, min_y, max_x, max_y) = poly.bbox();
    clip_rect_bounds(poly, min_x, min_y, max_x, max_y, x0, y0, x1, y1)
}

impl Nest {
    /// Color medio del píxel integrando exactamente las celdas.
    pub(super) fn pixel_area_green_quad(
        &self,
        start: &super::Start,
        quad: [(f64, f64); 4],
        quad_area: f64,
        scratch: &mut Scratch,
    ) -> [u8; 3] {
        let q = Quad::from_points(quad);
        let acc = self.fast_chain(start.cell, &start.geom, &q, quad_area, start.area, scratch);
        let scale = start.area;
        [
            super::to_byte(acc.color[0] * scale),
            super::to_byte(acc.color[1] * scale),
            super::to_byte(acc.color[2] * scale),
        ]
    }

    #[cfg(test)]
    pub(super) fn integrate_tiling_green(
        &self,
        cell_id: u32,
        geom: &TilingGeom,
        poly: &GPoly,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let poly_area = poly.area();
        self.integrate_tiling_area(cell_id, geom, poly, poly_area, area_scale, scratch)
    }

    /// Recorre la cadena de casillas cuando el polígono cabe entero en una
    /// casilla de cada nivel; si no, sigue por la vía general desde ese nivel.
    #[allow(clippy::too_many_arguments)]
    fn fast_chain(
        &self,
        cell_id: u32,
        geom: &TilingGeom,
        quad: &Quad,
        poly_area: f64,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let mut cell_id = cell_id;
        let mut geom = *geom;
        let mut quad = *quad;
        let mut poly_area = poly_area;
        let mut area_scale = area_scale;
        let mut factor = 1.0f64;
        let mut acc;
        loop {
            let Some(cell) = self.cells.get(cell_id as usize) else {
                acc = Accum::default();
                break;
            };
            if poly_area <= AREA_EPS {
                acc = Accum::default();
                break;
            }
            if area_scale <= cell.mean_scale {
                let fraction = geom.coverage_fraction();
                let covered = poly_area * fraction;
                let mut value = Accum::solid(cell.mean, covered);
                value.area = covered;
                acc = value;
                break;
            }
            let periodic = geom.periodic;
            if cell.flat_ok && periodic && area_scale <= cell.flat_max_scale {
                let poly = quad.to_gpoly();
                acc = integrate_flat_periodic(cell, &poly, poly_area, area_scale, scratch)
                    .unwrap_or_default();
                break;
            }
            if scratch.use_phase && cell.flat_ok && periodic && area_scale <= cell.phase_max_scale {
                let mut empty = None;
                let mut found = None;
                for slot in &cell.phases {
                    if let Some(table) = slot.get() {
                        if table.matches(&quad) {
                            found = Some(table);
                            break;
                        }
                    } else if empty.is_none() {
                        empty = Some(slot);
                    }
                }
                if found.is_none()
                    && let Some(slot) = empty
                {
                    let table = slot.get_or_init(|| {
                        self.build_phase_table(
                            cell_id, &geom, cell, &quad, poly_area, area_scale, scratch,
                        )
                    });
                    if table.matches(&quad) {
                        found = Some(table);
                    }
                }
                if let Some(table) = found {
                    acc = self.lookup_phase_table(&geom, table, cell, &quad, poly_area);
                    break;
                }
            }
            if cell.slots.is_empty() {
                acc = Accum::default();
                break;
            }
            let (min_x, min_y, max_x, max_y) = quad.bbox();
            let bbox = geom.bbox;
            let tx = ((min_x - bbox.x0()) * geom.inv_x_step).floor() * geom.x_step;
            let ty = ((min_y - bbox.y0()) * geom.inv_y_step).floor() * geom.y_step;
            if !(max_x <= bbox.x1() + tx
                && max_y <= bbox.y1() + ty
                && min_x >= bbox.x0() + tx
                && min_y >= bbox.y0() + ty)
            {
                let poly = quad.to_gpoly();
                acc = self
                    .integrate_tiling_area(cell_id, &geom, &poly, poly_area, area_scale, scratch);
                break;
            }
            let local = quad.translate(tx, ty);
            let lmin_x = min_x - tx;
            let lmin_y = min_y - ty;
            let lmax_x = max_x - tx;
            let lmax_y = max_y - ty;
            let nx = cell.xs.len() - 1;
            let ny = cell.ys.len() - 1;
            if lmin_x < cell.xs[0]
                || lmax_x > cell.xs[nx]
                || lmin_y < cell.ys[0]
                || lmax_y > cell.ys[ny]
            {
                let poly = quad.to_gpoly();
                acc = self
                    .integrate_tiling_area(cell_id, &geom, &poly, poly_area, area_scale, scratch);
                break;
            }
            let (ix, iy) = (cell.x_index_inside(lmin_x), cell.y_index_inside(lmin_y));
            if !(lmin_x >= cell.xs[ix]
                && lmax_x <= cell.xs[ix + 1]
                && lmin_y >= cell.ys[iy]
                && lmax_y <= cell.ys[iy + 1])
            {
                let poly = local.to_gpoly();
                if let Some(value) = self.integrate_in_cell(
                    cell, &poly, poly_area, lmin_x, lmin_y, lmax_x, lmax_y, area_scale, scratch,
                ) {
                    acc = value;
                    break;
                }
                let poly = quad.to_gpoly();
                acc = self
                    .integrate_tiling_area(cell_id, &geom, &poly, poly_area, area_scale, scratch);
                break;
            }
            match cell.slots[iy * nx + ix] {
                Slot::Empty => {
                    acc = Accum::default();
                    break;
                }
                Slot::Solid(color) => {
                    acc = Accum::solid(color, poly_area);
                    break;
                }
                Slot::Child(index) => {
                    let Some(child) = cell.children.get(index as usize) else {
                        let poly = quad.to_gpoly();
                        acc = self.integrate_tiling_area(
                            cell_id, &geom, &poly, poly_area, area_scale, scratch,
                        );
                        break;
                    };
                    quad = local.transform(&child.inv);
                    poly_area *= child.inv_det_abs;
                    area_scale *= child.det_abs;
                    factor *= child.det_abs;
                    geom = child.geom;
                    cell_id = child.cell;
                }
                Slot::Stack(_) => {
                    let poly = quad.to_gpoly();
                    acc = self.integrate_tiling_area(
                        cell_id, &geom, &poly, poly_area, area_scale, scratch,
                    );
                    break;
                }
            }
        }
        if factor != 1.0 {
            acc = acc.scaled(factor);
        }
        acc
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn integrate_tiling_area(
        &self,
        cell_id: u32,
        geom: &TilingGeom,
        poly: &GPoly,
        poly_area: f64,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let Some(cell) = self.cells.get(cell_id as usize) else {
            return Accum::default();
        };
        if poly_area <= AREA_EPS {
            return Accum::default();
        }
        if area_scale <= cell.mean_scale {
            let fraction = geom.coverage_fraction();
            let mut acc = Accum::solid(cell.mean, poly_area * fraction);
            acc.area = poly_area * fraction;
            return acc;
        }
        if cell.flat_ok
            && geom.x_step == geom.bbox.width()
            && geom.y_step == geom.bbox.height()
            && area_scale <= cell.flat_max_scale
            && let Some(acc) = integrate_flat_periodic(cell, poly, poly_area, area_scale, scratch)
        {
            return acc;
        }
        let (min_x, min_y, max_x, max_y) = poly.bbox();
        let bbox = geom.bbox;
        let tx = ((min_x - bbox.x0()) * geom.inv_x_step).floor() * geom.x_step;
        let ty = ((min_y - bbox.y0()) * geom.inv_y_step).floor() * geom.y_step;
        if max_x <= bbox.x1() + tx
            && max_y <= bbox.y1() + ty
            && min_x >= bbox.x0() + tx
            && min_y >= bbox.y0() + ty
        {
            if tx == 0.0 && ty == 0.0 {
                if let Some(acc) = self.integrate_in_cell(
                    cell, poly, poly_area, min_x, min_y, max_x, max_y, area_scale, scratch,
                ) {
                    return acc;
                }
                return self.integrate_cell_area(
                    cell_id, poly, poly_area, min_x, min_y, max_x, max_y, area_scale, scratch,
                );
            }
            let local = poly.translate(tx, ty);
            let lmin_x = min_x - tx;
            let lmin_y = min_y - ty;
            let lmax_x = max_x - tx;
            let lmax_y = max_y - ty;
            if let Some(acc) = self.integrate_in_cell(
                cell, &local, poly_area, lmin_x, lmin_y, lmax_x, lmax_y, area_scale, scratch,
            ) {
                return acc;
            }
            return self.integrate_cell_area(
                cell_id, &local, poly_area, lmin_x, lmin_y, lmax_x, lmax_y, area_scale, scratch,
            );
        }
        let x_lo = ((min_x - bbox.x1()) * geom.inv_x_step).ceil() as i64;
        let x_hi = ((max_x - bbox.x0()) * geom.inv_x_step).floor() as i64;
        let y_lo = ((min_y - bbox.y1()) * geom.inv_y_step).ceil() as i64;
        let y_hi = ((max_y - bbox.y0()) * geom.inv_y_step).floor() as i64;
        if x_lo > x_hi || y_lo > y_hi {
            return Accum::default();
        }
        let mut out = Accum::default();
        for tile_y in y_lo..=y_hi {
            let oy = if tile_y == 0 {
                0.0
            } else {
                tile_y as f64 * geom.y_step
            };
            for tile_x in x_lo..=x_hi {
                let ox = if tile_x == 0 {
                    0.0
                } else {
                    tile_x as f64 * geom.x_step
                };
                let clipped = clip_rect(
                    poly,
                    bbox.x0() + ox,
                    bbox.y0() + oy,
                    bbox.x1() + ox,
                    bbox.y1() + oy,
                );
                let area = clipped.area();
                if area <= AREA_EPS {
                    continue;
                }
                let local = clipped.translate(ox, oy);
                let (cmin_x, cmin_y, cmax_x, cmax_y) = local.bbox();
                out.add(self.integrate_cell_area(
                    cell_id, &local, area, cmin_x, cmin_y, cmax_x, cmax_y, area_scale, scratch,
                ));
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn build_phase_table(
        &self,
        cell_id: u32,
        geom: &TilingGeom,
        cell: &Cell,
        quad: &Quad,
        poly_area: f64,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> PhaseTable {
        let n = std::env::var("TESEO_PHASE_N")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(48);
        let step_x = geom.x_step;
        let step_y = geom.y_step;
        let x0 = cell.xs[0];
        let y0 = cell.ys[0];
        let mut values = Vec::with_capacity(n * n);
        let corners = quad.corners();
        let base = corners[0];
        let shape = [
            (corners[0].0 - base.0, corners[0].1 - base.1),
            (corners[1].0 - base.0, corners[1].1 - base.1),
            (corners[2].0 - base.0, corners[2].1 - base.1),
            (corners[3].0 - base.0, corners[3].1 - base.1),
        ];
        let mut points = [(0.0, 0.0); 4];
        for j in 0..n {
            let py = y0 + (j as f64 / n as f64) * step_y;
            for i in 0..n {
                let px = x0 + (i as f64 / n as f64) * step_x;
                for (slot, &(sx, sy)) in points.iter_mut().zip(shape.iter()) {
                    *slot = (px + sx, py + sy);
                }
                let poly = GPoly::from_quad(points);
                let acc = self.integrate_tiling_area(
                    cell_id,
                    geom,
                    &poly,
                    poly_area,
                    area_scale,
                    scratch,
                );
                values.push([
                    acc.color[0] as f32,
                    acc.color[1] as f32,
                    acc.color[2] as f32,
                ]);
            }
        }
        PhaseTable {
            n,
            u: quad.u,
            v: quad.v,
            values,
        }
    }

    #[inline]
    fn lookup_phase_table(
        &self,
        geom: &TilingGeom,
        table: &PhaseTable,
        cell: &Cell,
        quad: &Quad,
        poly_area: f64,
    ) -> Accum {
        let n = table.n;
        let x0 = cell.xs[0];
        let y0 = cell.ys[0];
        let u = (quad.p.0 - x0) * geom.inv_x_step;
        let v = (quad.p.1 - y0) * geom.inv_y_step;
        let fu = (u - u.floor()) * n as f64;
        let fv = (v - v.floor()) * n as f64;
        let i0 = (fu as usize).min(n - 1);
        let j0 = (fv as usize).min(n - 1);
        let i1 = (i0 + 1) % n;
        let j1 = (j0 + 1) % n;
        let au = (fu - i0 as f64) as f32;
        let av = (fv - j0 as f64) as f32;
        let w00 = (1.0 - au) * (1.0 - av);
        let w10 = au * (1.0 - av);
        let w01 = (1.0 - au) * av;
        let w11 = au * av;
        let p00 = table.values[j0 * n + i0];
        let p10 = table.values[j0 * n + i1];
        let p01 = table.values[j1 * n + i0];
        let p11 = table.values[j1 * n + i1];
        let mut color = [0.0f64; 3];
        for ch in 0..3 {
            color[ch] = f64::from(
                w00 * p00[ch] + w10 * p10[ch] + w01 * p01[ch] + w11 * p11[ch],
            );
        }
        Accum {
            color,
            area: poly_area,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn integrate_in_cell(
        &self,
        cell: &Cell,
        poly: &GPoly,
        poly_area: f64,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Option<Accum> {
        if cell.slots.is_empty() {
            return Some(Accum::default());
        }
        let nx = cell.xs.len() - 1;
        if min_x < cell.xs[0]
            || max_x > cell.xs[nx]
            || min_y < cell.ys[0]
            || max_y > cell.ys[cell.ys.len() - 1]
        {
            return None;
        }
        if poly_area <= AREA_EPS {
            return Some(Accum::default());
        }
        let ix0 = cell.x_index(min_x)?;
        let iy0 = cell.y_index(min_y)?;
        if min_x >= cell.xs[ix0]
            && max_x <= cell.xs[ix0 + 1]
            && min_y >= cell.ys[iy0]
            && max_y <= cell.ys[iy0 + 1]
        {
            let slot = cell.slots[iy0 * nx + ix0];
            return match slot {
                Slot::Empty => Some(Accum::default()),
                Slot::Solid(color) => Some(Accum::solid(color, poly_area)),
                Slot::Child(index) => {
                    let child = cell.children.get(index as usize)?;
                    Some(self.integrate_child_green(child, poly, poly_area, area_scale, scratch))
                }
                Slot::Stack(_) => {
                    let mut out = Accum::default();
                    self.integrate_slot_green(
                        cell, slot, poly, poly_area, area_scale, scratch, &mut out,
                    );
                    Some(out)
                }
            };
        }
        let ix1 = cell.x_index(max_x)?;
        let iy1 = cell.y_index(max_y)?;
        Some(self.integrate_grid_pieces(
            cell, poly, min_x, min_y, max_x, max_y, ix0, ix1, iy0, iy1, area_scale, scratch,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn integrate_cell_area(
        &self,
        cell_id: u32,
        poly: &GPoly,
        poly_area: f64,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let Some(cell) = self.cells.get(cell_id as usize) else {
            return Accum::default();
        };
        if cell.slots.is_empty() {
            return Accum::default();
        }
        let nx = cell.xs.len() - 1;
        let bx0 = cell.xs[0];
        let bx1 = cell.xs[nx];
        let by0 = cell.ys[0];
        let by1 = cell.ys[cell.ys.len() - 1];
        if min_x >= bx0 && max_x <= bx1 && min_y >= by0 && max_y <= by1 {
            if poly_area <= AREA_EPS {
                return Accum::default();
            }
            if area_scale <= cell.mean_scale {
                return Accum::solid(cell.mean, poly_area);
            }
            let (Some(ix0), Some(iy0)) = (cell.x_index(min_x), cell.y_index(min_y)) else {
                return Accum::default();
            };
            if min_x >= cell.xs[ix0]
                && max_x <= cell.xs[ix0 + 1]
                && min_y >= cell.ys[iy0]
                && max_y <= cell.ys[iy0 + 1]
            {
                let mut out = Accum::default();
                let slot = cell.slots[iy0 * nx + ix0];
                self.integrate_slot_green(
                    cell, slot, poly, poly_area, area_scale, scratch, &mut out,
                );
                return out;
            }
            let (Some(ix1), Some(iy1)) = (cell.x_index(max_x), cell.y_index(max_y)) else {
                return Accum::default();
            };
            return self.integrate_grid_pieces(
                cell, poly, min_x, min_y, max_x, max_y, ix0, ix1, iy0, iy1, area_scale, scratch,
            );
        }
        let q = clip_rect(poly, bx0, by0, bx1, by1);
        let q_area = q.area();
        if q_area <= AREA_EPS {
            return Accum::default();
        }
        if area_scale <= cell.mean_scale {
            return Accum::solid(cell.mean, q_area);
        }
        if area_scale <= cell.flat_max_scale
            && let Some(acc) = integrate_flat(cell, &q, q_area, scratch)
        {
            return acc;
        }
        let (min_x, min_y, max_x, max_y) = q.bbox();
        let (Some(ix0), Some(ix1), Some(iy0), Some(iy1)) = (
            cell.x_index(min_x),
            cell.x_index(max_x),
            cell.y_index(min_y),
            cell.y_index(max_y),
        ) else {
            return Accum::default();
        };
        self.integrate_grid_pieces(
            cell, &q, min_x, min_y, max_x, max_y, ix0, ix1, iy0, iy1, area_scale, scratch,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn integrate_grid_pieces(
        &self,
        cell: &Cell,
        poly: &GPoly,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        ix0: usize,
        ix1: usize,
        iy0: usize,
        iy1: usize,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let nx = cell.xs.len() - 1;
        let poly_area = poly.area();
        let mut out = Accum::default();
        if cell.rects.len() > 64 {
            for rect in &cell.rects {
                self.integrate_one_rect(
                    cell, poly, poly_area, min_x, min_y, max_x, max_y, rect, area_scale, scratch,
                    &mut out,
                );
            }
            return out;
        }
        let mut mask = 0u64;
        for iy in iy0..=iy1 {
            for ix in ix0..=ix1 {
                let id = cell.slot_rect[iy * nx + ix];
                if id != u16::MAX {
                    mask |= 1u64 << id;
                }
            }
        }
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let rect = &cell.rects[index];
            self.integrate_one_rect(
                cell, poly, poly_area, min_x, min_y, max_x, max_y, rect, area_scale, scratch,
                &mut out,
            );
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn integrate_one_rect(
        &self,
        cell: &Cell,
        poly: &GPoly,
        poly_area: f64,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        rect: &super::VisRect,
        area_scale: f64,
        scratch: &mut Scratch,
        out: &mut Accum,
    ) {
        if rect.x0 >= max_x || rect.x1 <= min_x || rect.y0 >= max_y || rect.y1 <= min_y {
            return;
        }
        if min_x >= rect.x0 && max_x <= rect.x1 && min_y >= rect.y0 && max_y <= rect.y1 {
            self.integrate_slot_green(cell, rect.slot, poly, poly_area, area_scale, scratch, out);
            return;
        }
        if let Slot::Child(index) = rect.slot
            && let Some(child) = cell.children.get(index as usize)
            && let Some(child_cell) = self.cells.get(child.cell as usize)
        {
            let child_scale = area_scale * child.det_abs;
            if child_cell.flat_ok
                && child_scale > child_cell.mean_scale
                && child.geom.x_step == child.geom.bbox.width()
                && child.geom.y_step == child.geom.bbox.height()
                && child_scale <= child_cell.flat_max_scale
            {
                let approx = scratch.approx;
                let simple = self.simple;
                let Scratch { pa, pb, pc, .. } = scratch;
                let pts = clip_rect_bufs(
                    poly, min_x, min_y, max_x, max_y, rect.x0, rect.y0, rect.x1, rect.y1, pa, pb,
                );
                let area = if simple {
                    0.0
                } else {
                    let area = polygon_area(pts);
                    if area <= AREA_EPS {
                        return;
                    }
                    area
                };
                let inv = &child.inv;
                let count = pts.len();
                for (slot, &(x, y)) in pc.iter_mut().zip(pts.iter()).take(count) {
                    *slot = (inv.a * x + inv.c * y + inv.e, inv.b * x + inv.d * y + inv.f);
                }
                let mapped_area = area / child.det_abs;
                let acc = integrate_flat_points(
                    child_cell,
                    &pc[..count],
                    mapped_area,
                    child_scale,
                    approx,
                )
                .unwrap_or_default();
                out.add(acc.scaled(child.det_abs));
                return;
            }
        }
        if let Slot::Solid(color) = rect.slot {
            let Scratch { pa, pb, .. } = scratch;
            let pts = clip_rect_bufs(
                poly, min_x, min_y, max_x, max_y, rect.x0, rect.y0, rect.x1, rect.y1, pa, pb,
            );
            let area = polygon_area(pts);
            if area > AREA_EPS {
                out.add(Accum::solid(color, area));
            }
            return;
        }
        let Scratch { pa, pb, .. } = scratch;
        let pts = clip_rect_bufs(
            poly, min_x, min_y, max_x, max_y, rect.x0, rect.y0, rect.x1, rect.y1, pa, pb,
        );
        let area = polygon_area(pts);
        if area <= AREA_EPS {
            return;
        }
        let piece = poly_from_slice(pts);
        self.integrate_slot_green(cell, rect.slot, &piece, area, area_scale, scratch, out);
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn integrate_slot_green(
        &self,
        cell: &Cell,
        slot: Slot,
        poly: &GPoly,
        area: f64,
        area_scale: f64,
        scratch: &mut Scratch,
        out: &mut Accum,
    ) {
        match slot {
            Slot::Empty => {}
            Slot::Solid(color) => out.add(Accum::solid(color, area)),
            Slot::Child(index) => {
                if let Some(child) = cell.children.get(index as usize) {
                    out.add(self.integrate_child_green(child, poly, area, area_scale, scratch));
                }
            }
            Slot::Stack(index) => {
                let entries = cell.stacks[index as usize].as_slice();
                self.integrate_stack_green(cell, entries, poly, area, area_scale, scratch, out);
            }
        }
    }

    fn integrate_child_green(
        &self,
        child: &ChildRef,
        poly: &GPoly,
        area: f64,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let inv = &child.inv;
        let mapped = poly.transform(inv.a, inv.b, inv.c, inv.d, inv.e, inv.f);
        let child_scale = area_scale * child.det_abs;
        let mapped_area = area / child.det_abs;
        if mapped_area > AREA_EPS
            && let Some(cell) = self.cells.get(child.cell as usize)
            && child_scale > cell.mean_scale
            && cell.flat_ok
            && child.geom.x_step == child.geom.bbox.width()
            && child.geom.y_step == child.geom.bbox.height()
            && child_scale <= cell.flat_max_scale
        {
            let acc = integrate_flat_periodic(cell, &mapped, mapped_area, child_scale, scratch)
                .unwrap_or_default();
            return acc.scaled(child.det_abs);
        }
        let acc = self.integrate_tiling_area(
            child.cell,
            &child.geom,
            &mapped,
            mapped_area,
            child_scale,
            scratch,
        );
        acc.scaled(child.det_abs)
    }

    #[allow(clippy::too_many_arguments)]
    fn integrate_stack_green(
        &self,
        cell: &Cell,
        entries: &[StackEntry],
        poly: &GPoly,
        area: f64,
        area_scale: f64,
        scratch: &mut Scratch,
        out: &mut Accum,
    ) {
        let mut covered = 0.0;
        for &entry in entries {
            match entry {
                StackEntry::Solid(color) => {
                    let remaining = (area - covered).max(0.0);
                    out.add(Accum::solid(color, remaining));
                    return;
                }
                StackEntry::Child(index) => {
                    let Some(child) = cell.children.get(index as usize) else {
                        continue;
                    };
                    let acc = self.integrate_child_green(child, poly, area, area_scale, scratch);
                    out.add(acc);
                    covered += acc.area;
                    if covered >= area * (1.0 - 1e-12) {
                        return;
                    }
                }
            }
        }
    }
}

/// Integral exacta de una celda plana sobre el polígono convexo `poly`.
fn integrate_flat(
    cell: &Cell,
    poly: &GPoly,
    poly_area: f64,
    scratch: &mut Scratch,
) -> Option<Accum> {
    if poly.len < 3 {
        return Some(Accum::default());
    }
    let mut signed = 0.0;
    let mut color = [0.0f64; 3];
    for index in 0..poly.len {
        let a = poly.pts[index];
        let b = poly.pts[(index + 1) % poly.len];
        signed += a.0 * b.1 - b.0 * a.1;
        let value = edge_flat(cell, a, b, scratch)?;
        color[0] += value[0];
        color[1] += value[1];
        color[2] += value[2];
    }
    if signed < 0.0 {
        color[0] = -color[0];
        color[1] = -color[1];
        color[2] = -color[2];
    }
    Some(Accum {
        color,
        area: poly_area,
    })
}

/// Integral de `F dy` a lo largo del lado `a -> b`, en coordenadas locales de
/// la celda. Devuelve `None` si el lado cruza más cortes de los previstos.
#[allow(clippy::too_many_lines)]
#[inline(always)]
fn edge_flat(cell: &Cell, a: (f64, f64), b: (f64, f64), scratch: &mut Scratch) -> Option<[f64; 3]> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    if dy == 0.0 {
        return Some([0.0; 3]);
    }
    let xs = &cell.xs;
    let ys = &cell.ys;
    let nx = xs.len() - 1;
    let mut nx_cross = 0usize;
    let mut ny_cross = 0usize;
    if !collect_crossings(xs, a.0, b.0, &mut scratch.tx, &mut nx_cross) {
        return None;
    }
    if !collect_crossings(ys, a.1, b.1, &mut scratch.ty, &mut ny_cross) {
        return None;
    }
    let mut ix_cross = 0usize;
    let mut iy_cross = 0usize;
    let mut t0 = 0.0f64;
    let first_x = if nx_cross > 0 { scratch.tx[0] } else { 2.0 };
    let first_y = if ny_cross > 0 { scratch.ty[0] } else { 2.0 };
    let first_end = first_x.min(first_y).min(1.0);
    let tm = 0.5 * first_end;
    let mut ix = cell.x_index(a.0 + dx * tm)?;
    let mut iy = cell.y_index(a.1 + dy * tm)?;
    let step_x: isize = if dx > 0.0 { 1 } else { -1 };
    let step_y: isize = if dy > 0.0 { 1 } else { -1 };
    let mut out = [0.0f64; 3];
    loop {
        let next_x = if ix_cross < nx_cross {
            scratch.tx[ix_cross]
        } else {
            2.0
        };
        let next_y = if iy_cross < ny_cross {
            scratch.ty[iy_cross]
        } else {
            2.0
        };
        let t1 = next_x.min(next_y).min(1.0);
        if t1 > t0 {
            let index = iy * nx + ix;
            let color = cell.flat_colors[index];
            let x_a = a.0 + dx * t0;
            let x_b = a.0 + dx * t1;
            let local_x = 0.5 * (x_a + x_b) - xs[ix];
            let prefix = cell.flat_prefix[index];
            let dt = (t1 - t0) * dy;
            out[0] += dt * (prefix[0] + color[0] * local_x);
            out[1] += dt * (prefix[1] + color[1] * local_x);
            out[2] += dt * (prefix[2] + color[2] * local_x);
        }
        t0 = t1;
        if t0 >= 1.0 {
            break;
        }
        if next_x <= next_y {
            ix_cross += 1;
            ix = (ix as isize + step_x) as usize;
            if next_y == next_x {
                if iy_cross < ny_cross {
                    iy_cross += 1;
                }
                iy = (iy as isize + step_y) as usize;
            }
        } else {
            iy_cross += 1;
            iy = (iy as isize + step_y) as usize;
        }
    }
    Some(out)
}

#[inline(always)]
fn collect_crossings(
    cuts: &[f64],
    a: f64,
    b: f64,
    out: &mut [f64; MAX_BREAKS],
    count: &mut usize,
) -> bool {
    let d = b - a;
    if d == 0.0 {
        *count = 0;
        return true;
    }
    let lo = a.min(b);
    let hi = a.max(b);
    let first = cuts.partition_point(|&c| c <= lo);
    let last = cuts.partition_point(|&c| c < hi);
    if last - first > MAX_BREAKS {
        return false;
    }
    if d > 0.0 {
        for (slot, &cut) in out.iter_mut().zip(cuts[first..last].iter()) {
            *slot = (cut - a) / d;
        }
    } else {
        for (slot, &cut) in out.iter_mut().zip(cuts[first..last].iter().rev()) {
            *slot = (cut - a) / d;
        }
    }
    *count = last - first;
    true
}

/// Coeficientes de la primitiva segunda por filas para integrar por bandas.
fn build_band(cell: &Cell) -> super::FlatBand {
    let nx = cell.xs.len() - 1;
    let ny = cell.ys.len() - 1;
    let x0 = cell.xs[0];
    let y0 = cell.ys[0];
    let step_x = cell.xs[nx] - x0;
    let step_y = cell.ys[ny] - y0;
    let mut c2 = vec![[0.0f64; 3]; nx * ny];
    let mut c1 = vec![[0.0f64; 3]; nx * ny];
    let mut c0 = vec![[0.0f64; 3]; nx * ny];
    let mut q = vec![[0.0f64; 3]; ny];
    let mut s = vec![[0.0f64; 3]; ny];
    for iy in 0..ny {
        let mut pre = [0.0f64; 3];
        let mut gpre = [0.0f64; 3];
        for ix in 0..nx {
            let index = iy * nx + ix;
            let color = cell.flat_colors[index];
            let left = cell.xs[ix] - x0;
            let width = cell.xs[ix + 1] - cell.xs[ix];
            for ch in 0..3 {
                c2[index][ch] = 0.5 * color[ch];
                c1[index][ch] = pre[ch] - color[ch] * left;
                c0[index][ch] = gpre[ch] - pre[ch] * left + 0.5 * color[ch] * left * left;
                gpre[ch] += width * (pre[ch] + 0.5 * color[ch] * width);
                pre[ch] += color[ch] * width;
            }
        }
        q[iy] = gpre;
        s[iy] = pre;
    }
    let mut usable = step_x > 0.0 && step_y > 0.0;
    if usable {
        for i in 0..nx {
            if cell.xs[i + 1] - cell.xs[i] < step_x / 128.0 {
                usable = false;
            }
        }
        for i in 0..ny {
            if cell.ys[i + 1] - cell.ys[i] < step_y / 128.0 {
                usable = false;
            }
        }
    }
    let inv_step_x = if step_x > 0.0 { 1.0 / step_x } else { 0.0 };
    let inv_step_y = if step_y > 0.0 { 1.0 / step_y } else { 0.0 };
    let lut_scale_x = if step_x > 0.0 { 128.0 / step_x } else { 0.0 };
    let stride = (TABLE_PERIODS * TABLE_RATE as f64) as usize + 2;
    let h = if step_x > 0.0 {
        step_x / TABLE_RATE as f64
    } else {
        0.0
    };
    let mut big = Vec::new();
    let mut max_color = 0.0f64;
    for color in &cell.flat_colors {
        for &value in color {
            max_color = max_color.max(value.abs());
        }
    }
    if usable && step_x > 0.0 {
        big.reserve(ny * stride);
        for iy in 0..ny {
            for kk in 0..stride {
                let x = x0 + kk as f64 * h;
                let u = x - x0;
                let k = (u * inv_step_x).floor();
                let r = u - k * step_x;
                let ix = cell.x_index(x0 + r).unwrap_or(nx - 1);
                let index = iy * nx + ix;
                let a = k;
                let b = k * (r + 0.5 * step_x * (k - 1.0));
                let mut out = [0.0f32; 4];
                for ch in 0..3 {
                    let value = a * q[iy][ch]
                        + b * s[iy][ch]
                        + c0[index][ch]
                        + r * (c1[index][ch] + r * c2[index][ch]);
                    out[ch] = value as f32;
                }
                big.push(out);
            }
        }
    }
    super::FlatBand {
        c2,
        c1,
        c0,
        q,
        s,
        x0,
        y0,
        step_x,
        step_y,
        inv_step_x,
        inv_step_y,
        lut_scale_x,
        lut_scale_y: if step_y > 0.0 { 128.0 / step_y } else { 0.0 },
        table_scale: inv_step_x * TABLE_RATE as f64,
        usable,
        big,
        big_stride: stride,
        window_max: x0 + h * (stride - 2) as f64,
        max_color,
    }
}

#[inline(always)]
fn band_column(cell: &Cell, r: f64, _step_x: f64, scale: f64) -> usize {
    let nx = cell.xs.len() - 1;
    let x0 = cell.xs[0];
    let bin = ((r * scale) as usize).min(super::LUT_BINS - 1);
    let mut index = cell.x_lut[bin] as usize;
    let up = (index + 1 < nx) & (cell.xs[index + 1] - x0 <= r);
    index += up as usize;
    let dn = (index > 0) & (cell.xs[index] - x0 > r);
    index -= dn as usize;
    index
}

#[inline(always)]
fn band_row_fast(cell: &Cell, r: f64, scale: f64) -> usize {
    let ny = cell.ys.len() - 1;
    let y0 = cell.ys[0];
    let bin = ((r * scale) as usize).min(super::LUT_BINS - 1);
    let mut index = cell.y_lut[bin] as usize;
    let up = (index + 1 < ny) & (cell.ys[index + 1] - y0 <= r);
    index += up as usize;
    let dn = (index > 0) & (cell.ys[index] - y0 > r);
    index -= dn as usize;
    index
}

#[inline(always)]
fn row_g_at(
    cell: &Cell,
    band: &super::FlatBand,
    iy: usize,
    x: f64,
    q: &[f64; 3],
    s: &[f64; 3],
) -> [f64; 3] {
    let nx = cell.xs.len() - 1;
    let u = x - band.x0;
    let k = (u * band.inv_step_x).floor();
    let r = u - k * band.step_x;
    let ix = band_column(cell, r, band.step_x, band.lut_scale_x);
    let index = iy * nx + ix;
    let a = k;
    let b = k * (r + 0.5 * band.step_x * (k - 1.0));
    let p2 = band.c2[index];
    let p1 = band.c1[index];
    let p0 = band.c0[index];
    let mut out = [0.0f64; 3];
    for ch in 0..3 {
        out[ch] = r.mul_add(
            r.mul_add(p2[ch], p1[ch]),
            a.mul_add(q[ch], b.mul_add(s[ch], p0[ch])),
        );
    }
    out
}

#[inline(always)]
fn row_f(cell: &Cell, band: &super::FlatBand, iy: usize, x: f64) -> [f64; 3] {
    let nx = cell.xs.len() - 1;
    let u = x - band.x0;
    let k = (u * band.inv_step_x).floor();
    let r = u - k * band.step_x;
    let ix = band_column(cell, r, band.step_x, band.lut_scale_x);
    let index = iy * nx + ix;
    let p2 = band.c2[index];
    let p1 = band.c1[index];
    let s = band.s[iy];
    let mut out = [0.0f64; 3];
    for ch in 0..3 {
        out[ch] = k.mul_add(s[ch], (2.0 * p2[ch]).mul_add(r, p1[ch]));
    }
    out
}

#[inline(always)]
fn edge_row_band(
    cell: &Cell,
    band: &super::FlatBand,
    a: (f64, f64),
    b: (f64, f64),
) -> Option<[f64; 3]> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    if dy == 0.0 {
        return Some([0.0; 3]);
    }
    let ys = &cell.ys;
    let ny = ys.len() - 1;
    let inv_dy = 1.0 / dy;
    let inv_dx = if dx != 0.0 { 1.0 / dx } else { 0.0 };
    let ky0 = ((a.1 - band.y0) * band.inv_step_y).floor();
    let mut iy = cell.y_index(a.1 - ky0 * band.step_y)?;
    let yl = ky0 * band.step_y + ys[iy];
    let mut ty = if dy > 0.0 {
        (yl + (ys[iy + 1] - ys[iy]) - a.1) * inv_dy
    } else {
        (yl - a.1) * inv_dy
    };
    while ty <= 0.0 {
        advance_y(ys, &mut iy, &mut ty, dy, inv_dy, ny);
    }
    let mut out = [0.0f64; 3];
    let mut t0 = 0.0f64;
    loop {
        let tn = if ty < 1.0 { ty } else { 1.0 };
        if tn > t0 {
            if dx != 0.0 {
                let factor = dy * inv_dx;
                let q = band.q[iy];
                let s = band.s[iy];
                let g1 = row_g_at(cell, band, iy, a.0 + dx * tn, &q, &s);
                let g0 = row_g_at(cell, band, iy, a.0 + dx * t0, &q, &s);
                for ch in 0..3 {
                    out[ch] = factor.mul_add(g1[ch] - g0[ch], out[ch]);
                }
            } else {
                let f = row_f(cell, band, iy, a.0);
                let w = dy * (tn - t0);
                for ch in 0..3 {
                    out[ch] = f[ch].mul_add(w, out[ch]);
                }
            }
        }
        t0 = tn;
        if t0 >= 1.0 {
            break;
        }
        advance_y(ys, &mut iy, &mut ty, dy, inv_dy, ny);
    }
    Some([out[0], out[1], out[2]])
}

#[inline(always)]
fn table_g(band: &super::FlatBand, iy: usize, x: f64) -> [f32; 4] {
    let stride = band.big_stride;
    let pos = (x - band.x0) * band.table_scale;
    let idx = (pos.max(0.0) as usize).min(stride - 2);
    let frac = (pos - idx as f64) as f32;
    let row = &band.big[iy * stride..iy * stride + stride];
    let a = row[idx];
    let b = row[idx + 1];
    [
        a[0] + (b[0] - a[0]) * frac,
        a[1] + (b[1] - a[1]) * frac,
        a[2] + (b[2] - a[2]) * frac,
        0.0,
    ]
}

#[inline(always)]
fn edge_row_band_table(
    cell: &Cell,
    band: &super::FlatBand,
    a: (f64, f64),
    b: (f64, f64),
    start_iy: usize,
    start_ky: f64,
    bound: &mut f64,
) -> Option<[f64; 3]> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    if dy == 0.0 {
        return Some([0.0; 3]);
    }
    let ys = &cell.ys;
    let ny = ys.len() - 1;
    let inv_dy = 1.0 / dy;
    let inv_dx = if dx != 0.0 { 1.0 / dx } else { 0.0 };
    let mut iy = start_iy;
    let yl = start_ky * band.step_y + ys[iy];
    let mut ty = if dy > 0.0 {
        (yl + (ys[iy + 1] - ys[iy]) - a.1) * inv_dy
    } else {
        (yl - a.1) * inv_dy
    };
    while ty <= 0.0 {
        advance_y(ys, &mut iy, &mut ty, dy, inv_dy, ny);
    }
    let mut out = [0.0f64; 3];
    let mut t0 = 0.0f64;
    if dx != 0.0 {
        let factor = dy * inv_dx;
        let h = band.step_x / TABLE_RATE as f64;
        let per_band = h * h * 0.25 * band.max_color * factor.abs();
        loop {
            let tn = if ty < 1.0 { ty } else { 1.0 };
            if tn > t0 {
                let g1 = table_g(band, iy, a.0 + dx * tn);
                let g0 = table_g(band, iy, a.0 + dx * t0);
                *bound += per_band;
                for ch in 0..3 {
                    out[ch] = factor.mul_add(f64::from(g1[ch]) - f64::from(g0[ch]), out[ch]);
                }
            }
            t0 = tn;
            if t0 >= 1.0 {
                break;
            }
            advance_y(ys, &mut iy, &mut ty, dy, inv_dy, ny);
        }
    } else {
        loop {
            let tn = if ty < 1.0 { ty } else { 1.0 };
            if tn > t0 {
                let f = row_f(cell, band, iy, a.0);
                let w = dy * (tn - t0);
                for ch in 0..3 {
                    out[ch] = f[ch].mul_add(w, out[ch]);
                }
            }
            t0 = tn;
            if t0 >= 1.0 {
                break;
            }
            advance_y(ys, &mut iy, &mut ty, dy, inv_dy, ny);
        }
    }
    Some([out[0], out[1], out[2]])
}

/// Tabla 2D de la integral de una celda periódica según la fase del píxel.
pub struct PhaseTable {
    n: usize,
    u: (f64, f64),
    v: (f64, f64),
    values: Vec<[f32; 3]>,
}

#[inline(always)]
fn quad_shape_matches(quad: &Quad, u: (f64, f64), v: (f64, f64)) -> bool {
    let du = (quad.u.0 - u.0, quad.u.1 - u.1);
    let dv = (quad.v.0 - v.0, quad.v.1 - v.1);
    let su = 1.0 + u.0.abs().max(u.1.abs());
    let sv = 1.0 + v.0.abs().max(v.1.abs());
    du.0.abs() <= 1e-6 * su
        && du.1.abs() <= 1e-6 * su
        && dv.0.abs() <= 1e-6 * sv
        && dv.1.abs() <= 1e-6 * sv
}

impl PhaseTable {
    #[inline(always)]
    fn matches(&self, quad: &Quad) -> bool {
        quad_shape_matches(quad, self.u, self.v)
    }
}

/// Integral exacta de una celda plana periódica (paso igual a su caja) sobre
/// un polígono que puede cruzar varios periodos.
fn integrate_flat_points(
    cell: &Cell,
    pts: &[(f64, f64)],
    poly_area: f64,
    area_scale: f64,
    approx: bool,
) -> Option<Accum> {
    let n = pts.len();
    if n < 3 {
        return Some(Accum::default());
    }
    let band = cell.flat_band.get_or_init(|| build_band(cell));
    let use_band = band.usable;
    let mut use_table = false;
    let mut shift_x = 0.0f64;
    let mut shift_y = 0.0f64;
    if approx && use_band && band.max_color <= 2.0 {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for &(x, y) in pts {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
        }
        shift_x = ((min_x - band.x0) * band.inv_step_x).floor() * band.step_x;
        shift_y = ((min_y - band.y0) * band.inv_step_y).floor() * band.step_y;
        if max_x - shift_x <= band.window_max {
            use_table = true;
        }
    }
    let mut viy = [0usize; MAX_POINTS];
    let mut vky = [0.0f64; MAX_POINTS];
    if use_table {
        for index in 0..n {
            let uy = pts[index].1 - shift_y - band.y0;
            let ky = (uy * band.inv_step_y).floor();
            let ry = uy - ky * band.step_y;
            viy[index] = band_row_fast(cell, ry, band.lut_scale_y);
            vky[index] = ky;
        }
    }
    let mut signed = 0.0;
    let mut color = [0.0f64; 3];
    let mut bound = 0.0f64;
    if use_table {
        for index in 0..n {
            let pa = pts[index];
            let pb = pts[(index + 1) % n];
            let a = (pa.0 - shift_x, pa.1 - shift_y);
            let b = (pb.0 - shift_x, pb.1 - shift_y);
            signed += a.0 * b.1 - b.0 * a.1;
            let value = edge_row_band_table(cell, band, a, b, viy[index], vky[index], &mut bound)?;
            color[0] += value[0];
            color[1] += value[1];
            color[2] += value[2];
        }
        if bound * area_scale > 0.0038 {
            signed = 0.0;
            color = [0.0; 3];
            for index in 0..n {
                let a = pts[index];
                let b = pts[(index + 1) % n];
                signed += a.0 * b.1 - b.0 * a.1;
                let value = edge_flat_segment(cell, a, b)?;
                color[0] += value[0];
                color[1] += value[1];
                color[2] += value[2];
            }
        }
    } else {
        for index in 0..n {
            let a = pts[index];
            let b = pts[(index + 1) % n];
            signed += a.0 * b.1 - b.0 * a.1;
            let value = if approx && use_band {
                edge_row_band(cell, band, a, b)?
            } else {
                edge_flat_segment(cell, a, b)?
            };
            color[0] += value[0];
            color[1] += value[1];
            color[2] += value[2];
        }
    }
    if signed < 0.0 {
        color[0] = -color[0];
        color[1] = -color[1];
        color[2] = -color[2];
    }
    Some(Accum {
        color,
        area: poly_area,
    })
}

fn integrate_flat_periodic(
    cell: &Cell,
    poly: &GPoly,
    poly_area: f64,
    area_scale: f64,
    scratch: &mut Scratch,
) -> Option<Accum> {
    integrate_flat_points(
        cell,
        &poly.pts[..poly.len],
        poly_area,
        area_scale,
        scratch.approx,
    )
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn advance_x(
    xs: &[f64],
    ix: &mut usize,
    kx: &mut i64,
    tx: &mut f64,
    x_left: &mut f64,
    dx: f64,
    inv_dx: f64,
    nx: usize,
) {
    if dx > 0.0 {
        let old_w = xs[*ix + 1] - xs[*ix];
        *x_left += old_w;
        if *ix + 1 == nx {
            *ix = 0;
            *kx += 1;
        } else {
            *ix += 1;
        }
        let new_w = xs[*ix + 1] - xs[*ix];
        *tx += new_w * inv_dx;
    } else {
        if *ix == 0 {
            *ix = nx - 1;
            *kx -= 1;
        } else {
            *ix -= 1;
        }
        let new_w = xs[*ix + 1] - xs[*ix];
        *x_left -= new_w;
        *tx -= new_w * inv_dx;
    }
}

#[inline(always)]
fn advance_y(ys: &[f64], iy: &mut usize, ty: &mut f64, dy: f64, inv_dy: f64, ny: usize) {
    if dy > 0.0 {
        if *iy + 1 == ny {
            *iy = 0;
        } else {
            *iy += 1;
        }
    } else if *iy == 0 {
        *iy = ny - 1;
    } else {
        *iy -= 1;
    }
    let new_w = ys[*iy + 1] - ys[*iy];
    if dy > 0.0 {
        *ty += new_w * inv_dy;
    } else {
        *ty -= new_w * inv_dy;
    }
}

#[inline(always)]
fn edge_flat_segment(cell: &Cell, a: (f64, f64), b: (f64, f64)) -> Option<[f64; 3]> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    if dy == 0.0 {
        return Some([0.0; 3]);
    }
    let xs = &cell.xs;
    let ys = &cell.ys;
    let nx = xs.len() - 1;
    let ny = ys.len() - 1;
    let x0 = xs[0];
    let y0 = ys[0];
    let step_x = xs[nx] - xs[0];
    let step_y = ys[ny] - ys[0];
    let kx0 = ((a.0 - x0) / step_x).floor();
    let ky0 = ((a.1 - y0) / step_y).floor();
    let mut ix = cell.x_index(a.0 - kx0 * step_x)?;
    let mut iy = cell.y_index(a.1 - ky0 * step_y)?;
    let mut kx = kx0 as i64;
    let inv_dx = if dx != 0.0 { 1.0 / dx } else { 0.0 };
    let inv_dy = 1.0 / dy;
    let mut x_left = kx0 * step_x + xs[ix];
    let mut tx = if dx > 0.0 {
        (x_left + (xs[ix + 1] - xs[ix]) - a.0) * inv_dx
    } else if dx < 0.0 {
        (x_left - a.0) * inv_dx
    } else {
        f64::INFINITY
    };
    let y_left = ky0 * step_y + ys[iy];
    let mut ty = if dy > 0.0 {
        (y_left + (ys[iy + 1] - ys[iy]) - a.1) * inv_dy
    } else if dy < 0.0 {
        (y_left - a.1) * inv_dy
    } else {
        f64::INFINITY
    };
    while tx <= 0.0 && tx <= ty {
        advance_x(xs, &mut ix, &mut kx, &mut tx, &mut x_left, dx, inv_dx, nx);
    }
    while ty <= 0.0 {
        advance_y(ys, &mut iy, &mut ty, dy, inv_dy, ny);
    }
    let mut out = [0.0f64; 4];
    let mut t0 = 0.0f64;
    loop {
        let tn = if tx < ty { tx } else { ty };
        let tn = if tn < 1.0 { tn } else { 1.0 };
        if tn > t0 {
            let index = iy * nx + ix;
            let fc = cell.flat_cell[index];
            let run = cell.flat_run[iy];
            let w = (tn - t0) * dy;
            let local_mid = (a.0 - x_left) + dx * (0.5 * (t0 + tn));
            let wk = w * kx as f64;
            let wm = w * local_mid;
            out[0] += w * fc.prefix[0] + wk * run[0] + wm * fc.color[0];
            out[1] += w * fc.prefix[1] + wk * run[1] + wm * fc.color[1];
            out[2] += w * fc.prefix[2] + wk * run[2] + wm * fc.color[2];
        }
        t0 = tn;
        if t0 >= 1.0 {
            break;
        }
        if tx <= ty {
            let crossing = tx;
            advance_x(xs, &mut ix, &mut kx, &mut tx, &mut x_left, dx, inv_dx, nx);
            if ty == crossing {
                advance_y(ys, &mut iy, &mut ty, dy, inv_dy, ny);
            }
        } else {
            advance_y(ys, &mut iy, &mut ty, dy, inv_dy, ny);
        }
    }
    Some([out[0], out[1], out[2]])
}


#[derive(Clone, Copy)]
struct PendingTable {
    cell_id: u32,
    slot: u8,
    geom: TilingGeom,
    quad: Quad,
    poly_area: f64,
    area_scale: f64,
}

/// Tramo de píxeles resueltos sin recorrer la cadena: color liso o consulta
/// directa de la tabla 2D de fases.
#[derive(Clone, Copy)]
pub(super) struct FillSeg {
    pub start: usize,
    pub end: usize,
    pub solid: [u8; 3],
    pub phase: bool,
    pub cell: u32,
    pub slot: u8,
    pub u: (f64, f64),
    pub v: (f64, f64),
    pub base: (f64, f64),
    pub origin: (f64, f64),
    pub inv_x: f64,
    pub inv_y: f64,
    pub scale: f64,
    pub geom: TilingGeom,
    pub poly_area: f64,
    pub area_scale: f64,
}

#[derive(Clone, Copy)]
struct RawPhase {
    cell: u32,
    geom: TilingGeom,
    u: (f64, f64),
    v: (f64, f64),
    base: (f64, f64),
    origin: (f64, f64),
    inv_x: f64,
    inv_y: f64,
    scale: f64,
    poly_area: f64,
    area_scale: f64,
    poly: FillPoly,
}

/// Polígono convexo de hasta 16 vértices para el relleno de zonas lisas.
#[derive(Clone, Copy)]
struct FillPoly {
    pts: [(f64, f64); 16],
    len: usize,
}

impl FillPoly {
    fn new(pts: &[(f64, f64)]) -> Self {
        let mut out = Self {
            pts: [(0.0, 0.0); 16],
            len: pts.len().min(16),
        };
        out.pts[..out.len].copy_from_slice(&pts[..out.len]);
        out
    }

    fn clip_axis(&self, x_axis: bool, bound: f64, greater: bool) -> Self {
        let mut out = Self {
            pts: [(0.0, 0.0); 16],
            len: 0,
        };
        if self.len == 0 {
            return out;
        }
        let coord = |p: (f64, f64)| if x_axis { p.0 } else { p.1 };
        let inside = |p: (f64, f64)| {
            let v = coord(p);
            if greater { v >= bound } else { v <= bound }
        };
        let mut prev = self.pts[self.len - 1];
        let mut prev_in = inside(prev);
        for &cur in self.pts.iter().take(self.len) {
            let cur_in = inside(cur);
            if cur_in != prev_in && out.len < 16 {
                let a = coord(prev);
                let b = coord(cur);
                let t = (bound - a) / (b - a);
                out.pts[out.len] = if x_axis {
                    (bound, prev.1 + t * (cur.1 - prev.1))
                } else {
                    (prev.0 + t * (cur.0 - prev.0), bound)
                };
                out.len += 1;
            }
            if cur_in && out.len < 16 {
                out.pts[out.len] = cur;
                out.len += 1;
            }
            prev = cur;
            prev_in = cur_in;
        }
        out
    }

    fn bbox(&self) -> (f64, f64, f64, f64) {
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &(x, y) in self.pts.iter().take(self.len) {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        (min_x, min_y, max_x, max_y)
    }

    fn reversed(&self) -> Self {
        let mut out = Self {
            pts: [(0.0, 0.0); 16],
            len: self.len,
        };
        for i in 0..self.len {
            out.pts[i] = self.pts[self.len - 1 - i];
        }
        out
    }
}

fn poly_signed_twice(poly: &FillPoly) -> f64 {
    let mut sum = 0.0;
    for i in 0..poly.len {
        let a = poly.pts[i];
        let b = poly.pts[(i + 1) % poly.len];
        sum += a.0 * b.1 - b.0 * a.1;
    }
    sum
}

fn shape_visible(poly: &FillPoly, width: usize, height: usize) -> bool {
    if poly.len < 3 {
        return false;
    }
    let (min_x, min_y, max_x, max_y) = poly.bbox();
    if max_x <= 0.0 || min_x >= width as f64 || max_y <= 0.0 || min_y >= height as f64 {
        return false;
    }
    poly_signed_twice(poly).abs() * 0.5 > 1.0
}

/// Convierte un polígono convexo en coordenadas de dispositivo en filas de
/// píxeles completamente contenidos en él, con su color.
fn fill_eroded_polygon(
    poly: &FillPoly,
    template: FillSeg,
    width: usize,
    row_min: usize,
    row_max: usize,
    rows: &mut [Vec<FillSeg>],
) {
    if poly.len < 3 {
        return;
    }
    let (_, pmin_y, _, pmax_y) = poly.bbox();
    if pmax_y < row_min as f64 || pmin_y >= row_max as f64 {
        return;
    }
    let poly = if poly_signed_twice(poly) < 0.0 {
        poly.reversed()
    } else {
        *poly
    };
    let mut planes = [(0.0f64, 0.0f64, 0.0f64); 16];
    let mut count = 0usize;
    for i in 0..poly.len {
        let a = poly.pts[i];
        let b = poly.pts[(i + 1) % poly.len];
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let norm = dx.abs() + dy.abs();
        if norm < 1e-15 {
            continue;
        }
        let nx = -dy;
        let ny = dx;
        let c = nx * a.0 + ny * a.1;
        // Erosión por el cuadrado unidad: las cuatro esquinas deben cumplir.
        let shifted = c - (nx.min(0.0) + ny.min(0.0));
        let eps = 1e-7 * (1.0 + shifted.abs() + nx.abs() + ny.abs());
        planes[count] = (nx, ny, shifted + eps);
        count += 1;
    }
    if count == 0 {
        return;
    }
    let row_start = (pmin_y.floor() as i64).max(row_min as i64) as usize;
    let row_end = (pmax_y.ceil() as i64).min(row_max as i64 - 1);
    if row_end < row_start as i64 {
        return;
    }
    for row in row_start..=row_end as usize {
        let y = row as f64;
        let mut lo = f64::NEG_INFINITY;
        let mut hi = f64::INFINITY;
        let mut empty = false;
        for &(nx, ny, c) in &planes[..count] {
            let rhs = c - ny * y;
            if nx > 1e-18 {
                lo = lo.max(rhs / nx);
            } else if nx < -1e-18 {
                hi = hi.min(rhs / nx);
            } else if rhs > 0.0 {
                empty = true;
                break;
            }
        }
        if empty || lo > hi {
            continue;
        }
        let x0 = (lo.ceil() as i64).max(0) as usize;
        let x1 = (hi.floor() as i64).min(width as i64 - 1);
        if x1 < x0 as i64 {
            continue;
        }
        let mut seg = template;
        seg.start = x0;
        seg.end = x1 as usize + 1;
        rows[row - row_min].push(seg);
    }
}

impl Nest {
    #[allow(clippy::too_many_arguments)]
    fn reserve_phase_slot(
        &self,
        cell_id: u32,
        cell: &Cell,
        geom: &TilingGeom,
        quad: &Quad,
        poly_area: f64,
        area_scale: f64,
        pending: &mut Vec<PendingTable>,
    ) -> Option<u8> {
        for (index, slot) in cell.phases.iter().enumerate() {
            if let Some(table) = slot.get() {
                if table.matches(quad) {
                    return Some(index as u8);
                }
            } else if !pending
                .iter()
                .any(|item| item.cell_id == cell_id && item.slot == index as u8)
            {
                pending.push(PendingTable {
                    cell_id,
                    slot: index as u8,
                    geom: *geom,
                    quad: *quad,
                    poly_area,
                    area_scale,
                });
                return Some(index as u8);
            } else if let Some(item) = pending
                .iter()
                .find(|item| item.cell_id == cell_id && item.slot == index as u8)
                && quad_shape_matches(quad, item.quad.u, item.quad.v)
            {
                return Some(index as u8);
            }
        }
        None
    }

    /// Filas de píxeles interiores a casillas lisas de los dos primeros
    /// niveles o a regiones cuya integral sale de una tabla 2D de fases.
    pub(super) fn row_fills(
        &self,
        start: &super::Start,
        quad_area: f64,
    ) -> Vec<Vec<FillSeg>> {
        let width = self.width as usize;
        let height = self.height as usize;
        let empty_rows: Vec<Vec<FillSeg>> = vec![Vec::new(); height];
        if width == 0 || height == 0 || !self.simple {
            return empty_rows;
        }
        let Some(root_cell) = self.cells.get(start.cell as usize) else {
            return empty_rows;
        };
        if start.area <= root_cell.mean_scale
            || start.area <= root_cell.flat_max_scale
            || start.area <= root_cell.phase_max_scale
        {
            return empty_rows;
        }
        let geom = start.geom;
        if !geom.periodic {
            return empty_rows;
        }
        let Some(forward_lin) = start.map.linear.invert() else {
            return empty_rows;
        };
        let origin = start.map.origin;
        let to_device = |p: (f64, f64)| {
            let point = Point::new(p.0, p.1);
            let v = forward_lin.apply_vector(point);
            (origin.x + v.x, origin.y + v.y)
        };
        let wf = width as f64;
        let hf = height as f64;
        let mut smin_x = f64::INFINITY;
        let mut smax_x = f64::NEG_INFINITY;
        let mut smin_y = f64::INFINITY;
        let mut smax_y = f64::NEG_INFINITY;
        for &(x, y) in &[(0.0, 0.0), (wf, 0.0), (wf, hf), (0.0, hf)] {
            let (lx, ly) = start.map.apply(x, y);
            smin_x = smin_x.min(lx);
            smax_x = smax_x.max(lx);
            smin_y = smin_y.min(ly);
            smax_y = smax_y.max(ly);
        }
        let bbox = geom.bbox;
        let step_x = geom.x_step;
        let step_y = geom.y_step;
        let tile_range = |lo: f64, hi: f64, b0: f64, b1: f64, step: f64| -> (i64, i64) {
            (
                ((lo - b1) / step).ceil() as i64,
                ((hi - b0) / step).floor() as i64,
            )
        };
        let (tx0, tx1) = tile_range(smin_x, smax_x, bbox.x0(), bbox.x1(), step_x);
        let (ty0, ty1) = tile_range(smin_y, smax_y, bbox.y0(), bbox.y1(), step_y);
        let empty_template = FillSeg {
            start: 0,
            end: 0,
            solid: [0; 3],
            phase: false,
            cell: 0,
            slot: 0,
            u: (0.0, 0.0),
            v: (0.0, 0.0),
            base: (0.0, 0.0),
            origin: (0.0, 0.0),
            inv_x: 0.0,
            inv_y: 0.0,
            scale: 1.0,
            geom: start.geom,
            poly_area: 0.0,
            area_scale: 0.0,
        };
        let mut scratch = Scratch::default();
        scratch.approx = true;
        let mut pending: Vec<PendingTable> = Vec::new();
        let mut shapes: Vec<(FillPoly, FillSeg)> = Vec::new();
        let t_all = std::time::Instant::now();

        // Zonas lisas del primer nivel y del segundo.
        let mut base_solids: Vec<(FillPoly, [f32; 3], f64, f64)> = Vec::new();
        for rect in &root_cell.rects {
            let corners = [
                (rect.x0, rect.y0),
                (rect.x1, rect.y0),
                (rect.x1, rect.y1),
                (rect.x0, rect.y1),
            ];
            match rect.slot {
                Slot::Solid(color) => {
                    base_solids.push((FillPoly::new(&corners), color, quad_area, 1.0));
                }
                Slot::Child(index) => {
                    let Some(child) = root_cell.children.get(index as usize) else {
                        continue;
                    };
                    let Some(child_cell) = self.cells.get(child.cell as usize) else {
                        continue;
                    };
                    let child_scale = start.area * child.det_abs;
                    if !child.geom.periodic
                        || child_scale <= child_cell.mean_scale
                        || child_scale <= child_cell.flat_max_scale
                        || child_scale <= child_cell.phase_max_scale
                    {
                        continue;
                    }
                    let inv = &child.inv;
                    let mut map_pts = [(0.0f64, 0.0f64); 4];
                    for (slot, &(x, y)) in map_pts.iter_mut().zip(corners.iter()) {
                        *slot = (inv.a * x + inv.c * y + inv.e, inv.b * x + inv.d * y + inv.f);
                    }
                    let mut rmin_x = f64::INFINITY;
                    let mut rmax_x = f64::NEG_INFINITY;
                    let mut rmin_y = f64::INFINITY;
                    let mut rmax_y = f64::NEG_INFINITY;
                    for &(x, y) in &map_pts {
                        rmin_x = rmin_x.min(x);
                        rmax_x = rmax_x.max(x);
                        rmin_y = rmin_y.min(y);
                        rmax_y = rmax_y.max(y);
                    }
                    let cbbox = child.geom.bbox;
                    let cstep_x = child.geom.x_step;
                    let cstep_y = child.geom.y_step;
                    let (cx0, cx1) =
                        tile_range(rmin_x, rmax_x, cbbox.x0(), cbbox.x1(), cstep_x);
                    let (cy0, cy1) =
                        tile_range(rmin_y, rmax_y, cbbox.y0(), cbbox.y1(), cstep_y);
                    let fwd = &child.forward;
                    for child_rect in &child_cell.rects {
                        let Slot::Solid(color) = child_rect.slot else {
                            continue;
                        };
                        let cc = [
                            (child_rect.x0, child_rect.y0),
                            (child_rect.x1, child_rect.y0),
                            (child_rect.x1, child_rect.y1),
                            (child_rect.x0, child_rect.y1),
                        ];
                        for cy in cy0..=cy1 {
                            let oy = cy as f64 * cstep_y;
                            for cx in cx0..=cx1 {
                                let ox = cx as f64 * cstep_x;
                                let mut mapped = [(0.0f64, 0.0f64); 4];
                                for (slot, &(x, y)) in mapped.iter_mut().zip(cc.iter()) {
                                    let qx = x + ox;
                                    let qy = y + oy;
                                    *slot = (
                                        fwd.a * qx + fwd.c * qy + fwd.e,
                                        fwd.b * qx + fwd.d * qy + fwd.f,
                                    );
                                }
                                let mut poly = FillPoly::new(&mapped);
                                poly = poly.clip_axis(true, rect.x0, true);
                                poly = poly.clip_axis(true, rect.x1, false);
                                poly = poly.clip_axis(false, rect.y0, true);
                                poly = poly.clip_axis(false, rect.y1, false);
                                if poly.len < 3 {
                                    continue;
                                }
                                base_solids.push((
                                    poly,
                                    color,
                                    quad_area * child.inv_det_abs,
                                    child.det_abs,
                                ));
                            }
                        }
                    }
                }
                Slot::Empty | Slot::Stack(_) => {}
            }
        }
        for (poly, color, area_local, factor) in base_solids {
            let byte = [
                super::to_byte((f64::from(color[0]) * area_local * factor) * start.area),
                super::to_byte((f64::from(color[1]) * area_local * factor) * start.area),
                super::to_byte((f64::from(color[2]) * area_local * factor) * start.area),
            ];
            let mut template = empty_template;
            template.solid = byte;
            for ty in ty0..=ty1 {
                let oy = ty as f64 * step_y;
                for tx in tx0..=tx1 {
                    let ox = tx as f64 * step_x;
                    let mut device = [(0.0f64, 0.0f64); 16];
                    for i in 0..poly.len {
                        device[i] = to_device((poly.pts[i].0 + ox, poly.pts[i].1 + oy));
                    }
                    let dpoly = FillPoly::new(&device[..poly.len]);
                    if shape_visible(&dpoly, width, height) {
                        shapes.push((dpoly, template));
                    }
                }
            }
        }

        let t_solid = std::time::Instant::now();
        // Regiones cuyo tercer nivel es una celda con tabla de fases.
        let nx45 = root_cell.xs.len() - 1;
        let ny45 = root_cell.ys.len() - 1;
        let mut tasks: Vec<(f64, f64, usize, usize)> = Vec::new();
        for ty in ty0..=ty1 {
            let oy45 = ty as f64 * step_y;
            for tx in tx0..=tx1 {
                let ox45 = tx as f64 * step_x;
                for iy in 0..ny45 {
                    for ix in 0..nx45 {
                        if matches!(root_cell.slots[iy * nx45 + ix], Slot::Child(_)) {
                            tasks.push((ox45, oy45, iy, ix));
                        }
                    }
                }
            }
        }
        let no_phase = std::env::var_os("TESEO_NO_FILL_PHASE").is_some();
        let raw_groups = if no_phase {
            Vec::new()
        } else {
            crate::pool::parallel_map(tasks.len().max(1), |task_index| {
            let mut local = Vec::new();
            let Some(&(ox45, oy45, iy, ix)) = tasks.get(task_index) else {
                return local;
            };
            let Slot::Child(a_index) = root_cell.slots[iy * nx45 + ix] else {
                return local;
            };
            let Some(child_a) = root_cell.children.get(a_index as usize) else {
                return local;
            };
            let Some(cell_a) = self.cells.get(child_a.cell as usize) else {
                return local;
            };
            if !child_a.geom.periodic {
                return local;
            }
            let s45 = FillPoly::new(&[
                (root_cell.xs[ix], root_cell.ys[iy]),
                (root_cell.xs[ix + 1], root_cell.ys[iy]),
                (root_cell.xs[ix + 1], root_cell.ys[iy + 1]),
                (root_cell.xs[ix], root_cell.ys[iy + 1]),
            ]);
            let mut qmin_x = f64::INFINITY;
            let mut qmax_x = f64::NEG_INFINITY;
            let mut qmin_y = f64::INFINITY;
            let mut qmax_y = f64::NEG_INFINITY;
            for &(x, y) in &s45.pts[..4] {
                let p = Point::new(x - ox45, y - oy45);
                let q = child_a.inv.apply(p);
                qmin_x = qmin_x.min(q.x);
                qmax_x = qmax_x.max(q.x);
                qmin_y = qmin_y.min(q.y);
                qmax_y = qmax_y.max(q.y);
            }
            let abbox = child_a.geom.bbox;
            let astep_x = child_a.geom.x_step;
            let astep_y = child_a.geom.y_step;
            let (ka0, ka1) = tile_range(qmin_x, qmax_x, abbox.x0(), abbox.x1(), astep_x);
            let (la0, la1) = tile_range(qmin_y, qmax_y, abbox.y0(), abbox.y1(), astep_y);
            let nxa = cell_a.xs.len() - 1;
            let nya = cell_a.ys.len() - 1;
            for la in la0..=la1 {
                let oya = la as f64 * astep_y;
                for ka in ka0..=ka1 {
                    let oxa = ka as f64 * astep_x;
                    for jy in 0..nya {
                        for jx in 0..nxa {
                            let Slot::Child(b_index) = cell_a.slots[jy * nxa + jx] else {
                                continue;
                            };
                            let Some(child_b) = cell_a.children.get(b_index as usize) else {
                                continue;
                            };
                            let Some(cell_b) = self.cells.get(child_b.cell as usize) else {
                                continue;
                            };
                            let scale_b = start.area * child_a.det_abs * child_b.det_abs;
                            if !child_b.geom.periodic
                                || !cell_b.flat_ok
                                || scale_b <= cell_b.mean_scale
                                || scale_b <= cell_b.flat_max_scale
                                || scale_b > cell_b.phase_max_scale
                            {
                                continue;
                            }
                            let fa = &child_a.forward;
                            let a_rect = [
                                (cell_a.xs[jx] + oxa, cell_a.ys[jy] + oya),
                                (cell_a.xs[jx + 1] + oxa, cell_a.ys[jy] + oya),
                                (cell_a.xs[jx + 1] + oxa, cell_a.ys[jy + 1] + oya),
                                (cell_a.xs[jx] + oxa, cell_a.ys[jy + 1] + oya),
                            ];
                            let mut mapped = [(0.0f64, 0.0f64); 4];
                            for (slot, &(x, y)) in mapped.iter_mut().zip(a_rect.iter()) {
                                *slot = (
                                    fa.a * x + fa.c * y + fa.e,
                                    fa.b * x + fa.d * y + fa.f,
                                );
                            }
                            let mut poly = FillPoly::new(&mapped);
                            poly = poly.clip_axis(true, s45.pts[0].0, true);
                            poly = poly.clip_axis(true, s45.pts[1].0, false);
                            poly = poly.clip_axis(false, s45.pts[0].1, true);
                            poly = poly.clip_axis(false, s45.pts[2].1, false);
                            if poly.len < 3 {
                                continue;
                            }
                            let map_point = |x: f64, y: f64| -> (f64, f64) {
                                let (lx, ly) = start.map.apply(x, y);
                                let p = Point::new(lx - ox45, ly - oy45);
                                let q = child_a.inv.apply(p);
                                let q2 = Point::new(q.x - oxa, q.y - oya);
                                let r = child_b.inv.apply(q2);
                                (r.x, r.y)
                            };
                            let r00 = map_point(0.0, 0.0);
                            let r10 = map_point(1.0, 0.0);
                            let r01 = map_point(0.0, 1.0);
                            let u = (r10.0 - r00.0, r10.1 - r00.1);
                            let v = (r01.0 - r00.0, r01.1 - r00.1);
                            let poly_area =
                                quad_area * child_a.inv_det_abs * child_b.inv_det_abs;
                            let factor = child_a.det_abs * child_b.det_abs;
                            let mut device = [(0.0f64, 0.0f64); 16];
                            for i in 0..poly.len {
                                device[i] =
                                    to_device((poly.pts[i].0 + ox45, poly.pts[i].1 + oy45));
                            }
                            let dpoly = FillPoly::new(&device[..poly.len]);
                            if shape_visible(&dpoly, width, height) {
                                local.push(RawPhase {
                                    cell: child_b.cell,
                                    geom: child_b.geom,
                                    u,
                                    v,
                                    base: r00,
                                    origin: (cell_b.xs[0], cell_b.ys[0]),
                                    inv_x: child_b.geom.inv_x_step,
                                    inv_y: child_b.geom.inv_y_step,
                                    scale: factor * start.area,
                                    poly_area,
                                    area_scale: scale_b,
                                    poly: dpoly,
                                });
                            }
                        }
                    }
                }
            }
            local
        })
        };
        for group in raw_groups {
            for raw in group {
                let quad = Quad {
                    p: raw.base,
                    u: raw.u,
                    v: raw.v,
                };
                let cell_b = &self.cells[raw.cell as usize];
                let Some(slot_index) = self.reserve_phase_slot(
                    raw.cell,
                    cell_b,
                    &raw.geom,
                    &quad,
                    raw.poly_area,
                    raw.area_scale,
                    &mut pending,
                ) else {
                    continue;
                };
                let mut template = empty_template;
                template.phase = true;
                template.cell = raw.cell;
                template.slot = slot_index;
                template.u = raw.u;
                template.v = raw.v;
                template.base = raw.base;
                template.origin = raw.origin;
                template.inv_x = raw.inv_x;
                template.inv_y = raw.inv_y;
                template.scale = raw.scale;
                template.geom = raw.geom;
                template.poly_area = raw.poly_area;
                template.area_scale = raw.area_scale;
                shapes.push((raw.poly, template));
            }
        }
        let t_phase = std::time::Instant::now();
        let t_build = std::time::Instant::now();
        let threads = crate::pool::thread_count().min(height.max(1));
        let row_chunk = height.div_ceil(threads.max(1)).max(1);
        let band_count = height.div_ceil(row_chunk);
        let bands = crate::pool::parallel_map(band_count, |band| {
            let row_min = band * row_chunk;
            let row_max = (row_min + row_chunk).min(height);
            let mut local: Vec<Vec<FillSeg>> = vec![Vec::new(); row_max - row_min];
            for (poly, template) in &shapes {
                fill_eroded_polygon(poly, *template, width, row_min, row_max, &mut local);
            }
            local
        });
        let t_raster = std::time::Instant::now();
        let mut rows = empty_rows;
        for (band, local) in bands.into_iter().enumerate() {
            let row_min = band * row_chunk;
            for (offset, mut segments) in local.into_iter().enumerate() {
                rows[row_min + offset].append(&mut segments);
            }
        }
        for row in &mut rows {
            row.sort_unstable_by_key(|segment| segment.start);
        }
        if std::env::var_os("TESEO_FILL_STATS").is_some() {
            eprintln!("fills solid {:.2} phase {:.2} build {:.2} raster {:.2} total {:.2} shapes {} pending {}",
                (t_solid - t_all).as_secs_f64() * 1000.0,
                (t_phase - t_solid).as_secs_f64() * 1000.0,
                (t_build - t_phase).as_secs_f64() * 1000.0,
                (t_raster - t_build).as_secs_f64() * 1000.0,
                t_raster.elapsed().as_secs_f64() * 1000.0,
                shapes.len(),
                pending.len());
        }
        rows
    }
}

impl Nest {
    /// Color de un píxel de un tramo de fase, sin recorrer la cadena.
    #[inline]
    pub(super) fn fill_segment_pixel(
        &self,
        seg: &FillSeg,
        col: usize,
        row: usize,
        scratch: &mut Scratch,
    ) -> [u8; 3] {
        let Some(cell) = self.cells.get(seg.cell as usize) else {
            return [0; 3];
        };
        let x = seg.base.0 + col as f64 * seg.u.0 + row as f64 * seg.v.0;
        let y = seg.base.1 + col as f64 * seg.u.1 + row as f64 * seg.v.1;
        let table = cell.phases[seg.slot as usize].get_or_init(|| {
            let quad = Quad {
                p: (x, y),
                u: seg.u,
                v: seg.v,
            };
            self.build_phase_table(
                seg.cell,
                &seg.geom,
                cell,
                &quad,
                seg.poly_area,
                seg.area_scale,
                scratch,
            )
        });
        let n = table.n;
        let u = (x - seg.origin.0) * seg.inv_x;
        let v = (y - seg.origin.1) * seg.inv_y;
        let fu = (u - u.floor()) * n as f64;
        let fv = (v - v.floor()) * n as f64;
        let i0 = (fu as usize).min(n - 1);
        let j0 = (fv as usize).min(n - 1);
        let i1 = if i0 + 1 == n { 0 } else { i0 + 1 };
        let j1 = if j0 + 1 == n { 0 } else { j0 + 1 };
        let au = (fu - i0 as f64) as f32;
        let av = (fv - j0 as f64) as f32;
        let w00 = (1.0 - au) * (1.0 - av);
        let w10 = au * (1.0 - av);
        let w01 = (1.0 - au) * av;
        let w11 = au * av;
        let p00 = table.values[j0 * n + i0];
        let p10 = table.values[j0 * n + i1];
        let p01 = table.values[j1 * n + i0];
        let p11 = table.values[j1 * n + i1];
        [
            super::to_byte(
                f64::from(w00 * p00[0] + w10 * p10[0] + w01 * p01[0] + w11 * p11[0])
                    * seg.scale,
            ),
            super::to_byte(
                f64::from(w00 * p00[1] + w10 * p10[1] + w01 * p01[1] + w11 * p11[1])
                    * seg.scale,
            ),
            super::to_byte(
                f64::from(w00 * p00[2] + w10 * p10[2] + w01 * p01[2] + w11 * p11[2])
                    * seg.scale,
            ),
        ]
    }
}
