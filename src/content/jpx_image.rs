//! Imágenes `JPXDecode` (ISO 32000-1, 7.4.9 y tabla 89): el espacio de color,
//! la precisión y a veces la máscara salen del propio JPEG 2000.

use std::sync::{Arc, Mutex, PoisonError};

use crate::color::{Lab, Space, cmyk};
use crate::content::image_budget::{AreaReducer, Shrink, Size};
use crate::content::image_mask::{self, Weights};
use crate::content::pixels::{self, Converter};
use crate::content::resources::{ImageInput, as_integer, get_optional};
use crate::document::Document;
use crate::error::Error;
use crate::filters::{Cap, STREAM_LIMIT};
use crate::jpx::{self, ColourSpec, Decoded, Header, Plane, Samples};
use crate::pool;
use crate::scene::{ImageAlpha, ImageData, ImageSource};
use crate::syntax::{Dict, Obj};

/// Indica si el último filtro de la imagen es JPXDecode.
pub(crate) fn is_jpx(doc: &Document, dict: &Dict) -> Result<bool, Error> {
    pixels::last_filter_is(doc, dict, b"JPXDecode")
}

/// Un canal de salida: de qué componente sale y, si pasa por la paleta, por
/// qué columna.
#[derive(Debug, Clone, Copy)]
struct Channel {
    component: usize,
    column: Option<usize>,
}

/// Los canales de color y el de opacidad.
struct Channels {
    colour: Vec<Channel>,
    /// El canal y si el color viene multiplicado por él.
    opacity: Option<(Channel, bool)>,
}

/// Un canal ya listo para leer: su plano, su tabla y su profundidad.
struct Source<'a> {
    plane: &'a Plane,
    palette: Option<(&'a [i64], usize, usize)>,
    depth: u8,
    signed: bool,
}

impl<'a> Source<'a> {
    fn new(image: &'a Decoded, channel: Channel) -> Option<Self> {
        let plane = image.components.get(channel.component)?;
        let mut source = Self {
            plane,
            palette: None,
            depth: plane.depth.min(16),
            signed: false,
        };
        if let Some(column) = channel.column {
            let palette = image.header.palette.as_ref()?;
            let &(depth, signed) = palette.depths.get(column)?;
            source.palette = Some((&palette.values, column, palette.depths.len()));
            source.depth = depth;
            source.signed = signed;
        }
        Some(source)
    }

    /// Fila de la imagen `y` en muestras de `bits` bits.
    fn row(&self, image: &Decoded, y: usize, bits: u8, out: &mut [u16], stride: usize) {
        let plane = self.plane;
        if plane.width == 0 || plane.height == 0 {
            return;
        }
        let at = |position: usize, step: u32, origin: usize, len: usize| {
            (position / step as usize)
                .saturating_sub(origin)
                .min(len - 1)
        };
        let row = at(image.origin.1 + y, plane.dy, plane.origin.1, plane.height);
        let start = row * plane.width;
        // Sin submuestreo, paleta ni cambio de profundidad, se copia.
        if self.palette.is_none()
            && self.depth == bits
            && plane.dx == 1
            && plane.origin.0 == image.origin.0
            && let Samples::Byte(v) = &plane.data
        {
            let line = &v[start..start + plane.width];
            for (slot, &value) in out.iter_mut().step_by(stride).zip(line) {
                *slot = u16::from(value);
            }
            return;
        }
        let max = (1u64 << bits) - 1;
        let from = (1u64 << self.depth.min(38)) - 1;
        for (x, slot) in out.iter_mut().step_by(stride).enumerate() {
            let column = at(image.origin.0 + x, plane.dx, plane.origin.0, plane.width);
            let mut value = match &plane.data {
                Samples::Byte(v) => u64::from(v[start + column]),
                Samples::Word(v) => u64::from(v[start + column]),
            };
            if let Some((values, column, columns)) = self.palette {
                let entries = values.len() / columns;
                let index = (value as usize).min(entries - 1);
                let offset = if self.signed {
                    1i64 << (self.depth - 1)
                } else {
                    0
                };
                value = (values[index * columns + column] + offset).max(0) as u64;
            }
            *slot = if from == max {
                value.min(max) as u16
            } else {
                ((value.min(from) * max + from / 2) / from) as u16
            };
        }
    }
}

