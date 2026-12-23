//! Fuentes sin incrustar (ISO 32000, 9.6.2.2 y 9.6.6): las 14 estándar y las
//! demás se sustituyen por LiberationSans, con negrita y cursiva sintéticas;
//! por TeX Gyre Termes si tienen remates, por TeX Gyre Heros Condensed si son
//! estrechas y por Heros Bold si son Helvetica o Arial en negra (`included`).
//! El glifo se ajusta a su anchura. Courier y Symbol se dibujan con el diseño
//! de LiberationSans y sus propios avances.

use super::dingbats;
use super::encoding::{BaseEncoding, name_to_unicode};
use super::fallback::{self, SQUEEZE};
use super::included::{self, Faces, Gid};
use super::load::{Encoding, load_encoding};
use super::metrics;
use super::synthetic;
use super::system::{self, Pictures};
use super::truetype::TrueTypeFont;
use super::{Kind, Mapping, OutlineFont, PdfFont, Program};
use crate::content::resources::{as_integer, as_number, get_optional};
use crate::document::Document;
use crate::error::Error;
use crate::scene::PathData;
use crate::syntax::{Dict, Obj};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const FIXED_PITCH: i64 = 1;
const SERIF: i64 = 2;
const SYMBOLIC: i64 = 4;
const ITALIC: i64 = 64;
/// Avance de Courier en todos sus glifos.
const COURIER_WIDTH: f64 = 0.6;
/// Fuentes sustituidas vivas por documento como máximo (unos 12 KiB cada una).
pub const MAX_SUBSTITUTES: usize = 4096;
/// Avance de un glifo que solo está en las fuentes del sistema, sin `/Widths`.
const MISSING_WIDTH: f64 = 0.5;

/// Contorno y avance de un carácter en la fuente incluida, si lo tiene.
pub fn character(unicode: u32) -> Option<(PathData, f64)> {
    let font = included::sans().ok()?;
    let gid = usize::from(glyph_for_unicode(font, unicode)?);
    Some((font.outline(gid).ok()?, font.advance(gid)))
}

fn glyph_for_unicode(font: &TrueTypeFont, unicode: u32) -> Option<u16> {
    font.cmaps.unicode.as_ref()?.get(&unicode).copied()
}

/// Unicode de un nombre de glifo: de la lista o, si no está, el que le da la
/// fuente incluida, que trae los nombres que el recorte con remates no lleva.
fn unicode_of(name: &str) -> Option<u32> {
    name_to_unicode(name).or_else(|| {
        let sans = included::sans().ok()?;
        let gid = sans.post_names.get(name.as_bytes())?;
        let cmap = sans.cmaps.unicode.iter().flatten();
        cmap.filter(|&(_, g)| g == gid).map(|(&u, _)| u).min()
    })
}

fn glyph_for_name(faces: &Faces, name: &str) -> Option<Gid> {
    let by_unicode = unicode_of(name).and_then(|u| faces.by_unicode(u));
    by_unicode.or_else(|| faces.by_name(name.as_bytes()))
}

/// Glifo de la fuente incluida para un código de StandardEncoding.
pub fn standard_glyph(code: u8) -> Option<u32> {
    let name = BaseEncoding::Standard.glyph_name(code)?;
    match glyph_for_name(&Faces::plain().ok()?, name)? {
        Gid::Main(gid) | Gid::Spare(gid) => Some(u32::from(gid)),
    }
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Text,
    Courier,
    /// Simbólica y desconocida: su codificación base no se sabe.
    Symbolic,
    /// De dibujos y desconocida: ninguna codificación de texto le vale.
    Marks,
    Symbol,
    Dingbats,
    /// Wingdings y Webdings: solo están en el sistema.
    Pictures(Pictures),
}

