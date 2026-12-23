//! Máscaras propias de una imagen (ISO 32000-1, 8.9.6 y 11.6.5.3): `/SMask`,
//! la máscara por color y la máscara de recorte explícita. Todas acaban en un
//! plano de alfa de 8 bits.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::color::{MAX_COMPONENTS, Space};
use crate::content::image_budget::{AreaReducer, MOST_SOURCE_PIXELS, Shrink, Size};
use crate::content::jpx_image;
use crate::content::pixels;
use crate::content::resources::{
    ImageInput, as_integer, get_optional, image_size, parse_interpolate, required,
};
use crate::content::stencil;
use crate::document::Document;
use crate::error::Error;
use crate::scene::ImageAlpha;
use crate::syntax::{Dict, Obj, ObjRef, Stream};

pub(crate) mod matte;
mod weights;
pub(crate) use weights::{Weights, weights};

/// Máscaras ya decodificadas de un documento, mientras alguna imagen las use:
/// muchas imágenes pequeñas pueden compartir una máscara enorme. El plano va
/// aparte, en débil; el booleano distingue `/SMask` de `/Mask`.
#[derive(Default)]
pub(crate) struct MaskCache {
    masks: Mutex<HashMap<MaskKey, CachedMask>>,
    /// Los pesos de la última máscara, mientras se leen las que la comparten.
    weights: Mutex<Option<(ObjRef, bool, Weights)>>,
}

/// La máscara, si es `/SMask` y a qué tamaño se leyó.
type MaskKey = (ObjRef, bool, Option<Size>);

type CachedMask = (ImageAlpha, Weak<[u8]>);

impl MaskCache {
    /// La máscara `stream`, decodificada con `decode` si nadie la tiene ya. Se
    /// decodifica sin el cerrojo: varios hilos pueden repetirla, no esperarse.
    fn get(
        &self,
        (stream, soft, target): (&Stream, bool, Option<Size>),
        decode: impl FnOnce() -> Result<ImageAlpha, Error>,
    ) -> Result<ImageAlpha, Error> {
        let key = (stream.id, soft, target);
        let live = |cached: &CachedMask| {
            let data = cached.1.upgrade()?;
            Some(ImageAlpha {
                data,
                ..cached.0.clone()
            })
        };
        let lock = || self.masks.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(alpha) = lock().get(&key).and_then(live) {
            return Ok(alpha);
        }
        let alpha = decode()?;
        let mut cache = lock();
        if let Some(first) = cache.get(&key).and_then(live) {
            return Ok(first);
        }
        let empty = ImageAlpha {
            data: Arc::from([]),
            ..alpha.clone()
        };
        cache.insert(key, (empty, Arc::downgrade(&alpha.data)));
        Ok(alpha)
    }

    /// Los pesos de la máscara `stream`, calculados con `compute` si la última
    /// pedida era otra.
    fn weights(
        &self,
        (stream, soft): (&Stream, bool),
        compute: impl FnOnce() -> Result<Weights, Error>,
    ) -> Result<Weights, Error> {
        let mut last = self.weights.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((id, kind, weights)) = last.as_ref()
            && (*id, *kind) == (stream.id, soft)
        {
            return Ok(weights.clone());
        }
        let weights = compute()?;
        *last = Some((stream.id, soft, weights.clone()));
        Ok(weights)
    }

