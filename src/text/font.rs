//! Lo que la extracción necesita de una fuente: dónde acaba cada código, cuánto
//! avanza y qué texto es. Reutiliza `PdfFont` cuando la fuente se puede cargar
//! y, si no (por ejemplo, sin programa incrustado), lee las métricas del
//! diccionario.

use super::tounicode::ToUnicode;
use super::unicode::glyph_name_text;
use crate::content::resources::{get_optional, parse_number_array};
use crate::document::Document;
use crate::error::Error;
use crate::fonts::cmap::CMap;
use crate::fonts::encoding::BaseEncoding;
use crate::fonts::{Kind, PdfFont, Program, Vertical};
use crate::syntax::{Dict, Obj};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Arriba y abajo de la caja de un glifo, en em, cuando la fuente no dice.
const DEFAULT_ASCENT: f64 = 0.95;
const DEFAULT_DESCENT: f64 = -0.25;

/// Un código leído de una cadena.
pub struct TextGlyph {
    pub len: usize,
    /// Avance horizontal en em.
    pub width: f64,
    /// El espaciado de palabra solo va con el código de un byte 32.
    pub word_space: bool,
    pub text: String,
    pub vertical: Option<Vertical>,
}

pub struct TextFont {
    pdf: Option<Arc<PdfFont>>,
    to_unicode: Option<ToUnicode>,
    /// Texto de cada código de una fuente simple, por su codificación.
    names: Option<Vec<Option<String>>>,
    /// De glifo a Unicode, invirtiendo la `cmap` del programa incrustado.
    inverse: OnceLock<HashMap<u32, u32>>,
    composite: bool,
    cmap: Option<CMap>,
    simple_widths: Option<(i64, Vec<f64>)>,
    missing_width: f64,
    default_width: f64,
    cid_widths: Vec<(u32, u32, f64)>,
    monospaced: bool,
    pub ascent: f64,
    pub descent: f64,
}

fn dict_of(doc: &Document, dict: &Dict, key: &[u8]) -> Result<Option<Arc<Dict>>, Error> {
    Ok(match get_optional(doc, dict, key)? {
        Some(Obj::Dict(d)) => Some(d),
        _ => None,
    })
}

fn numbers(doc: &Document, dict: &Dict, key: &[u8]) -> Option<Vec<f64>> {
    let list = get_optional(doc, dict, key).ok()??;
    parse_number_array(doc, &list, "métrica").ok()
}

fn number(doc: &Document, dict: &Dict, key: &[u8]) -> Option<f64> {
    get_optional(doc, dict, key).ok()??.as_f64()
}

/// `W` de una fuente CID: `c [w ...]` o `c1 c2 w`.
fn cid_widths(doc: &Document, cid: &Dict) -> Vec<(u32, u32, f64)> {
    let mut out = Vec::new();
    let Ok(Some(list)) = get_optional(doc, cid, b"W") else {
        return out;
    };
    let Some(items) = list.as_array() else {
        return out;
    };
    let num = |o: &Obj| doc.deref(o).ok().and_then(|v| v.as_f64());
    let mut rest = items;
    while let [first, second, tail @ ..] = rest {
        let (Some(first), Ok(second)) = (num(first), doc.deref(second)) else {
            break;
        };
        let first = first.max(0.0) as u32;
        if let Some(values) = second.as_array() {
            for (i, v) in (0u32..).zip(values) {
                let at = first.saturating_add(i);
                out.push((at, at, num(v).unwrap_or(0.0) / 1000.0));
            }
            rest = tail;
        } else if let ([width, ..], Some(last)) = (tail, second.as_f64()) {
            let width = num(width).unwrap_or(0.0) / 1000.0;
            out.push((first, last.max(0.0) as u32, width));
            rest = &tail[1..];
        } else {
            break;
        }
        if out.len() > 1 << 17 {
            break;
        }
    }
    out
}

/// Codificación de una fuente simple: base y `Differences`.
fn simple_names(doc: &Document, dict: &Dict, truetype: bool) -> Vec<Option<String>> {
    let mut base = None;
    let mut differences: Vec<(usize, String)> = Vec::new();
    match get_optional(doc, dict, b"Encoding").ok().flatten() {
        Some(Obj::Name(name)) => base = BaseEncoding::from_name(&name),
        Some(Obj::Dict(d)) => {
            if let Ok(Some(Obj::Name(name))) = get_optional(doc, &d, b"BaseEncoding") {
                base = BaseEncoding::from_name(&name);
            }
            if let Ok(Some(list)) = get_optional(doc, &d, b"Differences") {
                differences = read_differences(doc, &list);
            }
        }
        _ => {}
    }
    let base = base.unwrap_or(if truetype {
        BaseEncoding::WinAnsi
    } else {
        BaseEncoding::Standard
    });
    (0..256usize)
        .map(|code| {
            let named = differences
                .iter()
                .rfind(|d| d.0 == code)
                .map(|d| d.1.clone());
            let name = named.or_else(|| base.glyph_name(code as u8).map(str::to_string))?;
            glyph_name_text(&name)
        })
        .collect()
}

