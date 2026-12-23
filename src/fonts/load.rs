//! De los diccionarios de fuente del PDF a `PdfFont`.

use super::cff::CffFont;
use super::cmap::CMap;
use super::encoding::{BaseEncoding, mac_roman_code, name_to_unicode};
use super::fallback::{Characters, Fallback};
use super::truetype::{Cmaps, Sfnt, TrueTypeFont};
use super::type1::Type1Font;
use super::{
    CidMetrics, Composite, Kind, Mapping, OutlineFont, PdfFont, Program, Type3Font, Vertical,
};
use crate::content::resources::{
    FormResources, ResourceScopeId, as_integer, as_number, get_optional, parse_matrix_values,
    parse_number_array, required,
};
use crate::document::Document;
use crate::error::Error;
use crate::filters::Cap;
use crate::syntax::{Dict, Obj, ObjRef};
use crate::text::tounicode::ToUnicode;
use std::sync::Arc;

const MAX_PROGRAM_BYTES: usize = 64 << 20;
const MAX_CID_METRICS: usize = 1 << 17;
/// Marca de fuente simbólica en `FontDescriptor /Flags`.
const SYMBOLIC: i64 = 4;

fn invalid(what: &str) -> Error {
    Error::Invalid(what.into())
}

/// Carga una fuente Type 0, Type 3 o simple con programa embebido. `None` deja
/// la fuente al camino de las no embebidas.
pub fn load(doc: &Document, dict: &Dict, subtype: &[u8]) -> Result<Option<Arc<PdfFont>>, Error> {
    let kind = match subtype {
        b"Type0" => load_composite(doc, dict)?,
        b"Type3" => Kind::Type3(load_type3(doc, dict)?),
        b"TrueType" | b"Type1" | b"MMType1" => {
            let descriptor = descriptor(doc, dict)?;
            // Un programa dañado es como si faltara.
            let Ok(Some(program)) = load_program(doc, &descriptor) else {
                return Ok(None);
            };
            load_simple(doc, dict, &descriptor, program, subtype == b"TrueType")?
        }
        _ => return Ok(None),
    };
    Ok(Some(Arc::new(PdfFont::new(kind).named(dict))))
}

fn dict_at(doc: &Document, dict: &Dict, key: &[u8]) -> Result<Option<Arc<Dict>>, Error> {
    match get_optional(doc, dict, key)? {
        None => Ok(None),
        Some(Obj::Dict(d)) => Ok(Some(d)),
        Some(_) => Err(invalid("se esperaba un diccionario en la fuente")),
    }
}

fn descriptor(doc: &Document, dict: &Dict) -> Result<Arc<Dict>, Error> {
    Ok(dict_at(doc, dict, b"FontDescriptor")?.unwrap_or_default())
}

fn number_at(doc: &Document, dict: &Dict, key: &[u8], default: f64) -> Result<f64, Error> {
    match get_optional(doc, dict, key)? {
        None => Ok(default),
        Some(v) => as_number(&v, "métrica de fuente"),
    }
}

fn stream_bytes(doc: &Document, obj: &Obj) -> Result<Vec<u8>, Error> {
    let stream = obj
        .as_stream()
        .ok_or_else(|| invalid("se esperaba un flujo en la fuente"))?;
    let data = doc.stream_data_capped(stream, Cap::truncated(MAX_PROGRAM_BYTES + 1))?;
    if data.len() > MAX_PROGRAM_BYTES {
        return Err(invalid("flujo de fuente demasiado grande"));
    }
    Ok(data)
}

fn load_program(doc: &Document, descriptor: &Dict) -> Result<Option<Program>, Error> {
    for key in [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"] {
        if let Some(obj) = get_optional(doc, descriptor, key)? {
            return parse_program(stream_bytes(doc, &obj)?).map(Some);
        }
    }
    Ok(None)
}

