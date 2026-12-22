//! Plantillas de 1 bit (ISO 32000-1, 8.9.6.2) convertidas en rectángulos del
//! cuadrado unidad, que es donde cae una imagen.

use crate::content::resources::{as_number, get_optional, required};
use crate::document::Document;
use crate::error::Error;
use crate::filters::{self, Cap};
use crate::geom::Point;
use crate::scene::PathBuilder;
use crate::syntax::{Dict, Obj, Stream};
use std::borrow::Cow;

/// Píxeles de una plantilla como mucho.
const MAX_PIXELS: u64 = 1 << 28;
/// Rectángulos de una plantilla como mucho: acota la escena.
const MAX_RECTS: usize = 1 << 21;
/// Rectángulos que puede sumar una plantilla aunque la página ya haya gastado
/// los suyos.
const LAST_RECTS: usize = 1 << 12;
/// A partir de aquí se reduce aunque baje del doble de lo dibujado.
const CEILING_RECTS: usize = 3 << 20;

pub(crate) fn is_mask(doc: &Document, dict: &Dict) -> Result<bool, Error> {
    Ok(get_optional(doc, dict, b"ImageMask")?.is_some_and(|v| v.as_bool() == Some(true)))
}

pub(crate) fn size(doc: &Document, dict: &Dict) -> Result<(usize, usize), Error> {
    let side = |key: &[u8], what| -> Result<u64, Error> {
        required(doc, dict, key, what)?
            .as_i64()
            .and_then(|n| u64::try_from(n).ok())
            .filter(|&n| n > 0 && n <= MAX_PIXELS)
            .ok_or_else(|| Error::Invalid("dimensiones de plantilla no válidas".into()))
    };
    let width = side(b"Width", "Image /Width")?;
    let height = side(b"Height", "Image /Height")?;
    if width * height > MAX_PIXELS {
        return Err(Error::Unsupported("plantilla demasiado grande".into()));
    }
    Ok((width as usize, height as usize))
}

fn sample_cap(doc: &Document, dict: &Dict) -> Result<Cap, Error> {
    let (width, height) = size(doc, dict)?;
    Ok(Cap::truncated(width.div_ceil(8) * height))
}

pub(crate) fn stream_samples(doc: &Document, stream: &Stream) -> Result<Vec<u8>, Error> {
    doc.stream_data_capped(stream, sample_cap(doc, &stream.dict)?)
}

pub(crate) fn inline_samples(doc: &Document, dict: &Dict, data: &[u8]) -> Result<Vec<u8>, Error> {
    let chain = filters::parse(dict, |obj| doc.deref(obj))?;
    filters::decode(&chain, data, sample_cap(doc, dict)?)
}

/// Con `/Decode [0 1]`, el valor por omisión, pinta el 0; con `[1 0]`, el 1.
pub(crate) fn painted_bit(doc: &Document, dict: &Dict) -> Result<bool, Error> {
    let Some(decode) = get_optional(doc, dict, b"Decode")? else {
        return Ok(false);
    };
    let first = decode
        .as_array()
        .and_then(<[Obj]>::first)
        .ok_or_else(|| Error::Invalid("Image /Decode de plantilla no válido".into()))?;
    Ok(as_number(&doc.deref(first)?, "Image /Decode")? > 0.5)
}

/// Tramos `[desde, hasta)` de píxeles que pintan en una fila.
fn runs(row: &[u8], width: usize, painted: bool, out: &mut Vec<(usize, usize)>) {
    out.clear();
    let blank = if painted { 0x00 } else { 0xff };
    let mut start = None;
    let mut x = 0;
    while x < width {
        let byte = row.get(x / 8).copied().unwrap_or(blank);
        if x % 8 == 0 && start.is_none() && byte == blank {
            x += 8;
            continue;
        }
        let on = (byte & (0x80 >> (x % 8)) != 0) == painted;
        match (on, start) {
            (true, None) => start = Some(x),
            (false, Some(from)) => {
                out.push((from, x));
                start = None;
            }
            _ => {}
        }
        x += 1;
    }
    if let Some(from) = start {
        out.push((from, width));
    }
}