fn read_differences(doc: &Document, list: &Obj) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut code = 0usize;
    for item in list.as_array().unwrap_or(&[]).iter().take(4096) {
        match doc.deref(item) {
            Ok(Obj::Name(name)) => {
                out.push((code, String::from_utf8_lossy(&name).into_owned()));
                code += 1;
            }
            Ok(other) => {
                code = other
                    .as_i64()
                    .map_or(code, |n| n.clamp(0, 1 << 16) as usize)
            }
            Err(_) => {}
        }
    }
    out
}

fn load_cmap(doc: &Document, dict: &Dict) -> Option<CMap> {
    match get_optional(doc, dict, b"Encoding").ok()?? {
        Obj::Name(name) => Some(CMap::identity(name.ends_with(b"V"))),
        Obj::Stream(stream) => CMap::parse(&doc.stream_data_vec(&stream).ok()?).ok(),
        _ => None,
    }
}

impl TextFont {
    pub fn load(doc: &Document, obj: &Obj) -> Result<Self, Error> {
        let resolved = doc.deref(obj)?;
        let dict = resolved
            .as_dict()
            .ok_or_else(|| Error::Invalid("fuente sin diccionario".into()))?;
        let subtype = get_optional(doc, dict, b"Subtype")?;
        let subtype = subtype.as_ref().and_then(Obj::as_name).unwrap_or(b"");
        let composite = subtype == b"Type0";
        let pdf = crate::fonts::load::load(doc, dict, subtype).ok().flatten();
        let to_unicode = match get_optional(doc, dict, b"ToUnicode") {
            Ok(Some(Obj::Stream(s))) => doc.stream_data_vec(&s).ok(),
            _ => None,
        };
        let descendant = if composite {
            descendant(doc, dict)
        } else {
            None
        };
        let metrics = descendant.as_deref().unwrap_or(dict);
        let descriptor = dict_of(doc, metrics, b"FontDescriptor")?;
        let (ascent, descent) =
            descriptor
                .as_deref()
                .map_or((DEFAULT_ASCENT, DEFAULT_DESCENT), |d| {
                    let up = number(doc, d, b"Ascent").map(|a| a / 1000.0);
                    let down = number(doc, d, b"Descent").map(|a| a / 1000.0);
                    (
                        up.filter(|a| (0.5..=1.3).contains(a))
                            .unwrap_or(DEFAULT_ASCENT),
                        down.filter(|a| (-0.6..=-0.05).contains(a))
                            .unwrap_or(DEFAULT_DESCENT),
                    )
                });
        let base = get_optional(doc, dict, b"BaseFont")?;
        let monospaced = base
            .as_ref()
            .and_then(Obj::as_name)
            .is_some_and(|n| String::from_utf8_lossy(n).contains("Courier"));
        let widths = numbers(doc, dict, b"Widths").map(|w| {
            let first = number(doc, dict, b"FirstChar").unwrap_or(0.0) as i64;
            (first, w)
        });
        let truetype = subtype == b"TrueType";
        Ok(Self {
            pdf,
            to_unicode: to_unicode.map(|d| ToUnicode::parse(&d)),
            names: (!composite).then(|| simple_names(doc, dict, truetype)),
            inverse: OnceLock::new(),
            composite,
            cmap: if composite {
                load_cmap(doc, dict)
            } else {
                None
            },
            simple_widths: widths,
            missing_width: descriptor
                .as_deref()
                .and_then(|d| number(doc, d, b"MissingWidth"))
                .unwrap_or(0.0)
                / 1000.0,
            default_width: number(doc, metrics, b"DW").unwrap_or(1000.0) / 1000.0,
            cid_widths: if composite {
                cid_widths(doc, metrics)
            } else {
                Vec::new()
            },
            monospaced,
            ascent,
            descent,
        })
    }

    /// Una fuente que no se pudo leer: cada byte es un código y avanza media em.
    pub fn fallback() -> Self {
        Self {
            pdf: None,
            to_unicode: None,
            names: Some(simple_names_default()),
            inverse: OnceLock::new(),
            composite: false,
            cmap: None,
            simple_widths: None,
            missing_width: 0.5,
            default_width: 0.5,
            cid_widths: Vec::new(),
            monospaced: false,
            ascent: DEFAULT_ASCENT,
            descent: DEFAULT_DESCENT,
        }
    }