struct Face {
    family: Family,
    bold: bool,
    italic: bool,
    serif: bool,
    /// Estrecha y sin remates: Arial Narrow, las «Condensed» e Impact.
    narrow: bool,
    /// Helvetica o Arial en negra.
    heavy_sans: bool,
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

/// La clase de fuente que falta, por su nombre y sus marcas.
fn family(name: &str, stem: &str, flags: i64) -> Family {
    let bare = stem.replace(' ', "");
    // Las variantes de ITC y de otros son la misma fuente.
    if name.replace(' ', "").contains("zapfdingbats") {
        return Family::Dingbats;
    }
    // Por el nombre exacto: Wingdings 2 y 3 tienen otros signos.
    match bare.trim_end_matches("regular").trim_end_matches("mt") {
        "symbol" => Family::Symbol,
        "wingdings" => Family::Pictures(Pictures::Wingdings),
        "wingdings2" => Family::Pictures(Pictures::Wingdings2),
        "wingdings3" => Family::Pictures(Pictures::Wingdings3),
        "webdings" => Family::Pictures(Pictures::Webdings),
        f if f.starts_with("courier") => Family::Courier,
        f => {
            let known = ["helvetica", "arial", "times"];
            let known = known.iter().any(|k| f.starts_with(k));
            // De una fuente de símbolos desconocida no se adivinan los glifos.
            if ["dings", "dingbat", "marlett"]
                .iter()
                .any(|k| f.contains(k))
            {
                Family::Marks
            } else if !known && flags & SYMBOLIC != 0 {
                Family::Symbolic
            } else if !known && flags & FIXED_PITCH != 0 {
                Family::Courier
            } else {
                Family::Text
            }
        }
    }
}

/// Por el nombre (en minúsculas) o por `FontStretch`.
fn is_narrow(name: &str, stretch: &[u8]) -> bool {
    ["narrow", "condensed", "-cond", "impact"]
        .iter()
        .any(|w| name.contains(w))
        || stretch.ends_with(b"Condensed")
}

impl Face {
    fn faces(&self) -> Result<Faces, Error> {
        if self.serif {
            Faces::serif(self.bold, self.italic)
        } else if self.narrow {
            Faces::condensed(self.bold)
        } else if self.heavy_sans {
            Faces::sans_bold()
        } else {
            Faces::plain()
        }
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
    let family = family(&name, stem, flags);
    // Impact solo existe en negra.
    let bold = ["bold", "black", "heavy", "impact"]
        .iter()
        .any(|w| name.contains(w));
    let italic = name.contains("italic") || name.contains("oblique");
    let bold = bold || number(b"FontWeight")? >= 600.0;
    let italic = italic || flags & ITALIC != 0 || number(b"ItalicAngle")? != 0.0;
    let text = matches!(family, Family::Text | Family::Symbolic | Family::Marks);
    // Times y las desconocidas que dicen tener remates.
    let serif = text
        && (stem.starts_with("times")
            || (flags & SERIF != 0
                && !stem.starts_with("helvetica")
                && !stem.starts_with("arial")));
    let stretch = get_optional(doc, &descriptor, b"FontStretch")?;
    let stretch = stretch.as_ref().and_then(Obj::as_name).unwrap_or_default();
    let narrow = family == Family::Text && !serif && is_narrow(&name, stretch);
    Ok(Face {
        family,
        bold,
        italic,
        serif,
        narrow,
        heavy_sans: bold
            && !serif
            && !narrow
            && (stem.starts_with("helvetica") || stem.starts_with("arial")),
        // Las métricas estándar no son las de una estrecha.
        widths: latin_widths(stem, bold, italic).filter(|_| !narrow),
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
    } else if face.family == Family::Dingbats {
        match dingbats::find(name, code) {
            Some(row) => row.2,
            None => {
                Some(dingbats::WIDTHS[usize::from(code)]).filter(|&w| w > 0 && name.is_none())?
            }
        }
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
    /// Un carácter que la fuente incluida no tiene (0: no se sabe cuál).
    Missing(u32),
    Glyph(Gid),
    /// Una figura de ZapfDingbats, por su fila en `metrics::DINGBATS`.
    Dingbat(usize),
}

fn wanted(faces: &Faces, family: Family, encoding: &Encoding, code: u8) -> Wanted {
    let found = |gid: Option<Gid>, unicode: Option<u32>| {
        gid.map_or_else(|| Wanted::Missing(unicode.unwrap_or(0)), Wanted::Glyph)
    };
    let name = encoding.name(code);
    if name == Some(b".notdef") {
        return Wanted::Nothing;
    }
    let name = name.map(|n| std::str::from_utf8(n).unwrap_or_default());
    match (family, name) {
        (Family::Dingbats, name) => dingbats::index(name, code).map_or_else(
            || Wanted::Missing(dingbats::unicode(code).unwrap_or(0)),
            Wanted::Dingbat,
        ),
        (Family::Pictures(_), _) => Wanted::Missing(0),
        (_, Some(name)) => found(glyph_for_name(faces, name), unicode_of(name)),
        (Family::Symbol, None) => {
            let unicode = symbol_unicode(code);
            let gid = unicode.and_then(|u| faces.by_unicode(u));
            found(gid, unicode)
        }
        (Family::Symbolic | Family::Marks, None) => Wanted::Missing(0),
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
    faces: Faces,
    cells: Box<[Cell; 256]>,
    bold: bool,
    italic: bool,
    pictures: Option<Pictures>,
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

    /// Lo que no está en la fuente incluida, de una del sistema o en hueco.
    fn missing(&self, code: usize, unicode: u32, width: f64) -> PathData {
        if let (Some(font), Ok(code)) = (self.pictures, u8::try_from(code)) {
            let found = system::picture(font, code);
            return found.map_or_else(PathData::default, |glyph| {
                fallback::fit(glyph, Some(width), false, false)
            });
        }
        if unicode == 0 {
            return PathData::default();
        }
        fallback::character(unicode, Some(width), self.bold, self.italic)
    }

    /// Si el código pide algo que la fuente incluida no tiene.
    pub fn is_missing(&self, code: usize) -> bool {
        let cell = self.cells.get(code);
        cell.is_some_and(|c| matches!(c.wanted, Wanted::Missing(_)))
    }

    pub fn outline(&self, code: usize) -> Result<PathData, Error> {
        let cell = self.cells.get(code);
        let cell = cell.ok_or_else(|| Error::Invalid("código fuera de rango".into()))?;
        let (mut path, bold, italic) = match cell.wanted {
            Wanted::Glyph(gid) => self.faces.outline(gid)?,
            Wanted::Dingbat(row) => (dingbats::outline(row), true, true),
            Wanted::Nothing => return Ok(PathData::default()),
            Wanted::Missing(unicode) => return Ok(self.missing(code, unicode, cell.width)),
        };
        if self.bold && bold {
            synthetic::embolden(&mut path);
        }
        synthetic::place(&mut path, cell.scale, cell.shift, self.italic && italic);
        Ok(path)
    }
}

/// `centred`: el glifo va en medio de su celda. Si no, su origen se queda en
/// el punto de texto, aunque la anchura pida más de lo que se puede estirar.
fn cell(faces: &Faces, wanted: Wanted, declared: Option<f64>, centred: bool) -> Cell {
    let natural = match wanted {
        Wanted::Glyph(gid) => faces.advance(gid),
        Wanted::Dingbat(row) => dingbats::advance(row),
        _ => 0.0,
    };
    let missing = matches!(wanted, Wanted::Missing(_));
    let width = declared.unwrap_or(if missing { MISSING_WIDTH } else { natural });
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
    let faces = face.faces()?;
    let mut encoding = load_encoding(doc, dict)?;
    if matches!(
        face.family,
        Family::Symbol | Family::Dingbats | Family::Pictures(_) | Family::Marks
    ) {
        // Su codificación es la suya; una de texto no les dice nada.
        encoding.base = None;
    } else if encoding.base.is_none() && face.family != Family::Symbolic {
        // Una simbólica desconocida no dice qué es cada código: mejor el hueco.
        encoding.base = Some(BaseEncoding::Standard);
    }
    let widths = Declared::load(doc, dict)?;
    let mut cells = Box::new([cell(&faces, Wanted::Nothing, None, false); 256]);
    let mut table = Box::new([(None, 0.0); 256]);
    for (code, (out, entry)) in (0..=255u8).zip(cells.iter_mut().zip(table.iter_mut())) {
        let wanted = wanted(&faces, face.family, &encoding, code);
        let courier = face.family == Family::Courier;
        let declared = match &widths {
            Some(w) => Some(w.width(doc, code)?),
            None if courier => Some(COURIER_WIDTH),
            // `.notdef` no se pinta pero avanza como el espacio.
            None if encoding.name(code) == Some(b".notdef") => {
                Some(standard_width(&face, &encoding, b' ').unwrap_or_else(|| {
                    glyph_for_name(&faces, "space").map_or(0.0, |g| faces.advance(g))
                }))
            }
            None => standard_width(&face, &encoding, code),
        };
        // Courier en su celda de 600: las letras estrechas van en medio.
        let centred = courier && declared == Some(COURIER_WIDTH);
        *out = cell(&faces, wanted, declared, centred);
        let glyph = (wanted != Wanted::Nothing).then_some(u32::from(code));
        *entry = (glyph, out.width);
    }
    let program = Program::Substitute(Substitute {
        faces,
        cells,
        bold: face.bold,
        italic: face.italic,
        pictures: match face.family {
            Family::Pictures(font) => Some(font),
            _ => None,
        },
        _slot: slot,
    });
    let kind = Kind::Outline(Box::new(OutlineFont {
        program,
        mapping: Mapping::Simple(table),
    }));
    Ok(Arc::new(PdfFont::new(kind).named(dict)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_fonts_are_told_apart_by_their_exact_name() {
        let pictures = |name: &str| match family(name, name.split('-').next().unwrap(), 4) {
            Family::Pictures(font) => Some(font),
            _ => None,
        };
        assert_eq!(pictures("wingdings"), Some(Pictures::Wingdings));
        assert_eq!(pictures("wingdings-regular"), Some(Pictures::Wingdings));
        assert_eq!(pictures("wingdings 2"), Some(Pictures::Wingdings2));
        assert_eq!(pictures("wingdings3"), Some(Pictures::Wingdings3));
        assert_eq!(pictures("webdings"), Some(Pictures::Webdings));
        assert_eq!(pictures("wingdingsneo"), None);
    }

    #[test]
    fn every_standard_and_symbol_code_has_a_glyph_or_is_left_out() {
        let font = included::sans().unwrap();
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
        assert_eq!(symbol_unicode(b'D'), Some(0x394));
        assert_eq!(symbol_unicode(b'w'), Some(0x3c9));
        assert_eq!(symbol_unicode(b'z'), Some(0x3b6));
    }
}
