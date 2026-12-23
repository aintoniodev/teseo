//! Cuánto ocupan las imágenes pendientes y cuánto hay que reducirlas. Una
//! máscara que comparten varias se cuenta una vez y se lee al mayor tamaño al
//! que se dibuja cualquiera de ellas.

use super::{Group, PendingImage};
use crate::content::image_budget::{self, BUDGET, CEILING, Shrink, Size};
use crate::content::jpx_image;
use crate::content::resources::{
    ImageInput, get_optional, image_dims, image_header, image_size, lazy_rgb,
};
use crate::content::stencil;
use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Obj, ObjRef, Stream};
use std::collections::{HashMap, HashSet};

/// Cuánto reducir una página.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Plan {
    /// `None` si todo cabe entero.
    pub factor: Option<f64>,
    /// Las imágenes enteras pasan del tope.
    pub coarse: bool,
}

/// El objeto de una máscara y si es `/SMask`.
pub(super) type MaskRef = (ObjRef, bool);

struct Plane {
    size: Size,
    bytes: usize,
    mask: Option<MaskRef>,
}

/// Apunta en cada grupo su máscara y el tamaño al que leerla, junta los que la
/// comparten y dice cuánto reducir.
pub(super) fn plan(doc: &Document, groups: &mut [Group]) -> Result<Plan, Error> {
    let (full, least) = totals(doc, groups)?;
    groups.sort_by_key(|group| group.mask.map(|(r, soft)| (r.num, r.r#gen, soft)));
    Ok(Plan {
        factor: (full > BUDGET).then(|| image_budget::factor(least)),
        coarse: full > CEILING,
    })
}

/// Los bytes de las imágenes enteras y lo mínimo que pueden ocupar. Antes
/// apunta las máscaras compartidas: se cuentan al mayor tamaño de sus usos.
pub(super) fn totals(doc: &Document, groups: &mut [Group]) -> Result<(usize, usize), Error> {
    let mut shared: HashMap<MaskRef, (f64, f64)> = HashMap::new();
    for group in groups.iter_mut() {
        // Lo que no se deja leer falla después, con su imagen.
        group.mask = mask_of(doc, &group.pending).unwrap_or_default();
        if let Some(mask) = group.mask {
            let most = shared.entry(mask).or_default();
            *most = (most.0.max(group.drawn.0), most.1.max(group.drawn.1));
        }
    }
    let (mut full, mut least) = (0usize, 0usize);
    let mut counted = HashSet::new();
    for group in groups.iter_mut() {
        group.shared = group.mask.and_then(|mask| shared.get(&mask).copied());
        for plane in planes(doc, &group.pending).unwrap_or_default() {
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
    Ok((full, least))
}

/// El objeto de la máscara propia de la imagen, si es un flujo.
fn mask_of(doc: &Document, pending: &PendingImage) -> Result<Option<MaskRef>, Error> {
    let (dict, _) = pending.input.parts();
    if pending.stencil.is_some() {
        return Ok(None);
    }
    for key in [&b"SMask"[..], b"Mask"] {
        if let Some(mask) = get_optional(doc, dict, key)? {
            let stream = mask.as_stream();
            return Ok(stream.map(|stream| (stream.id, key == b"SMask")));
        }
    }
    Ok(None)
}

/// Píxeles de una imagen de 1 bit a partir de los que se reduce aunque la
/// página quepa: es un escaneado, y expandirlo y muestrearlo cuesta más.
const SCAN_PIXELS: u64 = 1 << 22;

/// La imagen gris de 1 bit, sin máscara, cuya lectura al doble de lo dibujado
/// deja como mucho la mitad de sus píxeles (se dibuja a unos 0,35 de ellos por
/// lado o menos) se lee así, contando bits.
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
    let Ok((size, bits)) = image_dims(doc, dict, &input) else {
        return Ok(Vec::new());
    };
    let jpx = jpx_image::is_jpx(doc, dict)?;
    // Una JPX ocupa lo que diga su fichero, no su diccionario.
    let size = match jpx {
        true => match jpx_image::stored_size(doc, dict, &input, None) {
            Ok(size) => size,
            Err(_) => return Ok(Vec::new()),
        },
        false => size,
    };
    let mut planes = Vec::with_capacity(2);
    if jpx && jpx_image::own_opacity(doc, dict, &input).unwrap_or(false) {
        planes.extend([plane(size, 3, None), plane(size, 1, None)]);
        return Ok(planes);
    }
    if !(pending.opaque && lazy_rgb(doc, dict, &input, (size, bits)).unwrap_or(false)) {
        planes.push(plane(size, 3, None));
    }
    for key in [&b"SMask"[..], b"Mask"] {
        match get_optional(doc, dict, key)? {
            Some(Obj::Array(_)) => planes.push(plane(size, 1, None)),
            Some(mask) => {
                if let Some(stream) = mask.as_stream()
                    && let Ok(size) = mask_size(doc, stream)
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

/// El tamaño de una máscara: el de su fichero si es JPX.
fn mask_size(doc: &Document, stream: &Stream) -> Result<Size, Error> {
    if jpx_image::is_jpx(doc, &stream.dict)? {
        let input = ImageInput::Stream(stream);
        return jpx_image::stored_size(doc, &stream.dict, &input, None);
    }
    image_size(doc, &stream.dict)
}
