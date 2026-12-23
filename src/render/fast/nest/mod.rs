//! Mosaicos anidados como pintura de un relleno.
//!
//! Un relleno con un mosaico de mosaicos (`babel`) no se dibuja celda a celda:
//! la cobertura del trazado, el recorte y lo que hay debajo y encima salen del
//! camino general por bandas, y el color de cada píxel cubierto sale de
//! `eval.rs`, que sigue el modelo de la referencia de la arena.

mod area;
mod eval;
mod leaf;
mod model;
mod paint;
mod pieces;
mod raster;
mod scales;
mod shapes;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_bounds;
#[cfg(test)]
mod tests_footprint;
#[cfg(test)]
mod tests_hostile;
#[cfg(test)]
mod tests_raster;
#[cfg(test)]
mod tests_shapes;
#[cfg(test)]
mod tests_texture;

pub use model::Model;
