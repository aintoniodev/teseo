//! Integración exacta por área de las casillas de un mosaico anidado.
//!
//! El píxel se transforma en un cuadrilátero convexo en las coordenadas de
//! cada celda y se recorta contra la cuadrícula y los mosaicos hijos. Nada se
//! muestrea con puntos fijos: cada casilla aporta el área de su intersección
//! por su color, o por el color medio del hijo cuando su celda entera cae
//! dentro del píxel.

use super::{ChildRef, Nest, Slot, StackEntry, TilingGeom};

const MAX_VERTICES: usize = 16;
const AREA_EPS: f64 = 1e-14;

/// Polígono convexo en coordenadas locales o de patrón.
#[derive(Clone, Copy)]
pub(super) struct Poly {
    pub pts: [(f64, f64); MAX_VERTICES],
    pub len: usize,
}

impl Poly {
    #[inline(always)]
    pub(super) fn transform(&self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        let mut out = *self;
        for (slot, &(x, y)) in out.pts.iter_mut().zip(self.pts.iter()).take(self.len) {
            *slot = (a * x + c * y + e, b * x + d * y + f);
        }
        out
    }

    #[inline(always)]
    pub(super) fn translate(&self, dx: f64, dy: f64) -> Self {
        let mut out = *self;
        if dx != 0.0 || dy != 0.0 {
            for (slot, &(x, y)) in out.pts.iter_mut().zip(self.pts.iter()).take(self.len) {
                *slot = (x - dx, y - dy);
            }
        }
        out
    }

