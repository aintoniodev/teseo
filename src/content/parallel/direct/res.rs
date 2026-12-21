//! Recursos de la página que necesita el intérprete directo: fuentes y
//! espacios de color, leídos una vez y compartidos entre hilos.

use super::exec::Fail;
use crate::content::builder::Builder;
use crate::content::resources::{ResourceScopeId, WidthsTable};
use crate::content::state::{ColorSpace, FontDefId};
use crate::document::Document;
use crate::pages::PageInfo;
use std::sync::{Arc, Mutex};

/// Fuente ya leída: su identificador en esta tabla y sus anchuras.
pub(super) struct FontEntry {
    pub(super) id: FontDefId,
    pub(super) widths: Option<WidthsTable>,
    pub(super) standard_encoding: bool,
}

struct Tables<'d> {
    builder: Builder<'d>,
    fonts: Vec<(Vec<u8>, Arc<FontEntry>)>,
}

pub(super) struct Resources<'d> {
    tables: Mutex<Tables<'d>>,
}

impl<'d> Resources<'d> {
    pub(super) fn new(doc: &'d Document, page: &PageInfo) -> Self {
        let mut builder = Builder::new(doc);
        builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
        Self {
            tables: Mutex::new(Tables {
                builder,
                fonts: Vec::new(),
            }),
        }
    }

    /// Fuente del recurso `name` (ya decodificado).
    pub(super) fn font(&self, name: &[u8]) -> Result<Arc<FontEntry>, Fail> {
        let mut tables = self.tables.lock().unwrap();
        if let Some((_, entry)) = tables.fonts.iter().find(|(n, _)| n.as_slice() == name) {
            return Ok(entry.clone());
        }
        let builder_id = tables
            .builder
            .get_font(ResourceScopeId::Page, name)
            .map_err(|_| Fail::Unsupported)?;
        let def = tables.builder.font_def(builder_id);
        // Los contornos propios solo los sabe poner el intérprete general.
        if def.embedded.is_some() {
            return Err(Fail::Unsupported);
        }
        let (widths, standard_encoding) = (def.widths.clone(), def.standard_encoding);
        let entry = Arc::new(FontEntry {
            id: FontDefId(tables.fonts.len() as u32),
            widths,
            standard_encoding,
        });
        tables.fonts.push((name.to_vec(), entry.clone()));
        Ok(entry)
    }

    pub(super) fn font_by_id(&self, id: FontDefId) -> Result<Arc<FontEntry>, Fail> {
        let tables = self.tables.lock().unwrap();
        match tables.fonts.get(id.0 as usize) {
            Some((_, entry)) => Ok(entry.clone()),
            None => Err(Fail::Unsupported),
        }
    }

    /// Espacio de color del nombre crudo de `cs`/`CS`.
    pub(super) fn color_space(&self, raw: &[u8]) -> Result<ColorSpace, Fail> {
        let name = crate::content::lexer::decode_name(raw).map_err(|_| Fail::Unsupported)?;
        let mut tables = self.tables.lock().unwrap();
        tables
            .builder
            .get_colorspace(ResourceScopeId::Page, name.as_ref())
            .map_err(|_| Fail::Unsupported)
    }
}
