//! Integración exacta por el borde (teorema de Green) sobre las celdas de un
//! mosaico anidado.
//!
//! En una celda plana el color es constante sobre cada casilla de su rejilla.
//! Su primitiva por filas `F(x, y) = ∫ f(t, y) dt` es lineal a trozos en `x`,
//! así que la integral sobre un polígono convexo es la integral de línea de
//! `F dy` por su contorno. Cada lado se parte en los cortes de la rejilla que
//! cruza y cada tramo se integra de forma exacta.

use super::area::Accum;
use super::phase::{self, PhaseSet};
use super::{Cell, ChildRef, Nest, Slot, StackEntry, TilingGeom};
use crate::geom::Matrix;

const AREA_EPS: f64 = 1e-14;
/// Una parte con hijo que ocupa menos de esta fracción del píxel, o más que
/// su complemento, toma el valor de la tabla de fase del píxel entero: el
/// error es de esa fracción del contraste. Las partes intermedias se integran.
const EDGE_TABLE_FRACTION: f64 = 0.1;

const TABLE_RATE: usize = 256;
const TABLE_PERIODS: f64 = 2.5;

const MAX_POINTS: usize = 12;
const MAX_BREAKS: usize = 64;

/// Memoria de trabajo reutilizada por hilo para no inicializar pilas en cada
/// lado de cada celda.
pub(super) struct Scratch {
    tx: [f64; MAX_BREAKS],
    ty: [f64; MAX_BREAKS],
    pa: [(f64, f64); MAX_POINTS],
    pb: [(f64, f64); MAX_POINTS],
    pc: [(f64, f64); MAX_POINTS],
    pub(super) approx: bool,
    /// Dibujo por subdivisión en bloques (`block.rs`).
    pub(super) subdivide: bool,
}

