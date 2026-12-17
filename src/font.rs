//! Contornos de Liberation Sans y tabla WinAnsi.
//!
//! Solo firmas. La implementación llegará en otra tarea.

use crate::error::Error;
use crate::scene::{GlyphId, PathData};

/// Devuelve el glifo correspondiente a un código WinAnsi.
pub fn glyph_for_code(_code: u8) -> GlyphId {
    GlyphId(0)
}

/// Avance del glifo en milésimas de em.
pub fn advance(_glyph: GlyphId) -> f64 {
    0.0
}

/// Contorno del glifo en unidades de em.
pub fn outline(_glyph: GlyphId) -> Result<PathData, Error> {
    Err(Error::Unsupported("font sin implementar".into()))
}