/// El formato lo dicen los bytes, no la clave con que se declaran.
pub fn parse_program(data: Vec<u8>) -> Result<Program, Error> {
    match data.get(..4) {
        Some(b"OTTO" | b"ttcf" | b"true" | [0, 1, 0, 0]) => {
            let sfnt = Sfnt::parse(&data)?;
            let Some(cff) = sfnt.table(b"CFF ") else {
                return Ok(Program::TrueType(TrueTypeFont::parse(data)?));
            };
            let cmaps = sfnt.table(b"cmap").map(Cmaps::parse).unwrap_or_default();
            Ok(Program::Cff(CffFont::parse(cff.to_vec())?, cmaps))
        }
        Some([1, 0, ..]) => Ok(Program::Cff(CffFont::parse(data)?, Cmaps::default())),
        _ => Ok(Program::Type1(Type1Font::parse(data)?)),
    }
}

/// Un código de `/Differences` y el nombre de su glifo.
pub type Difference = (u8, Arc<[u8]>);

/// `/Encoding` de una fuente simple o Type 3.
#[derive(Default)]
pub struct Encoding {
    /// Si el diccionario de la fuente trae `/Encoding`.
    pub present: bool,
    pub base: Option<BaseEncoding>,
    pub differences: Vec<Difference>,
}

impl Encoding {
    /// Nombre que el PDF da al código, si da alguno.
    pub fn name(&self, code: u8) -> Option<&[u8]> {
        let difference = self.differences.iter().rfind(|d| d.0 == code);
        match difference {
            Some((_, name)) => Some(name),
            None => self.base?.glyph_name(code).map(str::as_bytes),
        }
    }
}

/// Un nombre que no existe (`/NULL`) es como no dar codificación; la experta
/// existe y no está.
fn base_encoding(name: &[u8]) -> Result<Option<BaseEncoding>, Error> {
    if name == b"MacExpertEncoding" {
        return Err(Error::Unsupported("Encoding /MacExpertEncoding".into()));
    }
    Ok(BaseEncoding::from_name(name))
}

pub(super) fn load_encoding(doc: &Document, dict: &Dict) -> Result<Encoding, Error> {
    let mut encoding = Encoding::default();
    let Some(value) = get_optional(doc, dict, b"Encoding")? else {
        return Ok(encoding);
    };
    encoding.present = true;
    match &value {
        Obj::Name(name) => {
            encoding.base = base_encoding(name)?;
            encoding.present = encoding.base.is_some();
        }
        Obj::Dict(d) => {
            if let Some(Obj::Name(name)) = get_optional(doc, d, b"BaseEncoding")? {
                encoding.base = base_encoding(&name)?;
            }
            if let Some(list) = get_optional(doc, d, b"Differences")? {
                encoding.differences = differences(doc, &list)?;
            }
        }
        _ => return Err(invalid("Encoding no es nombre ni diccionario")),
    }
    Ok(encoding)
}

fn differences(doc: &Document, list: &Obj) -> Result<Vec<Difference>, Error> {
    let items = list
        .as_array()
        .ok_or_else(|| invalid("Differences no es array"))?;
    if items.len() > 4096 {
        return Err(invalid("Differences demasiado largo"));
    }
    let mut out = Vec::new();
    let mut code = 0i64;
    for item in items {
        match doc.deref(item)? {
            Obj::Name(name) => {
                if let Ok(byte) = u8::try_from(code) {
                    out.push((byte, name));
                }
                code = code.saturating_add(1);
            }
            other => code = as_integer(&other, "Differences")?,
        }
    }
    Ok(out)
}

/// `FirstChar` y `Widths`, si la fuente las trae.
pub(super) fn load_widths(doc: &Document, dict: &Dict) -> Result<Option<(i64, Vec<f64>)>, Error> {
    let Some(list) = get_optional(doc, dict, b"Widths")? else {
        return Ok(None);
    };
    let widths = parse_number_array(doc, &list, "Widths")?;
    let first = match get_optional(doc, dict, b"FirstChar")? {
        None => 0,
        Some(v) => as_integer(&v, "FirstChar")?,
    };
    Ok(Some((first, widths)))
}

