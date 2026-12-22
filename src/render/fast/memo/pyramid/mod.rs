//! Pirámide de texturas para cadenas de grupos con el mismo operador.
//!
//! Cada nivel aplica la misma lista de colocaciones (matrices y estados) al
//! nivel anterior. Se calcula una textura por nivel, de la hoja hacia arriba, y
//! el nivel superior se muestrea directamente sobre la rejilla de píxeles.

mod deferred;
mod leaf;
mod lod;
mod plan;
mod render;
mod tiled;

pub(crate) use lod::{cacheable, render_over};
pub(crate) use plan::{MIN_LEAVES, Plan, compile, compile_parts};
pub use render::Timings;
pub(crate) use render::{render_plan, render_timed};

/// Número máximo de niveles de grupo que se bajan.
pub(super) const MAX_LEVELS: usize = 64;
