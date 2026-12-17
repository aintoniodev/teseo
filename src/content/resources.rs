//! Lectura de recursos PDF: formularios, patrones, fuentes, estados, imágenes y
//! espacios de color.

use crate::content::state::{
    ColorSpace, DeviceSpace, clamp_unit, parse_blend_name, parse_line_cap, parse_line_join,
};
use crate::document::Document;
use crate::error::Error;
use crate::geom::{Matrix, Rect};
use crate::scene::{Blend, Group, ImageData, ImageSource, LineCap, LineJoin};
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

/// Analiza un `/Group` de transparencia. Un valor nulo o ausente no es grupo.
pub fn parse_group_value(doc: &Document, value: Option<&Obj>) -> Result<Option<Group>, Error> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let resolved = doc.deref(raw)?;
    let dict = match resolved {
        Obj::Null => return Ok(None),
        Obj::Dict(d) => d,
        _ => return Err(Error::Invalid("Group no es diccionario".into())),
    };
    let s = required(doc, &dict, b"S", "Group /S")?;
    let name = s
        .as_name()
        .ok_or_else(|| Error::Invalid("Group /S no es nombre".into()))?;
    if name != b"Transparency" {
        return Err(Error::Unsupported(format!(
            "Group /S /{}",
            String::from_utf8_lossy(name)
        )));
    }
    let isolated = match get_optional(doc, &dict, b"I")? {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| Error::Invalid("Group /I no es booleano".into()))?,
    };
    let knockout = match get_optional(doc, &dict, b"K")? {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| Error::Invalid("Group /K no es booleano".into()))?,
    };
    Ok(Some(Group { isolated, knockout }))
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

pub struct PatternHeader {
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
    Shading { shading: Obj, matrix: Matrix },
}

pub fn parse_pattern_header(doc: &Document, reference: ObjRef) -> Result<ParsedPattern, Error> {
    let resolved = doc.resolve(reference)?;
    let dict = resolved
        .as_dict()
        .ok_or_else(|| Error::Invalid("patrón sin diccionario".into()))?;
    let pattern_type = required(doc, dict, b"PatternType", "PatternType")?;
    let pattern_type = as_integer(&pattern_type, "PatternType")?;
    match pattern_type {
        1 => {
            let stream = resolved
                .as_stream()
                .cloned()
                .map(Arc::new)
                .ok_or_else(|| Error::Invalid("patrón de mosaico sin flujo".into()))?;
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
            Ok(ParsedPattern::Tiling(PatternHeader {
                stream,
                stream_bbox: bbox,
                x_step,
                y_step,
                matrix,
                paint_type,
                resources,
            }))
        }
        2 => {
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
            })
        }
        other => Err(Error::Unsupported(format!("PatternType {other}"))),
    }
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
    pub font: Option<(Vec<u8>, f64)>,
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
        let name_obj = doc.deref(&arr[0])?;
        let name = name_obj
            .as_name()
            .ok_or_else(|| Error::Invalid("Font de ExtGState sin nombre".into()))?
            .to_vec();
        let size_obj = doc.deref(&arr[1])?;
        let size = as_number(&size_obj, "Font de ExtGState")?;
        out.font = Some((name, size));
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
    if let Some(fd) = get_optional(doc, dict, b"FontDescriptor")?
        && let Some(fd_dict) = fd.as_dict()
    {
        for key in [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"] {
            if get_optional(doc, fd_dict, key)?.is_some() {
                return Err(Error::Unsupported("Font incrustada".into()));
            }
        }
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
    Ok(FontDef { widths })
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
            if first_name == b"Pattern" {
                let base = if let Some(second) = items.get(1) {
                    let base_obj = doc.deref(second)?;
                    let base_name = base_obj
                        .as_name()
                        .ok_or_else(|| Error::Invalid("ColorSpace base no es nombre".into()))?;
                    Some(parse_device_space(base_name)?)
                } else {
                    None
                };
                Ok(ColorSpace::Pattern(base))
            } else {
                Err(Error::Unsupported(format!(
                    "ColorSpace /{}",
                    String::from_utf8_lossy(first_name)
                )))
            }
        }
        _ => Err(Error::Invalid("ColorSpace no válido".into())),
    }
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

