//! Pirámide de texturas para cadenas de grupos con el mismo operador.
//!
//! Cada nivel aplica la misma lista de colocaciones (matrices y estados) al
//! nivel anterior. Se calcula una textura por nivel, de la hoja hacia arriba, y
//! el nivel superior se muestrea directamente sobre la rejilla de píxeles.

mod leaf;
mod plan;
mod render;

pub(crate) use plan::{Plan, compile};
pub use render::Timings;
pub(crate) use render::{render as render_plan, render_timed};

/// Sobremuestreo de la pirámide: muestras por píxel a lo largo de cada eje.
pub(super) const OVERSCALE: f64 = 2.0;
/// Resolución de la rejilla propia de cada hoja.
pub(super) const LEAF_RESOLUTION: usize = 64;
/// Tolerancia de aplanado de las curvas de la hoja, en unidades del trazado.
pub(super) const LEAF_FLATNESS: f64 = 0.25;
/// Número máximo de niveles de grupo que se bajan.
pub(super) const MAX_LEVELS: usize = 64;
