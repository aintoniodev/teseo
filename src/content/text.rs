//! Ayudas de texto: anchuras y presencia de contorno en los glifos.

use crate::font;
use std::sync::OnceLock;

static HAS_OUTLINE: OnceLock<[bool; 256]> = OnceLock::new();
static ADVANCES: OnceLock<[f64; 256]> = OnceLock::new();

/// Tabla de presencia de contorno por código WinAnsi, ya inicializada.
pub fn outline_table() -> &'static [bool; 256] {
    HAS_OUTLINE.get_or_init(|| {
        let mut table = [false; 256];
        for (c, slot) in table.iter_mut().enumerate() {
            let glyph = font::glyph_for_code(c as u8);
            *slot = match font::outline(glyph) {
                Ok(path) => !path.is_empty(),
                Err(_) => false,
            };
        }
        table
    })
}

/// Avance sin `/Widths` del código WinAnsi en milésimas de em.
pub fn code_advance(code: u8) -> f64 {
    let table = ADVANCES.get_or_init(|| {
        let mut table = [0.0; 256];
        for (c, slot) in table.iter_mut().enumerate() {
            let glyph = font::glyph_for_code(c as u8);
            *slot = font::advance(glyph);
        }
        table
    });
    table[code as usize]
}
