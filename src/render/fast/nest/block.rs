//! Dibujo de un bloque de píxeles por subdivisión.
//!
//! Un bloque entero dentro de una casilla lisa se rellena con un solo
//! cálculo; uno entero dentro de una celda con tabla de fase recorre la
//! tabla sin pasar por la cadena de celdas; el resto se parte en cuatro
//! hasta llegar a bloques de `MIN_BLOCK` píxeles, que van píxel a píxel.
//! Así solo los píxeles que cruzan un corte de la cuadrícula pagan la
//! integración completa.

use super::{Cell, ChildRef, Nest, Slot, Start, green, phase, tile_region, uniform_solid};
use crate::geom::Matrix;
use std::ops::Range;

/// Píxeles del bloque desde los que compensa subdividirlo: con menos, el
/// recorrido por casillas cuesta más de lo que ahorra.
pub(super) const SUBDIVIDE_PIXELS: usize = 1 << 17;
/// Lado, en píxeles, por debajo del cual un bloque ya no se parte.
const MIN_BLOCK: usize = 4;
const AREA_EPS: f64 = 1e-14;
/// Hijos como mucho de una celda para usar el camino corto de las hojas.
const MAX_LEAF_CHILDREN: usize = 8;

/// Hijo con su tabla de fase, listo para consultarla desde una hoja.
#[derive(Clone, Copy)]
struct LeafChild<'a> {
    table: &'a [[f32; 3]],
    origin: (f64, f64),
    inv_step: (f64, f64),
    inv: Matrix,
    det_abs: f64,
    inv_det_abs: f64,
}

/// Celda de un bloque pequeño y lo que hace falta para clasificar sus píxeles.
struct Leaf<'a> {
    cell: &'a Cell,
    offset: (f64, f64),
    extent: (f64, f64, f64, f64),
    quad_area: f64,
    children: [Option<LeafChild<'a>>; MAX_LEAF_CHILDREN],
}

impl Leaf<'_> {
    /// Color del píxel si cae entero en una casilla lisa o de un hijo con
    /// tabla; `None` si cruza un corte y necesita la cadena completa.
    #[inline]
    fn pixel(&self, tile: &Start, col: usize, row: usize) -> Option<[u8; 3]> {
        let cell = self.cell;
        let linear = tile.map.linear;
        let dx = col as f64 - tile.map.origin.x;
        let dy = row as f64 - tile.map.origin.y;
        let px = linear.a * dx + linear.c * dy - self.offset.0;
        let py = linear.b * dx + linear.d * dy - self.offset.1;
        let (ex0, ex1, ey0, ey1) = self.extent;
        let (min_x, max_x, min_y, max_y) = (px + ex0, px + ex1, py + ey0, py + ey1);
        let nx = cell.xs.len() - 1;
        let ny = cell.ys.len() - 1;
        if min_x < cell.xs[0] || max_x > cell.xs[nx] || min_y < cell.ys[0] || max_y > cell.ys[ny] {
            return None;
        }
        let ix = cell.x_index_inside(min_x);
        let iy = cell.y_index_inside(min_y);
        if max_x > cell.xs[ix + 1]
            || max_y > cell.ys[iy + 1]
            || min_x < cell.xs[ix]
            || min_y < cell.ys[iy]
        {
            return None;
        }
        let scale = tile.area;
        match cell.slots[iy * nx + ix] {
            Slot::Empty => Some([0; 3]),
            Slot::Solid(color) => {
                let area = self.quad_area;
                Some([0, 1, 2].map(|k| super::to_byte(f64::from(color[k]) * area * scale)))
            }
            Slot::Child(index) => {
                let child = self.children.get(index as usize)?.as_ref()?;
                let inv = &child.inv;
                let p = (
                    inv.a * px + inv.c * py + inv.e,
                    inv.b * px + inv.d * py + inv.f,
                );
                let acc = phase::lookup(
                    child.table,
                    child.origin,
                    child.inv_step,
                    p,
                    self.quad_area * child.inv_det_abs,
                )
                .scaled(child.det_abs);
                Some([0, 1, 2].map(|k| super::to_byte(acc.color[k] * scale)))
            }
            Slot::Stack(_) => None,
        }
    }
}

/// Destino de un bloque: filas de `stride` bytes y su esquina en la baldosa.
struct Sink<'a> {
    out: &'a mut [u8],
    stride: usize,
    x_base: usize,
    y_base: usize,
}

impl Sink<'_> {
    #[inline(always)]
    fn row(&mut self, x0: usize, x1: usize, y: usize) -> &mut [u8] {
        let start = (y - self.y_base) * self.stride + (x0 - self.x_base) * 3;
        &mut self.out[start..start + (x1 - x0) * 3]
    }
}

