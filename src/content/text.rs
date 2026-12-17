//! Ayudas de texto: anchuras y presencia de contorno en los glifos.

use crate::content::resources::FontDef;
use crate::font;
use crate::scene::GlyphId;
use std::sync::OnceLock;

static HAS_OUTLINE: OnceLock<[bool; 256]> = OnceLock::new();

/// Indica si el código WinAnsi tiene un contorno no vacío.
pub fn code_has_outline(code: u8) -> bool {
    let table = HAS_OUTLINE.get_or_init(|| {
        let mut table = [false; 256];
        for (c, slot) in table.iter_mut().enumerate() {
            let glyph = font::glyph_for_code(c as u8);
            *slot = match font::outline(glyph) {
                Ok(path) => !path.is_empty(),
                Err(_) => false,
            };
        }
        table
    });
    table[code as usize]
}

/// Anchura del glifo en milésimas de em. `/Widths` manda si existe.
pub fn width_units(font_def: &FontDef, code: u8, glyph: GlyphId) -> f64 {
    if let Some(table) = &font_def.widths {
        let index = i64::from(code) - table.first_char;
        if index >= 0 && (index as usize) < table.widths.len() {
            return table.widths[index as usize];
        }
    }
    font::advance(glyph)
}
