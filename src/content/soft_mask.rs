//! Lectura del `/SMask` de un estado gráfico (ISO 32000-1 §11.6.5.2).

use super::resources::{SoftMaskAction, as_number, get_optional, required};
use crate::color::{Space, cmyk};
use crate::document::Document;
use crate::error::Error;
use crate::function::Function;
use crate::soft_mask::{MaskParams, TRANSFER_SAMPLES};
use crate::syntax::{Dict, Obj, ObjRef};
use std::collections::HashMap;
use std::sync::Arc;

/// Memoria máxima para las tablas de `/TR` de una página.
const MAX_TABLE_BYTES: usize = 32 << 20;

/// Tablas de `/TR` de una página. Las de funciones con referencia se calculan
/// una vez; todas cuentan para el tope de memoria.
pub struct TransferTables {
    by_ref: HashMap<ObjRef, Arc<[u32]>>,
    bytes: usize,
    limit: usize,
}

impl Default for TransferTables {
    fn default() -> Self {
        Self {
            by_ref: HashMap::new(),
            bytes: 0,
            limit: MAX_TABLE_BYTES,
        }
    }
}

impl TransferTables {
    fn get(&mut self, doc: &Document, tr: &Obj) -> Result<Option<Arc<[u32]>>, Error> {
        let key = tr.as_ref();
        if let Some(table) = key.and_then(|k| self.by_ref.get(&k)) {
            return Ok(Some(table.clone()));
        }
        let Some(table) = transfer_table(doc, tr)? else {
            return Ok(None);
        };
        self.bytes += table.len() * size_of::<u32>();
        if self.bytes > self.limit {
            return Err(Error::Unsupported(
                "demasiadas funciones de transferencia en SMask".into(),
            ));
        }
        if let Some(key) = key {
            self.by_ref.insert(key, table.clone());
        }
        Ok(Some(table))
    }
}

pub fn parse_soft_mask(
    doc: &Document,
    obj: &Obj,
    tables: &mut TransferTables,
) -> Result<SoftMaskAction, Error> {
    match doc.deref(obj)? {
        Obj::Null => Ok(SoftMaskAction::None),
        Obj::Name(n) if n.as_ref() == b"None" => Ok(SoftMaskAction::None),
        Obj::Name(n) => Err(Error::Unsupported(format!(
            "SMask /{}",
            String::from_utf8_lossy(&n)
        ))),
        Obj::Dict(d) => parse_mask_dict(doc, &d, tables),
        _ => Err(Error::Invalid("SMask no válido".into())),
    }
}

fn parse_mask_dict(
    doc: &Document,
    d: &Dict,
    tables: &mut TransferTables,
) -> Result<SoftMaskAction, Error> {
    let s = required(doc, d, b"S", "SMask /S")?;
    let alpha = match s.as_name() {
        Some(b"Luminosity") => false,
        Some(b"Alpha") => true,
        Some(other) => {
            return Err(Error::Unsupported(format!(
                "SMask /S /{}",
                String::from_utf8_lossy(other)
            )));
        }
        None => return Err(Error::Invalid("SMask /S no es nombre".into())),
    };
    let raw_g = d.get(b"G").ok_or(Error::Missing("SMask /G"))?;
    let form = raw_g
        .as_ref()
        .ok_or_else(|| Error::Invalid("SMask /G no es referencia".into()))?;
    let Obj::Stream(group_form) = doc.deref(raw_g)? else {
        return Err(Error::Invalid("SMask /G no es un flujo".into()));
    };
    // `/BC` no interviene en las máscaras de opacidad.
    let backdrop = match get_optional(doc, d, b"BC")? {
        Some(bc) if !alpha => backdrop_rgb(doc, &group_form.dict, &bc)?,
        _ => [0.0; 3],
    };
    // Sin resolver: la referencia es la clave de la tabla.
    let transfer = match (d.get(b"TR"), get_optional(doc, d, b"TR")?) {
        (Some(raw), Some(_)) => tables.get(doc, raw)?,
        _ => None,
    };
    Ok(SoftMaskAction::Mask {
        form,
        params: MaskParams::new(alpha, backdrop, transfer),
    })
}

/// Color de fondo en RGB, leído en el espacio `/CS` del grupo `/G`.
fn backdrop_rgb(doc: &Document, form: &Dict, bc: &Obj) -> Result<[f32; 3], Error> {
    let items = bc
        .as_array()
        .ok_or_else(|| Error::Invalid("SMask /BC no es array".into()))?;
    let mut components = Vec::with_capacity(items.len().min(32));
    for item in items.iter().take(33) {
        components.push(as_number(&doc.deref(item)?, "SMask /BC")?);
    }
    let group = get_optional(doc, form, b"Group")?;
    let space = match group
        .as_ref()
        .and_then(Obj::as_dict)
        .and_then(|g| g.get(b"CS"))
    {
        Some(cs) => Space::parse(doc, cs)?,
        None => match components.len() {
            1 => Space::Gray,
            3 => Space::Rgb,
            4 => Space::Cmyk,
            _ => return Err(Error::Invalid("SMask /BC sin espacio de color".into())),
        },
    };
    if components.len() > 32 {
        return Err(Error::Invalid("SMask /BC demasiado largo".into()));
    }
    if matches!(space, Space::Cmyk) {
        let ink = |i: usize| components.get(i).copied().unwrap_or(0.0) as f32;
        return Ok(cmyk::backdrop([ink(0), ink(1), ink(2), ink(3)]));
    }
    space
        .to_rgb(&components)?
        .ok_or_else(|| Error::Unsupported("SMask /BC en un color que no pinta".into()))
}

/// Muestras de `/TR`; `None` si es `/Identity`.
fn transfer_table(doc: &Document, tr: &Obj) -> Result<Option<Arc<[u32]>>, Error> {
    let tr = &doc.deref(tr)?;
    if let Some(name) = tr.as_name() {
        if name == b"Identity" {
            return Ok(None);
        }
        return Err(Error::Unsupported(format!(
            "SMask /TR /{}",
            String::from_utf8_lossy(name)
        )));
    }
    let function = Function::parse(doc, tr)?;
    if function.inputs() != 1 || function.outputs() != 1 {
        return Err(Error::Invalid(
            "SMask /TR no es de 1 entrada y 1 salida".into(),
        ));
    }
    let mut table = Vec::with_capacity(TRANSFER_SAMPLES);
    let mut out = [0.0f64];
    for i in 0..TRANSFER_SAMPLES {
        function.eval(&[i as f64 / (TRANSFER_SAMPLES - 1) as f64], &mut out)?;
        table.push((out[0] as f32).clamp(0.0, 1.0).to_bits());
    }
    Ok(Some(table.into()))
}

#[cfg(test)]
mod tests;