impl Nest {
    /// Dibuja el bloque `cols × rows` en `out`, fila a fila.
    pub(super) fn draw_tile(
        &self,
        tile: &Start,
        cols: Range<usize>,
        rows: Range<usize>,
        phases: Option<&phase::PhaseSet>,
        scratch: &mut green::Scratch,
        out: &mut [u8],
    ) {
        let mut sink = Sink {
            stride: (cols.end - cols.start) * 3,
            x_base: cols.start,
            y_base: rows.start,
            out,
        };
        if scratch.subdivide {
            self.draw_block(tile, cols, rows, phases, scratch, &mut sink);
            return;
        }
        for row in rows.clone() {
            let line = sink.row(cols.start, cols.end, row);
            for (k, pixel) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                *pixel = self.pixel_at(tile, cols.start + k, row, phases, scratch);
            }
        }
    }

    fn draw_block(
        &self,
        start: &Start,
        cols: Range<usize>,
        rows: Range<usize>,
        phases: Option<&phase::PhaseSet>,
        scratch: &mut green::Scratch,
        sink: &mut Sink,
    ) {
        let width = cols.end - cols.start;
        let height = rows.end - rows.start;
        if width == 0 || height == 0 {
            return;
        }
        let tile = self.tile_start(start, cols.start, rows.start, cols.end, rows.end);
        if width > 1 && self.block_is_solid(&tile, &cols, &rows) {
            let first = self.pixel_at(&tile, cols.start, rows.start, phases, scratch);
            for y in rows.clone() {
                for pixel in sink.row(cols.start, cols.end, y).as_chunks_mut::<3>().0 {
                    *pixel = first;
                }
            }
            return;
        }
        if self.draw_phase_block(&tile, &cols, &rows, phases, sink) {
            return;
        }
        if width <= MIN_BLOCK && height <= MIN_BLOCK {
            self.draw_pixels(&tile, &cols, &rows, phases, scratch, sink);
            return;
        }
        let mid_x = cols.start + width.div_ceil(2);
        let mid_y = rows.start + height.div_ceil(2);
        for r in [rows.start..mid_y, mid_y..rows.end] {
            for c in [cols.start..mid_x, mid_x..cols.end] {
                self.draw_block(&tile, c, r.clone(), phases, scratch, sink);
            }
        }
    }

    /// El bloque entero cae dentro de una única casilla lisa.
    fn block_is_solid(&self, tile: &Start, cols: &Range<usize>, rows: &Range<usize>) -> bool {
        let Some(cell) = self.cells.get(tile.cell as usize) else {
            return false;
        };
        if tile.area <= cell.mean_scale {
            return false;
        }
        let (x0, y0) = (cols.start as f64, rows.start as f64);
        let (x1, y1) = (cols.end as f64, rows.end as f64);
        let mut mapped = [(0.0, 0.0); 4];
        for (slot, (x, y)) in mapped
            .iter_mut()
            .zip([(x0, y0), (x1, y0), (x1, y1), (x0, y1)])
        {
            *slot = tile.map.apply(x, y);
        }
        let Some((_, _, local)) = tile_region(&mapped, &tile.geom) else {
            return false;
        };
        let (min_x, max_x, min_y, max_y) = bounds(&local);
        uniform_solid(cell, min_x, max_x, min_y, max_y).is_some()
    }

    /// Recorre la tabla de fase de la celda de `tile` si le corresponde.
    fn draw_phase_block(
        &self,
        tile: &Start,
        cols: &Range<usize>,
        rows: &Range<usize>,
        phases: Option<&phase::PhaseSet>,
        sink: &mut Sink,
    ) -> bool {
        let Some(set) = phases else {
            return false;
        };
        let Some(cell) = self.cells.get(tile.cell as usize) else {
            return false;
        };
        if !phase_applies(cell, tile) {
            return false;
        }
        let linear = tile.map.linear;
        let quad_area = (linear.a * linear.d - linear.b * linear.c).abs();
        if quad_area <= AREA_EPS {
            return false;
        }
        let u = (linear.a, linear.b);
        let v = (linear.c, linear.d);
        let Some(entry) = set.find(tile.cell, &tile.geom, u, v) else {
            return false;
        };
        let origin = (cell.xs[0], cell.ys[0]);
        let inv_step = (tile.geom.inv_x_step, tile.geom.inv_y_step);
        let (ox, oy) = (tile.map.origin.x, tile.map.origin.y);
        for row in rows.clone() {
            let dy = row as f64 - oy;
            let dx = cols.start as f64 - ox;
            let mut px = linear.a * dx + linear.c * dy;
            let mut py = linear.b * dx + linear.d * dy;
            for pixel in sink.row(cols.start, cols.end, row).as_chunks_mut::<3>().0 {
                let acc = phase::lookup(&entry.table, origin, inv_step, (px, py), quad_area);
                *pixel = [
                    super::to_byte(acc.color[0] * tile.area),
                    super::to_byte(acc.color[1] * tile.area),
                    super::to_byte(acc.color[2] * tile.area),
                ];
                px += linear.a;
                py += linear.b;
            }
        }
        true
    }

    fn draw_pixels(
        &self,
        tile: &Start,
        cols: &Range<usize>,
        rows: &Range<usize>,
        phases: Option<&phase::PhaseSet>,
        scratch: &mut green::Scratch,
        sink: &mut Sink,
    ) {
        let leaf = self.leaf_context(tile, cols, rows, phases);
        for row in rows.clone() {
            let line = sink.row(cols.start, cols.end, row);
            for (k, pixel) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let col = cols.start + k;
                *pixel = match leaf.as_ref().and_then(|ctx| ctx.pixel(tile, col, row)) {
                    Some(rgb) => rgb,
                    None => self.pixel_at(tile, col, row, phases, scratch),
                };
            }
        }
    }

    /// Datos para resolver sin recorrer la cadena los píxeles de un bloque
    /// que caen enteros dentro de una casilla lisa o de un hijo con tabla.
    fn leaf_context<'a>(
        &'a self,
        tile: &Start,
        cols: &Range<usize>,
        rows: &Range<usize>,
        phases: Option<&'a phase::PhaseSet>,
    ) -> Option<Leaf<'a>> {
        let set = phases?;
        let cell = self.cells.get(tile.cell as usize)?;
        let linear = tile.map.linear;
        let quad_area = (linear.a * linear.d - linear.b * linear.c).abs();
        if cell.slots.is_empty()
            || cell.children.len() > MAX_LEAF_CHILDREN
            || tile.area <= cell.mean_scale
            || quad_area <= AREA_EPS
            || (cell.flat_ok && tile.geom.periodic && tile.area <= cell.flat_max_scale)
        {
            return None;
        }
        let (x0, y0) = (cols.start as f64, rows.start as f64);
        let (x1, y1) = (cols.end as f64, rows.end as f64);
        let mut mapped = [(0.0, 0.0); 4];
        for (slot, (x, y)) in mapped
            .iter_mut()
            .zip([(x0, y0), (x1, y0), (x1, y1), (x0, y1)])
        {
            *slot = tile.map.apply(x, y);
        }
        let (ox, oy, _) = tile_region(&mapped, &tile.geom)?;
        let corners = [
            (0.0, 0.0),
            (linear.a, linear.b),
            (linear.a + linear.c, linear.b + linear.d),
            (linear.c, linear.d),
        ];
        let (ex0, ex1, ey0, ey1) = bounds(&corners);
        let mut children = [None; MAX_LEAF_CHILDREN];
        for (slot, child) in children.iter_mut().zip(&cell.children) {
            *slot = self.leaf_child(child, linear, tile.area, set);
        }
        Some(Leaf {
            cell,
            offset: (ox, oy),
            extent: (ex0, ex1, ey0, ey1),
            quad_area,
            children,
        })
    }

    /// Tabla de fase del hijo, si la cadena terminaría en ella.
    fn leaf_child<'a>(
        &'a self,
        child: &ChildRef,
        linear: Matrix,
        area: f64,
        set: &'a phase::PhaseSet,
    ) -> Option<LeafChild<'a>> {
        let target = self.cells.get(child.cell as usize)?;
        let scale = area * child.det_abs;
        if scale <= target.mean_scale
            || target.slots.is_empty()
            || (target.flat_ok && child.geom.periodic && scale <= target.flat_max_scale)
        {
            return None;
        }
        let inv = child.inv;
        let u = (
            inv.a * linear.a + inv.c * linear.b,
            inv.b * linear.a + inv.d * linear.b,
        );
        let v = (
            inv.a * linear.c + inv.c * linear.d,
            inv.b * linear.c + inv.d * linear.d,
        );
        let entry = set.find(child.cell, &child.geom, u, v)?;
        Some(LeafChild {
            table: &entry.table,
            origin: (target.xs[0], target.ys[0]),
            inv_step: (child.geom.inv_x_step, child.geom.inv_y_step),
            inv,
            det_abs: child.det_abs,
            inv_det_abs: child.inv_det_abs,
        })
    }

    /// Color de un píxel desde la celda de `tile`.
    fn pixel_at(
        &self,
        tile: &Start,
        col: usize,
        row: usize,
        phases: Option<&phase::PhaseSet>,
        scratch: &mut green::Scratch,
    ) -> [u8; 3] {
        let linear = tile.map.linear;
        let quad_area = (linear.a * linear.d - linear.b * linear.c).abs();
        let dx = col as f64 - tile.map.origin.x;
        let dy = row as f64 - tile.map.origin.y;
        let px = linear.a * dx + linear.c * dy;
        let py = linear.b * dx + linear.d * dy;
        let quad = [
            (px, py),
            (px + linear.a, py + linear.b),
            (px + linear.a + linear.c, py + linear.b + linear.d),
            (px + linear.c, py + linear.d),
        ];
        self.pixel_area_green_quad(tile, quad, quad_area, phases, scratch)
    }
}

/// La cadena de `fast_chain` terminaría en la tabla de fase de esta celda.
fn phase_applies(cell: &Cell, tile: &Start) -> bool {
    tile.area > cell.mean_scale
        && tile.geom.periodic
        && !(cell.flat_ok && tile.area <= cell.flat_max_scale)
        && !cell.slots.is_empty()
}

fn bounds(points: &[(f64, f64); 4]) -> (f64, f64, f64, f64) {
    let min_x = points.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let max_x = points.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let min_y = points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let max_y = points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    (min_x, max_x, min_y, max_y)
}