pub fn parse_image(
    doc: &Document,
    _reference: ObjRef,
    stream: Arc<Stream>,
) -> Result<ImageSource, Error> {
    let dict = &stream.dict;
    if let Some(v) = get_optional(doc, dict, b"ImageMask")?
        && v.as_bool() == Some(true)
    {
        return Err(Error::Unsupported("Image /ImageMask".into()));
    }
    if get_optional(doc, dict, b"Mask")?.is_some() {
        return Err(Error::Unsupported("Image /Mask".into()));
    }
    if get_optional(doc, dict, b"SMask")?.is_some() {
        return Err(Error::Unsupported("Image /SMask".into()));
    }
    let width_obj = required(doc, dict, b"Width", "Image /Width")?;
    let height_obj = required(doc, dict, b"Height", "Image /Height")?;
    let width_i = as_integer(&width_obj, "Width")?;
    let height_i = as_integer(&height_obj, "Height")?;
    if width_i <= 0 || height_i <= 0 || width_i > u32::MAX as i64 || height_i > u32::MAX as i64 {
        return Err(Error::Invalid("dimensiones de imagen no válidas".into()));
    }
    let width = width_i as u32;
    let height = height_i as u32;
    let bits = match get_optional(doc, dict, b"BitsPerComponent")? {
        None => return Err(Error::Unsupported("Image sin BitsPerComponent".into())),
        Some(v) => as_integer(&v, "BitsPerComponent")?,
    };
    if bits != 8 {
        return Err(Error::Unsupported(format!("BitsPerComponent {bits}")));
    }
    let cs_obj = required(doc, dict, b"ColorSpace", "Image /ColorSpace")?;
    let cs_name = cs_obj
        .as_name()
        .ok_or_else(|| Error::Unsupported("Image ColorSpace no admitido".into()))?;
    let components = match cs_name {
        b"DeviceRGB" => 3usize,
        b"DeviceGray" => 1usize,
        other => {
            return Err(Error::Unsupported(format!(
                "Image ColorSpace /{}",
                String::from_utf8_lossy(other)
            )));
        }
    };
    parse_image_decode(doc, dict, components)?;
    let interpolate = match get_optional(doc, dict, b"Interpolate")? {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| Error::Invalid("Interpolate no es booleano".into()))?,
    };
    let single_flate = is_single_flate_without_predictor(doc, dict)?;
    let data = if single_flate && components == 3 {
        let start = usize::try_from(stream.range.start)
            .map_err(|_| Error::Invalid("rango de imagen no válido".into()))?;
        let end = usize::try_from(stream.range.end)
            .map_err(|_| Error::Invalid("rango de imagen no válido".into()))?;
        ImageData::Flate {
            source: doc.source().clone(),
            range: start..end,
        }
    } else {
        let decoded = doc.stream_data(&stream)?;
        let pixels = (width as u64)
            .checked_mul(height as u64)
            .ok_or_else(|| Error::Invalid("imagen demasiado grande".into()))?;
        if components == 3 {
            let expected = pixels
                .checked_mul(3)
                .ok_or_else(|| Error::Invalid("imagen demasiado grande".into()))?;
            let expected = usize::try_from(expected)
                .map_err(|_| Error::Invalid("imagen demasiado grande".into()))?;
            if decoded.len() < expected {
                return Err(Error::Invalid("imagen RGB truncada".into()));
            }
            if decoded.len() == expected {
                ImageData::Rgb(decoded)
            } else {
                ImageData::Rgb(Arc::from(&decoded[..expected]))
            }
        } else {
            let expected = usize::try_from(pixels)
                .map_err(|_| Error::Invalid("imagen demasiado grande".into()))?;
            if decoded.len() < expected {
                return Err(Error::Invalid("imagen gris truncada".into()));
            }
            let mut rgb = Vec::with_capacity(
                expected
                    .checked_mul(3)
                    .ok_or_else(|| Error::Invalid("imagen demasiado grande".into()))?,
            );
            for &g in &decoded[..expected] {
                rgb.extend_from_slice(&[g, g, g]);
            }
            ImageData::Rgb(Arc::from(rgb))
        }
    };
    Ok(ImageSource {
        width,
        height,
        interpolate,
        data,
    })
}