pub(super) fn width_of(widths: &(i64, Vec<f64>), code: u8) -> Option<f64> {
    let index = usize::try_from(i64::from(code).checked_sub(widths.0)?).ok()?;
    widths.1.get(index).copied()
}

/// Lo que dice el PDF sobre cómo pasar de códigos a glifos.
struct Selector {
    encoding: Encoding,
    symbolic: bool,
    truetype: bool,
    /// Qué carácter es cada código, para los nombres que no dicen ninguno.
    text: Option<ToUnicode>,
}

impl Selector {
    fn gid(&self, program: &Program, code: u8) -> Option<usize> {
        match program {
            Program::Type1(font) => {
                let name = self.encoding.name(code);
                let name = name.or_else(|| font.name_for_code(code));
                font.gid_for_name(name?)
            }
            Program::Cff(font, cmaps) => {
                let by_name = match self.encoding.name(code) {
                    Some(name) => font.gid_for_name(name),
                    None => font.gid_for_code(code),
                };
                let by_cmap = || self.truetype_gid(cmaps, None, code);
                by_name.or_else(by_cmap)
            }
            // Las sustituidas traen ya su propia tabla.
            Program::Substitute(_) | Program::Fallback(_) => None,
            Program::TrueType(font) => {
                let found = self.truetype_gid(&font.cmaps, Some(font), code);
                // Sin ninguna `cmap`, el código es el glifo. Una que va por
                // código y no lo tiene pide el `.notdef` de la fuente.
                let no_cmap = font.cmaps.unicode.is_none()
                    && font.cmaps.symbol.is_none()
                    && font.cmaps.mac.is_none();
                let by_code = self.symbolic || !self.encoding.present;
                found
                    .or_else(|| no_cmap.then_some(usize::from(code)))
                    .or_else(|| by_code.then_some(0))
            }
        }
    }

    /// ISO 32000, 9.6.6.4.
    fn truetype_gid(&self, cmaps: &Cmaps, font: Option<&TrueTypeFont>, code: u8) -> Option<usize> {
        let by_name = || {
            let name = std::str::from_utf8(self.encoding.name(code)?).ok()?;
            let unicode = name_to_unicode(name);
            let in_unicode = unicode.and_then(|u| cmaps.unicode.as_ref()?.get(&u));
            let in_mac = || {
                let code = mac_roman_code(name)?;
                cmaps.mac.as_ref()?.get(&u32::from(code))
            };
            let in_post = || font?.post_names.get(name.as_bytes());
            in_unicode.or_else(in_mac).or_else(in_post).copied()
        };
        // Un nombre como `g5167`, que no está en la lista de Adobe ni en
        // `post`, no dice qué carácter es; el `ToUnicode` sí (9.10.3).
        let by_text = || {
            let name = std::str::from_utf8(self.encoding.name(code)?).ok()?;
            if name == ".notdef" || name_to_unicode(name).is_some() {
                return None;
            }
            let text = self.text.as_ref()?.get(u32::from(code))?;
            let mut letters = text.chars();
            let (first, None) = (letters.next()?, letters.next()) else {
                return None;
            };
            cmaps.unicode.as_ref()?.get(&u32::from(first)).copied()
        };
        let by_code = || {
            let code = u32::from(code);
            let symbol = cmaps.symbol.as_ref().and_then(|m| {
                let pages = [0, 0xf000, 0xf100, 0xf200];
                pages.iter().find_map(|page| m.get(&(page + code)))
            });
            let mac = || cmaps.mac.as_ref()?.get(&code);
            let unicode = || cmaps.unicode.as_ref()?.get(&code);
            symbol.or_else(mac).or_else(unicode).copied()
        };
        let gid = if self.truetype && (self.symbolic || !self.encoding.present) {
            by_code().or_else(by_name)
        } else {
            by_name().or_else(by_text).or_else(by_code)
        };
        gid.map(usize::from)
    }
}