/// Los canales tras la paleta (`cmap`), antes de `cdef`.
fn all_channels(header: &Header, count: usize, indexed: bool) -> Vec<Channel> {
    // Con `Indexed` en el PDF las muestras son los índices (7.4.9).
    if !indexed && header.palette.is_some() && !header.mapping.is_empty() {
        return header
            .mapping
            .iter()
            .map(|m| Channel {
                component: m.component,
                column: m.column,
            })
            .collect();
    }
    (0..count)
        .map(|component| Channel {
            component,
            column: None,
        })
        .collect()
}

/// Separa color y opacidad según `cdef` y ordena el color (I.5.3.6).
fn channels(header: &Header, count: usize, indexed: bool, colours: Option<usize>) -> Channels {
    let all = all_channels(header, count, indexed);
    let mut colour: Vec<(usize, Channel)> = Vec::new();
    let mut opacity = None;
    for (index, &channel) in all.iter().enumerate() {
        let definition = header.definitions.iter().find(|d| d.channel == index);
        match definition {
            Some(d) if d.kind == 1 || d.kind == 2 => {
                opacity.get_or_insert((channel, d.kind == 2));
            }
            Some(d) if d.kind == 0 && d.association > 0 && d.association < u16::MAX => {
                colour.push((usize::from(d.association) - 1, channel));
            }
            _ => colour.push((index, channel)),
        }
    }
    colour.sort_by_key(|&(order, _)| order);
    let mut colour: Vec<Channel> = colour.into_iter().map(|(_, c)| c).collect();
    let wanted = colours.unwrap_or_else(|| default_colours(header, colour.len()));
    // Sin `cdef`, el canal que sobra es la opacidad.
    if opacity.is_none() && header.definitions.is_empty() && colour.len() == wanted + 1 {
        opacity = colour.pop().map(|c| (c, false));
    }
    colour.truncate(wanted);
    Channels { colour, opacity }
}

/// Canales de color cuando el PDF no da espacio.
fn default_colours(header: &Header, available: usize) -> usize {
    let wanted = match header.colour {
        Some(ColourSpec::Enumerated(12)) => 4,
        Some(ColourSpec::Enumerated(17)) => 1,
        Some(ColourSpec::Enumerated(16 | 18) | ColourSpec::Lab(_)) => 3,
        Some(ColourSpec::Icc(components)) => usize::from(components),
        _ => match available {
            0..=2 => 1,
            3 => 3,
            _ => 4,
        },
    };
    wanted.min(available).max(1)
}

struct Picture {
    image: Decoded,
    channels: Channels,
    space: Space,
    /// El PDF trae su propio `/ColorSpace`.
    declared: bool,
}

/// El tamaño mínimo que hay que reconstruir de una imagen de `full` píxeles;
/// `None` es entera. La banda baja no es el promedio por áreas de la imagen, así
/// que solo se usa cuando entera no cabe: el doble de lo dibujado, o menos.
fn wanted(shrink: Option<Shrink>, full: Size) -> Option<Size> {
    shrink.filter(|shrink| shrink.coarse).map(|shrink| {
        let factor = shrink.factor.min(1.0);
        Shrink { factor, ..shrink }.least(full)
    })
}

/// El `/ColorSpace` del PDF, si sirve para este fichero: uno que pida más
/// canales de los que trae no vale.
fn declared_space(
    doc: &Document,
    dict: &Dict,
    header: &Header,
    count: usize,
) -> Result<Option<Space>, Error> {
    let Some(raw) = get_optional(doc, dict, b"ColorSpace")? else {
        return Ok(None);
    };
    let space = Space::parse(doc, &raw)?;
    let available = all_channels(header, count, false).len();
    Ok((space.components() <= available).then_some(space))
}

