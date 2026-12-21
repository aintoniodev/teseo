//! Glifos de las fuentes del PDF que dibuja el camino en flujo.
//!
//! El intérprete directo registra cada fuente una vez y prepara cada glifo la
//! primera vez que un código suyo se muestra; los hilos de bandas los leen sin
//! cerrojo. Sus identificadores empiezan en `FONT_GLYPH_BASE`, fuera de los de
//! la fuente incluida: ranura de la fuente y código.

use super::glyphs::{GlyphAreaInfo, compute_area_info};
use crate::error::Error;
use crate::fonts::{Kind, Mapping, PdfFont, Program};
use crate::geom::Rect;
use crate::scene::{GlyphId, PathData};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Primer identificador de glifo de una fuente del PDF.
pub(super) const FONT_GLYPH_BASE: u32 = 1 << 30;
/// Fuentes del PDF que admite una página en flujo.
const MAX_FONTS: usize = 32;
/// Puntos de contorno que suman como mucho los glifos de una página.
const MAX_PAGE_POINTS: usize = 1 << 20;
/// Ems desde el origen a los que llega como mucho un glifo: su área se mide
/// aplanándolo a 64 px por em, y uno descomunal daría millones de tramos.
const MAX_GLYPH_EMS: f64 = 16.0;

/// Glifo con tinta de una fuente registrada.
pub(super) struct FontGlyph {
    pub(super) outline: Arc<PathData>,
    pub(super) bbox: Rect,
    pub(super) area: GlyphAreaInfo,
}

enum Prepared {
    Blank,
    Ink(Box<FontGlyph>),
    /// No cabe en los topes: la página va por el camino general.
    Refused,
}

struct FontSlot {
    font: Arc<PdfFont>,
    gids: [Option<u32>; 256],
    glyphs: [OnceLock<Prepared>; 256],
}

/// Lo que un código pide pintar: su glifo, si la fuente lo tiene, y avance en
/// em. Que tenga tinta lo dice `FontStore::inked`.
pub(crate) type CodeTable = Box<[(Option<GlyphId>, f64); 256]>;

#[derive(Default)]
pub(crate) struct FontStore {
    slots: [OnceLock<Box<FontSlot>>; MAX_FONTS],
    points: AtomicUsize,
}

impl FontStore {
    /// Registra en la ranura `slot` una fuente simple TrueType incrustada.
    /// `None` si la fuente es de otra clase o no queda sitio: el llamador
    /// sigue por el camino general.
    pub(crate) fn register(&self, slot: usize, font: &Arc<PdfFont>) -> Option<CodeTable> {
        let Kind::Outline(outline_font) = &font.kind else {
            return None;
        };
        let Mapping::Simple(table) = &outline_font.mapping else {
            return None;
        };
        if !matches!(outline_font.program, Program::TrueType(_)) {
            return None;
        }
        let cell = self.slots.get(slot)?;
        let mut codes: CodeTable = Box::new([(None, 0.0); 256]);
        let mut gids = [None; 256];
        for (code, &(gid, width)) in table.iter().enumerate() {
            let id = FONT_GLYPH_BASE + (slot as u32) * 256 + code as u32;
            codes[code] = (gid.map(|_| GlyphId(id)), width);
            gids[code] = gid;
        }
        // La ranura es de una sola fuente: si ya estaba, es la misma.
        cell.get_or_init(|| {
            Box::new(FontSlot {
                font: font.clone(),
                gids,
                glyphs: [const { OnceLock::new() }; 256],
            })
        });
        Some(codes)
    }

    fn cell(&self, glyph: GlyphId) -> Option<(&FontSlot, usize)> {
        let index = glyph.0.checked_sub(FONT_GLYPH_BASE)? as usize;
        Some((self.slots.get(index / 256)?.get()?, index % 256))
    }

    /// Prepara el glifo, si no lo está, y dice si tiene tinta.
    pub(crate) fn inked(&self, glyph: GlyphId) -> Result<bool, Error> {
        let Some((slot, code)) = self.cell(glyph) else {
            return Err(Error::Invalid("glifo de fuente sin registrar".into()));
        };
        match slot.glyphs[code].get_or_init(|| self.prepare(slot, code)) {
            Prepared::Blank => Ok(false),
            Prepared::Ink(_) => Ok(true),
            Prepared::Refused => Err(Error::Unsupported("glifo fuera de los topes".into())),
        }
    }

    fn prepare(&self, slot: &FontSlot, code: usize) -> Prepared {
        let Some(gid) = slot.gids[code] else {
            return Prepared::Blank;
        };
        let outline = match slot.font.outline(gid) {
            Ok(Some(outline)) if !outline.is_empty() => outline,
            Ok(_) => return Prepared::Blank,
            Err(_) => return Prepared::Refused,
        };
        let used = self
            .points
            .fetch_add(outline.points.len(), Ordering::Relaxed);
        let Some(bbox) = outline.bbox() else {
            return Prepared::Blank;
        };
        let far = [bbox.x0(), bbox.y0(), bbox.x1(), bbox.y1()];
        if used.saturating_add(outline.points.len()) > MAX_PAGE_POINTS
            || !far.iter().all(|v| v.abs() <= MAX_GLYPH_EMS)
        {
            return Prepared::Refused;
        }
        let area = compute_area_info(&outline, bbox);
        Prepared::Ink(Box::new(FontGlyph {
            outline,
            bbox,
            area,
        }))
    }

    /// El glifo ya preparado, si tiene tinta.
    pub(super) fn get(&self, glyph: GlyphId) -> Option<&FontGlyph> {
        let (slot, code) = self.cell(glyph)?;
        match slot.glyphs[code].get()? {
            Prepared::Ink(glyph) => Some(glyph),
            Prepared::Blank | Prepared::Refused => None,
        }
    }
}

#[cfg(test)]
mod tests;
