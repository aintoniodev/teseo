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

const AREA_EPS: f64 = 1e-14;
const MAX_POINTS: usize = 12;
const MAX_BREAKS: usize = 64;

/// Memoria de trabajo reutilizada por hilo para no inicializar pilas en cada
/// lado de cada celda.
pub(super) struct Scratch {
    tx: [f64; MAX_BREAKS],
    ty: [f64; MAX_BREAKS],
}

impl Default for Scratch {
    fn default() -> Self {
        Self {
            tx: [0.0; MAX_BREAKS],
            ty: [0.0; MAX_BREAKS],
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
        let mut out = *self;
        for (slot, &(x, y)) in out.pts.iter_mut().zip(self.pts.iter()).take(self.len) {
            *slot = (a * x + c * y + e, b * x + d * y + f);
        }
        out
    }

    #[inline(always)]
    fn translate(&self, dx: f64, dy: f64) -> Self {
        let mut out = *self;
        if dx != 0.0 || dy != 0.0 {
            for (slot, &(x, y)) in out.pts.iter_mut().zip(self.pts.iter()).take(self.len) {
                *slot = (x - dx, y - dy);
            }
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

#[inline(always)]
fn clip_half(poly: &GPoly, x_axis: bool, bound: f64, greater: bool) -> GPoly {
    let mut out = GPoly {
        pts: [(0.0, 0.0); MAX_POINTS],
        len: 0,
    };
    if poly.len == 0 {
        return out;
    }
    let coord = |p: (f64, f64)| if x_axis { p.0 } else { p.1 };
    let inside = |p: (f64, f64)| {
        let v = coord(p);
        if greater { v >= bound } else { v <= bound }
    };
    let mut prev = poly.pts[poly.len - 1];
    let mut prev_in = inside(prev);
    for &cur in poly.pts.iter().take(poly.len) {
        let cur_in = inside(cur);
        if cur_in != prev_in {
            let a = coord(prev);
            let b = coord(cur);
            let t = (bound - a) / (b - a);
            let point = if x_axis {
                (bound, prev.1 + t * (cur.1 - prev.1))
            } else {
                (prev.0 + t * (cur.0 - prev.0), bound)
            };
            if out.len < MAX_POINTS {
                out.pts[out.len] = point;
                out.len += 1;
            }
        }
        if cur_in && out.len < MAX_POINTS {
            out.pts[out.len] = cur;
            out.len += 1;
        }
        prev = cur;
        prev_in = cur_in;
    }
    out
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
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
    let mut out = *poly;
    if min_x < x0 {
        out = clip_half(&out, true, x0, true);
        if out.len == 0 {
            return out;
        }
    }
    if max_x > x1 {
        out = clip_half(&out, true, x1, false);
        if out.len == 0 {
            return out;
        }
    }
    if min_y < y0 {
        out = clip_half(&out, false, y0, true);
        if out.len == 0 {
            return out;
        }
    }
    if max_y > y1 {
        out = clip_half(&out, false, y1, false);
    }
    out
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
        let poly = GPoly::from_quad(quad);
        let acc = self.integrate_tiling_area(
            start.cell,
            &start.geom,
            &poly,
            quad_area,
            start.area,
            scratch,
        );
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
            && let Some(acc) = integrate_flat_periodic(cell, poly, poly_area, scratch)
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
        let mut ids = [u16::MAX; 32];
        let mut count = 0usize;
        let mut overflow = false;
        'outer: for iy in iy0..=iy1 {
            for ix in ix0..=ix1 {
                let id = cell.slot_rect[iy * nx + ix];
                if id != u16::MAX && !ids[..count].contains(&id) {
                    if count == ids.len() {
                        overflow = true;
                        break 'outer;
                    }
                    ids[count] = id;
                    count += 1;
                }
            }
        }
        let mut out = Accum::default();
        if overflow {
            for rect in &cell.rects {
                self.integrate_one_rect(
                    cell, poly, poly_area, min_x, min_y, max_x, max_y, rect, area_scale, scratch,
                    &mut out,
                );
            }
        } else {
            for index in 0..count {
                let rect = &cell.rects[ids[index] as usize];
                self.integrate_one_rect(
                    cell, poly, poly_area, min_x, min_y, max_x, max_y, rect, area_scale, scratch,
                    &mut out,
                );
            }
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
        let piece = clip_rect_bounds(
            poly, min_x, min_y, max_x, max_y, rect.x0, rect.y0, rect.x1, rect.y1,
        );
        let area = piece.area();
        if area <= AREA_EPS {
            return;
        }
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

/// Integral exacta de una celda plana periódica (paso igual a su caja) sobre
/// un polígono que puede cruzar varios periodos.
fn integrate_flat_periodic(
    cell: &Cell,
    poly: &GPoly,
    poly_area: f64,
    _scratch: &mut Scratch,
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
        let value = edge_flat_periodic(cell, a, b)?;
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

#[inline(always)]
fn step_x_cell(ix: &mut usize, kx: &mut f64, nx: usize, dx: f64) {
    if dx > 0.0 {
        if *ix + 1 == nx {
            *ix = 0;
            *kx += 1.0;
        } else {
            *ix += 1;
        }
    } else if *ix == 0 {
        *ix = nx - 1;
        *kx -= 1.0;
    } else {
        *ix -= 1;
    }
}

#[inline(always)]
fn step_y_cell(iy: &mut usize, ky: &mut f64, ny: usize, dy: f64) {
    if dy > 0.0 {
        if *iy + 1 == ny {
            *iy = 0;
            *ky += 1.0;
        } else {
            *iy += 1;
        }
    } else if *iy == 0 {
        *iy = ny - 1;
        *ky -= 1.0;
    } else {
        *iy -= 1;
    }
}

#[inline(always)]
fn next_x_time(xs: &[f64], ix: usize, kx: f64, dx: f64, ax: f64, step_x: f64, inv: f64) -> f64 {
    if dx > 0.0 {
        (kx * step_x + xs[ix + 1] - ax) * inv
    } else if dx < 0.0 {
        (kx * step_x + xs[ix] - ax) * inv
    } else {
        f64::INFINITY
    }
}

#[inline(always)]
fn next_y_time(ys: &[f64], iy: usize, ky: f64, dy: f64, ay: f64, step_y: f64, inv: f64) -> f64 {
    if dy > 0.0 {
        (ky * step_y + ys[iy + 1] - ay) * inv
    } else if dy < 0.0 {
        (ky * step_y + ys[iy] - ay) * inv
    } else {
        f64::INFINITY
    }
}

#[allow(clippy::too_many_lines)]
#[inline(always)]
fn edge_flat_periodic(cell: &Cell, a: (f64, f64), b: (f64, f64)) -> Option<[f64; 3]> {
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
    let mut kx = kx0;
    let mut ky = ky0;
    let inv_dx = if dx != 0.0 { 1.0 / dx } else { 0.0 };
    let inv_dy = 1.0 / dy;
    let mut tx = next_x_time(xs, ix, kx, dx, a.0, step_x, inv_dx);
    let mut ty = next_y_time(ys, iy, ky, dy, a.1, step_y, inv_dy);
    while tx <= 0.0 && tx <= ty {
        step_x_cell(&mut ix, &mut kx, nx, dx);
        tx = next_x_time(xs, ix, kx, dx, a.0, step_x, inv_dx);
    }
    while ty <= 0.0 {
        step_y_cell(&mut iy, &mut ky, ny, dy);
        ty = next_y_time(ys, iy, ky, dy, a.1, step_y, inv_dy);
    }
    let mut out = [0.0f64; 3];
    let mut t0 = 0.0f64;
    loop {
        let t_next = if tx < ty { tx } else { ty };
        let t_next = if t_next < 1.0 { t_next } else { 1.0 };
        if t_next > t0 {
            let op = &cell.flat_ops[iy * nx + ix];
            let mid = a.0 + dx * (0.5 * (t0 + t_next));
            let dt = (t_next - t0) * dy;
            out[0] += dt * (op.base[0] + kx * op.slope[0] + op.color[0] * mid);
            out[1] += dt * (op.base[1] + kx * op.slope[1] + op.color[1] * mid);
            out[2] += dt * (op.base[2] + kx * op.slope[2] + op.color[2] * mid);
        }
        t0 = t_next;
        if t0 >= 1.0 {
            break;
        }
        if tx <= ty {
            let crossing = tx;
            step_x_cell(&mut ix, &mut kx, nx, dx);
            tx = next_x_time(xs, ix, kx, dx, a.0, step_x, inv_dx);
            if ty == crossing {
                step_y_cell(&mut iy, &mut ky, ny, dy);
                ty = next_y_time(ys, iy, ky, dy, a.1, step_y, inv_dy);
            }
        } else {
            step_y_cell(&mut iy, &mut ky, ny, dy);
            ty = next_y_time(ys, iy, ky, dy, a.1, step_y, inv_dy);
        }
    }
    Some(out)
}
