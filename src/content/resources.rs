//! Lectura de recursos PDF: formularios, patrones, fuentes, estados, imágenes y
//! espacios de color.

use super::soft_mask::{TransferTables, parse_soft_mask};
use crate::color::Space;
use crate::content::image_budget::Shrink;
use crate::content::image_mask;
use crate::content::jpx_image;
use crate::content::pixels;
use crate::content::state::{
    ColorSpace, DeviceSpace, SharedSpace, clamp_unit, parse_blend_name, parse_line_cap,
    parse_line_join,
};
use crate::document::Document;
use crate::error::Error;
use crate::filters::{self, Cap, Predictor};
use crate::fonts::PdfFont;
use crate::geom::{Matrix, Rect};
use crate::pages::parse_group_value;
use crate::scene::{Blend, Group, ImageAlpha, ImageData, ImageSource, LineCap, LineJoin};
use crate::soft_mask::MaskParams;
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
    Mask {
        form: ObjRef,
        params: Option<Arc<MaskParams>>,
    },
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

pub fn parse_extgstate(
    doc: &Document,
    obj: &Obj,
    tables: &mut TransferTables,
) -> Result<ExtGStateDef, Error> {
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
        out.soft_mask = Some(parse_soft_mask(doc, &v, tables)?);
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
    /// Fuente con contornos propios: embebida, Type 0, Type 3 o sustituida.
    pub embedded: Option<Arc<PdfFont>>,
    /// La Helvetica incluida va con StandardEncoding en vez de WinAnsi.
    pub standard_encoding: bool,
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
    let own = |font| FontDef {
        widths: None,
        embedded: Some(font),
        standard_encoding: false,
    };
    if let Some(font) = crate::fonts::load::load(doc, dict, subtype_name)? {
        return Ok(own(font));
    }
    if !matches!(subtype_name, b"Type1" | b"MMType1" | b"TrueType") {
        return Err(Error::Unsupported(format!(
            "Font /Subtype /{}",
            String::from_utf8_lossy(subtype_name)
        )));
    }
    let base = required(doc, dict, b"BaseFont", "Font /BaseFont")?;
    let base_name = base
        .as_name()
        .ok_or_else(|| Error::Invalid("Font /BaseFont no es nombre".into()))?;
    // Helvetica con WinAnsi o StandardEncoding va como serie de glifos.
    let encoding = get_optional(doc, dict, b"Encoding")?;
    let standard_encoding = match &encoding {
        None => Some(true),
        Some(e) => match e.as_name() {
            Some(b"WinAnsiEncoding") => Some(false),
            Some(b"StandardEncoding") => Some(true),
            _ => None,
        },
    };
    match standard_encoding {
        Some(standard_encoding) if subtype_name == b"Type1" && base_name == b"Helvetica" => {
            Ok(FontDef {
                widths: parse_widths(doc, dict)?,
                embedded: None,
                standard_encoding,
            })
        }
        _ => Ok(own(crate::fonts::standard::load(doc, dict)?)),
    }
}

fn parse_widths(doc: &Document, dict: &Dict) -> Result<Option<WidthsTable>, Error> {
    let Some(w) = get_optional(doc, dict, b"Widths")? else {
        return Ok(None);
    };
    let arr = w
        .as_array()
        .ok_or_else(|| Error::Invalid("Widths no es array".into()))?;
    let mut widths = Vec::with_capacity(arr.len());
    for item in arr.iter() {
        let v = doc.deref(item)?;
        widths.push(as_number(&v, "Widths")?);
    }
    let first_char = match get_optional(doc, dict, b"FirstChar")? {
        None => 0,
        Some(v) => as_integer(&v, "FirstChar")?,
    };
    Ok(Some(WidthsTable { first_char, widths }))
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
    (size, bits, target): ((u32, u32), i64, Option<(u32, u32)>),
    (alpha, weights): (ImageAlpha, Option<image_mask::Weights>),
) -> Result<ImageData, Error> {
    let data = match plain_components(doc, dict, bits)? {
        Some(components) if target.is_none() => {
            load_image(doc, dict, input, size, components, bits)?
        }
        _ => pixels::decode_image(doc, dict, input, (size, bits, target), weights)?,
    };
    match data {
        ImageData::Rgb(mut rgb) => {
            // Reducidas, las medidas ya no son las del `/Matte`.
            if target.is_none() {
                image_mask::matte::undo(doc, dict, size, &mut rgb, &alpha)?;
            }
            Ok(ImageData::Masked { rgb, alpha })
        }
        _ => Err(Error::Unsupported("Image con máscara sin muestras".into())),
    }
}