    pub fn is_vertical(&self) -> bool {
        self.pdf.as_ref().is_some_and(|p| p.is_vertical())
    }

    /// Lee el primer código de `bytes`, que no puede estar vacío.
    pub fn read(&self, bytes: &[u8]) -> TextGlyph {
        let (len, code, width, word_space, vertical, gid) = self.layout(bytes);
        let text = self.text(code, gid);
        TextGlyph {
            len,
            width,
            word_space,
            text,
            vertical,
        }
    }

    #[allow(clippy::type_complexity)]
    fn layout(&self, bytes: &[u8]) -> (usize, u32, f64, bool, Option<Vertical>, Option<u32>) {
        if let Some(pdf) = &self.pdf {
            let shown = pdf.show(bytes);
            let code = bytes[..shown.len.min(bytes.len())]
                .iter()
                .take(4)
                .fold(0u32, |acc, &b| acc << 8 | u32::from(b));
            return (
                shown.len,
                code,
                shown.width,
                shown.word_space,
                shown.vertical,
                shown.glyph,
            );
        }
        if self.composite {
            let (code, len, cid) = match &self.cmap {
                Some(cmap) => cmap.next(bytes),
                None => {
                    let len = bytes.len().min(2);
                    let code = bytes[..len]
                        .iter()
                        .fold(0u32, |a, &b| a << 8 | u32::from(b));
                    (code, len, code)
                }
            };
            let width = self.cid_width(cid);
            return (len, code, width, len == 1 && code == 32, None, None);
        }
        let code = bytes[0];
        (
            1,
            u32::from(code),
            self.simple_width(code),
            code == 32,
            None,
            None,
        )
    }

    fn cid_width(&self, cid: u32) -> f64 {
        let after = self.cid_widths.partition_point(|r| r.0 <= cid);
        let found = self.cid_widths[..after]
            .iter()
            .rev()
            .take(4)
            .find(|r| cid <= r.1);
        found.map_or(self.default_width, |r| r.2)
    }

    fn simple_width(&self, code: u8) -> f64 {
        if let Some((first, list)) = &self.simple_widths {
            let at = i64::from(code) - first;
            let found = usize::try_from(at).ok().and_then(|i| list.get(i));
            return found.map_or(self.missing_width, |w| w / 1000.0);
        }
        if self.monospaced {
            return 0.6;
        }
        let glyph = crate::font::glyph_for_code(code);
        crate::font::advance(glyph) / 1000.0
    }

    /// Texto de un código: `ToUnicode`, la codificación, la `cmap` invertida.
    fn text(&self, code: u32, gid: Option<u32>) -> String {
        if let Some(text) = self.to_unicode.as_ref().and_then(|t| t.get(code)) {
            return text;
        }
        let named = self
            .names
            .as_ref()
            .and_then(|n| n.get(code as usize)?.clone());
        if let Some(text) = named {
            return text;
        }
        let by_glyph = gid.and_then(|g| self.inverse().get(&g).copied());
        by_glyph.and_then(char::from_u32).map_or_else(
            || {
                if code == 32 {
                    " ".into()
                } else {
                    "\u{fffd}".into()
                }
            },
            String::from,
        )
    }

    fn inverse(&self) -> &HashMap<u32, u32> {
        self.inverse.get_or_init(|| {
            let mut out: HashMap<u32, u32> = HashMap::new();
            let Some(pdf) = &self.pdf else { return out };
            let Kind::Outline(font) = &pdf.kind else {
                return out;
            };
            let cmaps = match &font.program {
                Program::TrueType(f) => &f.cmaps,
                Program::Cff(_, cmaps) => cmaps,
                Program::Type1(_) | Program::Substitute(_) | Program::Fallback(_) => return out,
            };
            for (&unicode, &gid) in cmaps.unicode.iter().flatten() {
                let slot = out.entry(u32::from(gid)).or_insert(unicode);
                *slot = (*slot).min(unicode);
            }
            out
        })
    }
}

fn simple_names_default() -> Vec<Option<String>> {
    (0..256usize)
        .map(|c| {
            BaseEncoding::WinAnsi
                .glyph_name(c as u8)
                .and_then(glyph_name_text)
        })
        .collect()
}

fn descendant(doc: &Document, dict: &Dict) -> Option<Arc<Dict>> {
    let list = get_optional(doc, dict, b"DescendantFonts").ok()??;
    let first = doc.deref(list.as_array()?.first()?).ok()?;
    match first {
        Obj::Dict(d) => Some(d),
        _ => None,
    }
}
