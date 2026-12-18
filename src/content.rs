//! Conversión de operadores de contenido PDF a `Scene`.

mod builder;
pub mod compare;
mod interp;
mod lexer;
mod operands;
mod parallel;
pub use parallel::{ParallelOptions, ParallelStats, StreamPhases};

/// Tiempos de la ultima construccion en flujo (solo con mas de un hilo).
pub fn last_stream_phases() -> Option<StreamPhases> {
    parallel::last_stream_phases()
}
mod resources;
mod state;
mod text;

#[cfg(test)]
mod tests;

use crate::document::Document;
use crate::error::Error;
use crate::pages::PageInfo;
use crate::scene::Scene;
use builder::Builder;
pub use compare::same_scene;

/// Construye la escena de una página a partir de su contenido y recursos.
pub fn build_scene(doc: &Document, page: &PageInfo) -> Result<Scene, Error> {
    Builder::new(doc).build_page_scene(page)
}

/// Construye la escena forzando el camino paralelo con la configuración dada,
/// aunque el contenido sea pequeño. Sirve para pruebas y comparadores.
pub fn build_scene_with_options(
    doc: &Document,
    page: &PageInfo,
    options: ParallelOptions,
) -> Result<Scene, Error> {
    Builder::new(doc).build_page_scene_with_options(page, options)
}

/// Igual que `build_scene_with_options`, devolviendo además el recuento de
/// trozos aceptados a la primera y rehechos.
pub fn build_scene_with_options_stats(
    doc: &Document,
    page: &PageInfo,
    options: ParallelOptions,
) -> Result<(Scene, ParallelStats), Error> {
    Builder::new(doc).build_page_scene_with_options_stats(page, options)
}
