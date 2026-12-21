use super::{FONT_GLYPH_BASE, FontStore, MAX_PAGE_POINTS};
use crate::fonts::{Kind, Mapping, OutlineFont, PdfFont, Program, tests::truetype, truetype};
use crate::scene::GlyphId;
use std::sync::Arc;

/// Fuente simple: los códigos 0, 1 y 2 a los glifos vacío, caja y compuesto.
fn font() -> Arc<PdfFont> {
    let program = truetype::TrueTypeFont::parse(truetype(&[])).unwrap();
    let mut table = Box::new([(None, 0.5); 256]);
    for (code, gid) in [(0, 0), (1, 1), (2, 3)] {
        table[code].0 = Some(gid);
    }
    Arc::new(PdfFont::new(Kind::Outline(Box::new(OutlineFont {
        program: Program::TrueType(program),
        mapping: Mapping::Simple(table),
    }))))
}

#[test]
fn glyphs_are_prepared_only_when_shown() {
    let store = FontStore::default();
    let codes = store.register(0, &font()).unwrap();
    let (boxed, compound) = (codes[1].0.unwrap(), codes[2].0.unwrap());
    assert!(store.get(boxed).is_none() && store.get(compound).is_none());
    assert!(store.inked(boxed).unwrap());
    assert!(store.get(boxed).is_some() && store.get(compound).is_none());
    assert!(!store.inked(codes[0].0.unwrap()).unwrap());
    assert!(store.inked(GlyphId(FONT_GLYPH_BASE + 256)).is_err());
}

#[test]
fn a_page_over_the_point_budget_is_refused_every_time() {
    let store = FontStore::default();
    let codes = store.register(0, &font()).unwrap();
    store
        .points
        .store(MAX_PAGE_POINTS, std::sync::atomic::Ordering::Relaxed);
    let glyph = codes[1].0.unwrap();
    assert!(store.inked(glyph).is_err());
    assert!(store.inked(glyph).is_err());
    assert!(store.get(glyph).is_none());
}
