//! Geometría del modo exacto: series de muestras sobre rectas, relleno, trazo,
//! malla y un índice espacial de cajas.
//!
//! El modo exacto evalúa muestras puntuales. Las transformaciones afines
//! conservan las rectas, así que una serie de muestras se representa como
//! `origin + dir * t` y sirve en cualquier espacio cambiando `origin` y `dir`.

mod fill;
mod index;
mod mesh;
mod path;
mod stroke;
#[cfg(test)]
mod tests;

pub use fill::FillShape;
pub use index::BoxIndex;
pub use mesh::MeshShape;
pub use stroke::StrokeShape;

use crate::geom::{Matrix, Point};
use std::ops::Range;

/// Muestras sobre una recta: `punto_i = origin + dir * t[i]`, con `t` creciente.
#[derive(Debug, Clone, Copy)]
pub struct Run<'a> {
    pub origin: Point,
    pub dir: Point,
    pub t: &'a [f64],
}

impl<'a> Run<'a> {
    /// Punto de la muestra `i`.
    #[inline]
    pub fn point(&self, i: usize) -> Point {
        let t = self.t[i];
        Point::new(
            self.origin.x + self.dir.x * t,
            self.origin.y + self.dir.y * t,
        )
    }

    /// La misma serie de muestras vista en otro espacio. `t` no cambia.
    pub fn transform(&self, m: &Matrix) -> Run<'a> {
        Run {
            origin: m.apply(self.origin),
            dir: m.apply_vector(self.dir),
            t: self.t,
        }
    }

    /// Subserie de muestras con los índices de `range`.
    pub fn slice(&self, range: Range<usize>) -> Run<'a> {
        Run {
            origin: self.origin,
            dir: self.dir,
            t: &self.t[range],
        }
    }
}

/// Memoria de trabajo reutilizable, una por hilo.
#[derive(Default)]
pub struct Scratch {
    /// Cruces del relleno por muestra; a cero fuera de `FillShape::cover`.
    crossings: Vec<i32>,
    /// Intervalos de `t` del trazo sólido.
    intervals: Vec<(f64, f64)>,
    /// Marcas por muestra del trazo con guiones.
    covered: Vec<u8>,
    /// Índices candidatos devueltos por el índice espacial.
    candidates: Vec<u32>,
    /// Mayor índice de triángulo que cubre cada muestra de la malla.
    mesh_triangles: Vec<u32>,
    /// Cola de bloques de la malla, ordenada por índice máximo de triángulo.
    mesh_heap: Vec<(u32, u32, u32, u32)>,
}

#[inline]
pub(crate) fn dot(a: Point, b: Point) -> f64 {
    a.x * b.x + a.y * b.y
}

#[inline]
pub(crate) fn cross(a: Point, b: Point) -> f64 {
    a.x * b.y - a.y * b.x
}
