//! Fuentes sin incrustar (ISO 32000, 9.6.2.2 y 9.6.6): las 14 estándar y las
//! demás se sustituyen por LiberationSans, con negrita y cursiva sintéticas y
//! el glifo ajustado a su anchura. Times, Courier y Symbol se dibujan con el
//! diseño de LiberationSans y sus propios avances.

use super::encoding::{BaseEncoding, name_to_unicode};
use super::load::{Encoding, load_encoding};
use super::metrics;
use super::synthetic;
use super::truetype::TrueTypeFont;
use super::{Kind, Mapping, OutlineFont, PdfFont, Program};
use crate::content::resources::{as_integer, as_number, get_optional};
use crate::document::Document;
use crate::error::Error;
use crate::scene::PathData;
use crate::syntax::{Dict, Obj};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

const FONT_BYTES: &[u8] = include_bytes!("../../assets/liberation-sans/LiberationSans-Regular.ttf");
const FIXED_PITCH: i64 = 1;
const SYMBOLIC: i64 = 4;
const ITALIC: i64 = 64;
/// Avance de Courier en todos sus glifos.
const COURIER_WIDTH: f64 = 0.6;
/// Fuentes sustituidas vivas por documento como máximo (unos 12 KiB cada una).
pub const MAX_SUBSTITUTES: usize = 4096;
/// Cuánto se puede estrechar o ensanchar un glifo para cuadrar su anchura.
const SQUEEZE: (f64, f64) = (0.3, 1.2);

fn liberation() -> Result<&'static TrueTypeFont, Error> {
    static FONT: OnceLock<Option<TrueTypeFont>> = OnceLock::new();
    FONT.get_or_init(|| TrueTypeFont::parse(FONT_BYTES.to_vec()).ok())
        .as_ref()
        .ok_or_else(|| Error::Invalid("la fuente incluida no se puede leer".into()))
}

fn glyph_for_unicode(font: &TrueTypeFont, unicode: u32) -> Option<u16> {
    font.cmaps.unicode.as_ref()?.get(&unicode).copied()
}

fn glyph_for_name(font: &TrueTypeFont, name: &str) -> Option<u16> {
    let by_unicode = name_to_unicode(name).and_then(|u| glyph_for_unicode(font, u));
    by_unicode.or_else(|| font.post_names.get(name.as_bytes()).copied())
}

/// Glifo de la fuente incluida para un código de StandardEncoding.
pub fn standard_glyph(code: u8) -> Option<u32> {
    let name = BaseEncoding::Standard.glyph_name(code)?;
    glyph_for_name(liberation().ok()?, name).map(u32::from)
}

/// Codificación propia de la fuente Symbol (anexo D.5), en Unicode. Solo los
/// códigos que tienen un carácter Unicode inequívoco.
fn symbol_unicode(code: u8) -> Option<u32> {
    const UPPER: &str = "ΑΒΧΔΕΦΓΗΙϑΚΛΜΝΟΠΘΡΣΤΥςΩΞΨΖ";
    const LOWER: &str = "αβχδεφγηιϕκλμνοπθρστυϖωξψζ";
    let letter = |set: &str, first: u8| set.chars().nth(usize::from(code - first));
    let c = match code {
        b'A'..=b'Z' => letter(UPPER, b'A')?,
        b'a'..=b'z' => letter(LOWER, b'a')?,
        0x22 => '∀',
        0x24 => '∃',
        0x27 => '∋',
        0x2a => '∗',
        0x2d => '−',
        0x40 => '≅',
        0x5c => '∴',
        0x5e => '⊥',
        0x7e => '∼',
        0x20..=0x3f | 0x5b | 0x5d | 0x5f | 0x7b..=0x7d => char::from(code),
        0xa3 => '≤',
        0xa5 => '∞',
        0xac => '←',
        0xad => '↑',
        0xae => '→',
        0xaf => '↓',
        0xb0 => '°',
        0xb1 => '±',
        0xb3 => '≥',
        0xb4 => '×',
        0xb6 => '∂',
        0xb7 => '•',
        0xb8 => '÷',
        0xb9 => '≠',
        0xbb => '≈',
        0xd5 => '∏',
        0xd6 => '√',
        0xe5 => '∑',
        0xf2 => '∫',
        _ => return None,
    };
    Some(u32::from(c))
}

