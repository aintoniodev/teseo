//! Lectura de recursos PDF: formularios, patrones, fuentes, estados, imágenes y
//! espacios de color.

use crate::color::Space;
use crate::content::image_mask;
use crate::content::pixels;
use crate::content::state::{
    ColorSpace, DeviceSpace, SharedSpace, clamp_unit, parse_blend_name, parse_line_cap,
    parse_line_join,
};
use crate::document::Document;
use crate::error::Error;
use crate::filters::{self, Cap};
use crate::fonts::PdfFont;
use crate::geom::{Matrix, Rect};
use crate::pages::parse_group_value;
use crate::scene::{Blend, Group, ImageAlpha, ImageData, ImageSource, LineCap, LineJoin};
use crate::source::Source;
use crate::syntax::{Dict, Obj, ObjRef, Stream};
use std::sync::Arc;

/// Identidad estable de un ámbito de recursos dentro de una construcción de
/// escena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceScopeId {
    Page,
    /// `/Resources` referenciado indirectamente.
    Indirect(ObjRef),
    /// `/Resources` directo dentro de un objeto con referencia indirecta.
    Owner(ObjRef),
}

pub fn get_optional(doc: &Document, dict: &Dict, key: &[u8]) -> Result<Option<Obj>, Error> {
    let Some(raw) = dict.get(key) else {
        return Ok(None);
    };
    let resolved = doc.deref(raw)?;
    if matches!(resolved, Obj::Null) {
        Ok(None)
    } else {
        Ok(Some(resolved))
    }
}

pub fn required(doc: &Document, dict: &Dict, key: &[u8], what: &'static str) -> Result<Obj, Error> {
    get_optional(doc, dict, key)?.ok_or(Error::Missing(what))
}

pub fn as_number(obj: &Obj, what: &str) -> Result<f64, Error> {
    let v = obj
        .as_f64()
        .ok_or_else(|| Error::Invalid(format!("{what} no es numérico")))?;
    if !v.is_finite() {
        return Err(Error::Invalid(format!("{what} no es finito")));
    }
    Ok(v)
}

pub fn as_integer(obj: &Obj, what: &str) -> Result<i64, Error> {
    obj.as_i64()
        .ok_or_else(|| Error::Invalid(format!("{what} no es entero")))
}