/// Los rangos de una `/Mask` por color, si es la que manda.
fn key_ranges(doc: &Document, dict: &Dict) -> Result<Option<Vec<i64>>, Error> {
    if get_optional(doc, dict, b"SMask")?.is_some_and(|soft| soft.as_name() != Some(b"None")) {
        return Ok(None);
    }
    let Some(Obj::Array(items)) = get_optional(doc, dict, b"Mask")? else {
        return Ok(None);
    };
    items
        .iter()
        .map(|v| as_integer(&doc.deref(v)?, "Image /Mask"))
        .collect::<Result<_, Error>>()
        .map(Some)
}

/// Con índices (`Indexed` o paleta del fichero) o con clave de color, las
/// muestras no se pueden promediar: hay que reconstruirlas todas.
fn must_be_whole(doc: &Document, dict: &Dict, data: &[u8]) -> Result<bool, Error> {
    let (header, count) = jpx::info(data)?;
    Ok(header.palette.is_some()
        || matches!(
            declared_space(doc, dict, &header, count)?,
            Some(Space::Indexed(_))
        )
        || key_ranges(doc, dict)?.is_some())
}

/// Lo que se le pide al decodificador: `want`, o la imagen entera si no se
/// puede promediar. Una que no quepa entera no se sabe dibujar.
fn request(
    doc: &Document,
    dict: &Dict,
    data: &[u8],
    want: Option<Size>,
) -> Result<Option<Size>, Error> {
    if !must_be_whole(doc, dict, data)? {
        return Ok(want);
    }
    if jpx::output_size(data, None)? != jpx::size(data)? {
        return Err(Error::Unsupported(
            "JPX con índices demasiado grande".into(),
        ));
    }
    Ok(None)
}

/// El tamaño al que se reconstruirá, según su fichero y lo que se dibuje.
pub(crate) fn stored_size(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    shrink: Option<Shrink>,
) -> Result<Size, Error> {
    let (data, _) = pixels::coded_data(doc, dict, input, Cap::strict(STREAM_LIMIT))?;
    let want = request(doc, dict, &data, wanted(shrink, jpx::size(&data)?))?;
    jpx::output_size(&data, want)
}

/// Si el fichero trae el canal de opacidad que `/SMaskInData` pide usar.
pub(crate) fn own_opacity(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
) -> Result<bool, Error> {
    if mask_in_data(doc, dict)? <= 0 {
        return Ok(false);
    }
    let (data, _) = pixels::coded_data(doc, dict, input, Cap::strict(STREAM_LIMIT))?;
    let (header, count) = jpx::info(&data)?;
    let declared = declared_space(doc, dict, &header, count)?;
    let indexed = matches!(declared, Some(Space::Indexed(_)));
    let colours = declared.as_ref().map(Space::components);
    Ok(channels(&header, count, indexed, colours).opacity.is_some())
}

/// `/SMaskInData`: 0 si la opacidad del fichero no se usa.
pub(crate) fn mask_in_data(doc: &Document, dict: &Dict) -> Result<i64, Error> {
    Ok(match get_optional(doc, dict, b"SMaskInData")? {
        Some(Obj::Int(v)) => v,
        _ => 0,
    })
}