    #[inline(always)]
    pub(super) fn bbox(&self) -> (f64, f64, f64, f64) {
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

    pub(super) fn area(&self) -> f64 {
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

/// Integral de color (ponderada por área) y área cubierta.
#[derive(Clone, Copy, Default)]
pub(super) struct Accum {
    pub color: [f64; 3],
    pub area: f64,
}

impl Accum {
    pub(super) fn scaled(self, factor: f64) -> Self {
        Self {
            color: [
                self.color[0] * factor,
                self.color[1] * factor,
                self.color[2] * factor,
            ],
            area: self.area * factor,
        }
    }

    pub(super) fn add(&mut self, other: Self) {
        self.color[0] += other.color[0];
        self.color[1] += other.color[1];
        self.color[2] += other.color[2];
        self.area += other.area;
    }

    pub(super) fn solid(color: [f32; 3], area: f64) -> Self {
        Self {
            color: [
                f64::from(color[0]) * area,
                f64::from(color[1]) * area,
                f64::from(color[2]) * area,
            ],
            area,
        }
    }
}

/// Recorta `poly` a `x >= bound` o `x <= bound`.
pub(super) fn clip_x(poly: &Poly, bound: f64, greater: bool) -> Poly {
    clip_half(poly, true, bound, greater)
}

/// Recorta `poly` a `y >= bound` o `y <= bound`.
pub(super) fn clip_y(poly: &Poly, bound: f64, greater: bool) -> Poly {
    clip_half(poly, false, bound, greater)
}

fn clip_half(poly: &Poly, x_axis: bool, bound: f64, greater: bool) -> Poly {
    let mut out = Poly {
        pts: [(0.0, 0.0); MAX_VERTICES],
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
            if out.len < MAX_VERTICES {
                out.pts[out.len] = point;
                out.len += 1;
            }
        }
        if cur_in && out.len < MAX_VERTICES {
            out.pts[out.len] = cur;
            out.len += 1;
        }
        prev = cur;
        prev_in = cur_in;
    }
    out
}

#[inline(always)]
pub(super) fn clip_rect(poly: &Poly, x0: f64, y0: f64, x1: f64, y1: f64) -> Poly {
    let a = clip_x(poly, x0, true);
    let b = clip_x(&a, x1, false);
    let c = clip_y(&b, y0, true);
    clip_y(&c, y1, false)
}

/// Índices de las casillas de la cuadrícula que tocan la caja `[lo, hi]`.
pub(super) fn grid_range(cuts: &[f64], lo: f64, hi: f64) -> Option<(usize, usize)> {
    let n = cuts.len().checked_sub(1)?;
    if n == 0 {
        return None;
    }
    let first = cuts
        .partition_point(|&c| c <= lo)
        .saturating_sub(1)
        .min(n - 1);
    let last = cuts
        .partition_point(|&c| c < hi)
        .saturating_sub(1)
        .min(n - 1);
    if first > last {
        None
    } else {
        Some((first, last))
    }
}

impl Nest {
    /// Color medio del píxel integrando exactamente las casillas.
    pub(super) fn pixel_area(&self, start: &super::Start, col: u32, row: u32) -> [u8; 3] {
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
        let mut poly = Poly {
            pts: [(0.0, 0.0); MAX_VERTICES],
            len: 4,
        };
        poly.pts[..4].copy_from_slice(&device);
        let acc = self.integrate_tiling(start.cell, &start.geom, &poly, start.area);
        let scale = start.area;
        let color = [
            acc.color[0] * scale,
            acc.color[1] * scale,
            acc.color[2] * scale,
        ];
        [
            super::to_byte(color[0]),
            super::to_byte(color[1]),
            super::to_byte(color[2]),
        ]
    }

    /// Integra un mosaico completo sobre `poly`, en coordenadas de su patrón.
    pub(super) fn integrate_tiling(
        &self,
        cell_id: u32,
        geom: &TilingGeom,
        poly: &Poly,
        area_scale: f64,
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
        let (min_x, min_y, max_x, max_y) = poly.bbox();
        let bbox = geom.bbox;
        let (tx0, tx1) = tile_range(min_x, max_x, bbox.x0(), bbox.x1(), geom.x_step);
        let (ty0, ty1) = tile_range(min_y, max_y, bbox.y0(), bbox.y1(), geom.y_step);
        let mut out = Accum::default();
        for ty in ty0..=ty1 {
            let oy = if ty == 0 {
                0.0
            } else {
                ty as f64 * geom.y_step
            };
            for tx in tx0..=tx1 {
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
                out.add(self.integrate_cell(cell_id, &local, area_scale));
            }
        }
        out
    }

    /// Integra una celda compilada sobre `poly`, en sus coordenadas locales.
    pub(super) fn integrate_cell(&self, cell_id: u32, poly: &Poly, area_scale: f64) -> Accum {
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
        if cell.opaque && (q_area - cell.area).abs() <= 1e-9 * cell.area.max(1.0) {
            return Accum::solid(cell.mean, cell.area);
        }
        let (min_x, min_y, max_x, max_y) = q.bbox();
        let Some((ix0, ix1)) = grid_range(&cell.xs, min_x, max_x) else {
            return Accum::default();
        };
        let Some((iy0, iy1)) = grid_range(&cell.ys, min_y, max_y) else {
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
        if single {
            let slot = cell.slots[iy0 * nx + ix0];
            self.integrate_slot(cell_id, cell, slot, &q, q_area, area_scale, &mut out);
            return out;
        }
        for iy in iy0..=iy1 {
            for ix in ix0..=ix1 {
                let piece = clip_rect(
                    &q,
                    cell.xs[ix],
                    cell.ys[iy],
                    cell.xs[ix + 1],
                    cell.ys[iy + 1],
                );
                let area = piece.area();
                if area <= AREA_EPS {
                    continue;
                }
                let slot = cell.slots[iy * nx + ix];
                self.integrate_slot(cell_id, cell, slot, &piece, area, area_scale, &mut out);
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn integrate_slot(
        &self,
        _cell_id: u32,
        cell: &super::Cell,
        slot: Slot,
        poly: &Poly,
        area: f64,
        area_scale: f64,
        out: &mut Accum,
    ) {
        match slot {
            Slot::Empty => {}
            Slot::Solid(color) => out.add(Accum::solid(color, area)),
            Slot::Child(index) => {
                if let Some(child) = cell.children.get(index as usize) {
                    out.add(self.integrate_child(child, poly, area_scale));
                }
            }
            Slot::Stack(index) => {
                let entries = cell.stacks[index as usize].as_slice();
                self.integrate_stack(cell, entries, poly, area, area_scale, out);
            }
        }
    }

    fn integrate_child(&self, child: &ChildRef, poly: &Poly, area_scale: f64) -> Accum {
        let inv = &child.inv;
        let mapped = poly.transform(inv.a, inv.b, inv.c, inv.d, inv.e, inv.f);
        let child_scale = area_scale * child.det_abs;
        let acc = self.integrate_tiling(child.cell, &child.geom, &mapped, child_scale);
        acc.scaled(child.det_abs)
    }

    fn integrate_stack(
        &self,
        cell: &super::Cell,
        entries: &[StackEntry],
        poly: &Poly,
        area: f64,
        area_scale: f64,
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
                    let acc = self.integrate_child(child, poly, area_scale);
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

/// Rango de índices de baldosa que cortan `[min_x, max_x]`.
pub(super) fn tile_range(min_x: f64, max_x: f64, b0: f64, b1: f64, step: f64) -> (i64, i64) {
    let lo = ((min_x - b1) / step).floor() as i64;
    let hi = ((max_x - b0) / step).ceil() as i64;
    (lo, hi.max(lo))
}
