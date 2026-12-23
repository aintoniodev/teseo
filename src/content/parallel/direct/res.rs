//! Recursos de la página que necesita el intérprete directo: fuentes y
//! espacios de color, leídos una vez y compartidos entre hilos.

use super::exec::Fail;
use crate::content::builder::Builder;
use crate::content::resources::{ResourceScopeId, WidthsTable};
use crate::content::state::{ColorSpace, FontDefId};
use crate::document::Document;
use crate::geom::Matrix;
use crate::pages::PageInfo;
use crate::render::fast::font_glyphs::{CodeTable, FontStore};
use crate::scene::GlyphId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Fuente ya leída: su identificador en esta tabla y sus anchuras.
pub(super) struct FontEntry {
    pub(super) id: FontDefId,
    pub(super) widths: Option<WidthsTable>,
    pub(super) standard_encoding: bool,
    /// Glifo y avance de cada código, si la fuente va incrustada.
    pub(super) codes: Option<CodeTable>,
}

struct Tables<'d> {
    builder: Builder<'d>,
    fonts: Vec<(Vec<u8>, Arc<FontEntry>)>,
    /// Posición en `fonts` de cada nombre: una página puede tener miles.
    names: HashMap<Vec<u8>, usize>,
}

pub(super) struct Resources<'d> {
    tables: Mutex<Tables<'d>>,
    glyphs: Arc<FontStore>,
    /// Matriz real tras el último bloque aceptado: la que se supone al
    /// empezar los siguientes. Con el plano dentro de `q … cm`, suponer la
    /// identidad obliga a repetir en serie todos los bloques que trazan.
    ctm_hint: Mutex<Matrix>,
}

impl<'d> Resources<'d> {
    pub(super) fn new(doc: &'d Document, page: &PageInfo, glyphs: Arc<FontStore>) -> Self {
        let mut builder = Builder::new(doc);
        builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
        Self {
            tables: Mutex::new(Tables {
                builder,
                fonts: Vec::new(),
                names: HashMap::new(),
            }),
            glyphs,
            ctm_hint: Mutex::new(Matrix::identity()),
        }
    }

    pub(super) fn ctm_hint(&self) -> Matrix {
        *self.ctm_hint.lock().unwrap()
    }

    pub(super) fn set_ctm_hint(&self, ctm: Matrix) {
        *self.ctm_hint.lock().unwrap() = ctm;
    }

    /// Fuente del recurso `name` (ya decodificado).
    pub(super) fn font(&self, name: &[u8]) -> Result<Arc<FontEntry>, Fail> {
        let mut tables = self.tables.lock().unwrap();
        if let Some(&at) = tables.names.get(name) {
            return Ok(tables.fonts[at].1.clone());
        }
        let builder_id = tables
            .builder
            .get_font(ResourceScopeId::Page, name)
            .map_err(|_| Fail::Unsupported)?;
        let def = tables.builder.font_def(builder_id);
        let (widths, standard_encoding) = (def.widths.clone(), def.standard_encoding);
        // De los contornos propios, solo los de TrueType simple incrustada.
        let codes = match &def.embedded {
            Some(font) => {
                let registered = self.glyphs.register(tables.fonts.len(), font);
                Some(registered.ok_or(Fail::Unsupported)?)
            }
            None => None,
        };
        let entry = Arc::new(FontEntry {
            id: FontDefId(tables.fonts.len() as u32),
            widths,
            standard_encoding,
            codes,
        });
        let at = tables.fonts.len();
        tables.names.insert(name.to_vec(), at);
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

    /// Si el glifo de una fuente del PDF tiene tinta; lo prepara la primera
    /// vez.
    pub(super) fn inked(&self, glyph: GlyphId) -> Result<bool, Fail> {
        self.glyphs.inked(glyph).map_err(|_| Fail::Unsupported)
    }

    /// Nombre del recurso con el que se leyó la fuente `id`.
    pub(super) fn font_name(&self, id: FontDefId) -> Option<Vec<u8>> {
        let tables = self.tables.lock().unwrap();
        tables
            .fonts
            .get(id.0 as usize)
            .map(|(name, _)| name.clone())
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
