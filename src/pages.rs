//! Árbol de páginas y herencia de atributos de página.

use crate::document::Document;
use crate::error::Error;
use crate::geom::Rect;
use crate::syntax::{Dict, ObjRef};
use std::sync::Arc;

/// Giro de la página en sentido horario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rotate {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotate {
    /// Grados en sentido horario: 0, 90, 180 o 270.
    pub fn degrees(self) -> u16 {
        match self {
            Rotate::Deg0 => 0,
            Rotate::Deg90 => 90,
            Rotate::Deg180 => 180,
            Rotate::Deg270 => 270,
        }
    }
}

/// Una página, con la herencia ya resuelta.
#[derive(Debug, Clone)]
pub struct PageInfo {
    pub media_box: Rect,
    pub rotate: Rotate,
    pub user_unit: f64,
    pub resources: Arc<Dict>,
    pub contents: Vec<ObjRef>,
}

/// Árbol de páginas de un documento.
pub struct PageTree {
    _private: (),
}

impl PageTree {
    /// Recorre el documento y construye el árbol de páginas.
    pub fn open(_doc: &Document) -> Result<Self, Error> {
        Err(Error::Unsupported("pages sin implementar".into()))
    }

    /// Número de páginas del documento.
    pub fn len(&self) -> u32 {
        0
    }

    /// Indica si el documento no tiene páginas.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Devuelve la página número `number`, empezando en 1.
    pub fn page(&self, _doc: &Document, _number: u32) -> Result<PageInfo, Error> {
        Err(Error::Unsupported("pages sin implementar".into()))
    }
}
