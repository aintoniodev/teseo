//! Conversión de operadores de contenido PDF a `Scene`.
//!
//! Solo firmas. La implementación llegará en otra tarea.

use crate::document::Document;
use crate::error::Error;
use crate::pages::PageInfo;
use crate::scene::Scene;

/// Construye la escena de una página a partir de su contenido y recursos.
pub fn build_scene(_doc: &Document, _page: &PageInfo) -> Result<Scene, Error> {
    Err(Error::Unsupported("content sin implementar".into()))
}