/// Las figuras geométricas de ZapfDingbats (anexo D.6): código, nombre y
/// Unicode. El resto de sus glifos no está en la fuente incluida.
const DINGBATS: [(u8, &str, u32); 5] = [
    (0x20, "space", 0x20),
    (0x6c, "a71", 0x25cf),
    (0x6e, "a73", 0x25a0),
    (0x73, "a76", 0x25b2),
    (0x74, "a77", 0x25bc),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Text,
    Courier,
    /// Simbólica y desconocida: su codificación base no se sabe.
    Symbolic,
    Symbol,
    Dingbats,
}

struct Face {
    family: Family,
    bold: bool,
    italic: bool,
    /// Anchos sin `/Widths`, si no son los de la fuente incluida.
    widths: Option<&'static [u16; 315]>,
}

fn latin_widths(family: &str, bold: bool, italic: bool) -> Option<&'static [u16; 315]> {
    match (family, bold, italic) {
        ("helvetica" | "arial" | "arialmt", true, _) => Some(&metrics::HELVETICA_BOLD),
        (
            "times" | "timesroman" | "timesnewroman" | "timesnewromanps" | "timesnewromanpsmt",
            ..,
        ) => Some(match (bold, italic) {
            (false, false) => &metrics::TIMES_ROMAN,
            (true, false) => &metrics::TIMES_BOLD,
            (false, true) => &metrics::TIMES_ITALIC,
            (true, true) => &metrics::TIMES_BOLD_ITALIC,
        }),
        _ => None,
    }
}

/// Qué dicen `BaseFont` y `FontDescriptor` sobre la fuente que falta.
fn face(doc: &Document, dict: &Dict) -> Result<Face, Error> {
    let base = get_optional(doc, dict, b"BaseFont")?;
    let base = base.as_ref().and_then(Obj::as_name).unwrap_or_default();
    let mut name = String::from_utf8_lossy(base).to_ascii_lowercase();
    // Prefijo de subconjunto: seis letras y un `+`.
    if name.as_bytes().get(6) == Some(&b'+') {
        name.drain(..7);
    }
    let descriptor = match get_optional(doc, dict, b"FontDescriptor")? {
        Some(Obj::Dict(d)) => d,
        _ => Arc::default(),
    };
    let number = |key: &[u8]| -> Result<f64, Error> {
        get_optional(doc, &descriptor, key)?.map_or(Ok(0.0), |v| as_number(&v, "FontDescriptor"))
    };
    let flags = number(b"Flags")? as i64;
    let stem = name.split([',', '-']).next().unwrap_or_default();
    let family = match stem {
        "symbol" | "symbolmt" => Family::Symbol,
        "zapfdingbats" => Family::Dingbats,
        f if f.starts_with("courier") => Family::Courier,
        f => {
            let known = ["helvetica", "arial", "times"];
            let known = known.iter().any(|k| f.starts_with(k));
            let pictures = f.contains("dings") || f.contains("dingbat");
            // De una fuente de símbolos desconocida no se adivinan los glifos.
            let symbolic = !known && flags & SYMBOLIC != 0;
            if pictures || (symbolic && get_optional(doc, dict, b"Encoding")?.is_none()) {
                return Err(Error::Unsupported(format!("Font /{name} sin incrustar")));
            }
            if symbolic {
                Family::Symbolic
            } else if !known && flags & FIXED_PITCH != 0 {
                Family::Courier
            } else {
                Family::Text
            }
        }
    };
    let bold = ["bold", "black", "heavy"].iter().any(|w| name.contains(w));
    let italic = name.contains("italic") || name.contains("oblique");
    let bold = bold || number(b"FontWeight")? >= 600.0;
    let italic = italic || flags & ITALIC != 0 || number(b"ItalicAngle")? != 0.0;
    Ok(Face {
        family,
        bold,
        italic,
        widths: latin_widths(stem, bold, italic),
    })
}

/// Avance en em según las métricas estándar, si se conocen.
fn standard_width(face: &Face, encoding: &Encoding, code: u8) -> Option<f64> {
    let name = encoding.name(code);
    let name = name.map(|n| std::str::from_utf8(n).unwrap_or_default());
    let width = if face.family == Family::Symbol {
        let row = metrics::SYMBOL.iter().find(|row| match name {
            Some(name) => row.1 == name,
            None => row.0 == i16::from(code),
        });
        row?.2
    } else {
        let at = metrics::NAMES.binary_search(&name?).ok()?;
        face.widths?[at]
    };
    Some(f64::from(width) / 1000.0)
}

