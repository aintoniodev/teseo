//! Tablas 2D de la integral de una celda periódica según la fase del píxel.
//!
//! Con una vista afín, el píxel llega a cada celda con una forma fija (los
//! lados `u` y `v`) que solo depende del camino de celdas recorrido. Lo único
//! que cambia de un píxel a otro es su posición dentro del periodo, así que la
//! integral se tabula una vez por forma en una rejilla de fases y cada píxel la
//! interpola. Las formas se enumeran antes de dibujar y cada tabla se calcula
//! a partir de su forma canónica: el resultado no depende del orden ni del
//! número de hilos.
//!
//! Las tablas se calculan antes de dibujar, con todas sus filas repartidas
//! entre los hilos.

use super::area::Accum;
use super::{Nest, TilingGeom};
use crate::pool;

/// Fases por lado del periodo en cada tabla.
const PHASE_N: usize = 48;
/// Tope de formas por dibujo; si se pasa, no se usan tablas.
const MAX_SHAPES: usize = 16;
/// Píxeles del dibujo por cada entrada de tabla, como mínimo. Cada entrada
/// cuesta una integración completa; con menos píxeles las tablas no se pagan.
const PIXELS_PER_ENTRY: usize = 8;
/// Tope de nodos visitados al enumerar las formas.
const MAX_VISITS: usize = 1024;
/// Tolerancia relativa para tratar dos formas como la misma.
const SHAPE_TOL: f64 = 1e-6;

/// Forma del píxel en una celda: sus dos lados y la escala de área.
#[derive(Clone, Copy)]
pub(super) struct Shape {
    pub u: (f64, f64),
    pub v: (f64, f64),
    pub area_scale: f64,
}

impl Shape {
    fn same(&self, u: (f64, f64), v: (f64, f64)) -> bool {
        let size = self
            .u
            .0
            .abs()
            .max(self.u.1.abs())
            .max(self.v.0.abs())
            .max(self.v.1.abs());
        let tol = SHAPE_TOL * size;
        (u.0 - self.u.0).abs() <= tol
            && (u.1 - self.u.1).abs() <= tol
            && (v.0 - self.v.0).abs() <= tol
            && (v.1 - self.v.1).abs() <= tol
    }

    fn area(&self) -> f64 {
        (self.u.0 * self.v.1 - self.u.1 * self.v.0).abs()
    }
}

/// Tabla de una forma: integrales en `PHASE_N × PHASE_N` fases del periodo.
pub(super) struct PhaseEntry {
    pub shape: Shape,
    pub geom: TilingGeom,
    pub table: Vec<[f32; 3]>,
}

/// Formas tabulables de un dibujo, por celda.
#[derive(Default)]
pub(super) struct PhaseSet {
    cells: Vec<Vec<PhaseEntry>>,
}

impl PhaseSet {
    /// Entradas de todas las celdas, con su celda.
    #[cfg(test)]
    pub(super) fn entries(&self) -> impl Iterator<Item = (u32, &PhaseEntry)> {
        self.cells
            .iter()
            .enumerate()
            .flat_map(|(id, list)| list.iter().map(move |entry| (id as u32, entry)))
    }

    /// No hay ninguna tabla: el dibujo es demasiado pequeño o tiene demasiadas formas.
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Entrada de la celda con esta forma, si se enumeró.
    #[inline]
    pub(super) fn find(
        &self,
        cell: u32,
        geom: &TilingGeom,
        u: (f64, f64),
        v: (f64, f64),
    ) -> Option<&PhaseEntry> {
        self.cells
            .get(cell as usize)?
            .iter()
            .find(|entry| entry.shape.same(u, v) && same_geom(&entry.geom, geom))
    }
}

/// Estado de la enumeración de formas.
struct Walk {
    visited: Vec<(u32, TilingGeom, Shape)>,
    entries: Vec<Vec<PhaseEntry>>,
    shapes: usize,
    overflow: bool,
}

impl Nest {
    /// Enumera las formas con que el píxel `(u, v)` llega a las celdas
    /// tabulables desde la celda de partida y calcula sus tablas, si los
    /// `pixels` del dibujo bastan para pagarlas.
    pub(super) fn phase_set(
        &self,
        cell: u32,
        geom: TilingGeom,
        shape: Shape,
        pixels: usize,
    ) -> PhaseSet {
        let mut walk = Walk {
            visited: Vec::new(),
            entries: (0..self.cells.len()).map(|_| Vec::new()).collect(),
            shapes: 0,
            overflow: false,
        };
        self.walk_shapes(cell, geom, shape, &mut walk);
        if walk.overflow || walk.shapes * PHASE_N * PHASE_N * PIXELS_PER_ENTRY > pixels {
            return PhaseSet::default();
        }
        self.fill_tables(&mut walk.entries);
        PhaseSet {
            cells: walk.entries,
        }
    }

