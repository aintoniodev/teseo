//! CIDFont sin programa que leer (sin incrustar o dañado): cada código se pasa a
//! carácter y se dibuja con la fuente incluida o, si no lo tiene, con una del
//! sistema, ajustado a la anchura que dice el PDF. Sin ninguna, queda el hueco.

use super::predefined::japan1_unicode;
use super::{standard, synthetic, system};
use crate::error::Error;
use crate::scene::PathData;
use crate::text::tounicode::ToUnicode;
use std::collections::HashMap;
use std::sync::Mutex;

/// Parejas distintas de carácter y anchura por fuente.
const MAX_GLYPHS: usize = 1 << 16;
/// Cuánto se puede estrechar o ensanchar un glifo para cuadrar su anchura.
pub const SQUEEZE: (f64, f64) = (0.3, 1.2);

/// Contorno de un carácter en una anchura de `width` em.
pub fn character(unicode: u32, width: Option<f64>, bold: bool, italic: bool) -> PathData {
    let found = standard::character(unicode).or_else(|| system::glyph(unicode));
    found.map_or_else(PathData::default, |glyph| fit(glyph, width, bold, italic))
}

/// Estrecha o ensancha un glifo y le da negrita y cursiva sintéticas.
pub fn fit(glyph: (PathData, f64), width: Option<f64>, bold: bool, italic: bool) -> PathData {
    let (mut path, natural) = glyph;
    let width = width.filter(|&w| w > 0.0).unwrap_or(natural);
    let scale = if natural > 0.0 {
        (width / natural).clamp(SQUEEZE.0, SQUEEZE.1)
    } else {
        1.0
    };
    if bold {
        synthetic::embolden(&mut path);
    }
    synthetic::place(&mut path, scale, 0.0, italic);
    path
}

/// De dónde sale el carácter de cada código.
#[derive(Default)]
pub struct Characters {
    pub to_unicode: Option<ToUnicode>,
    /// `ToUnicode /Identity-H`: el código es el carácter.
    pub identity: bool,
    /// Los CID son de Adobe-Japan1.
    pub japan1: bool,
}

impl Characters {
    pub fn known(&self) -> bool {
        self.to_unicode.is_some() || self.identity || self.japan1
    }

    /// `predefined` es lo que dice el CMap predefinido, si lo hay.
    pub fn get(&self, code: u32, cid: u32, predefined: Option<u32>) -> Option<u32> {
        let listed = self.to_unicode.as_ref().and_then(|map| map.get(code));
        let listed = listed.and_then(|text| text.chars().next()).map(u32::from);
        listed
            .or(predefined)
            .or_else(|| self.identity.then_some(code))
            .or_else(|| self.japan1.then(|| japan1_unicode(cid))?)
    }
}

/// Parejas de carácter y anchura vistas, y el glifo de cada una.
type Seen = (Vec<(u32, f64)>, HashMap<(u32, u64), u32>);

/// Programa de una CIDFont sustituida: sus glifos se numeran según se piden.
pub struct Fallback {
    glyphs: Mutex<Seen>,
    bold: bool,
    italic: bool,
}

impl Fallback {
    pub fn new(bold: bool, italic: bool) -> Self {
        Self {
            glyphs: Mutex::default(),
            bold,
            italic,
        }
    }

    pub fn glyph(&self, unicode: u32, width: f64) -> Option<u32> {
        let mut seen = self.glyphs.lock().ok()?;
        let key = (unicode, width.to_bits());
        if let Some(&gid) = seen.1.get(&key) {
            return Some(gid);
        }
        let gid = u32::try_from(seen.0.len()).ok()?;
        if seen.0.len() >= MAX_GLYPHS {
            return None;
        }
        seen.0.push((unicode, width));
        seen.1.insert(key, gid);
        Some(gid)
    }

    fn entry(&self, gid: usize) -> Result<(u32, f64), Error> {
        let seen = self.glyphs.lock().ok();
        let found = seen.and_then(|s| s.0.get(gid).copied());
        found.ok_or_else(|| Error::Invalid("glifo sustituto desconocido".into()))
    }

    pub fn advance(&self, gid: usize) -> f64 {
        self.entry(gid).map_or(0.0, |e| e.1)
    }

    pub fn outline(&self, gid: usize) -> Result<PathData, Error> {
        let (unicode, width) = self.entry(gid)?;
        Ok(character(unicode, Some(width), self.bold, self.italic))
    }
}