/// Si el PDF dice que el código 32 es un espacio.
fn known_space(doc: &Document, dict: &Dict, encoding: &Encoding) -> Result<bool, Error> {
    let named = encoding
        .name(32)
        .is_some_and(|name| matches!(name, b"space" | b"nbspace" | b"uni0020" | b"uni00A0"));
    if named {
        return Ok(true);
    }
    let text = to_unicode(doc, dict)?.and_then(|map| map.get(32));
    Ok(text.is_some_and(|t| !t.is_empty() && t.chars().all(char::is_whitespace)))
}

/// El `ToUnicode` de una fuente simple; uno que no se lee no dice nada.
fn to_unicode(doc: &Document, dict: &Dict) -> Result<Option<ToUnicode>, Error> {
    let Some(stream @ Obj::Stream(_)) = get_optional(doc, dict, b"ToUnicode")? else {
        return Ok(None);
    };
    let data = stream_bytes(doc, &stream).ok();
    Ok(data.map(|data| ToUnicode::parse(&data)))
}

fn load_simple(
    doc: &Document,
    dict: &Dict,
    descriptor: &Dict,
    program: Program,
    truetype: bool,
) -> Result<Kind, Error> {
    let flags = number_at(doc, descriptor, b"Flags", 0.0)? as i64;
    let selector = Selector {
        encoding: load_encoding(doc, dict)?,
        symbolic: flags & SYMBOLIC != 0,
        truetype,
        text: if truetype {
            to_unicode(doc, dict)?
        } else {
            None
        },
    };
    let widths = load_widths(doc, dict)?;
    let missing = number_at(doc, descriptor, b"MissingWidth", 0.0)?;
    let space = known_space(doc, dict, &selector.encoding)?;
    let mut table = Box::new([(None, 0.0); 256]);
    for (code, slot) in (0..=255u8).zip(table.iter_mut()) {
        // El glifo 0 es `.notdef`: en CFF no se pinta.
        let gid = selector.gid(&program, code).filter(|&g| {
            g != 0
                || matches!(program, Program::Type1(_))
                // Un subconjunto sin espacio pintaría cajas; donde el 32 es
                // un código cualquiera, se pinta.
                || (matches!(program, Program::TrueType(_)) && !(code == 32 && space))
        });
        let width = match (&widths, gid) {
            (Some(w), _) => width_of(w, code).unwrap_or(missing) / 1000.0,
            (None, Some(g)) => program.advance(g)?,
            (None, None) => missing / 1000.0,
        };
        *slot = (gid.and_then(|g| u32::try_from(g).ok()), width);
    }
    Ok(Kind::Outline(Box::new(OutlineFont {
        program,
        mapping: Mapping::Simple(table),
    })))
}

fn load_cmap(doc: &Document, dict: &Dict) -> Result<CMap, Error> {
    match required(doc, dict, b"Encoding", "Type0 /Encoding")? {
        Obj::Name(name) => match &*name {
            b"Identity-H" => Ok(CMap::identity(false)),
            b"Identity-V" => Ok(CMap::identity(true)),
            other => CMap::predefined(other).ok_or_else(|| {
                Error::Unsupported(format!("CMap /{}", String::from_utf8_lossy(other)))
            }),
        },
        stream => CMap::parse(&stream_bytes(doc, &stream)?),
    }
}

fn characters(doc: &Document, dict: &Dict, cid: &Dict) -> Result<Characters, Error> {
    let mut out = Characters::default();
    match get_optional(doc, dict, b"ToUnicode")? {
        Some(Obj::Name(name)) => out.identity = name.starts_with(b"Identity"),
        Some(stream) => {
            // Uno dañado no quita lo que digan el CMap y la colección.
            let data = stream_bytes(doc, &stream).ok();
            out.to_unicode = data.map(|d| ToUnicode::parse(&d));
        }
        None => {}
    }
    if let Some(info) = dict_at(doc, cid, b"CIDSystemInfo")? {
        let ordering = get_optional(doc, &info, b"Ordering")?;
        out.japan1 = matches!(ordering, Some(Obj::Str(s)) if &*s == b"Japan1");
    }
    Ok(out)
}

