//! Apertura de documentos y lectura de los tamaños de página.

use crate::layout::Layout;
use crate::tiles::{Doc, Tile, preview_key, render_tile};
use std::path::Path;
use std::sync::Arc;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::view::page_size_pt;

/// Hasta este número de páginas se leen todos los tamaños en segundo plano.
pub const EXACT_LIMIT: u32 = 20_000;

pub struct Loaded {
    pub doc: Arc<Doc>,
    pub first_size: (f64, f64),
    /// Vista previa de la primera página, ya dibujada.
    pub preview: Option<Tile>,
}

/// Abre el documento y mide la primera página.
pub fn open(path: &Path) -> Result<Loaded, String> {
    let document = Document::open(path).map_err(|e| e.to_string())?;
    let tree = PageTree::open(&document).map_err(|e| e.to_string())?;
    if tree.is_empty() {
        return Err("el documento no tiene páginas".into());
    }
    let first = tree.page(&document, 1).map_err(|e| e.to_string())?;
    let first_size = page_size_pt(&first);
    let doc = Arc::new(Doc { document, tree });
    let preview = render_tile(&doc, &preview_key(1, first_size)).ok();
    Ok(Loaded {
        doc,
        first_size,
        preview,
    })
}

/// Lee el tamaño de cada página; las que fallan usan el de la primera.
pub fn exact_layout(doc: &Doc, fallback: (f64, f64)) -> Option<Layout> {
    let count = doc.tree.len();
    if count > EXACT_LIMIT {
        return None;
    }
    let sizes = (1..=count)
        .map(|n| match doc.tree.page(&doc.document, n) {
            Ok(page) => page_size_pt(&page),
            Err(_) => fallback,
        })
        .collect();
    Some(Layout::exact(sizes))
}