/// El trazado de la plantilla y sus rectángulos. `used` son los que la página
/// ya lleva y los píxeles a los que se dibuja esta; `None` sin vista de salida.
/// La que no cabe en lo que queda se dibuja con menos resolución, sin bajar del
/// doble de lo dibujado.
pub(crate) fn path(
    doc: &Document,
    dict: &Dict,
    samples: &[u8],
    used: Option<(usize, (f64, f64))>,
) -> Result<(PathBuilder, usize), Error> {
    let (width, height) = size(doc, dict)?;
    let painted = painted_bit(doc, dict)?;
    let (used, drawn) = used.unwrap_or((0, (f64::INFINITY, f64::INFINITY)));
    let mut allowed = MAX_RECTS.saturating_sub(used).max(LAST_RECTS);
    let mut bits = Bits {
        data: Cow::Borrowed(samples),
        width,
        height,
    };
    loop {
        if let Some(path) = rectangles(&bits, painted, allowed) {
            return Ok(path);
        }
        let fine = |side: usize, drawn: f64| side.div_ceil(2) as f64 >= 2.0 * drawn;
        let over = MAX_RECTS
            .min(CEILING_RECTS.saturating_sub(used))
            .max(LAST_RECTS);
        if fine(bits.width, drawn.0) && fine(bits.height, drawn.1) {
            bits = bits.halved(painted);
        } else if allowed < over {
            // Ya no se puede reducir sin perder detalle: se pasa de lo que quedaba.
            allowed = over;
        } else if used > 0 && (bits.width > 1 || bits.height > 1) {
            bits = bits.halved(painted);
        } else {
            return Err(Error::Unsupported("plantilla demasiado compleja".into()));
        }
    }
}

/// Las muestras de 1 bit de una plantilla, filas rellenas hasta un byte.
struct Bits<'a> {
    data: Cow<'a, [u8]>,
    width: usize,
    height: usize,
}

impl Bits<'_> {
    /// A la mitad de lado: un píxel pinta si pinta la mayoría de los cuatro;
    /// los empates, uno sí y uno no, para que un tramado siga siendo gris. Los
    /// que falten no pintan.
    fn halved(&self, painted: bool) -> Bits<'static> {
        let (width, height) = (self.width.div_ceil(2), self.height.div_ceil(2));
        let (from, to) = (self.width.div_ceil(8), width.div_ceil(8));
        let blank = if painted { 0x00 } else { 0xff };
        let mut data = vec![blank; to * height];
        let paints = |x: usize, y: usize| {
            x < self.width
                && self
                    .data
                    .get(y * from + x / 8)
                    .is_some_and(|b| (b & (0x80 >> (x % 8)) != 0) == painted)
        };
        for y in 0..height {
            for x in 0..width {
                let votes = [(0, 0), (1, 0), (0, 1), (1, 1)]
                    .into_iter()
                    .filter(|&(i, j)| paints(2 * x + i, 2 * y + j))
                    .count();
                if votes > 2 || (votes == 2 && (x + y) % 2 == 0) {
                    data[y * to + x / 8] ^= 0x80 >> (x % 8);
                }
            }
        }
        Bits {
            data: Cow::Owned(data),
            width,
            height,
        }
    }
}

/// Las filas seguidas con los mismos tramos forman un solo rectángulo. Las que
/// falten de unos datos cortados no pintan. `None` si salen más de `allowed`.
fn rectangles(bits: &Bits<'_>, painted: bool, allowed: usize) -> Option<(PathBuilder, usize)> {
    let Bits {
        ref data,
        width,
        height,
    } = *bits;
    let row_bytes = width.div_ceil(8);
    let mut builder = PathBuilder::new();
    let (mut open, mut row) = (Vec::new(), Vec::new());
    let (mut top, mut rects) = (0, 0);
    // La fila 0 es la de arriba del cuadrado.
    let mut emit = |open: &[(usize, usize)], top: usize, bottom: usize| {
        let y = |line: usize| 1.0 - line as f64 / height as f64;
        for &(from, to) in open {
            let x = |column: usize| column as f64 / width as f64;
            builder.move_to(Point::new(x(from), y(bottom)));
            builder.line_to(Point::new(x(to), y(bottom)));
            builder.line_to(Point::new(x(to), y(top)));
            builder.line_to(Point::new(x(from), y(top)));
            builder.close();
        }
    };
    for line in 0..height {
        match data.get(line * row_bytes..) {
            Some(rest) if !rest.is_empty() => {
                runs(&rest[..row_bytes.min(rest.len())], width, painted, &mut row);
            }
            _ => row.clear(),
        }
        if row != open {
            rects += open.len();
            if rects > allowed {
                return None;
            }
            emit(&open, top, line);
            std::mem::swap(&mut open, &mut row);
            top = line;
        }
    }
    emit(&open, top, height);
    Some((builder, rects + open.len()))
}