pub fn parse_number_array(doc: &Document, obj: &Obj, what: &str) -> Result<Vec<f64>, Error> {
    let resolved = doc.deref(obj)?;
    let arr = resolved
        .as_array()
        .ok_or_else(|| Error::Invalid(format!("{what} no es array")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let v = doc.deref(item)?;
        out.push(as_number(&v, what)?);
    }
    Ok(out)
}

pub fn parse_matrix_values(vals: &[f64], what: &str) -> Result<Matrix, Error> {
    if vals.len() != 6 {
        return Err(Error::Invalid(format!("{what} debe tener seis valores")));
    }
    Ok(Matrix::new(
        vals[0], vals[1], vals[2], vals[3], vals[4], vals[5],
    ))
}

pub fn parse_optional_matrix(doc: &Document, dict: &Dict, key: &[u8]) -> Result<Matrix, Error> {
    let Some(obj) = get_optional(doc, dict, key)? else {
        return Ok(Matrix::identity());
    };
    let what = String::from_utf8_lossy(key);
    let vals = parse_number_array(doc, &obj, &what)?;
    parse_matrix_values(&vals, &what)
}

pub fn parse_rect_array(vals: &[f64], what: &str) -> Result<Rect, Error> {
    if vals.len() != 4 {
        return Err(Error::Invalid(format!("{what} debe tener cuatro valores")));
    }
    Ok(Rect::new(vals[0], vals[1], vals[2], vals[3]))
}

#[derive(Debug, Clone)]
pub enum FormResources {
    Own {
        scope: ResourceScopeId,
        dict: Arc<Dict>,
    },
    Inherit,
}

#[derive(Debug, Clone)]
pub struct FormDef {
    pub object: ObjRef,
    pub stream: Arc<Stream>,
    pub bbox: Option<Rect>,
    pub matrix: Matrix,
    pub group: Option<Group>,
    pub resources: FormResources,
}

fn parse_own_resources(doc: &Document, dict: &Dict, owner: ObjRef) -> Result<FormResources, Error> {
    let Some(raw) = dict.get(b"Resources") else {
        return Ok(FormResources::Inherit);
    };
    match raw {
        Obj::Ref(r) => {
            let resolved = doc.resolve(*r)?;
            match resolved {
                Obj::Null => Ok(FormResources::Inherit),
                Obj::Dict(d) => Ok(FormResources::Own {
                    scope: ResourceScopeId::Indirect(*r),
                    dict: d,
                }),
                _ => Err(Error::Invalid("Resources no es diccionario".into())),
            }
        }
        _ => {
            let resolved = doc.deref(raw)?;
            match resolved {
                Obj::Null => Ok(FormResources::Inherit),
                Obj::Dict(d) => Ok(FormResources::Own {
                    scope: ResourceScopeId::Owner(owner),
                    dict: d,
                }),
                _ => Err(Error::Invalid("Resources no es diccionario".into())),
            }
        }
    }
}

pub fn parse_form_def(
    doc: &Document,
    reference: ObjRef,
    stream: Arc<Stream>,
) -> Result<FormDef, Error> {
    let dict = &stream.dict;
    let bbox = match get_optional(doc, dict, b"BBox")? {
        None => None,
        Some(obj) => {
            let vals = parse_number_array(doc, &obj, "BBox")?;
            Some(parse_rect_array(&vals, "BBox")?)
        }
    };
    let matrix = parse_optional_matrix(doc, dict, b"Matrix")?;
    let group = parse_group_value(doc, dict.get(b"Group"))?;
    let resources = parse_own_resources(doc, dict, reference)?;
    Ok(FormDef {
        object: reference,
        stream,
        bbox,
        matrix,
        group,
        resources,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaintType {
    Colored,
    Uncolored,
}

#[derive(Clone)]
pub struct PatternHeader {
    pub object: ObjRef,
    pub stream: Arc<Stream>,
    pub stream_bbox: Rect,
    pub x_step: f64,
    pub y_step: f64,
    pub matrix: Matrix,
    pub paint_type: PaintType,
    pub resources: FormResources,
}

pub enum ParsedPattern {
    Tiling(PatternHeader),
    Shading {
        shading: Obj,
        matrix: Matrix,
        ext_gstate: Option<Obj>,
    },
}

pub fn parse_pattern_header(doc: &Document, raw: &Obj) -> Result<ParsedPattern, Error> {
    let resolved = doc.deref(raw)?;
    let pattern_type = {
        let dict = resolved
            .as_dict()
            .ok_or_else(|| Error::Invalid("patrón sin diccionario".into()))?;
        let value = required(doc, dict, b"PatternType", "PatternType")?;
        as_integer(&value, "PatternType")?
    };
    match pattern_type {
        1 => {
            let reference = raw.as_ref().ok_or_else(|| {
                Error::Invalid("patrón de mosaico sin referencia indirecta".into())
            })?;
            let stream = match resolved {
                Obj::Stream(stream) => stream,
                _ => return Err(Error::Invalid("patrón de mosaico sin flujo".into())),
            };
            let header = parse_tiling_pattern_header(doc, reference, stream)?;
            Ok(ParsedPattern::Tiling(header))
        }
        2 => {
            let dict = resolved
                .as_dict()
                .ok_or_else(|| Error::Invalid("patrón sin diccionario".into()))?;
            let raw_shading = dict.get(b"Shading").ok_or(Error::Missing("Shading"))?;
            let resolved_shading = doc.deref(raw_shading)?;
            if matches!(resolved_shading, Obj::Null) {
                return Err(Error::Missing("Shading"));
            }
            let shading_obj = if raw_shading.as_ref().is_some() {
                raw_shading.clone()
            } else {
                resolved_shading
            };
            let matrix = parse_optional_matrix(doc, dict, b"Matrix")?;
            Ok(ParsedPattern::Shading {
                shading: shading_obj,
                matrix,
                ext_gstate: get_optional(doc, dict, b"ExtGState")?,
            })
        }
        other => Err(Error::Unsupported(format!("PatternType {other}"))),
    }
}

/// Lee la cabecera de un patrón de mosaico cuyo flujo ya está resuelto.
pub fn parse_tiling_pattern_header(
    doc: &Document,
    reference: ObjRef,
    stream: Arc<Stream>,
) -> Result<PatternHeader, Error> {
    let dict = &stream.dict;
    let paint = required(doc, dict, b"PaintType", "PaintType")?;
    let paint = as_integer(&paint, "PaintType")?;
    let paint_type = match paint {
        1 => PaintType::Colored,
        2 => PaintType::Uncolored,
        other => {
            return Err(Error::Unsupported(format!("PaintType {other}")));
        }
    };
    let bbox_obj = required(doc, dict, b"BBox", "BBox")?;
    let bbox_vals = parse_number_array(doc, &bbox_obj, "BBox")?;
    let bbox = parse_rect_array(&bbox_vals, "BBox")?;
    let x_step = as_number(&required(doc, dict, b"XStep", "XStep")?, "XStep")?;
    let y_step = as_number(&required(doc, dict, b"YStep", "YStep")?, "YStep")?;
    if x_step == 0.0 || y_step == 0.0 {
        return Err(Error::Invalid("XStep o YStep es cero".into()));
    }
    let matrix = parse_optional_matrix(doc, dict, b"Matrix")?;
    let resources = parse_own_resources(doc, dict, reference)?;
    Ok(PatternHeader {
        object: reference,
        stream,
        stream_bbox: bbox,
        x_step,
        y_step,
        matrix,
        paint_type,
        resources,
    })
}

#[derive(Debug, Clone)]
pub enum SoftMaskAction {
    None,
    Mask { form: ObjRef },
}

#[derive(Debug, Clone, Default)]
pub struct ExtGStateDef {
    pub line_width: Option<f64>,
    pub line_cap: Option<LineCap>,
    pub line_join: Option<LineJoin>,
    pub miter_limit: Option<f64>,
    pub dash: Option<(Vec<f64>, f64)>,
    pub fill_alpha: Option<f32>,
    pub stroke_alpha: Option<f32>,
    pub blend: Option<Blend>,
    pub soft_mask: Option<SoftMaskAction>,
    pub font: Option<(ObjRef, f64)>,
    pub ais_true: bool,
}

fn parse_blend(doc: &Document, obj: &Obj) -> Result<Blend, Error> {
    let resolved = doc.deref(obj)?;
    match resolved {
        Obj::Name(n) => {
            if let Some(b) = parse_blend_name(&n) {
                return Ok(b);
            }
            Err(Error::Unsupported(format!(
                "BM /{}",
                String::from_utf8_lossy(&n)
            )))
        }
        Obj::Array(items) => {
            let mut first: Option<Vec<u8>> = None;
            for item in items.iter() {
                let v = doc.deref(item)?;
                if let Obj::Name(n) = v {
                    if first.is_none() {
                        first = Some(n.to_vec());
                    }
                    if let Some(b) = parse_blend_name(&n) {
                        return Ok(b);
                    }
                }
            }
            if let Some(name) = first {
                Err(Error::Unsupported(format!(
                    "BM /{}",
                    String::from_utf8_lossy(&name)
                )))
            } else {
                Err(Error::Invalid("BM vacío".into()))
            }
        }
        _ => Err(Error::Invalid("BM no es nombre ni array".into())),
    }
}

fn parse_soft_mask(doc: &Document, obj: &Obj) -> Result<SoftMaskAction, Error> {
    let resolved = doc.deref(obj)?;
    match resolved {
        Obj::Null => Ok(SoftMaskAction::None),
        Obj::Name(n) => {
            if n.as_ref() == b"None" {
                Ok(SoftMaskAction::None)
            } else {
                Err(Error::Unsupported(format!(
                    "SMask /{}",
                    String::from_utf8_lossy(&n)
                )))
            }
        }
        Obj::Dict(d) => {
            let s = required(doc, &d, b"S", "SMask /S")?;
            let sname = s
                .as_name()
                .ok_or_else(|| Error::Invalid("SMask /S no es nombre".into()))?;
            if sname != b"Luminosity" {
                return Err(Error::Unsupported(format!(
                    "SMask /S /{}",
                    String::from_utf8_lossy(sname)
                )));
            }
            if let Some(bc) = get_optional(doc, &d, b"BC")? {
                let arr = bc
                    .as_array()
                    .ok_or_else(|| Error::Invalid("SMask /BC no es array".into()))?;
                let mut components = Vec::with_capacity(arr.len());
                for item in arr.iter() {
                    let v = doc.deref(item)?;
                    components.push(as_number(&v, "SMask /BC")?);
                }
                let black = components.iter().all(|&v| v == 0.0)
                    || (components.len() == 4
                        && components[0] == 0.0
                        && components[1] == 0.0
                        && components[2] == 0.0
                        && components[3] == 1.0);
                if !black {
                    return Err(Error::Unsupported("SMask /BC no negro".into()));
                }
            }
            if let Some(tr) = get_optional(doc, &d, b"TR")? {
                match &tr {
                    Obj::Name(n) if n.as_ref() == b"Identity" => {}
                    _ => return Err(Error::Unsupported("SMask /TR distinto de /Identity".into())),
                }
            }
            let raw_g = d.get(b"G").ok_or(Error::Missing("SMask /G"))?;
            let form = raw_g
                .as_ref()
                .ok_or_else(|| Error::Invalid("SMask /G no es referencia".into()))?;
            let g = doc.deref(raw_g)?;
            if !matches!(g, Obj::Stream(_)) {
                return Err(Error::Invalid("SMask /G no es un flujo".into()));
            }
            Ok(SoftMaskAction::Mask { form })
        }
        _ => Err(Error::Invalid("SMask no válido".into())),
    }
}

pub fn parse_extgstate(doc: &Document, obj: &Obj) -> Result<ExtGStateDef, Error> {
    let resolved = doc.deref(obj)?;
    let dict = resolved
        .as_dict()
        .ok_or_else(|| Error::Invalid("ExtGState no es diccionario".into()))?;
    let mut out = ExtGStateDef::default();
    if let Some(v) = get_optional(doc, dict, b"LW")? {
        out.line_width = Some(as_number(&v, "LW")?);
    }
    if let Some(v) = get_optional(doc, dict, b"LC")? {
        let n = as_integer(&v, "LC")?;
        out.line_cap = Some(parse_line_cap(n)?);
    }
    if let Some(v) = get_optional(doc, dict, b"LJ")? {
        let n = as_integer(&v, "LJ")?;
        out.line_join = Some(parse_line_join(n)?);
    }
    if let Some(v) = get_optional(doc, dict, b"ML")? {
        out.miter_limit = Some(as_number(&v, "ML")?);
    }
    if let Some(v) = get_optional(doc, dict, b"D")? {
        let arr = v
            .as_array()
            .ok_or_else(|| Error::Invalid("D no es array".into()))?;
        if arr.len() != 2 {
            return Err(Error::Invalid("D debe tener dos elementos".into()));
        }
        let dash_obj = doc.deref(&arr[0])?;
        let dash_arr = dash_obj
            .as_array()
            .ok_or_else(|| Error::Invalid("D[0] no es array".into()))?;
        let mut dash = Vec::with_capacity(dash_arr.len());
        for item in dash_arr.iter() {
            let d = doc.deref(item)?;
            dash.push(as_number(&d, "D")?);
        }
        let phase_obj = doc.deref(&arr[1])?;
        let phase = as_number(&phase_obj, "D[1]")?;
        out.dash = Some((dash, phase));
    }
    if let Some(v) = get_optional(doc, dict, b"ca")? {
        out.fill_alpha = Some(clamp_unit(as_number(&v, "ca")?));
    }
    if let Some(v) = get_optional(doc, dict, b"CA")? {
        out.stroke_alpha = Some(clamp_unit(as_number(&v, "CA")?));
    }
    if let Some(v) = get_optional(doc, dict, b"BM")? {
        out.blend = Some(parse_blend(doc, &v)?);
    }
    if let Some(v) = get_optional(doc, dict, b"SMask")? {
        out.soft_mask = Some(parse_soft_mask(doc, &v)?);
    }
    if let Some(v) = get_optional(doc, dict, b"Font")? {
        let arr = v
            .as_array()
            .ok_or_else(|| Error::Invalid("Font de ExtGState no es array".into()))?;
        if arr.len() != 2 {
            return Err(Error::Invalid(
                "Font de ExtGState debe tener dos elementos".into(),
            ));
        }
        let font_ref = arr[0].as_ref().ok_or_else(|| {
            Error::Invalid("Font de ExtGState debe ser una referencia indirecta".into())
        })?;
        let size_obj = doc.deref(&arr[1])?;
        let size = as_number(&size_obj, "Font de ExtGState")?;
        out.font = Some((font_ref, size));
    }
    if let Some(v) = get_optional(doc, dict, b"AIS")? {
        let ais = v
            .as_bool()
            .ok_or_else(|| Error::Invalid("AIS no es booleano".into()))?;
        out.ais_true = ais;
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct WidthsTable {
    pub first_char: i64,
    pub widths: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct FontDef {
    pub widths: Option<WidthsTable>,
    /// Fuente del propio PDF (embebida, Type 0 o Type 3).
    pub embedded: Option<Arc<PdfFont>>,
}

pub fn parse_font(doc: &Document, raw: &Obj) -> Result<FontDef, Error> {
    let resolved = doc.deref(raw)?;
    let dict = resolved
        .as_dict()
        .ok_or_else(|| Error::Invalid("fuente sin diccionario".into()))?;
    let subtype = required(doc, dict, b"Subtype", "Font /Subtype")?;
    let subtype_name = subtype
        .as_name()
        .ok_or_else(|| Error::Invalid("Font /Subtype no es nombre".into()))?;
    if let Some(font) = crate::fonts::load::load(doc, dict, subtype_name)? {
        return Ok(FontDef {
            widths: None,
            embedded: Some(font),
        });
    }
    if subtype_name != b"Type1" {
        return Err(Error::Unsupported(format!(
            "Font /Subtype /{}",
            String::from_utf8_lossy(subtype_name)
        )));
    }
    let base = required(doc, dict, b"BaseFont", "Font /BaseFont")?;
    let base_name = base
        .as_name()
        .ok_or_else(|| Error::Invalid("Font /BaseFont no es nombre".into()))?;
    if base_name != b"Helvetica" {
        return Err(Error::Unsupported(format!(
            "Font /{}",
            String::from_utf8_lossy(base_name)
        )));
    }
    if let Some(enc) = get_optional(doc, dict, b"Encoding")? {
        match enc.as_name() {
            Some(n) if n == b"WinAnsiEncoding" => {}
            Some(n) => {
                return Err(Error::Unsupported(format!(
                    "Encoding /{}",
                    String::from_utf8_lossy(n)
                )));
            }
            None => return Err(Error::Unsupported("Encoding no estándar".into())),
        }
    }
    let widths = match get_optional(doc, dict, b"Widths")? {
        None => None,
        Some(w) => {
            let arr = w
                .as_array()
                .ok_or_else(|| Error::Invalid("Widths no es array".into()))?;
            let mut values = Vec::with_capacity(arr.len());
            for item in arr.iter() {
                let v = doc.deref(item)?;
                values.push(as_number(&v, "Widths")?);
            }
            let first_char = match get_optional(doc, dict, b"FirstChar")? {
                None => 0,
                Some(v) => as_integer(&v, "FirstChar")?,
            };
            Some(WidthsTable {
                first_char,
                widths: values,
            })
        }
    };
    Ok(FontDef {
        widths,
        embedded: None,
    })
}

pub fn parse_color_space_obj(doc: &Document, raw: &Obj) -> Result<ColorSpace, Error> {
    let resolved = doc.deref(raw)?;
    match resolved {
        Obj::Name(n) => parse_color_space_name(&n),
        Obj::Array(items) => {
            let first = items
                .first()
                .ok_or_else(|| Error::Invalid("ColorSpace vacío".into()))?;
            let first_obj = doc.deref(first)?;
            let first_name = first_obj
                .as_name()
                .ok_or_else(|| Error::Invalid("ColorSpace no es nombre".into()))?;
            if first_name != b"Pattern" {
                return parse_special_space(doc, raw);
            }
            let Some(base) = items.get(1) else {
                return Ok(ColorSpace::Pattern(None));
            };
            match parse_special_space(doc, base)? {
                ColorSpace::Device(device) => Ok(ColorSpace::Pattern(Some(device))),
                ColorSpace::Special(shared) => Ok(ColorSpace::PatternSpecial(shared)),
                _ => Err(Error::Invalid("ColorSpace base no válido".into())),
            }
        }
        _ => Err(Error::Invalid("ColorSpace no válido".into())),
    }
}

/// Lee un espacio por su definición; los de dispositivo conservan su variante.
fn parse_special_space(doc: &Document, raw: &Obj) -> Result<ColorSpace, Error> {
    Ok(match Space::parse(doc, raw)? {
        Space::Gray => ColorSpace::Device(DeviceSpace::Gray),
        Space::Rgb => ColorSpace::Device(DeviceSpace::Rgb),
        Space::Cmyk => ColorSpace::Device(DeviceSpace::Cmyk),
        other => ColorSpace::Special(SharedSpace(Arc::new(other))),
    })
}

pub fn parse_color_space_name(name: &[u8]) -> Result<ColorSpace, Error> {
    match name {
        b"DeviceGray" => Ok(ColorSpace::Device(DeviceSpace::Gray)),
        b"DeviceRGB" => Ok(ColorSpace::Device(DeviceSpace::Rgb)),
        b"DeviceCMYK" => Ok(ColorSpace::Device(DeviceSpace::Cmyk)),
        b"Pattern" => Ok(ColorSpace::Pattern(None)),
        other => Err(Error::Unsupported(format!(
            "ColorSpace /{}",
            String::from_utf8_lossy(other)
        ))),
    }
}

pub fn parse_device_space(name: &[u8]) -> Result<DeviceSpace, Error> {
    match name {
        b"DeviceGray" => Ok(DeviceSpace::Gray),
        b"DeviceRGB" => Ok(DeviceSpace::Rgb),
        b"DeviceCMYK" => Ok(DeviceSpace::Cmyk),
        other => Err(Error::Unsupported(format!(
            "ColorSpace /{}",
            String::from_utf8_lossy(other)
        ))),
    }
}

fn predictor_is_identity(doc: &Document, parms: &Dict) -> Result<bool, Error> {
    match get_optional(doc, parms, b"Predictor")? {
        None => Ok(true),
        Some(v) => Ok(matches!(v, Obj::Int(1))),
    }
}

pub(crate) fn parse_interpolate(doc: &Document, dict: &Dict) -> Result<bool, Error> {
    match get_optional(doc, dict, b"Interpolate")? {
        None => Ok(false),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| Error::Invalid("Interpolate no es booleano".into())),
    }
}

/// Componentes de una imagen que se usa tal cual: gris de hasta 8 bits o RGB
/// de 8, sin DCT ni `/Decode`. `None` si hay que convertirla.
fn plain_components(doc: &Document, dict: &Dict, bits: i64) -> Result<Option<usize>, Error> {
    let space = required(doc, dict, b"ColorSpace", "Image /ColorSpace")?;
    let components = match (space.as_name(), bits) {
        (Some(b"DeviceRGB"), 8) => 3,
        (Some(b"DeviceGray"), 1 | 2 | 4 | 8) => 1,
        _ => return Ok(None),
    };
    let plain = !pixels::is_dct(doc, dict)? && parse_image_decode(doc, dict, components).is_ok();
    Ok(plain.then_some(components))
}

fn is_single_flate_without_predictor(doc: &Document, dict: &Dict) -> Result<bool, Error> {
    let Some(filter) = get_optional(doc, dict, b"Filter")? else {
        return Ok(false);
    };
    let names: Vec<Vec<u8>> = match filter {
        Obj::Name(n) => vec![n.to_vec()],
        Obj::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                let v = doc.deref(item)?;
                match v {
                    Obj::Name(n) => out.push(n.to_vec()),
                    _ => return Ok(false),
                }
            }
            out
        }
        _ => return Ok(false),
    };
    if names.len() != 1 || names[0] != b"FlateDecode" {
        return Ok(false);
    }
    match get_optional(doc, dict, b"DecodeParms")? {
        None => Ok(true),
        Some(Obj::Dict(d)) => predictor_is_identity(doc, &d),
        Some(Obj::Array(items)) => {
            if items.len() != 1 {
                return Ok(false);
            }
            let item = doc.deref(&items[0])?;
            match item {
                Obj::Null => Ok(true),
                Obj::Dict(d) => predictor_is_identity(doc, &d),
                _ => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

fn parse_image_decode(doc: &Document, dict: &Dict, components: usize) -> Result<(), Error> {
    let Some(decode) = get_optional(doc, dict, b"Decode")? else {
        return Ok(());
    };
    let arr = decode
        .as_array()
        .ok_or_else(|| Error::Unsupported("Image /Decode no es array".into()))?;
    if arr.len() != components * 2 {
        return Err(Error::Unsupported(
            "Image /Decode con longitud no admitida".into(),
        ));
    }
    for (i, item) in arr.iter().enumerate() {
        let v = doc.deref(item)?;
        let n = as_number(&v, "Image /Decode")?;
        let expected = if i % 2 == 0 { 0.0 } else { 1.0 };
        if n != expected {
            return Err(Error::Unsupported("Image /Decode no identidad".into()));
        }
    }
    Ok(())
}

/// De dónde salen las muestras de una imagen.
pub(crate) enum ImageInput<'a> {
    Stream(&'a Stream),
    /// Los bytes de una imagen en línea, aún con sus filtros.
    Inline(&'a [u8]),
}

impl ImageInput<'_> {
    /// Los bytes del fichero, aún con sus filtros.
    pub(crate) fn raw<'a>(&'a self, doc: &'a Document) -> Result<&'a [u8], Error> {
        match self {
            ImageInput::Stream(stream) => doc.raw_stream(stream),
            ImageInput::Inline(data) => Ok(data),
        }
    }

    /// Los primeros `expected` bytes descomprimidos, que es lo que se usa.
    pub(crate) fn samples(
        &self,
        doc: &Document,
        dict: &Dict,
        expected: usize,
    ) -> Result<Vec<u8>, Error> {
        let cap = Cap::truncated(expected);
        match self {
            ImageInput::Stream(stream) => doc.stream_data_capped(stream, cap),
            ImageInput::Inline(data) => {
                let chain = filters::parse(dict, |obj| doc.deref(obj))?;
                filters::decode(&chain, data, cap)
            }
        }
    }
}

/// Bytes de una imagen RGB que se monta entera en memoria como mucho.
const MAX_IMAGE_BYTES: u64 = 3 << 29;

/// `/Width` y `/Height` de una imagen.
pub(crate) fn image_size(doc: &Document, dict: &Dict) -> Result<(u32, u32), Error> {
    let width_obj = required(doc, dict, b"Width", "Image /Width")?;
    let height_obj = required(doc, dict, b"Height", "Image /Height")?;
    let width_i = as_integer(&width_obj, "Width")?;
    let height_i = as_integer(&height_obj, "Height")?;
    if width_i <= 0 || height_i <= 0 || width_i > u32::MAX as i64 || height_i > u32::MAX as i64 {
        return Err(Error::Invalid("dimensiones de imagen no válidas".into()));
    }
    Ok((width_i as u32, height_i as u32))
}

/// Imagen con máscara propia: las muestras se decodifican ya, nunca al dibujar.
fn masked_data(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    size: (u32, u32),
    bits: i64,
    alpha: ImageAlpha,
) -> Result<ImageData, Error> {
    let data = match plain_components(doc, dict, bits)? {
        Some(components) => load_image(doc, dict, input, size, components, bits)?,
        None => pixels::decode_image(doc, dict, input, size, bits)?,
    };
    match data {
        ImageData::Rgb(rgb) => Ok(ImageData::Masked { rgb, alpha }),
        _ => Err(Error::Unsupported("Image con máscara sin muestras".into())),
    }
}

pub fn parse_image(
    doc: &Document,
    _reference: ObjRef,
    stream: Arc<Stream>,
) -> Result<ImageSource, Error> {
    parse_image_source(doc, &stream.dict, ImageInput::Stream(&stream))
}

pub(crate) fn parse_image_source(
    doc: &Document,
    dict: &Dict,
    input: ImageInput<'_>,
) -> Result<ImageSource, Error> {
    if crate::content::stencil::is_mask(doc, dict)? {
        return Err(Error::Unsupported("Image /ImageMask".into()));
    }
    let (width, height) = image_size(doc, dict)?;
    let bits = match get_optional(doc, dict, b"BitsPerComponent")? {
        None => return Err(Error::Unsupported("Image sin BitsPerComponent".into())),
        Some(v) => as_integer(&v, "BitsPerComponent")?,
    };
    let interpolate = parse_interpolate(doc, dict)?;
    let size = (width, height);
    let data = match image_mask::parse(doc, dict, &input, size, bits)? {
        Some(alpha) => masked_data(doc, dict, &input, size, bits, alpha)?,
        None => match plain_components(doc, dict, bits)? {
            Some(components) => plain_data(doc, dict, &input, size, components, bits)?,
            None => pixels::decode_image(doc, dict, &input, size, bits)?,
        },
    };
    Ok(ImageSource {
        width,
        height,
        interpolate,
        data,
    })
}

/// Gris o RGB sin conversión de color. Un flujo RGB que solo lleva Flate se
/// descomprime al dibujar.
fn plain_data(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    size: (u32, u32),
    components: usize,
    bits: i64,
) -> Result<ImageData, Error> {
    let lazy = match input {
        ImageInput::Stream(stream) if components == 3 => {
            is_single_flate_without_predictor(doc, dict)?.then_some(stream)
        }
        _ => None,
    };
    match lazy {
        Some(stream) => flate_range(doc, stream),
        None => load_image(doc, dict, input, size, components, bits),
    }
}

/// El flujo se queda en el archivo y lo descomprime quien dibuja.
fn flate_range(doc: &Document, stream: &Stream) -> Result<ImageData, Error> {
    // Cifrado, los bytes del archivo no sirven: se quedan los descifrados.
    if doc.is_encrypted() {
        let plain = doc.raw_stream(stream)?.to_vec();
        return Ok(ImageData::Flate {
            range: 0..plain.len(),
            source: Source::from(plain),
        });
    }
    let bad = |_| Error::Invalid("rango de imagen no válido".into());
    let start = usize::try_from(stream.range.start).map_err(bad)?;
    let end = usize::try_from(stream.range.end).map_err(bad)?;
    Ok(ImageData::Flate {
        source: doc.source().clone(),
        range: start..end,
    })
}

/// Descomprime las muestras y las deja en RGB de 8 bits.
fn load_image(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (width, height): (u32, u32),
    components: usize,
    bits: i64,
) -> Result<ImageData, Error> {
    let too_big = || Error::Invalid("imagen demasiado grande".into());
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .filter(|&n| n.checked_mul(3).is_some_and(|n| n <= MAX_IMAGE_BYTES))
        .ok_or_else(too_big)? as usize;
    let width = width as usize;
    let row = (width * components * bits as usize).div_ceil(8);
    let expected = row.checked_mul(height as usize).ok_or_else(too_big)?;
    let mut decoded = input.samples(doc, dict, expected)?;
    if decoded.len() < expected {
        let kind = if components == 3 { "RGB" } else { "gris" };
        return Err(Error::Invalid(format!("imagen {kind} truncada")));
    }
    if components == 3 {
        return Ok(ImageData::Rgb(Arc::from(decoded)));
    }
    if bits != 8 {
        decoded = unpack_gray(&decoded, width, row, bits as usize);
    }
    let mut rgb = Vec::with_capacity(pixels * 3);
    for &g in &decoded[..pixels] {
        rgb.extend_from_slice(&[g, g, g]);
    }
    Ok(ImageData::Rgb(Arc::from(rgb)))
}

/// Muestras de 1, 2 o 4 bits escaladas a 8; cada fila empieza en un byte.
fn unpack_gray(data: &[u8], width: usize, row: usize, bits: usize) -> Vec<u8> {
    let max = (1u16 << bits) - 1;
    let mut out = Vec::with_capacity(data.len() / row * width);
    for line in data.chunks_exact(row) {
        out.extend((0..width).map(|x| {
            let shift = 8 - bits - (x * bits) % 8;
            let value = u16::from(line[x * bits / 8] >> shift) & max;
            (value * 255 / max) as u8
        }));
    }
    out
}
