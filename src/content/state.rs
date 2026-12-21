//! Estado gráfico persistente, colores y claves de deduplicación.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::color::Space;
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::{Blend, Clip, ClipId, LineCap, LineJoin, State, StrokeStyle};

/// Identificador de una definición de fuente ya validada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontDefId(pub u32);

/// Identificador de una definición de patrón ya analizada.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PatternDefId(pub u32);

/// Espacios de color de dispositivo admitidos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceSpace {
    Gray,
    Rgb,
    Cmyk,
}

impl DeviceSpace {
    pub fn components(self) -> usize {
        match self {
            DeviceSpace::Gray => 1,
            DeviceSpace::Rgb => 3,
            DeviceSpace::Cmyk => 4,
        }
    }

    pub fn initial_rgb(self) -> [f32; 3] {
        match self {
            DeviceSpace::Gray | DeviceSpace::Rgb | DeviceSpace::Cmyk => [0.0, 0.0, 0.0],
        }
    }

    /// Convierte componentes ya recortados a 0..1 en RGB.
    pub fn to_rgb(self, components: &[f32]) -> [f32; 3] {
        match self {
            DeviceSpace::Gray => [components[0], components[0], components[0]],
            DeviceSpace::Rgb => [components[0], components[1], components[2]],
            DeviceSpace::Cmyk => {
                let c = components[0];
                let m = components[1];
                let y = components[2];
                let k = components[3];
                [
                    1.0 - (c + k).min(1.0),
                    1.0 - (m + k).min(1.0),
                    1.0 - (y + k).min(1.0),
                ]
            }
        }
    }
}

/// Espacio que no es de dispositivo. Se compara por identidad: dos lecturas
/// iguales cuentan como distintas y, como mucho, repiten trabajo.
#[derive(Debug, Clone)]
pub struct SharedSpace(pub Arc<Space>);

impl PartialEq for SharedSpace {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SharedSpace {}

impl Hash for SharedSpace {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

/// Espacio de color actual, incluido el patrón con su espacio base opcional.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ColorSpace {
    Device(DeviceSpace),
    Pattern(Option<DeviceSpace>),
    Special(SharedSpace),
    PatternSpecial(SharedSpace),
}

impl ColorSpace {
    /// Color vigente nada más elegir el espacio (ISO 32000 §8.6).
    pub fn initial_color(&self) -> Result<ColorValue, Error> {
        match self {
            ColorSpace::Device(space) => Ok(ColorValue::Rgb(space.initial_rgb())),
            ColorSpace::Pattern(_) | ColorSpace::PatternSpecial(_) => Ok(ColorValue::UnsetPattern),
            ColorSpace::Special(SharedSpace(space)) => {
                Ok(ColorValue::from_tint(space.to_rgb(&space.initial())?))
            }
        }
    }
}

/// Color elegido para un patrón sin coloración, con su espacio base.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PatternColor {
    pub rgb: [f32; 3],
    pub space: DeviceSpace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PatternColorKey {
    pub rgb: [u32; 3],
    pub space: u8,
}

impl PatternColor {
    pub fn key(self) -> PatternColorKey {
        PatternColorKey {
            rgb: [
                self.rgb[0].to_bits(),
                self.rgb[1].to_bits(),
                self.rgb[2].to_bits(),
            ],
            space: match self.space {
                DeviceSpace::Gray => 0,
                DeviceSpace::Rgb => 1,
                DeviceSpace::Cmyk => 2,
            },
        }
    }
}

/// Color actual de relleno o trazo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorValue {
    Rgb([f32; 3]),
    Pattern {
        def: PatternDefId,
        color: Option<PatternColor>,
    },
    UnsetPattern,
    /// El color no pinta (`/None` en Separation o DeviceN).
    Invisible,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ColorValueKey {
    Rgb([u32; 3]),
    Pattern {
        def: PatternDefId,
        color: Option<PatternColorKey>,
    },
    UnsetPattern,
    Invisible,
}

impl ColorValue {
    /// De lo que da un espacio de color: sin tinta no se pinta.
    pub fn from_tint(rgb: Option<[f32; 3]>) -> ColorValue {
        rgb.map_or(ColorValue::Invisible, ColorValue::Rgb)
    }

