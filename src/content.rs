//! Conversión de operadores de contenido PDF a `Scene`.

mod builder;
mod interp;
mod lexer;
mod operands;
mod page;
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

/// Construye la escena de una página a partir de su contenido y recursos.
pub fn build_scene(doc: &Document, page: &PageInfo) -> Result<Scene, Error> {
    Builder::new(doc).build_page_scene(page)
}
