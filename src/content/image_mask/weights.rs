//! Cuánto pesa cada píxel de una imagen al promediar su color: su alfa, en
//! cuatro bits. Sin ellos, el color escondido bajo una máscara tiñe los bordes
//! de lo visible al reducir.

use super::{keyed_rows, stencil_rows};
use crate::content::image_budget::{MOST_SOURCE_PIXELS, Size};
use crate::content::jpx_image;
use crate::content::pixels;
use crate::content::resources::{ImageInput, as_integer, get_optional, image_size, required};
use crate::content::stencil;
use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Dict, Obj, ObjRef, Stream};
use std::sync::{Arc, Mutex, PoisonError};

/// Dos pesos por byte; solo es cero el de un píxel que no se ve.
#[derive(Clone)]
pub(crate) struct Weights {
    width: usize,
    height: usize,
    data: Arc<Vec<u8>>,
    filled: usize,
}

/// Los pesos de una fila de la imagen.
pub(crate) struct WeightRow<'a> {
    weights: &'a Weights,
    start: usize,
    /// Ancho de la imagen que se pesa.
    across: usize,
}

impl Weights {
    fn new((width, height): Size) -> Result<Self, Error> {
        let pixels = u64::from(width) * u64::from(height);
        if pixels == 0 || pixels > MOST_SOURCE_PIXELS {
            return Err(Error::Invalid("máscara demasiado grande".into()));
        }
        Ok(Self {
            width: width as usize,
            height: height as usize,
            data: Arc::new(vec![0; (pixels as usize).div_ceil(2)]),
            filled: 0,
        })
    }

    /// Los de un plano de alfa ya entero.
    pub(crate) fn of((width, height): Size, alpha: &[u8]) -> Result<Self, Error> {
        let mut weights = Self::new((width, height))?;
        for row in alpha.chunks(width.max(1) as usize) {
            weights.push(row);
        }
        Ok(weights)
    }

    fn push(&mut self, row: &[u8]) {
        let room = (self.width * self.height).saturating_sub(self.filled);
        // Se llena antes de compartirlos: no copia nada.
        let data = Arc::make_mut(&mut self.data);
        for (i, &alpha) in row.iter().take(room.min(self.width)).enumerate() {
            let weight = if alpha == 0 { 0 } else { (alpha >> 4).max(1) };
            let at = self.filled + i;
            data[at / 2] |= weight << (at % 2 * 4);
        }
        self.filled += self.width.min(room);
    }

    /// La fila `y` de una imagen de `size`, que puede medir otra cosa.
    pub(crate) fn row(&self, y: usize, size: (usize, usize)) -> WeightRow<'_> {
        WeightRow {
            weights: self,
            start: y * self.height / size.1.max(1) * self.width,
            across: size.0.max(1),
        }
    }
}

impl WeightRow<'_> {
    pub(crate) fn at(&self, x: usize) -> u8 {
        let at = self.start + x * self.weights.width / self.across;
        self.weights
            .data
            .get(at / 2)
            .map_or(0, |&b| (b >> (at % 2 * 4)) & 15)
    }
}

/// Los pesos de la última máscara, mientras se leen las que la comparten.
#[derive(Default)]
pub(crate) struct LastWeights(Mutex<Option<(ObjRef, bool, Weights)>>);

impl LastWeights {
    /// Los de la máscara `stream`, calculados con `compute` si la última pedida
    /// era otra. Se calculan con el cerrojo: quien la comparte, espera.
    fn get(
        &self,
        (stream, soft): (&Stream, bool),
        compute: impl FnOnce() -> Result<Weights, Error>,
    ) -> Result<Weights, Error> {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((id, kind, weights)) = last.as_ref()
            && (*id, *kind) == (stream.id, soft)
        {
            return Ok(weights.clone());
        }
        let weights = compute()?;
        *last = Some((stream.id, soft, weights.clone()));
        Ok(weights)
    }
}

/// Para las pruebas: cuántas veces se calculan.
fn count(_doc: &Document) {
    #[cfg(test)]
    _doc.image_masks
        .1
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Los pesos de la máscara propia de `dict`, con el mismo orden de preferencia
/// que `parse`.
pub(crate) fn weights(
    doc: &Document,
    dict: &Dict,
    input: &ImageInput<'_>,
    (size, bits): (Size, i64),
    last: &LastWeights,
) -> Result<Option<Weights>, Error> {
    if let Some(soft) = get_optional(doc, dict, b"SMask")?
        && let Some(stream) = soft.as_stream()
    {
        return gray_weights(doc, stream, true, last).map(Some);
    }
    match get_optional(doc, dict, b"Mask")? {
        None => Ok(None),
        Some(Obj::Array(ranges)) => {
            let mut weights = Weights::new(size)?;
            let shape = (size, bits, true);
            keyed_rows(doc, dict, input, &ranges, shape, &mut |line| {
                weights.push(line)
            })?;
            Ok(Some(weights))
        }
        Some(mask) => {
            let Some(stream) = mask.as_stream() else {
                return Ok(None);
            };
            if !stencil::is_mask(doc, &stream.dict)? {
                return gray_weights(doc, stream, false, last).map(Some);
            }
            let weights = last.get((stream, false), || {
                count(doc);
                let mut weights = Weights::new(image_size(doc, &stream.dict)?)?;
                stencil_rows(doc, stream, &mut |line| weights.push(line))?;
                Ok(weights)
            })?;
            Ok(Some(weights))
        }
    }
}

/// Los pesos de una máscara cuyas muestras son el alfa.
fn gray_weights(
    doc: &Document,
    stream: &Stream,
    soft: bool,
    last: &LastWeights,
) -> Result<Weights, Error> {
    let dict = &stream.dict;
    let input = ImageInput::Stream(stream);
    last.get((stream, soft), || {
        count(doc);
        if jpx_image::is_jpx(doc, dict)? {
            let (size, alpha) = jpx_image::mask(doc, dict, &input, None)?;
            return Weights::of(size, &alpha);
        }
        let bits = required(doc, dict, b"BitsPerComponent", "Mask /BitsPerComponent")?;
        let bits = as_integer(&bits, "BitsPerComponent")?;
        let size = image_size(doc, dict)?;
        let mut weights = Weights::new(size)?;
        pixels::plane_rows(doc, dict, &input, (size, bits, true), 1, &mut |line| {
            weights.push(line)
        })?;
        Ok(weights)
    })
}

#[cfg(test)]
mod tests;
