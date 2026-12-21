//! Glifos de las fuentes del PDF que dibuja el camino en flujo.
//!
//! El intérprete directo registra cada fuente una vez, con los 256 glifos de
//! sus códigos, y los hilos de bandas los leen sin cerrojo. Sus
//! identificadores empiezan en `FONT_GLYPH_BASE`, fuera de los de la fuente
//! incluida: ranura de la fuente y código.

use super::glyphs::{GlyphAreaInfo, compute_area_info};
use crate::error::Error;
use crate::fonts::{Kind, Mapping, PdfFont, Program};
use crate::geom::Rect;
use crate::scene::{GlyphId, PathData};
use std::sync::{Arc, OnceLock};

/// Primer identificador de glifo de una fuente del PDF.
pub(super) const FONT_GLYPH_BASE: u32 = 1 << 30;
/// Fuentes del PDF que admite una página en flujo.
const MAX_FONTS: usize = 32;

/// Glifo con tinta de una fuente registrada.
pub(super) struct FontGlyph {
    pub(super) outline: Arc<PathData>,
    pub(super) bbox: Rect,
    pub(super) area: GlyphAreaInfo,
}

/// Lo que un código pide pintar: glifo, si tiene tinta, y avance en em.
pub(crate) type CodeTable = Box<[(Option<GlyphId>, f64); 256]>;

#[derive(Default)]
pub(crate) struct FontStore {
    slots: [OnceLock<Box<[Option<FontGlyph>]>>; MAX_FONTS],
}

impl FontStore {
    /// Registra en la ranura `slot` una fuente simple TrueType incrustada.
    /// `None` si la fuente es de otra clase o no queda sitio: el llamador
    /// sigue por el camino general.
    pub(crate) fn register(&self, slot: usize, font: &PdfFont) -> Result<Option<CodeTable>, Error> {
        let Kind::Outline(outline_font) = &font.kind else {
            return Ok(None);
        };
        let Mapping::Simple(table) = &outline_font.mapping else {
            return Ok(None);
        };
        let Some(cell) = self.slots.get(slot) else {
            return Ok(None);
        };
        if !matches!(outline_font.program, Program::TrueType(_)) {
            return Ok(None);
        }
        let mut codes: CodeTable = Box::new([(None, 0.0); 256]);
        let mut glyphs = Vec::with_capacity(256);
        for (code, &(gid, width)) in table.iter().enumerate() {
            let outline = match gid {
                Some(gid) => font.outline(gid)?.filter(|p| !p.is_empty()),
                None => None,
            };
            let glyph = outline.and_then(|outline| {
                let bbox = outline.bbox()?;
                let area = compute_area_info(&outline, bbox);
                Some(FontGlyph {
                    outline,
                    bbox,
                    area,
                })
            });
            let id = FONT_GLYPH_BASE + (slot as u32) * 256 + code as u32;
            codes[code] = (glyph.is_some().then_some(GlyphId(id)), width);
            glyphs.push(glyph);
        }
        // La ranura es de una sola fuente: si ya estaba, es la misma.
        cell.get_or_init(|| glyphs.into_boxed_slice());
        Ok(Some(codes))
    }

    pub(super) fn get(&self, glyph: GlyphId) -> Option<&FontGlyph> {
        let index = glyph.0.checked_sub(FONT_GLYPH_BASE)? as usize;
        self.slots
            .get(index / 256)?
            .get()?
            .get(index % 256)?
            .as_ref()
    }
}
