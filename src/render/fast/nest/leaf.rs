//! Color de un píxel sobre una celda, tabulado.
//!
//! En un nivel dado el color de un píxel solo depende de su huella (la parte lineal
//! del paso a la celda) y de dónde cae su centro dentro de un periodo: es la
//! media de la celda sobre un paralelogramo, una función periódica y suave. Se
//! guarda en una rejilla que se rellena según se pide y se interpola.

use super::model::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

/// Nodos por lado del periodo: los que ponen `NODES_PER_SIDE` en un lado de la
/// huella, entre estos límites. Con huellas estrechas manda el tope: con 1/16
/// de celda quedan 6 por lado.
const MIN_GRID: usize = 32;
const MAX_GRID: usize = 96;
const NODES_PER_SIDE: f64 = 10.0;
/// Ancho mínimo de la huella, en celdas, que la rejilla resuelve: 1/16 de
/// celda son cuatro pasos de rejilla como poco.
pub(super) const MIN_WIDTH: f64 = 1.0 / 16.0;
/// Con periodo entero en píxeles se evalúa un solo periodo: las huellas de
/// menos de 1/8 de celda no dan para amortizar su rejilla.
pub(super) const MIN_WIDTH_PERIODIC: f64 = 1.0 / 8.0;
/// Tablas que guarda un modelo (72 KiB como mucho cada una).
pub(super) const MAX_TABLES: usize = 256;
/// Pasos por celda con que se cuantiza una huella.
const QUANTA: f64 = 1e7;
/// Bit que marca un nodo ya calculado.
const READY: u64 = 1 << 63;
const CHANNEL_MAX: u64 = (1 << 21) - 1;

/// Celda y huella cuantizada.
pub(super) type TableKey = (u32, [i64; 4]);

pub(super) fn key(index: u32, cell: &Cell, footprint: [f64; 4]) -> TableKey {
    let [a, b, c, d] = footprint;
    let quantize = |value: f64, step: f64| (value / step * QUANTA).round() as i64;
    (
        index,
        [
            quantize(a, cell.step_x),
            quantize(b, cell.step_y),
            quantize(c, cell.step_x),
            quantize(d, cell.step_y),
        ],
    )
}

/// Huella que representa a una clave. Las tablas se calculan con ella y no con
/// la del primer píxel que las pide: su valor no depende de quién llegó antes.
pub(super) fn footprint_of((_, quanta): TableKey, cell: &Cell) -> [f64; 4] {
    let steps = [cell.step_x, cell.step_y, cell.step_x, cell.step_y];
    std::array::from_fn(|k| quanta[k] as f64 / QUANTA * steps[k])
}

/// Cuadrado del ancho menor, en celdas, del paralelogramo de lados `(a, b)` y
/// `(c, d)`.
#[inline(always)]
pub(super) fn width_squared(cell: &Cell, [a, b, c, d]: [f64; 4]) -> f64 {
    let (ux, uy) = (a * cell.inv_step_x, b * cell.inv_step_y);
    let (vx, vy) = (c * cell.inv_step_x, d * cell.inv_step_y);
    let longest = (ux * ux + uy * uy).max(vx * vx + vy * vy);
    let cross = ux * vy - uy * vx;
    cross * cross / longest
}

/// Nodos por lado para una huella de ancho (al cuadrado, en celdas) `width`.
pub(super) fn grid_for(width: f64) -> usize {
    ((NODES_PER_SIDE / width.sqrt()).ceil() as usize).clamp(MIN_GRID, MAX_GRID)
}

pub(super) struct Table {
    /// Nodos por lado.
    grid: usize,
    /// Imágenes en la celda de los dos lados de la huella: `(a, b)` y `(c, d)`.
    footprint: [f64; 4],
    nodes: Vec<AtomicU64>,
}

impl Table {
    pub fn new(footprint: [f64; 4], grid: usize) -> Self {
        Self {
            footprint,
            grid,
            nodes: (0..grid * grid).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    /// Media de la celda sobre la huella centrada en `(px, py)`.
    #[inline(always)]
    pub fn color(
        &self,
        cell: &Cell,
        (px, py): (f64, f64),
        integrate: impl Fn((f64, f64), [f64; 4]) -> [f64; 3],
    ) -> [f32; 3] {
        let (ix, fx) = node_of(px, cell.bbox.x0(), cell.inv_step_x, self.grid);
        let (iy, fy) = node_of(py, cell.bbox.y0(), cell.inv_step_y, self.grid);
        let (jx, jy) = ((ix + 1) % self.grid, (iy + 1) % self.grid);
        let node = |x: usize, y: usize| {
            self.node(x, y, || {
                let (at, footprint) = self.node_at(cell, x, y);
                integrate(at, footprint)
            })
        };
        let (p, q) = (node(ix, iy), node(jx, iy));
        let (r, s) = (node(ix, jy), node(jx, jy));
        std::array::from_fn(|k| {
            let low = p[k] + fx * (q[k] - p[k]);
            let high = r[k] + fx * (s[k] - r[k]);
            low + fy * (high - low)
        })
    }

    /// Color del nodo `(ix, iy)`. Dos hilos que lo calculen a la vez guardan
    /// el mismo valor, así que basta el orden relajado.
    #[inline(always)]
    fn node(&self, ix: usize, iy: usize, make: impl FnOnce() -> [f64; 3]) -> [f32; 3] {
        let slot = &self.nodes[iy * self.grid + ix];
        let mut packed = slot.load(Ordering::Relaxed);
        if packed & READY == 0 {
            packed = pack(make());
            slot.store(packed, Ordering::Relaxed);
        }
        std::array::from_fn(|k| ((packed >> (21 * k)) & CHANNEL_MAX) as f32 / CHANNEL_MAX as f32)
    }

    /// Punto del nodo `(ix, iy)` y huella de la tabla.
    fn node_at(&self, cell: &Cell, ix: usize, iy: usize) -> ((f64, f64), [f64; 4]) {
        let x = cell.bbox.x0() + ix as f64 * cell.step_x / self.grid as f64;
        let y = cell.bbox.y0() + iy as f64 * cell.step_y / self.grid as f64;
        ((x, y), self.footprint)
    }
}

/// Nodo anterior a `point` en su periodo y fracción hasta el siguiente.
#[inline(always)]
fn node_of(point: f64, lo: f64, inv_step: f64, grid: usize) -> (usize, f32) {
    let turns = (point - lo) * inv_step;
    let at = (turns - turns.floor()) * grid as f64;
    let node = (at as usize).min(grid - 1);
    (node, (at - node as f64) as f32)
}

fn pack(color: [f64; 3]) -> u64 {
    color.iter().enumerate().fold(READY, |packed, (k, v)| {
        packed | (((v.clamp(0.0, 1.0) * CHANNEL_MAX as f64).round() as u64) << (21 * k))
    })
}