fn load(doc: &Document, dict: &Dict, data: &[u8], want: Option<Size>) -> Result<Picture, Error> {
    let image = jpx::decode(data, want)?;
    let count = image.components.len();
    let declared = declared_space(doc, dict, &image.header, count)?;
    let indexed = matches!(declared, Some(Space::Indexed(_)));
    let colours = declared.as_ref().map(Space::components);
    let channels = channels(&image.header, count, indexed, colours);
    let has_space = declared.is_some();
    let space = match declared {
        Some(space) => space,
        None if matches!(image.header.colour, Some(ColourSpec::Lab(_))) => lab_space(&image).0,
        None => match channels.colour.len() {
            3 => Space::Rgb,
            4 => Space::Cmyk,
            _ => Space::Gray,
        },
    };
    if channels.colour.len() != space.components() {
        return Err(Error::Invalid(
            "el JPX no tiene las componentes de su ColorSpace".into(),
        ));
    }
    Ok(Picture {
        image,
        channels,
        space,
        declared: has_space,
    })
}

/// El espacio CIELab del fichero y el `/Decode` de sus muestras, con los
/// valores por omisión de la norma si la caja no los trae (M.11.7.4.1).
fn lab_space(image: &Decoded) -> (Space, Dict) {
    let depth = |c: usize| image.components.get(c).map_or(8, |p| p.depth.clamp(3, 16));
    let given = match image.header.colour {
        Some(ColourSpec::Lab(values)) => values,
        _ => None,
    };
    let [rl, ol, ra, oa, rb, ob, light] = given.unwrap_or([
        100,
        0,
        170,
        1 << (depth(1) - 1),
        200,
        (1 << (depth(2) - 2)) + (1 << (depth(2) - 3)),
        0x0044_3530,
    ]);
    let range = |c: usize, length: u32, offset: u32| {
        let max = f64::from((1u32 << depth(c)) - 1);
        let low = -f64::from(offset) * f64::from(length) / max;
        [low, low + f64::from(length)]
    };
    let ([l0, l1], [a0, a1], [b0, b1]) = (range(0, rl, ol), range(1, ra, oa), range(2, rb, ob));
    // D65 o, para todo lo demás, D50.
    let white = if light == 0x0044_3635 {
        [0.9505, 1.0, 1.089]
    } else {
        [0.9642, 1.0, 0.8249]
    };
    let decode = [l0, l1, a0, a1, b0, b1].map(Obj::Real);
    let mut dict = Dict::default();
    dict.insert(b"Decode".to_vec(), Obj::Array(decode.to_vec().into()));
    let space = Space::Lab(Lab {
        white,
        range: [a0, a1, b0, b1],
    });
    (space, dict)
}

/// sYCC a RGB sobre muestras de `bits` bits (IEC 61966-2-1, anexo G).
fn ycc_to_rgb(row: &mut [u16], bits: u8) {
    let max = f32::from(u16::MAX >> (16 - bits));
    let half = f32::from(1u16 << (bits - 1));
    for pixel in row.as_chunks_mut::<3>().0 {
        let [y, cb, cr] = pixel.map(f32::from);
        let (cb, cr) = (cb - half, cr - half);
        let rgb = [
            y + 1.402 * cr,
            y - 0.344_136 * cb - 0.714_136 * cr,
            y + 1.772 * cb,
        ];
        *pixel = rgb.map(|v| v.clamp(0.0, max).round() as u16);
    }
}

/// Deshace la mezcla previa del color con el fondo `matte` (0 si no hay):
/// `c = m + (c' - m) / a` (11.6.5.3).
fn unblend(row: &mut [u16], alpha: &[u16], matte: &[u16], max: u16) {
    for (pixel, &a) in row.chunks_exact_mut(matte.len()).zip(alpha) {
        if a == 0 {
            continue;
        }
        for (v, &m) in pixel.iter_mut().zip(matte) {
            let diff = f32::from(*v) - f32::from(m);
            let out = f32::from(m) + diff * f32::from(max) / f32::from(a);
            *v = out.round().clamp(0.0, f32::from(max)) as u16;
        }
    }
}