    pub fn key(self) -> ColorValueKey {
        match self {
            ColorValue::Rgb(rgb) => {
                ColorValueKey::Rgb([rgb[0].to_bits(), rgb[1].to_bits(), rgb[2].to_bits()])
            }
            ColorValue::Pattern { def, color } => ColorValueKey::Pattern {
                def,
                color: color.map(PatternColor::key),
            },
            ColorValue::UnsetPattern => ColorValueKey::UnsetPattern,
            ColorValue::Invisible => ColorValueKey::Invisible,
        }
    }
}

pub fn clamp_unit(v: f64) -> f32 {
    v.clamp(0.0, 1.0) as f32
}

pub fn matrix_bits(m: Matrix) -> [u64; 6] {
    [
        m.a.to_bits(),
        m.b.to_bits(),
        m.c.to_bits(),
        m.d.to_bits(),
        m.e.to_bits(),
        m.f.to_bits(),
    ]
}

pub fn blend_code(blend: Blend) -> u8 {
    match blend {
        Blend::Normal => 0,
        Blend::Multiply => 1,
        Blend::Screen => 2,
        Blend::Overlay => 3,
        Blend::Darken => 4,
        Blend::Lighten => 5,
        Blend::ColorDodge => 6,
        Blend::ColorBurn => 7,
        Blend::HardLight => 8,
        Blend::SoftLight => 9,
        Blend::Difference => 10,
        Blend::Exclusion => 11,
        Blend::Hue => 12,
        Blend::Saturation => 13,
        Blend::Color => 14,
        Blend::Luminosity => 15,
    }
}

pub fn parse_blend_name(name: &[u8]) -> Option<Blend> {
    Some(match name {
        b"Normal" | b"Compatible" => Blend::Normal,
        b"Multiply" => Blend::Multiply,
        b"Screen" => Blend::Screen,
        b"Overlay" => Blend::Overlay,
        b"Darken" => Blend::Darken,
        b"Lighten" => Blend::Lighten,
        b"ColorDodge" => Blend::ColorDodge,
        b"ColorBurn" => Blend::ColorBurn,
        b"HardLight" => Blend::HardLight,
        b"SoftLight" => Blend::SoftLight,
        b"Difference" => Blend::Difference,
        b"Exclusion" => Blend::Exclusion,
        b"Hue" => Blend::Hue,
        b"Saturation" => Blend::Saturation,
        b"Color" => Blend::Color,
        b"Luminosity" => Blend::Luminosity,
        _ => return None,
    })
}

pub fn line_cap_code(cap: LineCap) -> u8 {
    match cap {
        LineCap::Butt => 0,
        LineCap::Round => 1,
        LineCap::Square => 2,
    }
}

pub fn parse_line_cap(n: i64) -> Result<LineCap, crate::error::Error> {
    match n {
        0 => Ok(LineCap::Butt),
        1 => Ok(LineCap::Round),
        2 => Ok(LineCap::Square),
        _ => Err(crate::error::Error::Invalid(format!(
            "extremo de línea {n} no válido"
        ))),
    }
}

pub fn line_join_code(join: LineJoin) -> u8 {
    match join {
        LineJoin::Miter => 0,
        LineJoin::Round => 1,
        LineJoin::Bevel => 2,
    }
}

pub fn parse_line_join(n: i64) -> Result<LineJoin, crate::error::Error> {
    match n {
        0 => Ok(LineJoin::Miter),
        1 => Ok(LineJoin::Round),
        2 => Ok(LineJoin::Bevel),
        _ => Err(crate::error::Error::Invalid(format!(
            "unión de línea {n} no válida"
        ))),
    }
}

/// Estado gráfico completo durante la ejecución de un flujo de contenido.
#[derive(Debug, Clone)]
pub struct GraphicsState {
    pub ctm: Matrix,
    pub line_width: f64,
    pub line_cap: LineCap,
    pub line_join: LineJoin,
    pub miter_limit: f64,
    /// Compartido por referencia: `q` lo copia sin duplicar guiones de miles de
    /// números. Se reemplaza entero, nunca se edita en sitio.
    pub dash: Arc<[f64]>,
    pub dash_phase: f64,
    pub fill_space: ColorSpace,
    pub fill_color: ColorValue,
    pub stroke_space: ColorSpace,
    pub stroke_color: ColorValue,
    pub char_spacing: f64,
    pub word_spacing: f64,
    pub horizontal_scale: f64,
    pub leading: f64,
    pub font: Option<FontDefId>,
    pub font_size: f64,
    pub render_mode: i64,
    pub rise: f64,
    pub text_matrix: Matrix,
    pub text_line_matrix: Matrix,
    pub blend: Blend,
    pub fill_alpha: f32,
    pub stroke_alpha: f32,
    pub soft_mask: Option<crate::scene::SoftMask>,
    pub clip: Option<ClipId>,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: Matrix::identity(),
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 10.0,
            dash: Arc::from([]),
            dash_phase: 0.0,
            fill_space: ColorSpace::Device(DeviceSpace::Gray),
            fill_color: ColorValue::Rgb([0.0, 0.0, 0.0]),
            stroke_space: ColorSpace::Device(DeviceSpace::Gray),
            stroke_color: ColorValue::Rgb([0.0, 0.0, 0.0]),
            char_spacing: 0.0,
            word_spacing: 0.0,
            horizontal_scale: 100.0,
            leading: 0.0,
            font: None,
            font_size: 0.0,
            render_mode: 0,
            rise: 0.0,
            text_matrix: Matrix::identity(),
            text_line_matrix: Matrix::identity(),
            blend: Blend::Normal,
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            soft_mask: None,
            clip: None,
        }
    }
}

