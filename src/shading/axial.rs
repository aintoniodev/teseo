//! Sombreado de tipo 2: el color varía a lo largo de un eje.

use super::color::parse_function;
use super::{ShadingKind, parse_domain2, parse_extend, parse_numbers, required};
use crate::color::Space;
use crate::document::Document;
use crate::error::Error;
use crate::geom::Point;
use crate::syntax::Dict;

pub(super) fn parse(doc: &Document, dict: &Dict, space: &Space) -> Result<ShadingKind, Error> {
    let obj = required(doc, dict, b"Coords", "Coords")?;
    let coords: [f64; 4] = parse_numbers(doc, &obj, "Coords")?
        .try_into()
        .map_err(|_| Error::Invalid("Coords debe tener cuatro valores".into()))?;
    let f_obj = required(doc, dict, b"Function", "Function")?;
    Ok(ShadingKind::Axial {
        coords,
        domain: parse_domain2(doc, dict)?,
        function: parse_function(doc, &f_obj, 1, space)?,
        extend: parse_extend(doc, dict)?,
    })
}

/// Parámetro `t` de la función en `p`, o `None` si ahí no se pinta. Un eje de
/// longitud cero no pinta nada.
pub(super) fn parameter(
    p: Point,
    coords: [f64; 4],
    domain: [f64; 2],
    extend: [bool; 2],
) -> Option<f64> {
    let [x0, y0, x1, y1] = coords;
    let (dx, dy) = (x1 - x0, y1 - y0);
    let length = dx * dx + dy * dy;
    if length == 0.0 || !length.is_finite() {
        return None;
    }
    let s = ((p.x - x0) * dx + (p.y - y0) * dy) / length;
    if !s.is_finite() || (s < 0.0 && !extend[0]) || (s > 1.0 && !extend[1]) {
        return None;
    }
    Some(domain[0] + s.clamp(0.0, 1.0) * (domain[1] - domain[0]))
}
