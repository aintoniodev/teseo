//! `CalGray` y `CalRGB` (ISO 32000-1, 8.6.5.2 y 8.6.5.3): cada componente se
//! eleva a su gamma, la matriz la lleva a XYZ y de ahí se pasa a sRGB como en
//! `Lab`. Con gamma 1 los valores son luz lineal y el color de dispositivo
//! saldría mucho más oscuro. Sin `/WhitePoint` utilizable, o con la gamma o la
//! matriz dañadas, no hay calibración y vale el espacio de dispositivo. `/BlackPoint` se ignora.

use super::{Space, numbers, srgb_encode, xyz_to_srgb_linear};
use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Dict, Obj};
use std::sync::{Arc, LazyLock};

/// Puntos de la curva de sRGB; entre dos se interpola.
const STEPS: usize = 4096;
static CURVE: LazyLock<Vec<f32>> = LazyLock::new(|| {
    let at = |i: usize| srgb_encode(i as f64 / STEPS as f64);
    (0..=STEPS).map(at).collect()
});

#[derive(Debug, Clone, Copy)]
pub enum Calibrated {
    Gray {
        gamma: f64,
    },
    Rgb {
        gamma: [f64; 3],
        /// Lo que aporta cada componente al RGB lineal de sRGB: calibración,
        /// adaptación del blanco y paso de XYZ, todo en uno.
        matrix: [[f64; 3]; 3],
    },
}

impl Calibrated {
    pub(super) fn components(&self) -> usize {
        match self {
            Calibrated::Gray { .. } => 1,
            Calibrated::Rgb { .. } => 3,
        }
    }

    /// Las componentes llegan ya recortadas a `[0, 1]`.
    pub(super) fn rgb(&self, [a, b, c]: [f64; 3]) -> [f32; 3] {
        match *self {
            // El punto blanco se adapta a D65: queda un gris neutro.
            Calibrated::Gray { gamma } => [encode(decode(a, gamma)); 3],
            Calibrated::Rgb { gamma, matrix } => {
                let [a, b, c] = [
                    decode(a, gamma[0]),
                    decode(b, gamma[1]),
                    decode(c, gamma[2]),
                ];
                std::array::from_fn(|i| {
                    encode(matrix[0][i] * a + matrix[1][i] * b + matrix[2][i] * c)
                })
            }
        }
    }
}

fn decode(value: f64, gamma: f64) -> f64 {
    if gamma == 1.0 {
        value
    } else {
        value.powf(gamma)
    }
}

fn encode(linear: f64) -> f32 {
    let at = linear.clamp(0.0, 1.0) * STEPS as f64;
    let low = (at as usize).min(STEPS - 1);
    let t = (at - low as f64) as f32;
    CURVE[low] + (CURVE[low + 1] - CURVE[low]) * t
}

pub(super) fn parse_gray(doc: &Document, raw: Option<&Obj>) -> Result<Space, Error> {
    let Some((dict, _)) = calibration(doc, raw)? else {
        return Ok(Space::Gray);
    };
    let gamma = match dict.get(b"Gamma") {
        Some(value) => doc.deref(value)?.as_f64().filter(|&g| usable(g)),
        None => Some(1.0),
    };
    Ok(match gamma {
        Some(gamma) => Space::Calibrated(Box::new(Calibrated::Gray { gamma })),
        None => Space::Gray,
    })
}

pub(super) fn parse_rgb(doc: &Document, raw: Option<&Obj>) -> Result<Space, Error> {
    let Some((dict, white)) = calibration(doc, raw)? else {
        return Ok(Space::Rgb);
    };
    let gamma = match dict.get(b"Gamma") {
        Some(value) => numbers::<3>(doc, value),
        None => Ok([1.0; 3]),
    };
    let m = match dict.get(b"Matrix") {
        Some(value) => numbers::<9>(doc, value),
        None => Ok([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
    };
    let (Ok(gamma), Ok(m)) = (gamma, m) else {
        return Ok(Space::Rgb);
    };
    let columns = [[m[0], m[1], m[2]], [m[3], m[4], m[5]], [m[6], m[7], m[8]]];
    let matrix = columns.map(|xyz| xyz_to_srgb_linear(white, xyz));
    let finite = matrix.iter().flatten().all(|v| v.is_finite());
    if !finite || !gamma.iter().all(|&g| usable(g)) {
        return Ok(Space::Rgb);
    }
    Ok(Space::Calibrated(Box::new(Calibrated::Rgb {
        gamma,
        matrix,
    })))
}

fn usable(gamma: f64) -> bool {
    gamma.is_finite() && gamma > 0.0
}

/// El diccionario de calibración y su punto blanco.
type Calibration = (Arc<Dict>, [f64; 3]);

/// `None` si faltan o el punto blanco no es positivo.
fn calibration(doc: &Document, raw: Option<&Obj>) -> Result<Option<Calibration>, Error> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Obj::Dict(dict) = doc.deref(raw)? else {
        return Ok(None);
    };
    let Some(white) = dict.get(b"WhitePoint") else {
        return Ok(None);
    };
    let white = numbers::<3>(doc, white).ok();
    let white = white.filter(|w| w.iter().all(|&v| v > 0.0));
    Ok(white.map(|white| (dict, white)))
}
