//! Espacios de color del ISO 32000 §8.6 y su conversión a sRGB.
//!
//! Gris y RGB de dispositivo pasan tal cual; CMYK, sin perfil, como lo pintan
//! los lectores maduros (ver [`cmyk`]). `ICCBased` se trata como el espacio de
//! dispositivo con sus mismas componentes (o su `/Alternate`). `CalGray` y
//! `CalRGB` aplican su gamma y su matriz (ver [`calibrated`]). `Lab` pasa a XYZ
//! con su punto blanco, se adapta a D65 con la matriz de Bradford y se codifica
//! con la curva de sRGB.

mod calibrated;
pub(crate) mod cmyk;

use calibrated::Calibrated;

use crate::document::Document;
use crate::error::Error;
use crate::filters::Cap;
use crate::function::Function;
use crate::syntax::{Dict, Obj};

/// Tintas que admite un `DeviceN` (límite del anexo C).
pub const MAX_COMPONENTS: usize = 32;
/// Niveles de espacios que se apoyan en otros.
const MAX_NESTING: usize = 4;

/// Un espacio de color ya leído.
#[derive(Debug, Clone)]
pub enum Space {
    Gray,
    Rgb,
    Cmyk,
    Lab(Lab),
    /// `CalGray` o `CalRGB` con punto blanco.
    Calibrated(Box<Calibrated>),
    Indexed(Box<Indexed>),
    /// `Separation` o `DeviceN`.
    Tint(Box<Tint>),
}

#[derive(Debug, Clone, Copy)]
pub struct Lab {
    pub white: [f64; 3],
    /// `amin amax bmin bmax`.
    pub range: [f64; 4],
}

#[derive(Debug, Clone)]
pub struct Indexed {
    pub base: Space,
    pub hival: u8,
    /// `(hival + 1) * base.components()` bytes.
    pub table: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Tint {
    pub components: usize,
    pub kind: TintKind,
}

#[derive(Debug, Clone)]
pub enum TintKind {
    /// Todas las tintas se llaman `None`: no pinta nada.
    Nothing,
    /// `Separation /All`: la tinta va a todos los colorantes.
    All,
    Alternate {
        space: Space,
        transform: Function,
    },
}

impl Space {
    /// Lee un espacio dado por nombre o por array.
    pub fn parse(doc: &Document, raw: &Obj) -> Result<Space, Error> {
        parse_nested(doc, raw, 0)
    }

    /// Si convertir a RGB pasa por `DeviceCMYK`.
    fn uses_cmyk(&self) -> bool {
        match self {
            Space::Cmyk => true,
            Space::Indexed(indexed) => indexed.base.uses_cmyk(),
            Space::Tint(tint) => match &tint.kind {
                TintKind::Alternate { space, .. } => space.uses_cmyk(),
                TintKind::Nothing | TintKind::All => false,
            },
            Space::Gray | Space::Rgb | Space::Lab(_) | Space::Calibrated(_) => false,
        }
    }

    /// Si lo que se lea ahora de `dict`, una imagen o un sombreado, depende de
    /// estar en una máscara de luminosidad. Lo que no convierte CMYK se lee
    /// una sola vez para la página y la máscara.
    pub(crate) fn formula_matters(doc: &Document, dict: &Dict) -> bool {
        if !cmyk::device_formula() {
            return false;
        }
        match dict.get(b"ColorSpace") {
            Some(raw) => Space::parse(doc, raw).map_or(true, |space| space.uses_cmyk()),
            // Las plantillas no tienen colores; una JPX puede traer CMYK.
            None => dict.get(b"ImageMask").is_none(),
        }
    }

    pub fn components(&self) -> usize {
        match self {
            Space::Gray | Space::Indexed(_) => 1,
            Space::Rgb | Space::Lab(_) => 3,
            Space::Cmyk => 4,
            Space::Calibrated(space) => space.components(),
            Space::Tint(tint) => tint.components,
        }
    }

    /// Intervalo de la componente `i`, para recortar operandos.
    pub fn bounds(&self, i: usize) -> (f64, f64) {
        match self {
            Space::Indexed(indexed) => (0.0, f64::from(indexed.hival)),
            Space::Lab(lab) => match i {
                0 => (0.0, 100.0),
                1 => (lab.range[0], lab.range[1]),
                _ => (lab.range[2], lab.range[3]),
            },
            _ => (0.0, 1.0),
        }
    }

