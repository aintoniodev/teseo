//! Imágenes en cualquier espacio de color y profundidad, o comprimidas con
//! DCTDecode: se convierten a RGB de 8 bits al leerlas.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use crate::color::{MAX_COMPONENTS, Space, cmyk};
use crate::content::bits::BitReducer;
use crate::content::image_budget::{AreaReducer, MOST_SOURCE_PIXELS, Size};
use crate::content::image_mask::Weights;
use crate::content::resources::{ImageInput, get_optional, required};
use crate::document::Document;
use crate::error::Error;
use crate::filters::{self, Cap, STREAM_LIMIT};
use crate::jpeg::{self, Decoder};
use crate::scene::ImageData;
use crate::syntax::{Dict, Obj};

/// Colores distintos que se recuerdan de una imagen.
const CACHE_LIMIT: usize = 1 << 16;

/// Indica si el último filtro de la imagen es DCTDecode.
pub fn is_dct(doc: &Document, dict: &Dict) -> Result<bool, Error> {
    last_filter_is(doc, dict, b"DCTDecode")
}

/// Indica si el último filtro de la imagen es `name`.
pub(crate) fn last_filter_is(doc: &Document, dict: &Dict, name: &[u8]) -> Result<bool, Error> {
    let Some(filter) = get_optional(doc, dict, b"Filter")? else {
        return Ok(false);
    };
    let last = match &filter {
        Obj::Array(items) => match items.last() {
            Some(item) => doc.deref(item)?,
            None => return Ok(false),
        },
        _ => filter,
    };
    Ok(last
        .as_name()
        .is_some_and(|n| filters::full_name(n) == name))
}

/// Bytes en los que se busca la cabecera de un JPEG con filtros delante.
const JPEG_HEADER: usize = 1 << 20;

/// Las medidas que dice la cabecera del JPEG, si la imagen es uno legible.
pub(crate) fn jpeg_size(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
) -> Result<Option<(u32, u32)>, Error> {
    if !is_dct(doc, dict)? {
        return Ok(None);
    }
    // La cabecera está al principio: los filtros de delante no se deshacen
    // enteros dos veces.
    let Ok((data, _)) = coded_data(doc, dict, input, Cap::truncated(JPEG_HEADER)) else {
        return Ok(None);
    };
    let Ok(decoder) = Decoder::new(&data) else {
        return Ok(None);
    };
    let size = (decoder.width(), decoder.height());
    Ok(u32::try_from(size.0).ok().zip(u32::try_from(size.1).ok()))
}

/// Lee una imagen de `width` x `height` a RGB; con `target`, reducida a ese
/// tamaño mientras se lee, pesando el color por `weights` si tiene máscara.
pub(crate) fn decode_image(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (size, bits, target): (Size, i64, Option<Size>),
    weights: Option<Weights>,
) -> Result<ImageData, Error> {
    if let Some(target) = target.filter(|_| bits == 1 && weights.is_none())
        && let Some(rgb) = bilevel(doc, dict, input, (size, target))?
    {
        return Ok(ImageData::Rgb(rgb));
    }
    let reducer = target.map(|target| AreaReducer::new(size, target, 3).weighted(weights));
    let rgb = read_plane(doc, dict, input, (size, bits), (3, reducer))?;
    Ok(ImageData::Rgb(rgb))
}

/// La reducción de una imagen gris de 1 bit sin expandir sus muestras; `None`
/// si no es una.
fn bilevel(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (size, target): (Size, Size),
) -> Result<Option<Arc<[u8]>>, Error> {
    let raw_space = required(doc, dict, b"ColorSpace", "Image /ColorSpace")?;
    let space = Space::parse(doc, &raw_space)?;
    if !matches!(space, Space::Gray) || is_dct(doc, dict)? {
        return Ok(None);
    }
    if u64::from(size.0) * u64::from(size.1) > MOST_SOURCE_PIXELS {
        return Err(Error::Invalid("imagen demasiado grande".into()));
    }
    let mut converter = Converter::new(doc, dict, &space, 1)?;
    let levels = (converter.pixel(&[0])?[0], converter.pixel(&[1])?[0]);
    let mut reducer = BitReducer::new(size, target, levels, 3);
    let shape = ((size.0 as usize).div_ceil(8), size.1 as usize);
    let chain = filters::parse(dict, |obj| doc.deref(obj))?;
    let streamed = filters::for_each_row(&chain, input.raw(doc)?, shape, &mut |packed| {
        reducer.push(packed);
        Ok(())
    })?;
    if !streamed {
        let data = packed_samples(doc, dict, input, shape)?;
        data.chunks_exact(shape.0)
            .take(shape.1)
            .for_each(|packed| reducer.push(packed));
    }
    Ok(Some(reducer.finish()))
}

