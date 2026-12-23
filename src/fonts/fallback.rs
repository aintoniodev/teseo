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
    /// El programa incrustado elige el glifo por CID cuando se conoce.
    pub by_cid: bool,
}

impl Characters {
    pub fn known(&self) -> bool {
        self.to_unicode.is_some() || self.identity || self.japan1
    }

    /// El texto de un código, que puede ser de varias letras. `predefined` es
    /// lo que dice el CMap predefinido, si lo hay.
    pub fn text(&self, code: u32, cid: u32, predefined: Option<u32>) -> Option<String> {
        let one = |unicode: u32| char::from_u32(unicode).map(String::from);
        self.listed(code)
            .or_else(|| one(predefined?))
            .or_else(|| one(self.identity.then_some(code)?))
            .or_else(|| one(self.japan1.then(|| japan1_unicode(cid))??))
    }

    /// El carácter con que elegir glifo en un programa incrustado: manda el
    /// CMap, que es de donde sale el CID (ISO 32000, 9.7.4.2), y de varias
    /// letras solo vale una ligadura que exista como carácter.
    pub fn embedded(&self, code: u32, predefined: Option<u32>) -> Option<u32> {
        predefined.or_else(|| {
            let text = self.listed(code)?;
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(only), None) => Some(u32::from(only)),
                _ => ligature(&text),
            }
        })
    }

    fn listed(&self, code: u32) -> Option<String> {
        let text = self.to_unicode.as_ref()?.get(code)?;
        (!text.is_empty()).then(|| text.chars().take(MAX_LETTERS).collect())
    }
}

/// Letras que un código puede dibujar.
const MAX_LETTERS: usize = 8;

fn ligature(text: &str) -> Option<u32> {
    Some(match text {
        "ff" => 0xfb00,
        "fi" => 0xfb01,
        "fl" => 0xfb02,
        "ffi" => 0xfb03,
        "ffl" => 0xfb04,
        _ => return None,
    })
}

/// Contorno de un texto en `width` em: la ligadura si la fuente incluida la
/// tiene y, si no, las letras seguidas y repartidas en la anchura.
pub fn word(text: &str, width: f64, bold: bool, italic: bool) -> PathData {
    let mut letters = text.chars();
    if let (Some(only), None) = (letters.next(), letters.next()) {
        return character(u32::from(only), Some(width), bold, italic);
    }
    if let Some(glyph) = ligature(text).and_then(standard::character) {
        return fit(glyph, Some(width), bold, italic);
    }
    let find = |c: char| {
        let unicode = u32::from(c);
        standard::character(unicode).or_else(|| system::glyph(unicode))
    };
    let glyphs: Vec<_> = text.chars().map(find).collect();
    // Con una letra que no está, mejor el hueco que media palabra.
    let Some(glyphs) = glyphs.into_iter().collect::<Option<Vec<_>>>() else {
        return PathData::default();
    };
    let natural: f64 = glyphs.iter().map(|g| g.1).sum();
    let scale = if natural > 0.0 && width > 0.0 {
        (width / natural).clamp(SQUEEZE.0, SQUEEZE.1)
    } else {
        1.0
    };
    let mut out = PathData::default();
    let mut at = 0.0;
    for (mut path, advance) in glyphs {
        if bold {
            synthetic::embolden(&mut path);
        }
        synthetic::place(&mut path, scale, at, italic);
        out.verbs.extend(path.verbs);
        out.points.extend(path.points);
        at += advance * scale;
    }
    out
}

/// Parejas de texto y anchura vistas, y el glifo de cada una.
type Seen = (Vec<(String, f64)>, HashMap<(String, u64), u32>);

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

    pub fn glyph(&self, text: String, width: f64) -> Option<u32> {
        let mut seen = self.glyphs.lock().ok()?;
        let key = (text, width.to_bits());
        if let Some(&gid) = seen.1.get(&key) {
            return Some(gid);
        }
        let gid = u32::try_from(seen.0.len()).ok()?;
        if seen.0.len() >= MAX_GLYPHS {
            return None;
        }
        seen.0.push((key.0.clone(), width));
        seen.1.insert(key, gid);
        Some(gid)
    }

    fn entry(&self, gid: usize) -> Result<(String, f64), Error> {
        let seen = self.glyphs.lock().ok();
        let found = seen.and_then(|s| s.0.get(gid).cloned());
        found.ok_or_else(|| Error::Invalid("glifo sustituto desconocido".into()))
    }

    /// Si el glifo debería verse: no es un espacio.
    pub fn is_visible(&self, gid: usize) -> bool {
        let entry = self.entry(gid);
        entry.is_ok_and(|e| !e.0.chars().all(|c| c.is_whitespace() || c.is_control()))
    }

    pub fn advance(&self, gid: usize) -> f64 {
        self.entry(gid).map_or(0.0, |e| e.1)
    }

    pub fn outline(&self, gid: usize) -> Result<PathData, Error> {
        let (text, width) = self.entry(gid)?;
        Ok(word(&text, width, self.bold, self.italic))
    }
}