/// Lee una imagen; con `shrink`, reducida a lo que pide lo que se dibuja.
pub(crate) fn parse_image_source(
    doc: &Document,
    dict: &Dict,
    input: ImageInput<'_>,
    shrink: Option<Shrink>,
) -> Result<ImageSource, Error> {
    parse_image_sharing(doc, dict, input, shrink, &Default::default())
}

/// Como `parse_image_source`, reutilizando los pesos de máscara de `last`.
pub(crate) fn parse_image_sharing(
    doc: &Document,
    dict: &Dict,
    input: ImageInput<'_>,
    shrink: Option<Shrink>,
    last: &image_mask::LastWeights,
) -> Result<ImageSource, Error> {
    let ((width, height), bits) = image_dims(doc, dict, &input)?;
    let size = (width, height);
    let interpolate = parse_interpolate(doc, dict)?;
    // `/Matte` se deshace con las muestras enteras; se reduce después.
    let matte = image_mask::matte::applies(doc, dict, size)?;
    let wanted = shrink.filter(|_| matte);
    let shrink = shrink.filter(|_| !matte);
    if jpx_image::is_jpx(doc, dict)? {
        let image = jpx_image::image(doc, dict, &input, interpolate, shrink, last)?;
        return image_mask::matte::finish(doc, dict, image, wanted);
    }
    let alpha = image_mask::parse(doc, dict, &input, (size, bits), shrink)?;
    // Un flujo que se descomprime al dibujar no guarda nada ahora.
    let lazy = alpha.is_none() && lazy_rgb(doc, dict, &input, (size, bits))?;
    let target = shrink
        .filter(|_| !lazy)
        .and_then(|shrink| shrink.target(size));
    let data = match alpha {
        Some(alpha) => {
            let weights = match target {
                Some(_) => image_mask::weights(doc, dict, &input, (size, bits), last)?,
                None => None,
            };
            let shape = (size, bits, target);
            masked_data(doc, dict, &input, shape, (alpha, weights))?
        }
        None => match plain_components(doc, dict, bits)? {
            Some(components) if target.is_none() => {
                plain_data(doc, dict, &input, size, components, bits)?
            }
            _ => pixels::decode_image(doc, dict, &input, (size, bits, target), None)?,
        },
    };
    let (width, height) = target.unwrap_or((width, height));
    let image = ImageSource {
        width,
        height,
        interpolate,
        data,
    };
    Ok(image_mask::matte::shrunk(image, wanted))
}

/// Tamaño y bits de una imagen que no es una plantilla.
pub(crate) fn image_header(doc: &Document, dict: &Dict) -> Result<((u32, u32), i64), Error> {
    if crate::content::stencil::is_mask(doc, dict)? {
        return Err(Error::Unsupported("Image /ImageMask".into()));
    }
    let size = image_size(doc, dict)?;
    // En JPX la profundidad la da el fichero y la entrada es opcional (7.4.9).
    if jpx_image::is_jpx(doc, dict)? {
        return Ok((size, 8));
    }
    let bits = match get_optional(doc, dict, b"BitsPerComponent")? {
        None => return Err(Error::Unsupported("Image sin BitsPerComponent".into())),
        Some(v) => as_integer(&v, "BitsPerComponent")?,
    };
    Ok((size, bits))
}

/// Como `image_header`, pero si la imagen es un JPEG mandan sus medidas: son
/// las de sus muestras.
pub(crate) fn image_dims(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
) -> Result<((u32, u32), i64), Error> {
    let (declared, bits) = image_header(doc, dict)?;
    let size = pixels::jpeg_size(doc, dict, input)?.unwrap_or(declared);
    Ok((size, bits))
}