/// Como `decode_image`, quedándose con las `channels` primeras componentes de
/// cada píxel RGB: con una, el plano de alfa de una `/SMask`.
pub(crate) fn decode_plane(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (size, bits, target): (Size, i64, Option<Size>),
    channels: usize,
) -> Result<Arc<[u8]>, Error> {
    let reducer = target.map(|target| AreaReducer::new(size, target, channels));
    read_plane(doc, dict, input, (size, bits), (channels, reducer))
}

fn read_plane(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (size, bits): (Size, i64),
    (channels, mut reducer): (usize, Option<AreaReducer>),
) -> Result<Arc<[u8]>, Error> {
    let pixels = u64::from(size.0) * u64::from(size.1);
    let shape = (size, bits, reducer.is_some());
    // Ya en el `Arc` donde se quedará: copiarlo al final dejaba el pico doblado.
    let mut plane: Arc<[u8]> = Arc::from([]);
    let mut filled = 0;
    plane_rows(doc, dict, input, shape, channels, &mut |line| {
        match &mut reducer {
            Some(reducer) => reducer.push(line),
            None => {
                // Se reserva con la primera fila: las muestras ya se han comprobado.
                if plane.is_empty() {
                    plane = std::iter::repeat_n(0, pixels as usize * channels).collect();
                }
                let room = Arc::get_mut(&mut plane)
                    .and_then(|plane| plane.get_mut(filled..filled + line.len()));
                if let Some(room) = room {
                    room.copy_from_slice(line);
                }
                filled += line.len();
            }
        }
    })?;
    Ok(reducer.map_or(plane, AreaReducer::finish))
}

/// Las filas de la imagen ya convertidas; con `streamed`, sin guardar entero lo
/// que se pueda leer por filas.
pub(crate) fn plane_rows(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (size, bits, streamed): (Size, i64, bool),
    channels: usize,
    sink: &mut dyn FnMut(&[u8]),
) -> Result<(), Error> {
    let (width, height) = size;
    let pixels = u64::from(width) * u64::from(height);
    let most = if streamed {
        MOST_SOURCE_PIXELS
    } else {
        jpeg::MAX_PIXELS
    };
    if pixels > most {
        return Err(Error::Invalid("imagen demasiado grande".into()));
    }
    let raw_space = required(doc, dict, b"ColorSpace", "Image /ColorSpace")?;
    let space = Space::parse(doc, &raw_space)?;
    let bits = if is_dct(doc, dict)? {
        8
    } else {
        checked_bits(bits)?
    };
    let mut converter = Converter::new(doc, dict, &space, bits as u32)?;
    let (mut line, components) = (Vec::new(), space.components());
    let shape = (components, (width as usize, height as usize), bits);
    let row = &mut |samples: &[u16]| {
        line.clear();
        converter.row(samples, &mut line)?;
        if channels == 1 {
            // Byte a byte: `copy_within` llamaba a `memmove` en cada píxel.
            let pixels = line.len() / 3;
            for i in 1..pixels {
                line[i] = line[i * 3];
            }
            line.truncate(pixels);
        } else if channels < 3 {
            for i in 0..line.len() / 3 {
                line.copy_within(i * 3..i * 3 + channels, i * channels);
            }
            line.truncate(line.len() / 3 * channels);
        }
        sink(&line);
        Ok(())
    };
    if streamed {
        reduced_rows(doc, dict, input, shape, row)
    } else {
        sample_rows(doc, dict, input, shape, row)
    }
}

