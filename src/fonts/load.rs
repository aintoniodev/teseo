//! De los diccionarios de fuente del PDF a `PdfFont`.

use super::cff::CffFont;
use super::cmap::CMap;
use super::encoding::{BaseEncoding, mac_roman_code, name_to_unicode};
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
            let Some(program) = load_program(doc, &descriptor)? else {
                return Ok(None);
            };
            load_simple(doc, dict, &descriptor, program, subtype == b"TrueType")?
        }
        _ => return Ok(None),
    };
    Ok(Some(Arc::new(PdfFont::new(kind))))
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

pub(super) fn load_encoding(doc: &Document, dict: &Dict) -> Result<Encoding, Error> {
    let mut encoding = Encoding::default();
    let Some(value) = get_optional(doc, dict, b"Encoding")? else {
        return Ok(encoding);
    };
    encoding.present = true;
    let base_of = |name: &[u8]| {
        let unknown = || Error::Unsupported(format!("Encoding /{}", String::from_utf8_lossy(name)));
        BaseEncoding::from_name(name).ok_or_else(unknown)
    };
    match &value {
        Obj::Name(name) => encoding.base = Some(base_of(name)?),
        Obj::Dict(d) => {
            if let Some(Obj::Name(name)) = get_optional(doc, d, b"BaseEncoding")? {
                encoding.base = Some(base_of(&name)?);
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
            Program::Substitute(_) => None,
            Program::TrueType(font) => {
                let found = self.truetype_gid(&font.cmaps, Some(font), code);
                // Sin ninguna `cmap`, el código es el glifo.
                let no_cmap = font.cmaps.unicode.is_none()
                    && font.cmaps.symbol.is_none()
                    && font.cmaps.mac.is_none();
                found.or_else(|| no_cmap.then_some(usize::from(code)))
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
            by_name().or_else(by_code)
        };
        gid.map(usize::from)
    }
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
    };
    let widths = load_widths(doc, dict)?;
    let missing = number_at(doc, descriptor, b"MissingWidth", 0.0)?;
    let mut table = Box::new([(None, 0.0); 256]);
    for (code, slot) in (0..=255u8).zip(table.iter_mut()) {
        // El glifo 0 es `.notdef`: no existe lo pedido, así que no se pinta.
        let gid = selector
            .gid(&program, code)
            .filter(|&g| g != 0 || matches!(program, Program::Type1(_)));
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
            other => Err(Error::Unsupported(format!(
                "CMap /{}",
                String::from_utf8_lossy(other)
            ))),
        },
        stream => CMap::parse(&stream_bytes(doc, &stream)?),
    }
}

fn load_composite(doc: &Document, dict: &Dict) -> Result<Kind, Error> {
    let cmap = load_cmap(doc, dict)?;
    let descendants = required(doc, dict, b"DescendantFonts", "Type0 /DescendantFonts")?;
    let first = descendants.as_array().and_then(<[Obj]>::first);
    let first = doc.deref(first.ok_or_else(|| invalid("DescendantFonts vacío"))?)?;
    let cid = first
        .as_dict()
        .ok_or_else(|| invalid("la fuente descendiente no es diccionario"))?;
    let cid_descriptor = descriptor(doc, cid)?;
    let program = load_program(doc, &cid_descriptor)?;
    let program = program.ok_or_else(|| Error::Unsupported("CIDFont sin incrustar".into()))?;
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
    };
    Ok(Kind::Outline(Box::new(OutlineFont {
        program,
        mapping: Mapping::Composite(composite),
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