/// `/Matte` en muestras de `bits` bits, con el `/Decode` por omisión.
fn matte_samples(doc: &Document, dict: &Dict, space: &Space, bits: u8) -> Result<Vec<u16>, Error> {
    let count = space.components();
    let values = match get_optional(doc, dict, b"Matte")? {
        Some(Obj::Array(items)) if items.len() == count => items
            .iter()
            .map(|v| Ok(doc.deref(v)?.as_f64().unwrap_or(0.0)))
            .collect::<Result<Vec<_>, Error>>()?,
        _ => return Ok(vec![0; count]),
    };
    let max = f64::from(u16::MAX >> (16 - bits));
    Ok(values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let (low, high) = space.default_decode(i, u32::from(bits));
            ((v - low) / (high - low) * max).clamp(0.0, max).round() as u16
        })
        .collect())
}

/// Lo que sale de convertir: el color, la opacidad del fichero y el alfa de la
/// clave de color.
struct Samples8 {
    rgb: Vec<u8>,
    alpha: Option<Vec<u8>>,
    keyed: Option<Vec<u8>>,
}

/// Las muestras en RGB y, con `/SMaskInData`, la opacidad del fichero.
fn convert(
    doc: &Document,
    dict: &Dict,
    picture: &Picture,
    (mask_in_data, key): (i64, Option<&[i64]>),
) -> Result<Samples8, Error> {
    let image = &picture.image;
    let sources: Vec<Source<'_>> = picture
        .channels
        .colour
        .iter()
        .filter_map(|&c| Source::new(image, c))
        .collect();
    let components = sources.len();
    if components == 0 || components != picture.channels.colour.len() {
        return Err(Error::Invalid("JPX: canales no válidos".into()));
    }
    let bits = sources.iter().map(|s| s.depth).max().unwrap_or(8).min(16);
    let opacity = picture
        .channels
        .opacity
        .filter(|_| mask_in_data > 0)
        .and_then(|(c, premultiplied)| {
            Some((Source::new(image, c)?, premultiplied || mask_in_data == 2))
        });
    // Sin `/ColorSpace` en el PDF, `/Decode` no cuenta.
    let empty = Dict::default();
    let lab = matches!(picture.space, Space::Lab(_)) && !picture.declared;
    let lab_dict = if lab {
        lab_space(image).1
    } else {
        Dict::default()
    };
    let decode_dict = match (picture.declared, lab) {
        (true, _) => dict,
        (false, true) => &lab_dict,
        (false, false) => &empty,
    };
    let ycc = !picture.declared
        && components == 3
        && image.header.colour == Some(ColourSpec::Enumerated(18));
    let matte = matte_samples(doc, dict, &picture.space, bits)?;
    // La opacidad del fichero manda sobre la clave.
    let key = key.filter(|_| opacity.is_none());
    if key.is_some_and(|key| key.len() != components * 2) {
        return Err(Error::Invalid("Image /Mask de color no válida".into()));
    }
    let rows = Rows {
        image,
        sources,
        opacity,
        key,
        ycc,
        bits,
        matte,
    };
    let pixels = image.width * image.height;
    let mut out = Samples8 {
        rgb: vec![0; pixels * 3],
        alpha: rows.opacity.is_some().then(|| vec![0; pixels]),
        keyed: key.is_some().then(|| vec![0; pixels]),
    };
    let decode = decode_dict;
    // El conversor se prueba antes: en los hilos ya no puede fallar al crearse.
    let converter = || Converter::new(doc, decode, &picture.space, u32::from(bits));
    converter()?;
    let across = image.width.max(1);
    let mut alpha = out
        .alpha
        .as_deref_mut()
        .map(|a| a.chunks_mut(across * BAND));
    let mut keyed = out
        .keyed
        .as_deref_mut()
        .map(|a| a.chunks_mut(across * BAND));
    let jobs: Vec<Job<'_>> = out
        .rgb
        .chunks_mut(across * BAND * 3)
        .enumerate()
        .map(|(band, rgb)| Job {
            top: band * BAND,
            rgb,
            alpha: alpha.as_mut().and_then(Iterator::next),
            keyed: keyed.as_mut().and_then(Iterator::next),
        })
        .collect();
    let failed = Mutex::new(None);
    // El modo CMYK es de cada hilo: el de quien pide la imagen vale en todos.
    let formula = cmyk::device_formula();
    pool::for_each_job(jobs, |job| {
        let _formula = cmyk::use_device_formula(formula);
        if let Err(error) = converter().and_then(|converter| rows.fill(converter, job)) {
            let mut failed = failed.lock().unwrap_or_else(PoisonError::into_inner);
            failed.get_or_insert(error);
        }
    });
    let failed = failed.into_inner().unwrap_or_else(PoisonError::into_inner);
    match failed {
        Some(error) => Err(error),
        None => Ok(out),
    }
}