/// Si la imagen, sin máscara, se queda comprimida hasta que se dibuje.
pub(crate) fn lazy_rgb(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (size, bits): ((u32, u32), i64),
) -> Result<bool, Error> {
    Ok(plain_components(doc, dict, bits)? == Some(3)
        && (is_lazy(doc, dict, input)?
            || large_predicted(doc, dict, input, size, MAX_IMAGE_BYTES)?.is_some()))
}

/// Un flujo de fichero que solo lleva Flate, sin predictor.
fn is_lazy(doc: &Document, dict: &Dict, input: &ImageInput<'_>) -> Result<bool, Error> {
    Ok(matches!(input, ImageInput::Stream(_)) && is_single_flate_without_predictor(doc, dict)?)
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
    if components == 3
        && let Some((stream, predictor)) = large_predicted(doc, dict, input, size, MAX_IMAGE_BYTES)?
    {
        return flate_range(doc, stream, Some(predictor));
    }
    let lazy = match input {
        ImageInput::Stream(stream) if components == 3 => {
            is_lazy(doc, dict, input)?.then_some(stream)
        }
        _ => None,
    };
    match lazy {
        Some(stream) => flate_range(doc, stream, None),
        None => load_image(doc, dict, input, size, components, bits),
    }
}

/// El flujo se queda en el archivo y lo descomprime quien dibuja.
pub(crate) fn flate_range(
    doc: &Document,
    stream: &Stream,
    predictor: Option<Predictor>,
) -> Result<ImageData, Error> {
    // Cifrado, los bytes del archivo no sirven: se quedan los descifrados.
    if doc.is_encrypted() {
        let plain = doc.raw_stream(stream)?.to_vec();
        return Ok(ImageData::Flate {
            range: 0..plain.len(),
            source: Source::from(plain),
            predictor,
        });
    }
    let bad = |_| Error::Invalid("rango de imagen no válido".into());
    let start = usize::try_from(stream.range.start).map_err(bad)?;
    let end = usize::try_from(stream.range.end).map_err(bad)?;
    Ok(ImageData::Flate {
        source: doc.source().clone(),
        range: start..end,
        predictor,
    })
}

/// Si la lectura entera acepta una imagen RGB de ese tamaño: con `limit`
/// bytes como mucho.
fn fits_whole((width, height): (u32, u32), limit: u64) -> bool {
    let pixels = u64::from(width).checked_mul(u64::from(height));
    pixels
        .and_then(|n| n.checked_mul(3))
        .is_some_and(|n| n <= limit)
}

/// El flujo y el predictor de una imagen RGB que solo lleva Flate y que la
/// lectura entera, con su tope de `limit` bytes, rechazaría.
pub(crate) fn large_predicted<'a>(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'a>,
    size: (u32, u32),
    limit: u64,
) -> Result<Option<(&'a Stream, Predictor)>, Error> {
    let ImageInput::Stream(stream) = input else {
        return Ok(None);
    };
    if fits_whole(size, limit) {
        return Ok(None);
    }
    let chain = filters::parse(dict, |obj| doc.deref(obj))?;
    let [filter] = chain.as_slice() else {
        return Ok(None);
    };
    if filter.name != b"FlateDecode" {
        return Ok(None);
    }
    Ok(Predictor::parse(&filter.parms)?.map(|predictor| (*stream, predictor)))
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
        .filter(|_| fits_whole((width, height), MAX_IMAGE_BYTES))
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
    // Directo en el `Arc`: montarlo en un `Vec` y copiarlo doblaba el pico.
    let mut rgb: Arc<[u8]> = std::iter::repeat_n(0, pixels * 3).collect();
    if let Some(rgb) = Arc::get_mut(&mut rgb) {
        for (out, &g) in rgb
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(&decoded[..pixels])
        {
            out.fill(g);
        }
    }
    Ok(ImageData::Rgb(rgb))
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