/// Como `sample_rows`, sin guardar entero lo que se pueda leer por filas: un
/// Flate con o sin predictor. Lo demás se decodifica como siempre.
pub(crate) fn reduced_rows(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    shape: (usize, (usize, usize), usize),
    row: &mut dyn FnMut(&[u16]) -> Result<(), Error>,
) -> Result<(), Error> {
    let (components, (width, height), bits) = shape;
    if !is_dct(doc, dict)? {
        let per_row = width * components;
        let mut samples = vec![0u16; per_row];
        let chain = filters::parse(dict, |obj| doc.deref(obj))?;
        let raw = input.raw(doc)?;
        let row_bytes = (per_row * bits).div_ceil(8);
        let streamed = filters::for_each_row(&chain, raw, (row_bytes, height), &mut |packed| {
            unpack(packed, bits, &mut samples);
            row(&samples)
        })?;
        if streamed {
            return Ok(());
        }
    }
    sample_rows(doc, dict, input, shape, row)
}

pub(crate) fn checked_bits(bits: i64) -> Result<usize, Error> {
    match bits {
        1 | 2 | 4 | 8 | 16 => Ok(bits as usize),
        _ => Err(Error::Invalid(format!("BitsPerComponent {bits}"))),
    }
}

/// Entrega, fila a fila, las muestras enteras de la imagen, aún sin `/Decode`.
/// `bits` ya está comprobado; con DCT son siempre 8.
pub(crate) fn sample_rows(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (components, size, bits): (usize, (usize, usize), usize),
    row: &mut dyn FnMut(&[u16]) -> Result<(), Error>,
) -> Result<(), Error> {
    if is_dct(doc, dict)? {
        return jpeg_rows(doc, dict, input, (components, size), row);
    }
    let (width, height) = size;
    let per_row = width * components;
    let row_bytes = (per_row * bits).div_ceil(8);
    let data = packed_samples(doc, dict, input, (row_bytes, height))?;
    let mut samples = vec![0u16; per_row];
    for packed in data.chunks_exact(row_bytes).take(height) {
        unpack(packed, bits, &mut samples);
        row(&samples)?;
    }
    Ok(())
}

/// Las muestras ya sin filtros, todas las que pide la imagen.
fn packed_samples(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (row_bytes, height): (usize, usize),
) -> Result<Vec<u8>, Error> {
    let expected = row_bytes
        .checked_mul(height)
        .ok_or_else(|| Error::Invalid("imagen demasiado grande".into()))?;
    let data = input.samples(doc, dict, expected)?;
    if data.len() < expected {
        return Err(Error::Invalid("imagen truncada".into()));
    }
    Ok(data)
}

fn unpack(row: &[u8], bits: usize, samples: &mut [u16]) {
    match bits {
        8 => {
            for (slot, &byte) in samples.iter_mut().zip(row) {
                *slot = u16::from(byte);
            }
        }
        16 => {
            for (slot, pair) in samples.iter_mut().zip(row.as_chunks::<2>().0) {
                *slot = u16::from_be_bytes(*pair);
            }
        }
        1 => unpack_packed::<1>(row, samples),
        2 => unpack_packed::<2>(row, samples),
        _ => unpack_packed::<4>(row, samples),
    }
}

/// Muestras de menos de un byte, de la más alta a la más baja de cada uno.
fn unpack_packed<const BITS: usize>(row: &[u8], samples: &mut [u16]) {
    let mask = (1u8 << BITS) - 1;
    for (slots, &byte) in samples.chunks_mut(8 / BITS).zip(row) {
        for (i, slot) in slots.iter_mut().enumerate() {
            *slot = u16::from((byte >> (8 - BITS - i * BITS)) & mask);
        }
    }
}