    pub(crate) fn forget_weights(&self) {
        *self.weights.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// El alfa propio de la imagen `dict`, de `size` píxeles, si tiene alguno.
/// `/SMask` manda sobre `/Mask`.
pub(crate) fn parse(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (size, bits): (Size, i64),
    shrink: Option<Shrink>,
) -> Result<Option<ImageAlpha>, Error> {
    if let Some(soft) = get_optional(doc, dict, b"SMask")?
        && soft.as_name() != Some(b"None")
    {
        let stream = soft
            .as_stream()
            .ok_or_else(|| Error::Invalid("Image /SMask no es un flujo".into()))?;
        let target = target_of(doc, stream, shrink)?;
        let masks = &doc.image_masks;
        return masks
            .get((stream, true, target), || soft_mask(doc, stream, target))
            .map(Some);
    }
    match get_optional(doc, dict, b"Mask")? {
        None => Ok(None),
        Some(Obj::Array(ranges)) => {
            let target = shrink.and_then(|shrink| shrink.target(size));
            color_key(doc, dict, input, &ranges, (size, bits, target)).map(Some)
        }
        Some(mask) => {
            let stream = mask
                .as_stream()
                .ok_or_else(|| Error::Invalid("Image /Mask no válida".into()))?;
            let target = target_of(doc, stream, shrink)?;
            let masks = &doc.image_masks;
            // Sin `/ImageMask` los lectores maduros la toman por alfa: como
            // plantilla destaparía justo lo que oculta.
            let stencil = stencil::is_mask(doc, &stream.dict)?;
            masks
                .get((stream, false, target), || match stencil {
                    true => explicit_mask(doc, stream, target),
                    false => alpha_mask(doc, stream, target),
                })
                .map(Some)
        }
    }
}

/// El tamaño al que se lee la máscara de diccionario `dict`.
fn target_of(
    doc: &Document,
    stream: &Stream,
    shrink: Option<Shrink>,
) -> Result<Option<Size>, Error> {
    let dict = &stream.dict;
    let Some(shrink) = shrink else {
        return Ok(None);
    };
    let drawn = shrink.shared.unwrap_or(shrink.drawn);
    let shrink = Shrink { drawn, ..shrink };
    if jpx_image::is_jpx(doc, dict)? {
        // Su tamaño sale del fichero y se elige siempre, quepa o no.
        let input = ImageInput::Stream(stream);
        let stored = jpx_image::stored_size(doc, dict, &input, Some(shrink))?;
        return Ok(Some(shrink.target(stored).unwrap_or(stored)));
    }
    Ok(shrink.target(image_size(doc, dict)?))
}

/// Una imagen `DeviceGray` cuyo valor, tras `/Decode`, es el alfa.
fn soft_mask(doc: &Document, stream: &Stream, target: Option<Size>) -> Result<ImageAlpha, Error> {
    let dict = &stream.dict;
    if !jpx_image::is_jpx(doc, dict)? {
        let space = required(doc, dict, b"ColorSpace", "SMask /ColorSpace")?;
        if space.as_name() != Some(b"DeviceGray") {
            return Err(Error::Unsupported(
                "Image /SMask que no es DeviceGray".into(),
            ));
        }
    }
    gray_alpha(doc, stream, target)
}

/// Una `/Mask` sin `/ImageMask`, de una componente: su valor es el alfa, pero
/// no sustituye a la máscara del estado. Con más componentes no se sabe qué
/// tapa y la imagen se omite.
fn alpha_mask(doc: &Document, stream: &Stream, target: Option<Size>) -> Result<ImageAlpha, Error> {
    let dict = &stream.dict;
    if !jpx_image::is_jpx(doc, dict)? {
        let space = required(doc, dict, b"ColorSpace", "Image /Mask /ColorSpace")?;
        if Space::parse(doc, &space)?.components() != 1 {
            return Err(Error::Invalid("Image /Mask que no es plantilla".into()));
        }
    }
    let alpha = gray_alpha(doc, stream, target)?;
    Ok(ImageAlpha {
        replaces_soft_mask: false,
        ..alpha
    })
}

/// El plano de alfa que son las muestras de una imagen gris.
fn gray_alpha(doc: &Document, stream: &Stream, target: Option<Size>) -> Result<ImageAlpha, Error> {
    let dict = &stream.dict;
    let input = ImageInput::Stream(stream);
    let ((width, height), data) = if jpx_image::is_jpx(doc, dict)? {
        jpx_image::mask(doc, dict, &input, target)?
    } else {
        let size = image_size(doc, dict)?;
        let bits = required(doc, dict, b"BitsPerComponent", "Mask /BitsPerComponent")?;
        let bits = as_integer(&bits, "BitsPerComponent")?;
        let data = pixels::decode_plane(doc, dict, &input, (size, bits, target), 1)?;
        (target.unwrap_or(size), data)
    };
    Ok(ImageAlpha {
        width,
        height,
        interpolate: parse_interpolate(doc, dict)?,
        replaces_soft_mask: true,
        data,
    })
}

/// Un píxel cuyas muestras, sin decodificar, caen todas en su rango no pinta.
fn color_key(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    ranges: &[Obj],
    ((width, height), bits, target): (Size, i64, Option<Size>),
) -> Result<ImageAlpha, Error> {
    let most = target.map_or(crate::jpeg::MAX_PIXELS, |_| MOST_SOURCE_PIXELS);
    if u64::from(width) * u64::from(height) > most {
        return Err(Error::Invalid("imagen demasiado grande".into()));
    }
    let mut plane = Plane::new((width, height), target);
    let shape = ((width, height), bits, target.is_some());
    keyed_rows(doc, dict, input, ranges, shape, &mut |line| {
        plane.push(line)
    })?;
    Ok(plane.alpha(false, false))
}

/// El alfa de una clave de color, fila a fila.
fn keyed_rows(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    ranges: &[Obj],
    ((width, height), bits, streamed): (Size, i64, bool),
    sink: &mut dyn FnMut(&[u8]),
) -> Result<(), Error> {
    let space = required(doc, dict, b"ColorSpace", "Image /ColorSpace")?;
    let components = Space::parse(doc, &space)?.components();
    if components == 0 || components > MAX_COMPONENTS || ranges.len() != components * 2 {
        return Err(Error::Invalid("Image /Mask de color no válida".into()));
    }
    let bounds = ranges
        .iter()
        .map(|v| as_integer(&doc.deref(v)?, "Image /Mask"))
        .collect::<Result<Vec<_>, Error>>()?;
    let bits = if pixels::is_dct(doc, dict)? {
        8
    } else {
        pixels::checked_bits(bits)?
    };
    let size = (width as usize, height as usize);
    let mut line = Vec::new();
    let row = &mut |row: &[u16]| {
        line.clear();
        line.extend(row.chunks_exact(components).map(|pixel| {
            let keyed = pixel
                .iter()
                .zip(bounds.as_chunks::<2>().0)
                .all(|(&v, &[low, high])| (low..=high).contains(&i64::from(v)));
            if keyed { 0 } else { 255 }
        }));
        sink(&line);
        Ok(())
    };
    let shape = (components, size, bits);
    if streamed {
        pixels::reduced_rows(doc, dict, input, shape, row)
    } else {
        pixels::sample_rows(doc, dict, input, shape, row)
    }
}

/// El alfa de una plantilla, fila a fila. Las muestras que falten no pintan.
fn stencil_rows(doc: &Document, stream: &Stream, sink: &mut dyn FnMut(&[u8])) -> Result<(), Error> {
    let dict = &stream.dict;
    let (width, height) = stencil::size(doc, dict)?;
    let painted = stencil::painted_bit(doc, dict)?;
    let samples = stencil::stream_samples(doc, stream)?;
    let row_bytes = width.div_ceil(8);
    let mut line = vec![0u8; width];
    for y in 0..height {
        for (x, alpha) in line.iter_mut().enumerate() {
            let byte = samples.get(y * row_bytes + x / 8);
            let paints = byte.is_some_and(|b| (b & (0x80 >> (x % 8)) != 0) == painted);
            *alpha = if paints { 255 } else { 0 };
        }
        sink(&line);
    }
    Ok(())
}

/// Un plano de alfa que se llena fila a fila, entero o reducido.
struct Plane {
    size: Size,
    reducer: Option<AreaReducer>,
    data: Vec<u8>,
}

impl Plane {
    fn new(size: Size, target: Option<Size>) -> Self {
        Self {
            size: target.unwrap_or(size),
            reducer: target.map(|target| AreaReducer::new(size, target, 1)),
            data: Vec::new(),
        }
    }

    fn push(&mut self, row: &[u8]) {
        match &mut self.reducer {
            Some(reducer) => reducer.push(row),
            None => self.data.extend_from_slice(row),
        }
    }

    fn alpha(self, interpolate: bool, replaces_soft_mask: bool) -> ImageAlpha {
        let data = self
            .reducer
            .map_or_else(|| Arc::from(self.data), AreaReducer::finish);
        ImageAlpha {
            width: self.size.0,
            height: self.size.1,
            interpolate,
            replaces_soft_mask,
            data,
        }
    }
}

/// Una plantilla de 1 bit: pinta donde ella pintaría.
fn explicit_mask(
    doc: &Document,
    stream: &Stream,
    target: Option<Size>,
) -> Result<ImageAlpha, Error> {
    let (width, height) = stencil::size(doc, &stream.dict)?;
    let mut plane = Plane::new((width as u32, height as u32), target);
    stencil_rows(doc, stream, &mut |line| plane.push(line))?;
    Ok(plane.alpha(parse_interpolate(doc, &stream.dict)?, false))
}

#[cfg(test)]
mod tests;