    fn walk_shapes(&self, cell_id: u32, geom: TilingGeom, shape: Shape, walk: &mut Walk) {
        if walk.overflow {
            return;
        }
        let Some(cell) = self.cells.get(cell_id as usize) else {
            return;
        };
        if walk.visited.iter().any(|(id, g, seen)| {
            *id == cell_id && same_geom(g, &geom) && seen.same(shape.u, shape.v)
        }) {
            return;
        }
        if walk.visited.len() >= MAX_VISITS {
            walk.overflow = true;
            return;
        }
        walk.visited.push((cell_id, geom, shape));
        // Mismas salidas tempranas que `fast_chain`: color medio o celda plana.
        if shape.area_scale <= cell.mean_scale {
            return;
        }
        let periodic = cell.flat_ok && geom.periodic;
        if periodic && shape.area_scale <= cell.flat_max_scale {
            return;
        }
        if periodic && shape.area_scale <= cell.phase_max_scale {
            if walk.shapes >= MAX_SHAPES {
                walk.overflow = true;
                return;
            }
            walk.shapes += 1;
            walk.entries[cell_id as usize].push(PhaseEntry {
                shape,
                geom,
                table: Vec::new(),
            });
            return;
        }
        for child in &cell.children {
            let m = &child.inv;
            let next = Shape {
                u: (
                    m.a * shape.u.0 + m.c * shape.u.1,
                    m.b * shape.u.0 + m.d * shape.u.1,
                ),
                v: (
                    m.a * shape.v.0 + m.c * shape.v.1,
                    m.b * shape.v.0 + m.d * shape.v.1,
                ),
                area_scale: shape.area_scale * child.det_abs,
            };
            self.walk_shapes(child.cell, child.geom, next, walk);
        }
    }

    /// Calcula todas las tablas a la vez, repartiendo sus filas entre los
    /// hilos: así ningún hilo espera a otro que esté llenando una tabla.
    fn fill_tables(&self, cells: &mut [Vec<PhaseEntry>]) {
        let jobs: Vec<(u32, usize)> = cells
            .iter()
            .enumerate()
            .flat_map(|(id, list)| (0..list.len()).map(move |k| (id as u32, k)))
            .collect();
        let rows = {
            let cells = &*cells;
            pool::parallel_map(jobs.len() * PHASE_N, |job| {
                let (cell_id, k) = jobs[job / PHASE_N];
                let entry = &cells[cell_id as usize][k];
                self.phase_row(cell_id, entry, job % PHASE_N)
            })
        };
        for (chunk, &(cell_id, k)) in rows.chunks(PHASE_N).zip(&jobs) {
            cells[cell_id as usize][k].table = chunk.concat();
        }
    }

    /// Fila `j` de la tabla de una entrada.
    fn phase_row(&self, cell_id: u32, entry: &PhaseEntry, j: usize) -> Vec<[f32; 3]> {
        let Some(cell) = self.cells.get(cell_id as usize) else {
            return vec![[0.0; 3]; PHASE_N];
        };
        let mut scratch = super::green::Scratch::default();
        scratch.approx = true;
        let geom = &entry.geom;
        let (u, v) = (entry.shape.u, entry.shape.v);
        let poly_area = entry.shape.area();
        let py = cell.ys[0] + (j as f64 / PHASE_N as f64) * geom.y_step;
        (0..PHASE_N)
            .map(|i| {
                let px = cell.xs[0] + (i as f64 / PHASE_N as f64) * geom.x_step;
                let quad = [
                    (px, py),
                    (px + u.0, py + u.1),
                    (px + u.0 + v.0, py + u.1 + v.1),
                    (px + v.0, py + v.1),
                ];
                let acc = self.integrate_quad_area(
                    cell_id,
                    geom,
                    quad,
                    poly_area,
                    entry.shape.area_scale,
                    &mut scratch,
                );
                [
                    acc.color[0] as f32,
                    acc.color[1] as f32,
                    acc.color[2] as f32,
                ]
            })
            .collect()
    }
}

/// Integral interpolada de la tabla para un píxel con esquina `p`.
#[inline]
pub(super) fn lookup(
    table: &[[f32; 3]],
    origin: (f64, f64),
    inv_step: (f64, f64),
    p: (f64, f64),
    poly_area: f64,
) -> Accum {
    let n = PHASE_N;
    let u = (p.0 - origin.0) * inv_step.0;
    let v = (p.1 - origin.1) * inv_step.1;
    let fu = (u - u.floor()) * n as f64;
    let fv = (v - v.floor()) * n as f64;
    let i0 = (fu as usize).min(n - 1);
    let j0 = (fv as usize).min(n - 1);
    let i1 = if i0 + 1 == n { 0 } else { i0 + 1 };
    let j1 = if j0 + 1 == n { 0 } else { j0 + 1 };
    let au = (fu - i0 as f64) as f32;
    let av = (fv - j0 as f64) as f32;
    let p00 = table[j0 * n + i0];
    let p10 = table[j0 * n + i1];
    let p01 = table[j1 * n + i0];
    let p11 = table[j1 * n + i1];
    let mut color = [0.0f64; 3];
    for (ch, out) in color.iter_mut().enumerate() {
        let top = p00[ch] + au * (p10[ch] - p00[ch]);
        let bottom = p01[ch] + au * (p11[ch] - p01[ch]);
        *out = f64::from(top + av * (bottom - top));
    }
    Accum {
        color,
        area: poly_area,
    }
}

fn same_geom(a: &TilingGeom, b: &TilingGeom) -> bool {
    a.x_step == b.x_step && a.y_step == b.y_step && a.bbox == b.bbox
}