/// Lo que pide un código.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wanted {
    Nothing,
    /// Un glifo que la fuente incluida no tiene.
    Missing,
    Glyph(u16),
}

fn wanted(font: &TrueTypeFont, family: Family, encoding: &Encoding, code: u8) -> Wanted {
    let found = |gid: Option<u16>| gid.map_or(Wanted::Missing, Wanted::Glyph);
    let name = encoding.name(code);
    if name == Some(b".notdef") {
        return Wanted::Nothing;
    }
    let name = name.map(|n| std::str::from_utf8(n).unwrap_or_default());
    match (family, name) {
        (Family::Dingbats, name) => {
            let row = DINGBATS.iter().find(|row| match name {
                Some(name) => row.1 == name,
                None => row.0 == code,
            });
            found(row.and_then(|row| glyph_for_unicode(font, row.2)))
        }
        (_, Some(name)) => found(glyph_for_name(font, name)),
        (Family::Symbol, None) => {
            found(symbol_unicode(code).and_then(|u| glyph_for_unicode(font, u)))
        }
        (Family::Symbolic, None) => Wanted::Missing,
        (_, None) => Wanted::Nothing,
    }
}

/// Cómo se pinta un código: glifo de la fuente incluida, estrechado y movido.
#[derive(Clone, Copy)]
struct Cell {
    wanted: Wanted,
    scale: f64,
    shift: f64,
    width: f64,
}

/// Programa de una fuente sustituida: sus glifos son los códigos.
pub struct Substitute {
    font: &'static TrueTypeFont,
    cells: Box<[Cell; 256]>,
    bold: bool,
    italic: bool,
    _slot: Slot,
}

/// Plaza en la cuenta de fuentes sustituidas vivas del documento.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(live: &Arc<AtomicUsize>) -> Result<Self, Error> {
        let slot = Self(live.clone());
        if live.fetch_add(1, Ordering::Relaxed) >= MAX_SUBSTITUTES {
            return Err(Error::Unsupported(
                "demasiadas fuentes sin incrustar".into(),
            ));
        }
        Ok(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Substitute {
    pub fn advance(&self, code: usize) -> f64 {
        self.cells.get(code).map_or(0.0, |c| c.width)
    }

    pub fn outline(&self, code: usize) -> Result<PathData, Error> {
        let cell = self.cells.get(code);
        let cell = cell.ok_or_else(|| Error::Invalid("código fuera de rango".into()))?;
        let gid = match cell.wanted {
            Wanted::Glyph(gid) => gid,
            Wanted::Nothing => return Ok(PathData::default()),
            Wanted::Missing => {
                let what = format!("glifo del código {code} en una fuente sin incrustar");
                return Err(Error::Unsupported(what));
            }
        };
        let mut path = self.font.outline(usize::from(gid))?;
        if self.bold {
            synthetic::embolden(&mut path);
        }
        synthetic::place(&mut path, cell.scale, cell.shift, self.italic);
        Ok(path)
    }
}

/// `centred`: el glifo va en medio de su celda. Si no, su origen se queda en
/// el punto de texto, aunque la anchura pida más de lo que se puede estirar.
fn cell(font: &TrueTypeFont, wanted: Wanted, declared: Option<f64>, centred: bool) -> Cell {
    let natural = match wanted {
        Wanted::Glyph(gid) => font.advance(usize::from(gid)),
        _ => 0.0,
    };
    let width = declared.unwrap_or(natural);
    let scale = if natural > 0.0 && width > 0.0 {
        (width / natural).clamp(SQUEEZE.0, SQUEEZE.1)
    } else {
        1.0
    };
    let shift = if centred && natural > 0.0 {
        (width - natural * scale) / 2.0
    } else {
        0.0
    };
    Cell {
        wanted,
        scale,
        shift,
        width,
    }
}

/// `/Widths` de la fuente: como mucho se leen los 256 de los códigos posibles.
struct Declared {
    list: Obj,
    first: i64,
    missing: f64,
}

impl Declared {
    fn load(doc: &Document, dict: &Dict) -> Result<Option<Self>, Error> {
        let Some(list) = get_optional(doc, dict, b"Widths")? else {
            return Ok(None);
        };
        let first = get_optional(doc, dict, b"FirstChar")?;
        let first = first.map_or(Ok(0), |v| as_integer(&v, "FirstChar"))?;
        let missing = match get_optional(doc, dict, b"FontDescriptor")? {
            Some(Obj::Dict(d)) => get_optional(doc, &d, b"MissingWidth")?,
            _ => None,
        };
        let missing = missing.map_or(Ok(0.0), |v| as_number(&v, "MissingWidth"))?;
        Ok(Some(Self {
            list,
            first,
            missing,
        }))
    }

    /// Avance en em de un código.
    fn width(&self, doc: &Document, code: u8) -> Result<f64, Error> {
        let items = self.list.as_array();
        let items = items.ok_or_else(|| Error::Invalid("Widths no es array".into()))?;
        let index = i64::from(code).checked_sub(self.first);
        let item = index
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| items.get(i));
        let width = match item {
            Some(item) => as_number(&doc.deref(item)?, "Widths")?,
            None => self.missing,
        };
        Ok(width / 1000.0)
    }
}