    /// `/Decode` por omisión de una imagen con `bits` por componente.
    pub fn default_decode(&self, i: usize, bits: u32) -> (f64, f64) {
        match self {
            Space::Indexed(_) => (0.0, ((1u32 << bits) - 1) as f64),
            _ => self.bounds(i),
        }
    }

    /// Componentes del color inicial tras `cs`.
    pub fn initial(&self) -> Vec<f64> {
        match self {
            Space::Tint(tint) => vec![1.0; tint.components],
            Space::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
            _ => (0..self.components())
                .map(|i| {
                    let (low, high) = self.bounds(i);
                    0.0f64.clamp(low, high)
                })
                .collect(),
        }
    }

    /// Color sRGB de unas componentes; `None` si el espacio no pinta.
    /// Las componentes que falten valen cero.
    pub fn to_rgb(&self, components: &[f64]) -> Result<Option<[f32; 3]>, Error> {
        let at = |i: usize| {
            let (low, high) = self.bounds(i);
            components.get(i).copied().unwrap_or(0.0).clamp(low, high)
        };
        let unit = |i: usize| at(i) as f32;
        Ok(match self {
            Space::Gray => Some([unit(0); 3]),
            Space::Rgb => Some([unit(0), unit(1), unit(2)]),
            Space::Cmyk => Some(cmyk::to_rgb([unit(0), unit(1), unit(2), unit(3)])),
            Space::Lab(lab) => Some(lab_to_rgb(lab.white, [at(0), at(1), at(2)])),
            Space::Calibrated(space) => Some(space.rgb([at(0), at(1), at(2)])),
            Space::Indexed(indexed) => indexed.lookup(at(0).round() as usize)?,
            Space::Tint(tint) => tint.to_rgb(components)?,
        })
    }
}

impl Indexed {
    pub(crate) fn lookup(&self, index: usize) -> Result<Option<[f32; 3]>, Error> {
        let values = self.base_values(index);
        self.base.to_rgb(&values[..self.base.components()])
    }

