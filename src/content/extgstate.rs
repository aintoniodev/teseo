//! Diccionario `ExtGState` (ISO 32000-1 §8.4.5). Cada clave se lee por
//! separado: una mal escrita no se lleva las demás.

use super::lenient::is_damage;
use super::resources::{
    ExtGStateDef, SoftMaskAction, as_integer, as_number, get_optional, parse_blend,
};
use super::soft_mask::{TransferTables, parse_soft_mask};
use super::state::{clamp_unit, parse_line_cap, parse_line_join};
use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Dict, Obj, ObjRef};
use std::sync::Arc;

const KEYS: [&[u8]; 11] = [
    b"LW", b"LC", b"LJ", b"ML", b"D", b"ca", b"CA", b"BM", b"SMask", b"Font", b"AIS",
];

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
    for key in KEYS {
        let Err(error) = parse_key(doc, dict, key, tables, &mut out) else {
            continue;
        };
        if !is_damage(&error) {
            return Err(error);
        }
        match key {
            b"SMask" => out.soft_mask = Some(SoftMaskAction::Broken),
            b"Font" => out.font = Some(None),
            _ => {}
        }
        out.lost.get_or_insert_with(|| Arc::new(error));
    }
    Ok(out)
}

fn parse_key(
    doc: &Document,
    dict: &Dict,
    key: &[u8],
    tables: &mut TransferTables,
    out: &mut ExtGStateDef,
) -> Result<(), Error> {
    let Some(v) = get_optional(doc, dict, key)? else {
        return Ok(());
    };
    match key {
        b"LW" => out.line_width = Some(as_number(&v, "LW")?.abs()),
        b"LC" => out.line_cap = Some(parse_line_cap(as_integer(&v, "LC")?)?),
        b"LJ" => out.line_join = Some(parse_line_join(as_integer(&v, "LJ")?)?),
        b"ML" => out.miter_limit = Some(as_number(&v, "ML")?),
        b"D" => out.dash = Some(parse_dash(doc, &v)?),
        b"ca" => out.fill_alpha = Some(clamp_unit(as_number(&v, "ca")?)),
        b"CA" => out.stroke_alpha = Some(clamp_unit(as_number(&v, "CA")?)),
        b"BM" => out.blend = Some(parse_blend(doc, &v)?),
        b"SMask" => out.soft_mask = Some(parse_soft_mask(doc, &v, tables)?),
        b"Font" => out.font = Some(Some(parse_font_pair(doc, &v)?)),
        b"AIS" => {
            out.ais_true = v
                .as_bool()
                .ok_or_else(|| Error::Invalid("AIS no es booleano".into()))?;
        }
        _ => {}
    }
    Ok(())
}

fn parse_dash(doc: &Document, v: &Obj) -> Result<(Vec<f64>, f64), Error> {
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
        dash.push(as_number(&doc.deref(item)?, "D")?);
    }
    let phase = as_number(&doc.deref(&arr[1])?, "D[1]")?;
    Ok((dash, phase))
}

fn parse_font_pair(doc: &Document, v: &Obj) -> Result<(ObjRef, f64), Error> {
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
    let size = as_number(&doc.deref(&arr[1])?, "Font de ExtGState")?;
    Ok((font_ref, size))
}