fn jpeg_rows(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (components, (width, height)): (usize, (usize, usize)),
    row: &mut dyn FnMut(&[u16]) -> Result<(), Error>,
) -> Result<(), Error> {
    let (data, transform) = coded_data(doc, dict, input, Cap::strict(STREAM_LIMIT))?;
    let decoder = Decoder::new(&data)?;
    if decoder.width() != width || decoder.height() != height {
        return Err(Error::Invalid(
            "el JPEG no mide lo que dice la imagen".into(),
        ));
    }
    if decoder.components() != components {
        return Err(Error::Invalid(
            "el JPEG no tiene las componentes de su ColorSpace".into(),
        ));
    }
    let mut samples = vec![0u16; width * components];
    let mut failure = None;
    decoder.decode(transform, &mut |_, decoded| {
        unpack(decoded, 8, &mut samples);
        if failure.is_none() {
            failure = row(&samples).err();
        }
    })?;
    failure.map_or(Ok(()), Err)
}

/// Aplica los filtros anteriores al de imagen (DCT o JPX) y devuelve sus datos
/// y `/ColorTransform`.
pub(crate) fn coded_data<'a>(
    doc: &'a Document,
    dict: &Dict,
    input: &'a ImageInput<'_>,
    cap: Cap,
) -> Result<(Cow<'a, [u8]>, Option<bool>), Error> {
    let filter = get_optional(doc, dict, b"Filter")?;
    let prefix: Vec<Obj> = match &filter {
        Some(Obj::Array(items)) => items[..items.len().saturating_sub(1)].to_vec(),
        _ => Vec::new(),
    };
    let parameters = get_optional(doc, dict, b"DecodeParms")?;
    let (own, previous) = match &parameters {
        Some(Obj::Array(items)) => {
            let own = items.get(prefix.len()).map(|p| doc.deref(p)).transpose()?;
            let previous = items.iter().take(prefix.len()).cloned().collect();
            (own, Obj::Array(previous))
        }
        other => (other.clone(), Obj::Null),
    };
    let transform = match &own {
        Some(Obj::Dict(own)) => get_optional(doc, own, b"ColorTransform")?
            .and_then(|v| v.as_f64())
            .map(|v| v != 0.0),
        _ => None,
    };
    let data = apply_prefix(doc, dict, input.raw(doc)?, prefix, previous, cap)?;
    Ok((data, transform))
}

/// Quita a `raw` los filtros `prefix`, los de delante del de imagen.
fn apply_prefix<'a>(
    doc: &Document,
    dict: &Dict,
    raw: &'a [u8],
    prefix: Vec<Obj>,
    parameters: Obj,
    cap: Cap,
) -> Result<Cow<'a, [u8]>, Error> {
    if prefix.is_empty() {
        return Ok(Cow::Borrowed(raw));
    }
    let mut partial = dict.clone();
    partial.insert(&b"Filter"[..], Obj::Array(prefix.into()));
    partial.insert(&b"DecodeParms"[..], parameters);
    let chain = filters::parse(&partial, |obj| doc.deref(obj))?;
    Ok(Cow::Owned(filters::decode(&chain, raw, cap)?))
}

/// De muestras enteras a RGB pasando por `/Decode` y el espacio de color.
pub(crate) struct Converter<'s> {
    /// Las imágenes CMYK de 8 bits, que son grandes, van por su cuenta.
    cmyk: Option<Box<cmyk::Bytes>>,
    space: &'s Space,
    decode: Vec<(f64, f64)>,
    max: f64,
    /// Con un componente, el RGB de cada valor posible ya visto.
    table: Vec<Option<[u8; 3]>>,
    cache: HashMap<Vec<u16>, [u8; 3]>,
    /// Gris o RGB de 8 bits sin `/Decode` propio: cada muestra ya es su byte.
    direct: bool,
}

