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
    bx: [u8; MAX_BREAKS],
    by: [u8; MAX_BREAKS],
}

impl Default for Scratch {
    fn default() -> Self {
        Self {
            tx: [0.0; MAX_BREAKS],
            ty: [0.0; MAX_BREAKS],
            bx: [0; MAX_BREAKS],
            by: [0; MAX_BREAKS],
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
fn clip_rect(poly: &GPoly, x0: f64, y0: f64, x1: f64, y1: f64) -> GPoly {
    let a = clip_half(poly, true, x0, true);
    if a.len == 0 {
        return a;
    }
    let b = clip_half(&a, true, x1, false);
    if b.len == 0 {
        return b;
    }
    let c = clip_half(&b, false, y0, true);
    if c.len == 0 {
        return c;
    }
    clip_half(&c, false, y1, false)
}

impl Nest {
    /// Color medio del píxel integrando exactamente las celdas.
    pub(super) fn pixel_area_green(
        &self,
        start: &super::Start,
        col: u32,
        row: u32,
        scratch: &mut Scratch,
    ) -> [u8; 3] {
        let x0 = f64::from(col);
        let y0 = f64::from(row);
        let mut device = [(0.0, 0.0); 4];
        for (slot, (x, y)) in device.iter_mut().zip([
            (x0, y0),
            (x0 + 1.0, y0),
            (x0 + 1.0, y0 + 1.0),
            (x0, y0 + 1.0),
        ]) {
            *slot = start.map.apply(x, y);
        }
        let poly = GPoly::from_quad(device);
        let acc = self.integrate_tiling_green(start.cell, &start.geom, &poly, start.area, scratch);
        let scale = start.area;
        [
            super::to_byte(acc.color[0] * scale),
            super::to_byte(acc.color[1] * scale),
            super::to_byte(acc.color[2] * scale),
        ]
    }

    pub(super) fn integrate_tiling_green(
        &self,
        cell_id: u32,
        geom: &TilingGeom,
        poly: &GPoly,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let Some(cell) = self.cells.get(cell_id as usize) else {
            return Accum::default();
        };
        let poly_area = poly.area();
        if poly_area <= AREA_EPS {
            return Accum::default();
        }
        if cell.opaque && cell.area * area_scale <= self.mean_area {
            let fraction = geom.coverage_fraction();
            let mut acc = Accum::solid(cell.mean, poly_area * fraction);
            acc.area = poly_area * fraction;
            return acc;
        }
        if cell.flat_ok
            && geom.x_step == geom.bbox.width()
            && geom.y_step == geom.bbox.height()
            && self.flat_ready(cell, area_scale)
            && let Some(acc) = integrate_flat_periodic(cell, poly, scratch)
        {
            return acc;
        }
        let (min_x, min_y, max_x, max_y) = poly.bbox();
        let bbox = geom.bbox;
        let x_lo = ((min_x - bbox.x1()) / geom.x_step).ceil() as i64;
        let x_hi = ((max_x - bbox.x0()) / geom.x_step).floor() as i64;
        let y_lo = ((min_y - bbox.y1()) / geom.y_step).ceil() as i64;
        let y_hi = ((max_y - bbox.y0()) / geom.y_step).floor() as i64;
        if x_lo > x_hi || y_lo > y_hi {
            return Accum::default();
        }
        if x_lo == x_hi && y_lo == y_hi {
            let ox = if x_lo == 0 {
                0.0
            } else {
                x_lo as f64 * geom.x_step
            };
            let oy = if y_lo == 0 {
                0.0
            } else {
                y_lo as f64 * geom.y_step
            };
            let local = poly.translate(ox, oy);
            return self.integrate_cell_green(cell_id, &local, area_scale, scratch);
        }
        let mut out = Accum::default();
        for ty in y_lo..=y_hi {
            let oy = if ty == 0 {
                0.0
            } else {
                ty as f64 * geom.y_step
            };
            for tx in x_lo..=x_hi {
                let ox = if tx == 0 {
                    0.0
                } else {
                    tx as f64 * geom.x_step
                };
                let clipped = clip_rect(
                    poly,
                    bbox.x0() + ox,
                    bbox.y0() + oy,
                    bbox.x1() + ox,
                    bbox.y1() + oy,
                );
                if clipped.area() <= AREA_EPS {
                    continue;
                }
                let local = clipped.translate(ox, oy);
                out.add(self.integrate_cell_green(cell_id, &local, area_scale, scratch));
            }
        }
        out
    }

    fn integrate_cell_green(
        &self,
        cell_id: u32,
        poly: &GPoly,
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let Some(cell) = self.cells.get(cell_id as usize) else {
            return Accum::default();
        };
        let bx0 = cell.xs[0];
        let bx1 = cell.xs[cell.xs.len() - 1];
        let by0 = cell.ys[0];
        let by1 = cell.ys[cell.ys.len() - 1];
        let q = clip_rect(poly, bx0, by0, bx1, by1);
        let q_area = q.area();
        if q_area <= AREA_EPS {
            return Accum::default();
        }
        if cell.opaque && cell.area * area_scale <= self.mean_area {
            return Accum::solid(cell.mean, q_area);
        }
        if self.flat_ready(cell, area_scale)
            && let Some(acc) = integrate_flat(cell, &q, q_area, scratch)
        {
            return acc;
        }
        let (min_x, min_y, max_x, max_y) = q.bbox();
        let Some(ix0) = cell.x_index(min_x) else {
            return Accum::default();
        };
        let Some(ix1) = cell.x_index(max_x) else {
            return Accum::default();
        };
        let Some(iy0) = cell.y_index(min_y) else {
            return Accum::default();
        };
        let Some(iy1) = cell.y_index(max_y) else {
            return Accum::default();
        };
        let nx = cell.xs.len() - 1;
        let mut out = Accum::default();
        let single = ix0 == ix1
            && iy0 == iy1
            && min_x >= cell.xs[ix0]
            && max_x <= cell.xs[ix0 + 1]
            && min_y >= cell.ys[iy0]
            && max_y <= cell.ys[iy0 + 1];
        let uniform = if single {
            Some(cell.slots[iy0 * nx + ix0])
        } else {
            let first = cell.slots[iy0 * nx + ix0];
            let mut same = true;
            'check: for iy in iy0..=iy1 {
                for ix in ix0..=ix1 {
                    if cell.slots[iy * nx + ix] != first {
                        same = false;
                        break 'check;
                    }
                }
            }
            if same { Some(first) } else { None }
        };
        if let Some(slot) = uniform {
            self.integrate_slot_green(cell, slot, &q, q_area, area_scale, scratch, &mut out);
            return out;
        }
        for rect in &cell.rects {
            if rect.x0 >= max_x || rect.x1 <= min_x || rect.y0 >= max_y || rect.y1 <= min_y {
                continue;
            }
            let piece = clip_rect(&q, rect.x0, rect.y0, rect.x1, rect.y1);
            let area = piece.area();
            if area <= AREA_EPS {
                continue;
            }
            self.integrate_slot_green(cell, rect.slot, &piece, area, area_scale, scratch, &mut out);
        }
        out
    }

    #[inline(always)]
    fn flat_ready(&self, cell: &Cell, area_scale: f64) -> bool {
        cell.opaque
            && cell.flat_ok
            && cell.children.iter().all(|child| {
                self.cells.get(child.cell as usize).is_some_and(|cc| {
                    cc.opaque && cc.area * area_scale * child.det_abs <= self.mean_area
                })
            })
    }

    #[allow(clippy::too_many_arguments)]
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
                    out.add(self.integrate_child_green(child, poly, area_scale, scratch));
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
        area_scale: f64,
        scratch: &mut Scratch,
    ) -> Accum {
        let inv = &child.inv;
        let mapped = poly.transform(inv.a, inv.b, inv.c, inv.d, inv.e, inv.f);
        let child_scale = area_scale * child.det_abs;
        let acc =
            self.integrate_tiling_green(child.cell, &child.geom, &mapped, child_scale, scratch);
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
                    let acc = self.integrate_child_green(child, poly, area_scale, scratch);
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
            out[0] += dt * (prefix[0] + f64::from(color[0]) * local_x);
            out[1] += dt * (prefix[1] + f64::from(color[1]) * local_x);
            out[2] += dt * (prefix[2] + f64::from(color[2]) * local_x);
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
fn integrate_flat_periodic(cell: &Cell, poly: &GPoly, scratch: &mut Scratch) -> Option<Accum> {
    if poly.len < 3 {
        return Some(Accum::default());
    }
    let mut signed = 0.0;
    let mut color = [0.0f64; 3];
    for index in 0..poly.len {
        let a = poly.pts[index];
        let b = poly.pts[(index + 1) % poly.len];
        signed += a.0 * b.1 - b.0 * a.1;
        let value = edge_flat_periodic(cell, a, b, scratch)?;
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
        area: poly.area(),
    })
}

fn edge_flat_periodic(
    cell: &Cell,
    a: (f64, f64),
    b: (f64, f64),
    scratch: &mut Scratch,
) -> Option<[f64; 3]> {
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
    let cuts_x = &xs[1..];
    let cuts_y = &ys[1..];
    let mut nx_cross = 0usize;
    let mut ny_cross = 0usize;
    if !collect_periodic(
        cuts_x,
        x0,
        step_x,
        a.0,
        b.0,
        &mut scratch.tx,
        &mut scratch.bx,
        &mut nx_cross,
    ) {
        return None;
    }
    if !collect_periodic(
        cuts_y,
        y0,
        step_y,
        a.1,
        b.1,
        &mut scratch.ty,
        &mut scratch.by,
        &mut ny_cross,
    ) {
        return None;
    }
    let mut ix_cross = 0usize;
    let mut iy_cross = 0usize;
    let mut t0 = 0.0f64;
    let first_x = if nx_cross > 0 { scratch.tx[0] } else { 2.0 };
    let first_y = if ny_cross > 0 { scratch.ty[0] } else { 2.0 };
    let first_end = first_x.min(first_y).min(1.0);
    let tm = 0.5 * first_end;
    let xm = a.0 + dx * tm;
    let ym = a.1 + dy * tm;
    let mut kx = ((xm - x0) / step_x).floor();
    let local_x = xm - kx * step_x;
    let local_y = ym - ((ym - y0) / step_y).floor() * step_y;
    let mut ix = cell.x_index(local_x)?;
    let mut iy = cell.y_index(local_y)?;
    let step_dir_x: isize = if dx > 0.0 { 1 } else { -1 };
    let step_dir_y: isize = if dy > 0.0 { 1 } else { -1 };
    let kx_dir = step_dir_x as f64;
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
            let idx = iy * nx + ix;
            let color = cell.flat_colors[idx];
            let prefix = cell.flat_prefix[idx];
            let total = cell.flat_row_total[iy];
            let xa = a.0 + dx * t0;
            let xb = a.0 + dx * t1;
            let lx = 0.5 * (xa + xb) - kx * step_x - xs[ix];
            let dt = (t1 - t0) * dy;
            out[0] += dt * (kx * total[0] + prefix[0] + f64::from(color[0]) * lx);
            out[1] += dt * (kx * total[1] + prefix[1] + f64::from(color[1]) * lx);
            out[2] += dt * (kx * total[2] + prefix[2] + f64::from(color[2]) * lx);
        }
        t0 = t1;
        if t0 >= 1.0 {
            break;
        }
        if next_x <= next_y {
            let boundary = scratch.bx[ix_cross] != 0;
            ix_cross += 1;
            if boundary {
                kx += kx_dir;
                ix = if step_dir_x > 0 { 0 } else { nx - 1 };
            } else {
                ix = (ix as isize + step_dir_x) as usize;
            }
            if next_y == next_x {
                let boundary = scratch.by[iy_cross] != 0;
                iy_cross += 1;
                if boundary {
                    iy = if step_dir_y > 0 { 0 } else { ny - 1 };
                } else {
                    iy = (iy as isize + step_dir_y) as usize;
                }
            }
        } else {
            let boundary = scratch.by[iy_cross] != 0;
            iy_cross += 1;
            if boundary {
                iy = if step_dir_y > 0 { 0 } else { ny - 1 };
            } else {
                iy = (iy as isize + step_dir_y) as usize;
            }
        }
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn collect_periodic(
    cuts: &[f64],
    x0: f64,
    step: f64,
    a: f64,
    b: f64,
    out_t: &mut [f64; MAX_BREAKS],
    out_boundary: &mut [u8; MAX_BREAKS],
    count: &mut usize,
) -> bool {
    let d = b - a;
    if d == 0.0 {
        *count = 0;
        return true;
    }
    let lo = a.min(b);
    let hi = a.max(b);
    let eps = 1e-9 * step.max(1.0);
    let first_k = ((lo - x0) / step).floor() as i64 - 1;
    let mut total = 0usize;
    if d > 0.0 {
        'forward: for offset in 0..16i64 {
            let k = first_k + offset;
            let base = x0 + k as f64 * step;
            for &cut in cuts {
                let pos = base + (cut - x0);
                if pos <= lo {
                    continue;
                }
                if pos >= hi {
                    break 'forward;
                }
                if total >= MAX_BREAKS {
                    return false;
                }
                out_t[total] = (pos - a) / d;
                out_boundary[total] = u8::from(step - (cut - x0) <= eps);
                total += 1;
            }
        }
    } else {
        let last_k = ((hi - x0) / step).ceil() as i64 + 1;
        'backward: for offset in 0..16i64 {
            let k = last_k - offset;
            let base = x0 + k as f64 * step;
            for &cut in cuts.iter().rev() {
                let pos = base + (cut - x0);
                if pos >= hi {
                    continue;
                }
                if pos <= lo {
                    break 'backward;
                }
                if total >= MAX_BREAKS {
                    return false;
                }
                out_t[total] = (pos - a) / d;
                out_boundary[total] = u8::from(step - (cut - x0) <= eps);
                total += 1;
            }
        }
    }
    *count = total;
    true
}