/// Filas que convierte un hilo de una vez.
const BAND: usize = 64;

/// Lo común a todas las filas de una imagen.
struct Rows<'a> {
    image: &'a Decoded,
    sources: Vec<Source<'a>>,
    opacity: Option<(Source<'a>, bool)>,
    key: Option<&'a [i64]>,
    ycc: bool,
    bits: u8,
    matte: Vec<u16>,
}

/// Una banda de filas desde `top` y dónde dejarla.
struct Job<'a> {
    top: usize,
    rgb: &'a mut [u8],
    alpha: Option<&'a mut [u8]>,
    keyed: Option<&'a mut [u8]>,
}

impl Rows<'_> {
    fn fill(&self, mut converter: Converter<'_>, mut job: Job<'_>) -> Result<(), Error> {
        let (image, width) = (self.image, self.image.width);
        let components = self.sources.len();
        let mut row = vec![0u16; width * components];
        let mut plane = vec![0u16; width];
        let mut colour = Vec::with_capacity(width * 3);
        for (line, rgb) in job.rgb.chunks_mut(width.max(1) * 3).enumerate() {
            let y = job.top + line;
            for (c, source) in self.sources.iter().enumerate() {
                source.row(image, y, self.bits, &mut row[c..], components);
            }
            if self.ycc {
                ycc_to_rgb(&mut row, self.bits);
            }
            let here = line * width..(line + 1) * width;
            if let (Some((source, premultiplied)), Some(alpha)) = (&self.opacity, &mut job.alpha) {
                source.row(image, y, 8, &mut plane, 1);
                for (slot, &a) in alpha[here.clone()].iter_mut().zip(&plane) {
                    *slot = a as u8;
                }
                if *premultiplied {
                    source.row(image, y, self.bits, &mut plane, 1);
                    unblend(&mut row, &plane, &self.matte, u16::MAX >> (16 - self.bits));
                }
            }
            if let (Some(key), Some(keyed)) = (self.key, &mut job.keyed) {
                for (slot, pixel) in keyed[here].iter_mut().zip(row.chunks_exact(components)) {
                    *slot = keyed_alpha(pixel, key);
                }
            }
            colour.clear();
            converter.row(&row, &mut colour)?;
            rgb.copy_from_slice(&colour);
        }
        Ok(())
    }
}

/// Un píxel cuyas muestras caen todas en su rango no pinta.
fn keyed_alpha(pixel: &[u16], key: &[i64]) -> u8 {
    let inside = pixel
        .iter()
        .zip(key.as_chunks::<2>().0)
        .all(|(&v, &[low, high])| (low..=high).contains(&i64::from(v)));
    if inside { 0 } else { 255 }
}

/// El plano de `size` promediado por áreas hasta `target`.
fn reduced(
    plane: &[u8],
    (size, target): (Size, Size),
    channels: usize,
    weights: Option<Weights>,
) -> Arc<[u8]> {
    let mut reducer = AreaReducer::new(size, target, channels).weighted(weights);
    for row in plane.chunks_exact(size.0 as usize * channels) {
        reducer.push(row);
    }
    reducer.finish()
}