impl<'s> Converter<'s> {
    pub(crate) fn new(
        doc: &Document,
        dict: &Dict,
        space: &'s Space,
        bits: u32,
    ) -> Result<Self, Error> {
        let count = space.components();
        if count == 0 || count > MAX_COMPONENTS {
            return Err(Error::Invalid("componentes de imagen no válidas".into()));
        }
        let decode: Vec<(f64, f64)> = match get_optional(doc, dict, b"Decode")? {
            None => (0..count).map(|i| space.default_decode(i, bits)).collect(),
            Some(Obj::Array(items)) if items.len() == count * 2 => items
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[low, high]| Ok((number(doc, low)?, number(doc, high)?)))
                .collect::<Result<_, Error>>()?,
            Some(_) => return Err(Error::Invalid("Image /Decode no válido".into())),
        };
        let table = if count == 1 {
            vec![None; 1 << bits]
        } else {
            Vec::new()
        };
        let cmyk = (bits == 8 && matches!(space, Space::Cmyk))
            .then(|| Box::new(cmyk::Bytes::new(&decode)));
        let direct = bits == 8
            && matches!(space, Space::Gray | Space::Rgb)
            && decode.iter().all(|&range| range == (0.0, 1.0));
        Ok(Self {
            cmyk,
            space,
            direct,
            decode,
            max: f64::from((1u32 << bits) - 1),
            table,
            cache: HashMap::new(),
        })
    }

    pub(crate) fn row(&mut self, samples: &[u16], out: &mut Vec<u8>) -> Result<(), Error> {
        if let Some(cmyk) = &mut self.cmyk {
            cmyk.row(samples, out);
            return Ok(());
        }
        if self.direct {
            match self.decode.len() {
                1 => out.extend(samples.iter().flat_map(|&v| [v as u8; 3])),
                _ => out.extend(samples.iter().map(|&v| v as u8)),
            }
            return Ok(());
        }
        if self.decode.len() == 1 {
            return self.gray_row(samples, out);
        }
        for pixel in samples.chunks_exact(self.decode.len()) {
            let rgb = self.pixel(pixel)?;
            out.extend_from_slice(&rgb);
        }
        Ok(())
    }

    /// Una componente: casi todo sale de la tabla, sin una llamada por píxel.
    fn gray_row(&mut self, samples: &[u16], out: &mut Vec<u8>) -> Result<(), Error> {
        let start = out.len();
        out.resize(start + samples.len() * 3, 0);
        let slots = out[start..].as_chunks_mut::<3>().0;
        for (slot, &sample) in slots.iter_mut().zip(samples) {
            *slot = match self.table.get(usize::from(sample)) {
                Some(Some(rgb)) => *rgb,
                _ => self.pixel(&[sample])?,
            };
        }
        Ok(())
    }

    fn pixel(&mut self, pixel: &[u16]) -> Result<[u8; 3], Error> {
        if let [sample] = pixel {
            let slot = usize::from(*sample);
            if let Some(Some(rgb)) = self.table.get(slot) {
                return Ok(*rgb);
            }
            let rgb = self.convert(pixel)?;
            if let Some(entry) = self.table.get_mut(slot) {
                *entry = Some(rgb);
            }
            return Ok(rgb);
        }
        // Los espacios de dispositivo salen baratos: no se recuerdan.
        if matches!(self.space, Space::Rgb | Space::Cmyk) {
            return self.convert(pixel);
        }
        if let Some(rgb) = self.cache.get(pixel) {
            return Ok(*rgb);
        }
        let rgb = self.convert(pixel)?;
        if self.cache.len() < CACHE_LIMIT {
            self.cache.insert(pixel.to_vec(), rgb);
        }
        Ok(rgb)
    }

    fn convert(&self, pixel: &[u16]) -> Result<[u8; 3], Error> {
        let mut components = [0.0; MAX_COMPONENTS];
        for ((slot, &sample), &(low, high)) in components.iter_mut().zip(pixel).zip(&self.decode) {
            *slot = low + f64::from(sample) * (high - low) / self.max;
        }
        let rgb = self
            .space
            .to_rgb(&components[..pixel.len()])?
            .ok_or_else(|| Error::Unsupported("Image en un color sin tinta".into()))?;
        Ok(rgb.map(|v| (v * 255.0 + 0.5) as u8))
    }
}

fn number(doc: &Document, object: &Obj) -> Result<f64, Error> {
    doc.deref(object)?
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| Error::Invalid("Image /Decode no numérico".into()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn packed_samples_unpack_high_bits_first() {
        let mut samples = [0u16; 10];
        super::unpack(&[0b1010_0001, 0b1100_0000], 1, &mut samples);
        assert_eq!(samples, [1, 0, 1, 0, 0, 0, 0, 1, 1, 1]);
        let mut samples = [0u16; 3];
        super::unpack(&[0x1b, 0x80], 4, &mut samples);
        assert_eq!(samples, [1, 11, 8]);
    }
}
