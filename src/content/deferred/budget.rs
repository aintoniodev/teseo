//! Cuánto ocupan las imágenes pendientes y cuánto hay que reducirlas. Una
//! máscara que comparten varias se cuenta una vez y se lee al mayor tamaño al
//! que se dibuja cualquiera de ellas.

use super::{Group, PendingImage};
use crate::content::image_budget::{self, BUDGET, Shrink, Size};
use crate::content::resources::{get_optional, image_header, image_size, lazy_rgb};
use crate::content::stencil;
use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Obj, ObjRef};
use std::collections::{HashMap, HashSet};

/// El objeto de una máscara y si es `/SMask`.
pub(super) type MaskRef = (ObjRef, bool);

struct Plane {
    size: Size,
    bytes: usize,
    mask: Option<MaskRef>,
}

/// Apunta en cada grupo su máscara y el tamaño al que leerla, junta los que la
/// comparten y dice cuánto reducir; `None` si todo cabe entero.
pub(super) fn plan(doc: &Document, groups: &mut [Group]) -> Result<Option<f64>, Error> {
    let mut planes_of = Vec::with_capacity(groups.len());
    let mut shared: HashMap<MaskRef, (f64, f64)> = HashMap::new();
    for group in groups.iter_mut() {
        let planes = planes(doc, &group.pending)?;
        group.mask = planes.iter().find_map(|plane| plane.mask);
        if let Some(mask) = group.mask {
            let most = shared.entry(mask).or_default();
            *most = (most.0.max(group.drawn.0), most.1.max(group.drawn.1));
        }
        planes_of.push(planes);
    }
    let (mut full, mut least) = (0usize, 0usize);
    let mut counted = HashSet::new();
    for (group, planes) in groups.iter_mut().zip(planes_of) {
        group.shared = group.mask.and_then(|mask| shared.get(&mask).copied());
        for plane in planes {
            if plane.mask.is_some_and(|mask| !counted.insert(mask)) {
                continue;
            }
            let drawn = plane.mask.and(group.shared).unwrap_or(group.drawn);
            let shrink = Shrink::new(drawn, 1.0);
            let bytes_of = |(w, h): Size| (w as usize).saturating_mul(h as usize);
            full = full.saturating_add(bytes_of(plane.size).saturating_mul(plane.bytes));
            let at_least = bytes_of(shrink.least(plane.size)).saturating_mul(plane.bytes);
            least = least.saturating_add(at_least);
        }
    }
    groups.sort_by_key(|group| group.mask.map(|(r, soft)| (r.num, r.r#gen, soft)));
    Ok((full > BUDGET).then(|| image_budget::factor(least)))
}

/// Píxeles de una imagen de 1 bit a partir de los que se reduce aunque la
/// página quepa: es un escaneado, y expandirlo y muestrearlo cuesta más.
const SCAN_PIXELS: u64 = 1 << 22;

/// La imagen gris de 1 bit, sin máscara, que se dibuja a menos de un tercio de
/// sus píxeles por lado se lee al doble de lo dibujado, contando bits.
pub(super) fn bilevel(doc: &Document, group: &Group) -> Option<Shrink> {
    let pending = &group.pending;
    if pending.stencil.is_some() || !pending.opaque {
        return None;
    }
    let (dict, _) = pending.input.parts();
    let ((width, height), bits) = image_header(doc, dict).ok()?;
    let pixels = u64::from(width) * u64::from(height);
    let space = get_optional(doc, dict, b"ColorSpace").ok()??;
    let gray = space.as_name() == Some(b"DeviceGray");
    if bits != 1
        || !gray
        || pixels < SCAN_PIXELS
        || crate::content::pixels::is_dct(doc, dict).ok()?
    {
        return None;
    }
    let shrink = Shrink::new(group.drawn, 1.0);
    let (w, h) = shrink.target((width, height))?;
    (u64::from(w) * u64::from(h) * 2 <= pixels).then_some(shrink)
}

/// Los planos que la imagen dejará en memoria. Lo que no se pueda saber aquí se
/// cuenta al leerla.
fn planes(doc: &Document, pending: &PendingImage) -> Result<Vec<Plane>, Error> {
    let (dict, input) = pending.input.parts();
    let plane = |size, bytes, mask| Plane { size, bytes, mask };
    if pending.stencil.is_some() {
        let (width, height) = stencil::size(doc, dict)?;
        return Ok(vec![plane((width as u32, height as u32), 1, None)]);
    }
    let Ok((size, bits)) = image_header(doc, dict) else {
        return Ok(Vec::new());
    };
    let mut planes = Vec::with_capacity(2);
    if !(pending.opaque && lazy_rgb(doc, dict, &input, bits).unwrap_or(false)) {
        planes.push(plane(size, 3, None));
    }
    for key in [&b"SMask"[..], b"Mask"] {
        match get_optional(doc, dict, key)? {
            Some(Obj::Array(_)) => planes.push(plane(size, 1, None)),
            Some(mask) => {
                if let Some(stream) = mask.as_stream()
                    && let Ok(size) = image_size(doc, &stream.dict)
                {
                    planes.push(plane(size, 1, Some((stream.id, key == b"SMask"))));
                }
            }
            None => continue,
        }
        break;
    }
    Ok(planes)
}