impl GraphicsState {
    pub fn scene_state(&self) -> State {
        State {
            clip: self.clip,
            blend: self.blend,
            fill_alpha: self.fill_alpha,
            stroke_alpha: self.stroke_alpha,
            soft_mask: self.soft_mask.clone(),
        }
    }

    pub fn stroke_style(&self) -> StrokeStyle {
        StrokeStyle {
            width: self.line_width,
            cap: self.line_cap,
            join: self.line_join,
            miter_limit: self.miter_limit,
            dash: self.dash.to_vec(),
            dash_phase: self.dash_phase,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StateKey {
    clip: Option<u32>,
    blend: u8,
    fill_alpha: u32,
    stroke_alpha: u32,
    soft_mask: Option<(
        u32,
        [u64; 6],
        Option<std::sync::Arc<crate::soft_mask::MaskParams>>,
    )>,
}

pub fn state_key(state: &State) -> StateKey {
    StateKey {
        clip: state.clip.map(|c| c.0),
        blend: blend_code(state.blend),
        fill_alpha: state.fill_alpha.to_bits(),
        stroke_alpha: state.stroke_alpha.to_bits(),
        soft_mask: state
            .soft_mask
            .as_ref()
            .map(|m| (m.node.0, matrix_bits(m.to_node), m.params.clone())),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClipKey {
    parent: Option<u32>,
    path: u32,
    to_node: [u64; 6],
    rule: u8,
}

pub fn clip_key(clip: &Clip) -> ClipKey {
    ClipKey {
        parent: clip.parent.map(|p| p.0),
        path: clip.path.0,
        to_node: matrix_bits(clip.to_node),
        rule: match clip.rule {
            crate::scene::FillRule::NonZero => 0,
            crate::scene::FillRule::EvenOdd => 1,
        },
    }
}

/// Dispersión barata para claves hechas de enteros, como `StrokeKey`: SipHash
/// costaba una quinta parte de montar una página con mil trazos distintos.
/// Una colisión buscada solo hace más lenta la tabla, no la rompe.
#[derive(Default)]
pub struct WordHasher(u64);

impl std::hash::Hasher for WordHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    fn write_u64(&mut self, value: u64) {
        // Mezcla de FxHash: rotar, combinar y multiplicar por una constante impar.
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

/// Tabla con claves de trazo dispersadas con `WordHasher`.
pub type StrokeMap<V> =
    std::collections::HashMap<StrokeKey, V, std::hash::BuildHasherDefault<WordHasher>>;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StrokeKey {
    width: u64,
    cap: u8,
    join: u8,
    miter_limit: u64,
    dash: DashKey,
    dash_phase: u64,
}

/// Bits del guion. Los cortos, que son casi todos, van dentro de la clave y no
/// reservan memoria en cada trazo. La variante depende solo de la longitud,
/// así que dos guiones iguales dan siempre la misma clave.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum DashKey {
    Short(u8, [u64; SHORT_DASH]),
    Long(Vec<u64>),
}

const SHORT_DASH: usize = 4;

pub fn stroke_key(style: &StrokeStyle) -> StrokeKey {
    let dash = if style.dash.len() <= SHORT_DASH {
        let mut bits = [0u64; SHORT_DASH];
        for (slot, value) in bits.iter_mut().zip(&style.dash) {
            *slot = value.to_bits();
        }
        DashKey::Short(style.dash.len() as u8, bits)
    } else {
        DashKey::Long(style.dash.iter().map(|v| v.to_bits()).collect())
    };
    StrokeKey {
        width: style.width.to_bits(),
        cap: line_cap_code(style.cap),
        join: line_join_code(style.join),
        miter_limit: style.miter_limit.to_bits(),
        dash,
        dash_phase: style.dash_phase.to_bits(),
    }
}
