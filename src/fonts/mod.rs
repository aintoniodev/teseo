//! Fuentes que trae el PDF: simples (TrueType, Type 1, CFF), compuestas
//! (Type 0) y Type 3.
//!
//! Los contornos salen en el espacio de texto (un em antes del cuerpo), como los
//! de la fuente incluida, y se interpretan una sola vez por glifo.

mod bytes;
pub mod cff;
pub mod cmap;
mod dingbats;
pub mod encoding;
mod fallback;
mod included;
pub mod load;
mod metrics;
mod pen;
mod predefined;
pub mod standard;
mod synthetic;
mod system;
pub mod truetype;
pub mod type1;
pub mod type1_cs;
pub mod type2;

#[cfg(test)]
pub(crate) mod tests;

use crate::content::resources::FormResources;
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::PathData;
use crate::syntax::{Dict, Obj, ObjRef};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Puntos guardados en la caché de una fuente como máximo.
const MAX_CACHED_POINTS: usize = 1 << 23;

/// El programa de la fuente.
pub enum Program {
    TrueType(truetype::TrueTypeFont),
    /// CFF suelto o la tabla `CFF ` de un OpenType, con sus `cmap`.
    Cff(cff::CffFont, truetype::Cmaps),
    Type1(type1::Type1Font),
    /// La fuente incluida en lugar de una sin incrustar.
    Substitute(standard::Substitute),
    /// CIDFont sin programa: se dibuja por carácter.
    Fallback(fallback::Fallback),
}

impl Program {
    pub fn outline(&self, gid: usize) -> Result<PathData, Error> {
        match self {
            Self::TrueType(f) => f.outline(gid),
            Self::Cff(f, _) => Ok(type2::run(f, gid, f.font_matrix(gid))?.path),
            Self::Type1(f) => Ok(type1_cs::run(f, gid, f.matrix)?.path),
            Self::Substitute(f) => f.outline(gid),
            Self::Fallback(f) => f.outline(gid),
        }
    }

    /// Avance en em según el propio programa.
    pub fn advance(&self, gid: usize) -> Result<f64, Error> {
        Ok(match self {
            Self::TrueType(f) => f.advance(gid),
            Self::Cff(f, _) => {
                let matrix = f.font_matrix(gid);
                let explicit = type2::run(f, gid, matrix)?.width;
                f.width(gid, explicit) * matrix.a
            }
            Self::Type1(f) => type1_cs::run(f, gid, f.matrix)?.width * f.matrix.a,
            Self::Substitute(f) => f.advance(gid),
            Self::Fallback(f) => f.advance(gid),
        })
    }
}

/// Métricas verticales de un CID, en em: avance y vector de posición.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vertical {
    pub advance: f64,
    pub origin: (f64, f64),
}

/// Valores por tramos de CID, ordenados por su principio.
#[derive(Debug, Default)]
pub struct CidMetrics<T>(pub Vec<(u32, u32, T)>);

impl<T: Copy> CidMetrics<T> {
    pub fn get(&self, cid: u32) -> Option<T> {
        let after = self.0.partition_point(|&(first, _, _)| first <= cid);
        let &(_, last, value) = self.0[..after].last()?;
        (cid <= last).then_some(value)
    }
}

/// De los CID de una fuente compuesta a glifos y métricas.
pub struct Composite {
    pub cmap: cmap::CMap,
    /// `CIDToGIDMap` en flujo; sin él, identidad.
    pub cid_to_gid: Option<Vec<u8>>,
    pub default_width: f64,
    pub widths: CidMetrics<f64>,
    /// `DW2`: posición `y` del vector y avance.
    pub default_vertical: (f64, f64),
    pub vertical: CidMetrics<Vertical>,
    /// Para elegir glifo por carácter en vez de por CID.
    pub characters: Option<Box<fallback::Characters>>,
}

impl Composite {
    fn gid(&self, program: &Program, cid: u32) -> Option<u32> {
        if let Program::Cff(font, _) = program
            && self.cid_to_gid.is_none()
        {
            return font.gid_for_cid(cid).map(|g| g as u32);
        }
        match &self.cid_to_gid {
            Some(map) => {
                let at = (cid as usize).checked_mul(2)?;
                let pair = map.get(at..at.checked_add(2)?)?;
                Some(u32::from(u16::from_be_bytes([pair[0], pair[1]])))
            }
            None => Some(cid),
        }
    }

    /// El glifo de un código: por su carácter o por su CID.
    fn glyph(
        &self,
        program: &Program,
        bytes: &[u8],
        code: u32,
        cid: u32,
        width: f64,
    ) -> Option<u32> {
        let Some(characters) = &self.characters else {
            return self.gid(program, cid);
        };
        let predefined = self.cmap.predefined_unicode(bytes);
        if let Program::Fallback(fallback) = program {
            return fallback.glyph(characters.text(code, cid, predefined)?, width);
        }
        if characters.by_cid && cid != u32::MAX {
            return self.gid(program, cid);
        }
        let unicode = characters.embedded(code, predefined)?;
        let cmaps = match program {
            Program::TrueType(f) => &f.cmaps,
            Program::Cff(_, cmaps) => cmaps,
            _ => return None,
        };
        cmaps.unicode.as_ref()?.get(&unicode).map(|&g| g.into())
    }

    fn vertical_metrics(&self, cid: u32, width: f64) -> Vertical {
        let (position, advance) = self.default_vertical;
        self.vertical.get(cid).unwrap_or(Vertical {
            advance,
            origin: (width / 2.0, position),
        })
    }
}

pub enum Mapping {
    /// Un byte por código: glifo y avance en em de cada uno.
    Simple(Box<[(Option<u32>, f64); 256]>),
    Composite(Box<Composite>),
}