impl Default for Scratch {
    fn default() -> Self {
        Self {
            tx: [0.0; MAX_BREAKS],
            ty: [0.0; MAX_BREAKS],
            pa: [(0.0, 0.0); MAX_POINTS],
            pb: [(0.0, 0.0); MAX_POINTS],
            pc: [(0.0, 0.0); MAX_POINTS],
            approx: false,
            subdivide: false,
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
        phases: Option<&PhaseSet>,
        scratch: &mut Scratch,
    ) -> [u8; 3] {
        let q = Quad::from_points(quad);
        let acc = self.fast_chain(
            start.cell,
            &start.geom,
            &q,
            quad_area,
            start.area,
            phases,
            scratch,
        );
        let scale = start.area;
        [
            super::to_byte(acc.color[0] * scale),
            super::to_byte(acc.color[1] * scale),
            super::to_byte(acc.color[2] * scale),
        ]
    }

    /// Integral de un cuadrilátero por la vía general, para las tablas de fase.
    pub(super) fn integrate_quad_area(
        &self,
        cell_id: u32,
        geom: &TilingGeom,
        quad: [(f64, f64); 4],
        poly_area: f64,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let poly = GPoly::from_quad(quad);
        self.integrate_tiling_area(cell_id, geom, &poly, poly_area, area_scale, scratch)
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
        phases: Option<&PhaseSet>,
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
            if let Some(entry) = phases.and_then(|set| set.find(cell_id, &geom, quad.u, quad.v)) {
                let origin = (cell.xs[0], cell.ys[0]);
                let inv_step = (geom.inv_x_step, geom.inv_y_step);
                acc = phase::lookup(&entry.table, origin, inv_step, quad.p, poly_area);
                break;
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
            let inside = lmin_x >= cell.xs[ix]
                && lmax_x <= cell.xs[ix + 1]
                && lmin_y >= cell.ys[iy]
                && lmax_y <= cell.ys[iy + 1];
            let slot = if inside {
                Some(cell.slots[iy * nx + ix])
            } else {
                let ix1 = cell.x_index_inside(lmax_x);
                let iy1 = cell.y_index_inside(lmax_y);
                uniform_slot(cell, ix..=ix1, iy..=iy1)
            };
            let Some(slot) = slot else {
                let poly = local.to_gpoly();
                if scratch.approx
                    && let Some(set) = phases.filter(|set| !set.is_empty())
                    && let Some(value) = self.edge_with_tables(
                        cell,
                        &local,
                        &poly,
                        poly_area,
                        set,
                        [lmin_x, lmin_y, lmax_x, lmax_y],
                        [
                            ix,
                            iy,
                            cell.x_index_inside(lmax_x),
                            cell.y_index_inside(lmax_y),
                        ],
                        area_scale,
                        scratch,
                    )
                {
                    acc = value;
                    break;
                }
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
            };
            match slot {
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

    /// Píxel que cruza cortes de la rejilla: las partes lisas se integran
    /// exactas y cada parte con hijo toma el valor de la tabla de fase del
    /// píxel entero, ponderado por la fracción de área que le toca.
    #[allow(clippy::too_many_arguments)]
    fn edge_with_tables(
        &self,
        cell: &Cell,
        local: &Quad,
        poly: &GPoly,
        poly_area: f64,
        set: &PhaseSet,
        bounds: [f64; 4],
        index: [usize; 4],
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Option<Accum> {
        let nx = cell.xs.len() - 1;
        if cell.rects.len() > 64 {
            return None;
        }
        let [min_x, min_y, max_x, max_y] = bounds;
        let mut mask = 0u64;
        for iy in index[1]..=index[3] {
            for ix in index[0]..=index[2] {
                let id = cell.slot_rect[iy * nx + ix];
                if id != u16::MAX {
                    mask |= 1u64 << id;
                }
            }
        }
        let mut out = Accum::default();
        while mask != 0 {
            let rect = &cell.rects[mask.trailing_zeros() as usize];
            mask &= mask - 1;
            if rect.x0 >= max_x || rect.x1 <= min_x || rect.y0 >= max_y || rect.y1 <= min_y {
                continue;
            }
            let Scratch { pa, pb, .. } = scratch;
            let pts = clip_rect_bufs(
                poly, min_x, min_y, max_x, max_y, rect.x0, rect.y0, rect.x1, rect.y1, pa, pb,
            );
            let area = polygon_area(pts);
            if area <= AREA_EPS {
                continue;
            }
            match rect.slot {
                Slot::Empty => {}
                Slot::Solid(color) => out.add(Accum::solid(color, area)),
                Slot::Child(child_index) => {
                    let child = cell.children.get(child_index as usize)?;
                    let fraction = area / poly_area;
                    if fraction > EDGE_TABLE_FRACTION && fraction < 1.0 - EDGE_TABLE_FRACTION {
                        self.integrate_one_rect(
                            cell, poly, poly_area, min_x, min_y, max_x, max_y, rect, area_scale,
                            scratch, &mut out,
                        );
                        continue;
                    }
                    let weight = area / poly_area * child.det_abs;
                    let target = self.cells.get(child.cell as usize)?;
                    let origin = (target.xs[0], target.ys[0]);
                    let value = child_table_value(child, local, poly_area, set, origin)?;
                    out.add(value.scaled(weight));
                }
                Slot::Stack(_) => return None,
            }
        }
        Some(out)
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
        let ix1 = cell.x_index(max_x)?;
        let iy1 = cell.y_index(max_y)?;
        if let Some(slot) = uniform_slot(cell, ix0..=ix1, iy0..=iy1) {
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

/// Valor de la tabla de fase de un hijo para el píxel entero.
fn child_table_value(
    child: &super::ChildRef,
    local: &Quad,
    poly_area: f64,
    set: &PhaseSet,
    origin: (f64, f64),
) -> Option<Accum> {
    let inv = &child.inv;
    let (px, py) = local.p;
    let p = (
        inv.a * px + inv.c * py + inv.e,
        inv.b * px + inv.d * py + inv.f,
    );
    let map = |v: (f64, f64)| (inv.a * v.0 + inv.c * v.1, inv.b * v.0 + inv.d * v.1);
    let (u, v) = (map(local.u), map(local.v));
    let entry = set.find(child.cell, &child.geom, u, v)?;
    Some(phase::lookup(
        &entry.table,
        origin,
        (child.geom.inv_x_step, child.geom.inv_y_step),
        p,
        poly_area * child.inv_det_abs,
    ))
}

/// Casillas a recorrer como mucho para ver si un píxel que cruza cortes de la
/// rejilla cae en casillas iguales.
const MAX_UNIFORM_SLOTS: usize = 16;

/// Contenido común de las casillas del rango, si todas son iguales. Los cortes
/// entre casillas iguales no separan nada: el mismo hijo con la misma matriz
/// sigue sin costura de una a otra, así que el píxel se integra como si
/// estuviera dentro de una sola.
fn uniform_slot(
    cell: &Cell,
    xs: std::ops::RangeInclusive<usize>,
    ys: std::ops::RangeInclusive<usize>,
) -> Option<Slot> {
    let nx = cell.xs.len() - 1;
    if xs.clone().count() * ys.clone().count() > MAX_UNIFORM_SLOTS {
        return None;
    }
    let first = cell.slots[ys.start() * nx + xs.start()];
    for iy in ys {
        for ix in xs.clone() {
            if cell.slots[iy * nx + ix] != first {
                return None;
            }
        }
    }
    Some(first)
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
        // La columna, el periodo y la posición de cada muestra no dependen de
        // la fila: se calculan una vez y no en cada una.
        let columns: Vec<(f64, f64, f64, usize)> = (0..stride)
            .map(|kk| {
                let x = x0 + kk as f64 * h;
                let u = x - x0;
                let k = (u * inv_step_x).floor();
                let r = u - k * step_x;
                let ix = cell.x_index(x0 + r).unwrap_or(nx - 1);
                let b = k * (r + 0.5 * step_x * (k - 1.0));
                (k, b, r, ix)
            })
            .collect();
        big.reserve(ny * stride);
        for iy in 0..ny {
            for &(a, b, r, ix) in &columns {
                let index = iy * nx + ix;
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