    /// Componentes en el espacio base de la entrada `index` de la tabla.
    pub(crate) fn base_values(&self, index: usize) -> [f64; MAX_COMPONENTS] {
        let n = self.base.components();
        let start = index.min(usize::from(self.hival)) * n;
        let mut values = [0.0f64; MAX_COMPONENTS];
        for (i, value) in values.iter_mut().enumerate().take(n) {
            let byte = self.table.get(start + i).copied().unwrap_or(0);
            let (low, high) = self.base.bounds(i);
            *value = low + f64::from(byte) / 255.0 * (high - low);
        }
        values
    }
}

impl Tint {
    fn to_rgb(&self, components: &[f64]) -> Result<Option<[f32; 3]>, Error> {
        let mut input = [0.0f64; MAX_COMPONENTS];
        for (slot, &v) in input.iter_mut().zip(components) {
            *slot = v.clamp(0.0, 1.0);
        }
        match &self.kind {
            TintKind::Nothing => Ok(None),
            TintKind::All => Ok(Some([1.0 - input[0] as f32; 3])),
            TintKind::Alternate { space, transform } => {
                let mut output = [0.0f64; MAX_COMPONENTS];
                transform.eval(&input[..self.components], &mut output)?;
                space.to_rgb(&output[..space.components()])
            }
        }
    }
}

fn srgb_encode(v: f64) -> f32 {
    let v = v.clamp(0.0, 1.0);
    let out = if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    out as f32
}

fn multiply(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

const BRADFORD: [[f64; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];
const BRADFORD_INVERSE: [[f64; 3]; 3] = [
    [0.986_992_9, -0.147_054_3, 0.159_962_7],
    [0.432_305_3, 0.518_360_3, 0.049_291_2],
    [-0.008_528_7, 0.040_042_8, 0.968_486_7],
];
const XYZ_TO_SRGB: [[f64; 3]; 3] = [
    [3.240_454_2, -1.537_138_5, -0.498_531_4],
    [-0.969_266, 1.876_010_8, 0.041_556],
    [0.055_643_4, -0.204_025_9, 1.057_225_2],
];
const D65: [f64; 3] = [0.950_47, 1.0, 1.088_83];

/// CIE L*a*b* relativo a `white` a sRGB.
fn lab_to_rgb(white: [f64; 3], [l, a, b]: [f64; 3]) -> [f32; 3] {
    let fy = (l + 16.0) / 116.0;
    let inverse = |t: f64| {
        if t >= 6.0 / 29.0 {
            t * t * t
        } else {
            108.0 / 841.0 * (t - 4.0 / 29.0)
        }
    };
    let xyz = [
        white[0] * inverse(fy + a / 500.0),
        white[1] * inverse(fy),
        white[2] * inverse(fy - b / 200.0),
    ];
    xyz_to_srgb(white, xyz)
}

/// XYZ relativo a `white`, adaptado a D65 y codificado en sRGB.
fn xyz_to_srgb(white: [f64; 3], xyz: [f64; 3]) -> [f32; 3] {
    let source = multiply(&BRADFORD, white);
    let target = multiply(&BRADFORD, D65);
    let mut cone = multiply(&BRADFORD, xyz);
    for i in 0..3 {
        if source[i] != 0.0 {
            cone[i] *= target[i] / source[i];
        }
    }
    let linear = multiply(&XYZ_TO_SRGB, multiply(&BRADFORD_INVERSE, cone));
    linear.map(srgb_encode)
}

fn unsupported(name: &[u8]) -> Error {
    Error::Unsupported(format!("ColorSpace /{}", String::from_utf8_lossy(name)))
}

fn device_by_name(name: &[u8]) -> Option<Space> {
    match name {
        b"DeviceGray" | b"CalGray" => Some(Space::Gray),
        b"DeviceRGB" | b"CalRGB" => Some(Space::Rgb),
        b"DeviceCMYK" => Some(Space::Cmyk),
        _ => None,
    }
}

fn parse_nested(doc: &Document, raw: &Obj, depth: usize) -> Result<Space, Error> {
    if depth > MAX_NESTING {
        return Err(Error::Invalid("ColorSpace demasiado anidado".into()));
    }
    match doc.deref(raw)? {
        Obj::Name(name) => device_by_name(&name).ok_or_else(|| unsupported(&name)),
        Obj::Array(items) => parse_array(doc, &items, depth),
        _ => Err(Error::Invalid("ColorSpace no válido".into())),
    }
}

fn parse_array(doc: &Document, items: &[Obj], depth: usize) -> Result<Space, Error> {
    let family = items
        .first()
        .map(|first| doc.deref(first))
        .transpose()?
        .ok_or_else(|| Error::Invalid("ColorSpace vacío".into()))?;
    let name = family
        .as_name()
        .ok_or_else(|| Error::Invalid("ColorSpace no es nombre".into()))?;
    let item = |i: usize| {
        items
            .get(i)
            .ok_or_else(|| Error::Invalid("ColorSpace incompleto".into()))
    };
    match name {
        b"ICCBased" => parse_icc(doc, item(1)?, depth),
        b"CalGray" => calibrated::parse_gray(doc, items.get(1)),
        b"CalRGB" => calibrated::parse_rgb(doc, items.get(1)),
        b"Lab" => parse_lab(doc, item(1)?),
        b"Indexed" | b"I" => parse_indexed(doc, item(1)?, item(2)?, item(3)?, depth),
        b"Separation" => parse_separation(doc, item(1)?, item(2)?, item(3)?, depth),
        b"DeviceN" => parse_device_n(doc, item(1)?, item(2)?, item(3)?, depth),
        other => device_by_name(other).ok_or_else(|| unsupported(other)),
    }
}

fn dict_of(doc: &Document, raw: &Obj, what: &'static str) -> Result<Dict, Error> {
    let resolved = doc.deref(raw)?;
    resolved
        .as_dict()
        .cloned()
        .ok_or_else(|| Error::Invalid(format!("{what} sin diccionario")))
}

fn parse_icc(doc: &Document, raw: &Obj, depth: usize) -> Result<Space, Error> {
    let dict = dict_of(doc, raw, "ICCBased")?;
    let n = match dict.get(b"N") {
        Some(n) => doc.deref(n)?.as_i64(),
        None => None,
    };
    if let Some(alternate) = dict.get(b"Alternate") {
        match parse_nested(doc, alternate, depth + 1) {
            Ok(space)
                if n.is_none_or(|n| n == space.components() as i64)
                    && !matches!(space, Space::Indexed(_) | Space::Tint(_)) =>
            {
                return Ok(space);
            }
            // Un `/Alternate` roto no estorba si `/N` basta.
            Err(e) if !matches!(n, Some(1 | 3 | 4)) => return Err(e),
            _ => {}
        }
    }
    match n {
        Some(1) => Ok(Space::Gray),
        Some(3) => Ok(Space::Rgb),
        Some(4) => Ok(Space::Cmyk),
        _ => Err(Error::Invalid("ICCBased sin /N válido".into())),
    }
}

fn numbers<const N: usize>(doc: &Document, raw: &Obj) -> Result<[f64; N], Error> {
    let resolved = doc.deref(raw)?;
    let items = resolved
        .as_array()
        .filter(|a| a.len() == N)
        .ok_or_else(|| Error::Invalid("ColorSpace: array de longitud no válida".into()))?;
    let mut out = [0.0; N];
    for (slot, item) in out.iter_mut().zip(items) {
        *slot = doc
            .deref(item)?
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| Error::Invalid("ColorSpace: número no válido".into()))?;
    }
    Ok(out)
}

fn parse_lab(doc: &Document, raw: &Obj) -> Result<Space, Error> {
    let dict = dict_of(doc, raw, "Lab")?;
    let white = numbers::<3>(
        doc,
        dict.get(b"WhitePoint")
            .ok_or(Error::Missing("WhitePoint"))?,
    )?;
    if white.iter().any(|&v| v <= 0.0) {
        return Err(Error::Invalid("WhitePoint no positivo".into()));
    }
    let range = match dict.get(b"Range") {
        Some(range) => numbers::<4>(doc, range)?,
        None => [-100.0, 100.0, -100.0, 100.0],
    };
    if range[0] > range[1] || range[2] > range[3] {
        return Err(Error::Invalid("Range de Lab invertido".into()));
    }
    Ok(Space::Lab(Lab { white, range }))
}

fn parse_indexed(
    doc: &Document,
    base: &Obj,
    hival: &Obj,
    table: &Obj,
    depth: usize,
) -> Result<Space, Error> {
    let base = parse_nested(doc, base, depth + 1)?;
    if matches!(base, Space::Indexed(_)) {
        return Err(Error::Invalid("Indexed sobre Indexed".into()));
    }
    let hival = doc
        .deref(hival)?
        .as_i64()
        .and_then(|h| u8::try_from(h).ok())
        .ok_or_else(|| Error::Invalid("hival de Indexed fuera de 0..255".into()))?;
    let needed = (usize::from(hival) + 1) * base.components();
    let mut table = match doc.deref(table)? {
        Obj::Str(bytes) => bytes.to_vec(),
        Obj::Stream(stream) => doc.stream_data_capped(&stream, Cap::truncated(needed))?,
        _ => return Err(Error::Invalid("tabla de Indexed no válida".into())),
    };
    if table.len() < needed {
        return Err(Error::Invalid("tabla de Indexed truncada".into()));
    }
    table.truncate(needed);
    table.shrink_to_fit();
    Ok(Space::Indexed(Box::new(Indexed { base, hival, table })))
}

/// Espacio alternativo y función de tinta de `components` entradas.
fn parse_alternate(
    doc: &Document,
    space: &Obj,
    function: &Obj,
    components: usize,
    depth: usize,
) -> Result<TintKind, Error> {
    let space = parse_nested(doc, space, depth + 1)?;
    if matches!(space, Space::Indexed(_) | Space::Tint(_)) {
        return Err(Error::Invalid("espacio alternativo no válido".into()));
    }
    let transform = Function::parse(doc, function)?;
    if transform.inputs() != components || transform.outputs() != space.components() {
        return Err(Error::Invalid(
            "la función de tinta no encaja con su espacio".into(),
        ));
    }
    Ok(TintKind::Alternate { space, transform })
}

fn parse_separation(
    doc: &Document,
    name: &Obj,
    space: &Obj,
    function: &Obj,
    depth: usize,
) -> Result<Space, Error> {
    let kind = match doc.deref(name)?.as_name() {
        Some(b"None") => TintKind::Nothing,
        Some(b"All") => TintKind::All,
        Some(_) => parse_alternate(doc, space, function, 1, depth)?,
        None => return Err(Error::Invalid("Separation sin nombre de tinta".into())),
    };
    Ok(Space::Tint(Box::new(Tint {
        components: 1,
        kind,
    })))
}

fn parse_device_n(
    doc: &Document,
    names: &Obj,
    space: &Obj,
    function: &Obj,
    depth: usize,
) -> Result<Space, Error> {
    let names = doc.deref(names)?;
    let names = names
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= MAX_COMPONENTS)
        .ok_or_else(|| Error::Invalid("DeviceN sin tintas válidas".into()))?;
    let mut nothing = true;
    for name in names {
        nothing &= doc.deref(name)?.as_name() == Some(b"None");
    }
    let kind = if nothing {
        TintKind::Nothing
    } else {
        parse_alternate(doc, space, function, names.len(), depth)?
    };
    Ok(Space::Tint(Box::new(Tint {
        components: names.len(),
        kind,
    })))
}

#[cfg(test)]
mod tests;