/// Lo que se guarda de la imagen: su color y su alfa, reducidos a `target`
/// sin que lo escondido tiña. `own` es la opacidad que trae el fichero.
fn finished(
    doc: &Document,
    (dict, input): (&Dict, &ImageInput<'_>),
    samples: Samples8,
    (size, interpolate): (Size, bool),
    shrink: Option<Shrink>,
    last: &image_mask::LastWeights,
) -> Result<ImageSource, Error> {
    let target = shrink.and_then(|shrink| shrink.target(size));
    let (width, height) = target.unwrap_or(size);
    let mut weights = None;
    let Samples8 {
        rgb,
        alpha: opacity,
        keyed,
    } = samples;
    // La opacidad del fichero sustituye a la máscara del estado; la clave, no.
    let own = opacity
        .map(|data| (data, true))
        .or_else(|| keyed.map(|data| (data, false)));
    let alpha = match own {
        Some((data, replaces_soft_mask)) => {
            if target.is_some() {
                weights = Some(Weights::of(size, &data)?);
            }
            Some(ImageAlpha {
                width,
                height,
                interpolate: interpolate && replaces_soft_mask,
                replaces_soft_mask,
                levels: Default::default(),
                data: match target {
                    Some(target) => reduced(&data, (size, target), 1, None),
                    None => Arc::from(data),
                },
            })
        }
        None => {
            let alpha = image_mask::parse(doc, dict, input, (size, 8), shrink)?;
            if target.is_some() && alpha.is_some() {
                weights = image_mask::weights(doc, dict, input, (size, 8), last)?;
            }
            alpha
        }
    };
    let rgb = match target {
        Some(target) => reduced(&rgb, (size, target), 3, weights),
        None => Arc::from(rgb),
    };
    Ok(ImageSource {
        width,
        height,
        interpolate,
        data: match alpha {
            Some(alpha) => ImageData::Masked { rgb, alpha },
            None => ImageData::Rgb(rgb),
        },
    })
}

/// La imagen `dict`, comprimida con JPXDecode. Con `shrink` se reconstruye la
/// resolución que pide lo que se dibuja; sin él, entera.
pub(crate) fn image(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    interpolate: bool,
    shrink: Option<Shrink>,
    last: &image_mask::LastWeights,
) -> Result<ImageSource, Error> {
    let mask_in_data = mask_in_data(doc, dict)?;
    let (data, _) = pixels::coded_data(doc, dict, input, Cap::strict(STREAM_LIMIT))?;
    let want = request(doc, dict, &data, wanted(shrink, jpx::size(&data)?))?;
    let picture = load(doc, dict, &data, want)?;
    let key = key_ranges(doc, dict)?;
    let samples = convert(doc, dict, &picture, (mask_in_data, key.as_deref()))?;
    let size = (picture.image.width as u32, picture.image.height as u32);
    drop(picture);
    finished(
        doc,
        (dict, input),
        samples,
        (size, interpolate),
        shrink,
        last,
    )
}

/// Una `/SMask` comprimida con JPXDecode: tamaño y plano de alfa. Con
/// `target`, reducida a ese tamaño.
pub(crate) fn mask(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    target: Option<Size>,
) -> Result<(Size, Arc<[u8]>), Error> {
    let (data, _) = pixels::coded_data(doc, dict, input, Cap::strict(STREAM_LIMIT))?;
    let picture = load(doc, dict, &data, request(doc, dict, &data, target)?)?;
    let rgb = convert(doc, dict, &picture, (0, None))?.rgb;
    let size = (picture.image.width as u32, picture.image.height as u32);
    let gray: Vec<u8> = rgb.iter().step_by(3).copied().collect();
    Ok(match target.filter(|&target| target != size) {
        Some((width, height)) => {
            let target = (width.min(size.0), height.min(size.1));
            (target, reduced(&gray, (size, target), 1, None))
        }
        None => (size, Arc::from(gray)),
    })
}

#[cfg(test)]
mod tests;
