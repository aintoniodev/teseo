//! El espacio de color de un sombreado: su fondo y su función, siempre a RGB.
//!
//! La función da componentes del espacio; se convierten al evaluarla, así que
//! el degradado se interpola donde manda la norma (ISO 32000, 8.7.4).

use super::{optional, parse_numbers, required};
use crate::color::Space;
use crate::document::Document;
use crate::error::Error;
use crate::function::Function;
use crate::syntax::{Dict, Obj};
use std::sync::Arc;

pub(super) fn parse_space(doc: &Document, dict: &Dict) -> Result<Space, Error> {
    let obj = required(doc, dict, b"ColorSpace", "ColorSpace")?;
    let space = Space::parse(doc, &obj)?;
    if space
        .to_rgb(&space.initial()[..space.components()])?
        .is_none()
    {
        return Err(Error::Unsupported(
            "sombreado en un espacio sin tintas".into(),
        ));
    }
    Ok(space)
}

pub(super) fn parse_background(
    doc: &Document,
    dict: &Dict,
    space: &Space,
) -> Result<Option<[f32; 3]>, Error> {
    let Some(obj) = optional(doc, dict, b"Background")? else {
        return Ok(None);
    };
    let values = parse_numbers(doc, &obj, "Background")?;
    if values.len() != space.components() {
        return Err(Error::Invalid(
            "Background no coincide con el espacio de color".into(),
        ));
    }
    space.to_rgb(&values)
}

pub(super) fn parse_function(
    doc: &Document,
    obj: &Obj,
    inputs: usize,
    space: &Space,
) -> Result<Arc<Function>, Error> {
    let function = match &doc.deref(obj)? {
        Obj::Array(items) => {
            let mut parts = Vec::with_capacity(items.len().min(crate::color::MAX_COMPONENTS));
            for item in items.iter().take(crate::color::MAX_COMPONENTS + 1) {
                let part = parse_one(doc, item, inputs)?;
                if part.outputs() != 1 {
                    return Err(Error::Invalid(
                        "cada función del array debe tener una salida".into(),
                    ));
                }
                parts.push(part);
            }
            Function::array(parts)?
        }
        _ => parse_one(doc, obj, inputs)?,
    };
    if function.inputs() != inputs {
        return Err(Error::Invalid(
            "número de entradas de la función no coincide".into(),
        ));
    }
    if function.outputs() != space.components() {
        return Err(Error::Invalid(
            "número de salidas no coincide con el espacio de color".into(),
        ));
    }
    Ok(Arc::new(match space {
        Space::Gray => function.gray_to_rgb()?,
        Space::Rgb => function,
        _ => function.converted(space),
    }))
}

/// Una función de `inputs` entradas. Un `/Domain` de otro tamaño hace el
/// sombreado no válido, aunque la función por sí sola lo admitiera.
fn parse_one(doc: &Document, obj: &Obj, inputs: usize) -> Result<Function, Error> {
    let resolved = doc.deref(obj)?;
    let domain = match resolved.as_dict().and_then(|d| d.get(b"Domain")) {
        Some(domain) => doc.deref(domain)?.as_array().map(<[Obj]>::len),
        None => None,
    };
    if domain.is_some_and(|n| n != 2 * inputs) {
        return Err(Error::Invalid(
            "número de entradas de la función no coincide".into(),
        ));
    }
    Function::parse(doc, obj)
}