/// Programa y forma de elegir glifo de la CIDFont.
fn load_cid_program(
    doc: &Document,
    dict: &Dict,
    cid: &Dict,
    cmap: &CMap,
) -> Result<(Program, Option<Box<Characters>>), Error> {
    let cid_descriptor = descriptor(doc, cid)?;
    let loaded = load_program(doc, &cid_descriptor);
    if let Ok(Some(program)) = loaded {
        if !cmap.is_predefined() {
            return Ok((program, None));
        }
        // El glifo se elige por CID donde el programa dice cómo y el CID se
        // calcula; si no, por la `cmap` del programa.
        let (by_cid, unicode) = match &program {
            Program::TrueType(f) => (cid.get(b"CIDToGIDMap").is_some(), f.cmaps.unicode.is_some()),
            Program::Cff(f, cmaps) => (
                f.is_cid() || cid.get(b"CIDToGIDMap").is_some(),
                cmaps.unicode.is_some(),
            ),
            _ => (false, false),
        };
        if !unicode && !(by_cid && cmap.has_japan1_cids()) {
            return Err(Error::Unsupported("CMap predefinido sin cmap".into()));
        }
        let mut characters = characters(doc, dict, cid)?;
        characters.by_cid = by_cid;
        return Ok((program, Some(Box::new(characters))));
    }
    let characters = characters(doc, dict, cid)?;
    // Con el programa dañado y sin forma de saber qué dice, no hay qué dibujar.
    if let Err(error) = loaded
        && !characters.known()
        && !cmap.is_predefined()
    {
        return Err(error);
    }
    let (bold, italic) = style(doc, cid, &cid_descriptor)?;
    let program = Program::Fallback(Fallback::new(bold, italic));
    Ok((program, Some(Box::new(characters))))
}

/// Negrita y cursiva, por el nombre y el descriptor.
fn style(doc: &Document, dict: &Dict, descriptor: &Dict) -> Result<(bool, bool), Error> {
    let base = get_optional(doc, dict, b"BaseFont")?;
    let base = base.as_ref().and_then(Obj::as_name).unwrap_or_default();
    let name = String::from_utf8_lossy(base).to_ascii_lowercase();
    let bold = name.contains("bold") || number_at(doc, descriptor, b"FontWeight", 0.0)? >= 600.0;
    let italic = name.contains("italic") || name.contains("oblique");
    let italic = italic || number_at(doc, descriptor, b"ItalicAngle", 0.0)? != 0.0;
    Ok((bold, italic))
}

fn load_composite(doc: &Document, dict: &Dict) -> Result<Kind, Error> {
    let cmap = load_cmap(doc, dict)?;
    let descendants = required(doc, dict, b"DescendantFonts", "Type0 /DescendantFonts")?;
    let first = descendants.as_array().and_then(<[Obj]>::first);
    let first = doc.deref(first.ok_or_else(|| invalid("DescendantFonts vacío"))?)?;
    // Una descendiente que no está (`[null]`) deja una fuente sin programa.
    let empty = Dict::default();
    let cid = first.as_dict().unwrap_or(&empty);
    let (program, characters) = load_cid_program(doc, dict, cid, &cmap)?;
    let cid_to_gid = match get_optional(doc, cid, b"CIDToGIDMap")? {
        None | Some(Obj::Name(_)) => None,
        Some(stream) => Some(stream_bytes(doc, &stream)?),
    };
    let default_vertical = match get_optional(doc, cid, b"DW2")? {
        None => (0.88, -1.0),
        Some(list) => match parse_number_array(doc, &list, "DW2")?[..] {
            [position, advance] => (position / 1000.0, advance / 1000.0),
            _ => return Err(invalid("DW2 debe tener dos números")),
        },
    };
    let composite = Composite {
        cmap,
        cid_to_gid,
        default_width: number_at(doc, cid, b"DW", 1000.0)? / 1000.0,
        widths: load_cid_metrics(doc, cid, b"W", 1, |v| v[0] / 1000.0)?,
        default_vertical,
        vertical: load_cid_metrics(doc, cid, b"W2", 3, |v| Vertical {
            advance: v[0] / 1000.0,
            origin: (v[1] / 1000.0, v[2] / 1000.0),
        })?,
        characters,
    };
    Ok(Kind::Outline(Box::new(OutlineFont {
        program,
        mapping: Mapping::Composite(Box::new(composite)),
    })))
}