/// Carga una fuente simple sin programa incrustado.
pub fn load(doc: &Document, dict: &Dict) -> Result<Arc<PdfFont>, Error> {
    let face = face(doc, dict)?;
    let slot = Slot::take(&doc.substitutes)?;
    let font = liberation()?;
    let mut encoding = load_encoding(doc, dict)?;
    if matches!(face.family, Family::Symbol | Family::Dingbats) {
        if encoding.base.is_some() {
            return Err(Error::Unsupported("Encoding de texto en Symbol".into()));
        }
    } else if encoding.base.is_none() && face.family != Family::Symbolic {
        encoding.base = Some(BaseEncoding::Standard);
    }
    let widths = Declared::load(doc, dict)?;
    let mut cells = Box::new([cell(font, Wanted::Nothing, None, false); 256]);
    let mut table = Box::new([(None, 0.0); 256]);
    for (code, (out, entry)) in (0..=255u8).zip(cells.iter_mut().zip(table.iter_mut())) {
        let wanted = wanted(font, face.family, &encoding, code);
        let courier = face.family == Family::Courier;
        let declared = match &widths {
            Some(w) => Some(w.width(doc, code)?),
            None if courier => Some(COURIER_WIDTH),
            None => standard_width(&face, &encoding, code),
        };
        // Courier en su celda de 600: las letras estrechas van en medio.
        let centred = courier && declared == Some(COURIER_WIDTH);
        *out = cell(font, wanted, declared, centred);
        let glyph = (wanted != Wanted::Nothing).then_some(u32::from(code));
        *entry = (glyph, out.width);
    }
    let program = Program::Substitute(Substitute {
        font,
        cells,
        bold: face.bold,
        italic: face.italic,
        _slot: slot,
    });
    Ok(Arc::new(PdfFont::new(Kind::Outline(Box::new(
        OutlineFont {
            program,
            mapping: Mapping::Simple(table),
        },
    )))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_standard_and_symbol_code_has_a_glyph_or_is_left_out() {
        let font = liberation().unwrap();
        for code in 0..=255u8 {
            if BaseEncoding::Standard.glyph_name(code).is_some() {
                assert!(standard_glyph(code).is_some(), "Standard {code:#x}");
            }
        }
        // Los códigos que se usan en fórmulas tienen que estar.
        for code in (b'A'..=b'Z').chain(b'a'..=b'z').chain([0xb1, 0xd6, 0xe5]) {
            let unicode = symbol_unicode(code).unwrap();
            assert!(
                glyph_for_unicode(font, unicode).is_some(),
                "Symbol {code:#x}"
            );
        }
        for (code, _, unicode) in DINGBATS {
            assert!(glyph_for_unicode(font, unicode).is_some(), "Zapf {code:#x}");
        }
        assert_eq!(symbol_unicode(b'D'), Some(0x394));
        assert_eq!(symbol_unicode(b'w'), Some(0x3c9));
        assert_eq!(symbol_unicode(b'z'), Some(0x3b6));
    }
}
