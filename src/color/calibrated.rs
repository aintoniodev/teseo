//! `CalGray` y `CalRGB` (ISO 32000-1, 8.6.5.2 y 8.6.5.3): cada componente se
//! eleva a su gamma, la matriz la lleva a XYZ y de ahí se pasa a sRGB como en
//! `Lab`. Con gamma 1 los valores son luz lineal y el color de dispositivo
//! saldría mucho más oscuro. Sin `/WhitePoint` utilizable no hay calibración y
//! vale el espacio de dispositivo. `/BlackPoint` se ignora.

use super::{Space, numbers, srgb_encode, xyz_to_srgb};
use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Dict, Obj};
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
pub enum Calibrated {
    Gray {
        gamma: f64,
    },
    Rgb {
        white: [f64; 3],
        gamma: [f64; 3],
        /// Una fila por componente: su X, su Y y su Z.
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
            Calibrated::Gray { gamma } => [srgb_encode(a.powf(gamma)); 3],
            Calibrated::Rgb {
                white,
                gamma,
                matrix,
            } => {
                let linear = [a.powf(gamma[0]), b.powf(gamma[1]), c.powf(gamma[2])];
                let xyz =
                    std::array::from_fn(|axis| (0..3).map(|i| matrix[i][axis] * linear[i]).sum());
                xyz_to_srgb(white, xyz)
            }
        }
    }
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
        Some(value) => numbers::<3>(doc, value)?,
        None => [1.0; 3],
    };
    let m = match dict.get(b"Matrix") {
        Some(value) => numbers::<9>(doc, value)?,
        None => [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
    };
    if !gamma.iter().all(|&g| usable(g)) {
        return Ok(Space::Rgb);
    }
    Ok(Space::Calibrated(Box::new(Calibrated::Rgb {
        white,
        gamma,
        matrix: [[m[0], m[1], m[2]], [m[3], m[4], m[5]], [m[6], m[7], m[8]]],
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
    let white = numbers::<3>(doc, white)?;
    Ok(white.iter().all(|&v| v > 0.0).then_some((dict, white)))
}