/// `W` y `W2`: `c [v ...]` o `c1 c2 v`, con `width` números por valor.
fn load_cid_metrics<T: Copy>(
    doc: &Document,
    dict: &Dict,
    key: &[u8],
    width: usize,
    value: impl Fn(&[f64]) -> T,
) -> Result<CidMetrics<T>, Error> {
    let mut out = Vec::new();
    let Some(list) = get_optional(doc, dict, key)? else {
        return Ok(CidMetrics(out));
    };
    let items = list.as_array().ok_or_else(|| invalid("W no es array"))?;
    let number = |obj: &Obj| as_number(&doc.deref(obj)?, "W");
    let cid = |obj: &Obj| number(obj).map(|n| n.clamp(0.0, f64::from(u32::MAX)) as u32);
    let mut rest = items;
    while let [first, second, tail @ ..] = rest {
        let first = cid(first)?;
        if let Some(values) = doc.deref(second)?.as_array() {
            let values = values.iter().map(number).collect::<Result<Vec<_>, _>>()?;
            for (i, chunk) in (0u32..).zip(values.chunks_exact(width)) {
                let at = first.saturating_add(i);
                out.push((at, at, value(chunk)));
            }
            rest = tail;
        } else {
            let numbers = tail.get(..width).ok_or_else(|| invalid("W truncado"))?;
            let numbers = numbers.iter().map(number).collect::<Result<Vec<_>, _>>()?;
            out.push((first, cid(second)?, value(&numbers)));
            rest = &tail[width..];
        }
        if out.len() > MAX_CID_METRICS {
            return Err(invalid("W demasiado largo"));
        }
    }
    out.sort_by_key(|&(first, _, _)| first);
    Ok(CidMetrics(out))
}

fn load_type3(doc: &Document, dict: &Dict) -> Result<Type3Font, Error> {
    let matrix = required(doc, dict, b"FontMatrix", "Type3 /FontMatrix")?;
    let matrix = parse_number_array(doc, &matrix, "FontMatrix")?;
    let matrix = parse_matrix_values(&matrix, "FontMatrix")?;
    let procs = dict_at(doc, dict, b"CharProcs")?.ok_or(Error::Missing("Type3 /CharProcs"))?;
    let encoding = load_encoding(doc, dict)?;
    let widths = load_widths(doc, dict)?;
    let mut glyphs: Box<[(Option<ObjRef>, f64); 256]> = Box::new([(None, 0.0); 256]);
    for (code, slot) in (0..=255u8).zip(glyphs.iter_mut()) {
        let name = encoding.name(code);
        let proc_ref = name.and_then(|n| procs.get(n)).and_then(Obj::as_ref);
        let width = widths.as_ref().and_then(|w| width_of(w, code));
        *slot = (proc_ref, width.unwrap_or(0.0));
    }
    Ok(Type3Font {
        matrix,
        resources: type3_resources(doc, dict, &glyphs)?,
        glyphs,
    })
}

fn type3_resources(
    doc: &Document,
    dict: &Dict,
    glyphs: &[(Option<ObjRef>, f64); 256],
) -> Result<FormResources, Error> {
    let Some(resources) = dict_at(doc, dict, b"Resources")? else {
        return Ok(FormResources::Inherit);
    };
    let scope = match dict.get(b"Resources").and_then(Obj::as_ref) {
        Some(reference) => ResourceScopeId::Indirect(reference),
        // Un diccionario directo se identifica por un procedimiento de la fuente.
        None => match glyphs.iter().find_map(|g| g.0) {
            Some(owner) => ResourceScopeId::Owner(owner),
            None => return Ok(FormResources::Inherit),
        },
    };
    Ok(FormResources::Own {
        scope,
        dict: resources,
    })
}