/// Fuente con contornos.
pub struct OutlineFont {
    pub program: Program,
    pub mapping: Mapping,
}

/// Fuente Type 3: cada glifo es un flujo de contenido.
pub struct Type3Font {
    pub matrix: Matrix,
    /// Procedimiento y avance (en espacio de glifo) de cada código.
    pub glyphs: Box<[(Option<ObjRef>, f64); 256]>,
    pub resources: FormResources,
}

pub enum Kind {
    Outline(Box<OutlineFont>),
    Type3(Type3Font),
}

/// Lo que un código de la cadena pide pintar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shown {
    /// Bytes consumidos.
    pub len: usize,
    /// El espaciado de palabra solo va con el código de un byte 32.
    pub word_space: bool,
    /// Glifo (o código, en Type 3); `None` si no existe.
    pub glyph: Option<u32>,
    /// Avance horizontal en em.
    pub width: f64,
    pub vertical: Option<Vertical>,
}

pub struct PdfFont {
    pub kind: Kind,
    /// `BaseFont`, para nombrarla en los avisos.
    pub name: Arc<[u8]>,
    cache: Mutex<(HashMap<u32, Arc<PathData>>, usize)>,
}

impl std::fmt::Debug for PdfFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match &self.kind {
            Kind::Outline(_) => "contornos",
            Kind::Type3(_) => "Type3",
        };
        write!(f, "PdfFont({kind})")
    }
}

impl PdfFont {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            name: Arc::default(),
            cache: Mutex::default(),
        }
    }

    /// La fuente, con el `BaseFont` de su diccionario.
    pub fn named(mut self, dict: &Dict) -> Self {
        if let Some(Obj::Name(name)) = dict.get(b"BaseFont") {
            self.name = name.clone();
        }
        self
    }

    pub fn is_vertical(&self) -> bool {
        matches!(&self.kind, Kind::Outline(f)
            if matches!(&f.mapping, Mapping::Composite(c) if c.cmap.vertical))
    }

    /// Lee el primer código de `bytes`, que no puede estar vacío.
    pub fn show(&self, bytes: &[u8]) -> Shown {
        let simple = |glyph, width| Shown {
            len: 1,
            word_space: bytes[0] == 32,
            glyph,
            width,
            vertical: None,
        };
        match &self.kind {
            Kind::Type3(font) => {
                let (proc_ref, width) = font.glyphs[usize::from(bytes[0])];
                let glyph = proc_ref.map(|_| u32::from(bytes[0]));
                simple(glyph, width * font.matrix.a)
            }
            Kind::Outline(font) => match &font.mapping {
                Mapping::Simple(table) => {
                    let (glyph, width) = table[usize::from(bytes[0])];
                    simple(glyph, width)
                }
                Mapping::Composite(composite) => {
                    let (code, len, cid) = composite.cmap.next(bytes);
                    let width = composite.widths.get(cid);
                    let width = width.unwrap_or(composite.default_width);
                    let vertical = composite.cmap.vertical;
                    Shown {
                        len,
                        word_space: len == 1 && code == 32,
                        glyph: composite.glyph(&font.program, &bytes[..len], code, cid, width),
                        width,
                        vertical: vertical.then(|| composite.vertical_metrics(cid, width)),
                    }
                }
            },
        }
    }

    /// Si lo pedido es texto que no se va a ver por no haber con qué dibujarlo.
    pub fn lost(&self, glyph: Option<u32>) -> bool {
        let Kind::Outline(font) = &self.kind else {
            return false;
        };
        let visible = match (&font.program, glyph) {
            (Program::Fallback(f), Some(gid)) => f.is_visible(gid as usize),
            (Program::Substitute(f), Some(code)) => f.is_missing(code as usize),
            // Un código de una CIDFont del que no se sabe el carácter.
            (_, None) => {
                return matches!(&font.mapping, Mapping::Composite(c) if c.characters.is_some());
            }
            _ => false,
        };
        visible && glyph.is_some_and(|g| matches!(self.outline(g), Ok(Some(p)) if p.is_empty()))
    }

    /// Contorno de un glifo, de la caché o recién interpretado. `None` si el
    /// glifo no existe o la fuente no tiene contornos.
    pub fn outline(&self, gid: u32) -> Result<Option<Arc<PathData>>, Error> {
        let Kind::Outline(font) = &self.kind else {
            return Ok(None);
        };
        let count = match &font.program {
            Program::TrueType(f) => f.num_glyphs,
            Program::Cff(f, _) => f.glyph_count(),
            Program::Type1(_) => usize::MAX,
            Program::Substitute(_) => 256,
            Program::Fallback(_) => usize::MAX,
        };
        if gid as usize >= count {
            return Ok(None);
        }
        let poisoned = || Error::Invalid("caché de glifos inutilizable".into());
        if let Some(path) = self.cache.lock().map_err(|_| poisoned())?.0.get(&gid) {
            return Ok(Some(path.clone()));
        }
        let path = match font.program.outline(gid as usize) {
            // Un glifo dañado se salta; el resto de la página se dibuja.
            Err(Error::Invalid(_)) => PathData::default(),
            other => other?,
        };
        let path = Arc::new(path);
        if !path
            .points
            .iter()
            .all(|p| p.x.is_finite() && p.y.is_finite())
        {
            return Err(Error::Invalid("glifo con coordenadas no finitas".into()));
        }
        let mut cache = self.cache.lock().map_err(|_| poisoned())?;
        cache.1 += path.points.len() + 1;
        if cache.1 > MAX_CACHED_POINTS {
            return Err(Error::Invalid("fuente con demasiados contornos".into()));
        }
        cache.0.insert(gid, path.clone());
        Ok(Some(path))
    }
}
