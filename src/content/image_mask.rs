//! Máscaras propias de una imagen (ISO 32000-1, 8.9.6 y 11.6.5.3): `/SMask`,
//! la máscara por color y la máscara de recorte explícita. Todas acaban en un
//! plano de alfa de 8 bits.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::color::{MAX_COMPONENTS, Space};
use crate::content::jpx_image;
use crate::content::pixels;
use crate::content::resources::{
    ImageInput, as_integer, get_optional, image_size, parse_interpolate, required,
};
use crate::content::stencil;
use crate::document::Document;
use crate::error::Error;
use crate::scene::{ImageAlpha, ImageData};
use crate::syntax::{Dict, Obj, ObjRef, Stream};

/// Máscaras ya decodificadas de un documento, mientras alguna imagen las use:
/// muchas imágenes pequeñas pueden compartir una máscara enorme. El plano va
/// aparte, en débil; el booleano distingue `/SMask` de `/Mask`.
#[derive(Default)]
pub(crate) struct MaskCache(Mutex<HashMap<(ObjRef, bool), CachedMask>>);

type CachedMask = (ImageAlpha, Weak<[u8]>);

impl MaskCache {
    /// La máscara `stream`, decodificada con `decode` si nadie la tiene ya. Se
    /// decodifica sin el cerrojo: varios hilos pueden repetirla, no esperarse.
    fn get(
        &self,
        (stream, soft): (&Stream, bool),
        decode: impl FnOnce() -> Result<ImageAlpha, Error>,
    ) -> Result<ImageAlpha, Error> {
        let key = (stream.id, soft);
        let live = |cached: &CachedMask| {
            let data = cached.1.upgrade()?;
            Some(ImageAlpha {
                data,
                ..cached.0.clone()
            })
        };
        let lock = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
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
}

/// El alfa propio de la imagen `dict`, de `size` píxeles, si tiene alguno.
/// `/SMask` manda sobre `/Mask`.
pub(crate) fn parse(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    size: (u32, u32),
    bits: i64,
) -> Result<Option<ImageAlpha>, Error> {
    if let Some(soft) = get_optional(doc, dict, b"SMask")?
        && soft.as_name() != Some(b"None")
    {
        let stream = soft
            .as_stream()
            .ok_or_else(|| Error::Invalid("Image /SMask no es un flujo".into()))?;
        let masks = &doc.image_masks;
        return masks
            .get((stream, true), || soft_mask(doc, stream))
            .map(Some);
    }
    match get_optional(doc, dict, b"Mask")? {
        None => Ok(None),
        Some(Obj::Array(ranges)) => color_key(doc, dict, input, &ranges, size, bits).map(Some),
        Some(mask) => {
            let stream = mask
                .as_stream()
                .ok_or_else(|| Error::Invalid("Image /Mask no válida".into()))?;
            let masks = &doc.image_masks;
            masks
                .get((stream, false), || explicit_mask(doc, stream))
                .map(Some)
        }
    }
}

/// Una imagen `DeviceGray` cuyo valor, tras `/Decode`, es el alfa.
fn soft_mask(doc: &Document, stream: &Stream) -> Result<ImageAlpha, Error> {
    let dict = &stream.dict;
    // Deshacer el color de fondo pide las muestras antes de convertirlas.
    if get_optional(doc, dict, b"Matte")?.is_some() {
        return Err(Error::Unsupported("Image /SMask con /Matte".into()));
    }
    if jpx_image::is_jpx(doc, dict)? {
        let input = ImageInput::Stream(stream);
        let ((width, height), data) = jpx_image::mask(doc, dict, &input)?;
        return Ok(ImageAlpha {
            width,
            height,
            interpolate: parse_interpolate(doc, dict)?,
            replaces_soft_mask: true,
            data,
        });
    }
    let space = required(doc, dict, b"ColorSpace", "SMask /ColorSpace")?;
    if space.as_name() != Some(b"DeviceGray") {
        return Err(Error::Unsupported(
            "Image /SMask que no es DeviceGray".into(),
        ));
    }
    let (width, height) = image_size(doc, dict)?;
    let bits = required(doc, dict, b"BitsPerComponent", "SMask /BitsPerComponent")?;
    let bits = as_integer(&bits, "BitsPerComponent")?;
    Ok(ImageAlpha {
        width,
        height,
        interpolate: parse_interpolate(doc, dict)?,
        replaces_soft_mask: true,
        data: gray_plane(doc, stream, (width, height), bits)?,
    })
}

/// Las muestras de una máscara gris como un byte por píxel. De 8 bits y sin
/// `/Decode` ya lo son: no hace falta pasar por RGB.
fn gray_plane(
    doc: &Document,
    stream: &Stream,
    (width, height): (u32, u32),
    bits: i64,
) -> Result<Arc<[u8]>, Error> {
    let dict = &stream.dict;
    let input = ImageInput::Stream(stream);
    let count = u64::from(width) * u64::from(height);
    let plain = bits == 8
        && count <= crate::jpeg::MAX_PIXELS
        && get_optional(doc, dict, b"Decode")?.is_none()
        && !pixels::is_dct(doc, dict)?;
    if plain {
        let data = input.samples(doc, dict, count as usize)?;
        if data.len() < count as usize {
            return Err(Error::Invalid("imagen truncada".into()));
        }
        return Ok(Arc::from(data));
    }
    let data = pixels::decode_image(doc, dict, &input, (width, height), bits)?;
    let ImageData::Rgb(gray) = data else {
        return Err(Error::Unsupported("Image /SMask sin muestras".into()));
    };
    Ok(gray.iter().step_by(3).copied().collect())
}

/// Un píxel cuyas muestras, sin decodificar, caen todas en su rango no pinta.
fn color_key(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    ranges: &[Obj],
    (width, height): (u32, u32),
    bits: i64,
) -> Result<ImageAlpha, Error> {
    if u64::from(width) * u64::from(height) > crate::jpeg::MAX_PIXELS {
        return Err(Error::Invalid("imagen demasiado grande".into()));
    }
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
    let mut data = Vec::new();
    pixels::sample_rows(doc, dict, input, (components, size, bits), &mut |row| {
        data.extend(row.chunks_exact(components).map(|pixel| {
            let keyed = pixel
                .iter()
                .zip(bounds.as_chunks::<2>().0)
                .all(|(&v, &[low, high])| (low..=high).contains(&i64::from(v)));
            if keyed { 0 } else { 255 }
        }));
        Ok(())
    })?;
    Ok(ImageAlpha {
        width,
        height,
        interpolate: false,
        replaces_soft_mask: false,
        data: Arc::from(data),
    })
}

/// Una plantilla de 1 bit: pinta donde ella pintaría. Las muestras que falten
/// no pintan.
fn explicit_mask(doc: &Document, stream: &Stream) -> Result<ImageAlpha, Error> {
    let dict = &stream.dict;
    if !stencil::is_mask(doc, dict)? {
        return Err(Error::Invalid("Image /Mask sin /ImageMask".into()));
    }
    let (width, height) = stencil::size(doc, dict)?;
    let painted = stencil::painted_bit(doc, dict)?;
    let samples = stencil::stream_samples(doc, stream)?;
    let row_bytes = width.div_ceil(8);
    let mut data = vec![0u8; width * height];
    for (y, row) in data.chunks_exact_mut(width).enumerate() {
        for (x, alpha) in row.iter_mut().enumerate() {
            let byte = samples.get(y * row_bytes + x / 8);
            if byte.is_some_and(|b| (b & (0x80 >> (x % 8)) != 0) == painted) {
                *alpha = 255;
            }
        }
    }
    Ok(ImageAlpha {
        width: width as u32,
        height: height as u32,
        interpolate: parse_interpolate(doc, dict)?,
        replaces_soft_mask: false,
        data: Arc::from(data),
    })
}

#[cfg(test)]
mod tests;
