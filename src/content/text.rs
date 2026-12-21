//! Ayudas de texto: anchuras y presencia de contorno en los glifos.

use crate::font;
use crate::fonts::standard::standard_glyph;
use crate::scene::GlyphId;
use std::sync::OnceLock;

/// Glifo, presencia de contorno y avance sin `/Widths` (en milésimas) de cada
/// código de la fuente incluida.
pub struct CodeTables {
    pub glyphs: [u32; 256],
    pub outline: [bool; 256],
    pub advances: [f64; 256],
}

/// Tablas de StandardEncoding o de WinAnsiEncoding, ya inicializadas.
pub fn code_tables(standard_encoding: bool) -> &'static CodeTables {
    static WIN_ANSI: OnceLock<CodeTables> = OnceLock::new();
    static STANDARD: OnceLock<CodeTables> = OnceLock::new();
    if standard_encoding {
        STANDARD.get_or_init(|| build(standard_glyph))
    } else {
        WIN_ANSI.get_or_init(|| build(|code| Some(font::glyph_for_code(code).0)))
    }
}

fn build(glyph_of: impl Fn(u8) -> Option<u32>) -> CodeTables {
    let mut tables = CodeTables {
        glyphs: [0; 256],
        outline: [false; 256],
        advances: [0.0; 256],
    };
    for code in 0..=255u8 {
        let at = usize::from(code);
        let glyph = glyph_of(code);
        let id = GlyphId(glyph.unwrap_or(0));
        tables.glyphs[at] = id.0;
        tables.outline[at] = glyph.is_some() && font::outline(id).is_ok_and(|p| !p.is_empty());
        // Un código sin glifo definido no avanza, como en las sustituidas.
        tables.advances[at] = glyph.map_or(0.0, |_| font::advance(id));
    }
    tables
}
