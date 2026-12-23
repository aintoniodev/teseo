//! JPEG 2000 (ISO/IEC 15444-1): la caja JP2 o el flujo J2K a secas, a planos
//! de muestras. Lo dañado o cortado se decodifica hasta donde se entiende.

mod block;
mod boxes;
mod codestream;
mod dwt;
mod geometry;
mod markers;
mod mq;
mod packets;
mod phase;
mod progression;
mod reader;
mod tagtree;
mod tile;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) use boxes::{ColourSpec, Header};

use crate::error::Error;
use codestream::{Codestream, TileData};
use markers::Size;
use tile::{Reconstructed, Values};

/// Píxeles de la imagen reconstruida como mucho: de ahí para arriba se
/// descartan niveles de resolución.
const MAX_PIXELS: u64 = 1 << 26;
/// Muestras de todos los componentes como mucho, ya reducidas.
const MAX_SAMPLES: u64 = 3 << 26;
/// Muestras por pasada de bloque como mucho en toda la imagen.
const MAX_WORK: u64 = 1 << 33;
/// Recintos y bloques que se montan como mucho entre todas las teselas.
const MAX_BUILT: usize = 1 << 22;
/// Paquetes y recintos que se recorren como mucho.
const MAX_VISITS: u64 = 1 << 26;

/// Lo que queda por gastar en toda la imagen, falle o no la tesela.
struct Budget {
    built: usize,
    visits: u64,
    work: u64,
}

fn bad(what: &str) -> Error {
    Error::Invalid(format!("JPX: {what}"))
}

/// Las muestras de un plano: de hasta 8 bits, un byte cada una.
pub(crate) enum Samples {
    Byte(Vec<u8>),
    Word(Vec<u16>),
}

impl Samples {
    fn gray(depth: u8, count: usize) -> Self {
        let half = 1u32 << (depth.clamp(1, 16) - 1);
        if depth <= 8 {
            Self::Byte(vec![half as u8; count])
        } else {
            Self::Word(vec![half as u16; count])
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Byte(v) => v.is_empty(),
            Self::Word(v) => v.is_empty(),
        }
    }

    #[cfg(test)]
    pub(crate) fn words(&self) -> Vec<u16> {
        match self {
            Self::Byte(v) => v.iter().map(|&b| u16::from(b)).collect(),
            Self::Word(v) => v.clone(),
        }
    }
}

/// Un componente, con las muestras sin signo en `0..2^depth`.
pub(crate) struct Plane {
    /// Precisión declarada; de más de 16 bits se guardan los 16 altos.
    pub depth: u8,
    pub dx: u32,
    pub dy: u32,
    /// Esquina en las coordenadas del componente.
    pub origin: (usize, usize),
    pub width: usize,
    pub height: usize,
    /// Vacío hasta que llega la primera tesela.
    pub data: Samples,
}

pub(crate) struct Decoded {
    pub header: Header,
    /// Esquina y tamaño de la imagen en la rejilla de referencia reducida.
    pub origin: (usize, usize),
    pub width: usize,
    pub height: usize,
    pub components: Vec<Plane>,
}

/// La cabecera y cuántos componentes hay, sin decodificar.
pub(crate) fn info(data: &[u8]) -> Result<(Header, usize), Error> {
    let (header, stream) = boxes::split(data)?;
    let count = Codestream::parse(stream)?.size.components.len();
    Ok((header, count))
}

/// Ancho y alto de la imagen entera.
pub(crate) fn size(data: &[u8]) -> Result<(u32, u32), Error> {
    let (_, stream) = boxes::split(data)?;
    let area = image_rect(&Codestream::parse(stream)?.size);
    Ok((area.width() as u32, area.height() as u32))
}

/// Ancho y alto de lo que daría `decode` con ese `want`.
pub(crate) fn output_size(data: &[u8], want: Option<(u32, u32)>) -> Result<(u32, u32), Error> {
    let (_, stream) = boxes::split(data)?;
    let stream = Codestream::parse(stream)?;
    let area = image_rect(&stream.size).reduced(reduction(&stream, want)?);
    Ok((area.width() as u32, area.height() as u32))
}

/// La imagen a la menor resolución que mida al menos `want`; sin él, entera.
pub(crate) fn decode(data: &[u8], want: Option<(u32, u32)>) -> Result<Decoded, Error> {
    let (header, stream) = boxes::split(data)?;
    let mut stream = Codestream::parse(stream)?;
    let reduce = reduction(&stream, want)?;
    let tiles = stream.tiles();
    let mut image = blank(&stream.size, header, reduce)?;
    let mut budget = Budget {
        built: MAX_BUILT,
        visits: MAX_VISITS,
        work: MAX_WORK,
    };
    let mut drawn = false;
    let mut failure = None;
    for (index, data) in tiles.iter().enumerate() {
        if data.body.is_empty() || budget.built == 0 {
            continue;
        }
        match decode_tile(&stream, (index, data), (reduce, &mut budget), &mut image) {
            Ok(()) => drawn = true,
            Err(error) => failure = Some(error),
        }
    }
    if !drawn {
        return Err(failure.unwrap_or_else(|| bad("sin datos de imagen")));
    }
    let area = image_rect(&stream.size);
    for plane in &mut image.components {
        if plane.data.is_empty() {
            plane.data = Samples::gray(plane.depth, plane.width * plane.height);
        }
        if reduce > 0 {
            let full = geometry::component_rect(area, plane.dx, plane.dy);
            let offset = |origin| phase::offset(origin, reduce);
            phase::shift(plane, (offset(full.x0), offset(full.y0)));
        }
    }
    Ok(image)
}

fn decode_tile(
    stream: &Codestream<'_>,
    (index, data): (usize, &TileData),
    (reduce, budget): (u32, &mut Budget),
    image: &mut Decoded,
) -> Result<(), Error> {
    let size = &stream.size;
    let params = geometry::params(&stream.main, &data.markers, size.components.len())?;
    let area = geometry::tile_rect(size, index);
    // Con menos niveles que la cabecera principal no se puede reducir igual.
    let rebuilt: u64 = size
        .components
        .iter()
        .zip(&params.components)
        .map(|(info, coded)| {
            let rect = geometry::component_rect(area, info.dx, info.dy);
            let dropped = reduce.min(u32::from(coded.style.levels));
            rect.reduced(dropped).area() as u64
        })
        .sum();
    if rebuilt > MAX_SAMPLES {
        return Err(bad("tesela demasiado grande"));
    }
    let mut tile = geometry::build(size, index, &params, &mut budget.built)?;
    packets::read(size, (&mut tile, area), &params, data, &mut budget.visits);
    tile::decode(
        size,
        &tile,
        &params,
        (reduce, &mut budget.work),
        &mut |c, part| paste(&mut image.components[c], part),
    );
    Ok(())
}

/// Niveles que se descartan: los que dejen todavía `want` píxeles por eje y,
/// en una imagen enorme, los que hagan falta para que quepa.
fn reduction(stream: &Codestream<'_>, want: Option<(u32, u32)>) -> Result<u32, Error> {
    let size = &stream.size;
    let main = &stream.main;
    let levels = main
        .styles
        .iter()
        .map(|(_, s)| s.levels)
        .chain(main.coding.iter().map(|(_, s)| s.levels))
        .min()
        .unwrap_or(0);
    let area = image_rect(size);
    // La salida mide la rejilla de referencia, aunque todos los componentes
    // vayan submuestreados.
    let pixels = |d: u32| area.reduced(d).area() as u64;
    let samples = |d: u32| {
        size.components
            .iter()
            .map(|c| geometry::component_rect(area, c.dx, c.dy).reduced(d).area() as u64)
            .sum::<u64>()
    };
    let fits = |d: u32| pixels(d) <= MAX_PIXELS && samples(d) <= MAX_SAMPLES;
    let levels = u32::from(levels).min(24);
    let enough = |d: u32, (width, height): (u32, u32)| {
        let rect = area.reduced(d);
        rect.width() >= width as usize && rect.height() >= height as usize
    };
    let mut reduce = 0;
    if let Some(want) = want {
        while reduce < levels && enough(reduce + 1, want) {
            reduce += 1;
        }
    }
    while reduce < levels && !fits(reduce) {
        reduce += 1;
    }
    if !fits(reduce) {
        return Err(bad("imagen demasiado grande"));
    }
    Ok(reduce)
}

fn image_rect(size: &Size) -> geometry::Rect {
    geometry::Rect {
        x0: size.x0,
        y0: size.y0,
        x1: size.x1,
        y1: size.y1,
    }
}

/// Los planos de la imagen, en gris medio donde no llegue ninguna tesela.
fn blank(size: &Size, header: Header, reduce: u32) -> Result<Decoded, Error> {
    let area = image_rect(size);
    let reduced = area.reduced(reduce);
    if reduced.area() == 0 {
        return Err(bad("imagen vacía"));
    }
    let components = size
        .components
        .iter()
        .map(|info| {
            let rect = geometry::component_rect(area, info.dx, info.dy).reduced(reduce);
            Plane {
                depth: info.depth,
                dx: info.dx,
                dy: info.dy,
                origin: (rect.x0 as usize, rect.y0 as usize),
                width: rect.width(),
                height: rect.height(),
                data: Samples::Byte(Vec::new()),
            }
        })
        .collect::<Vec<_>>();
    Ok(Decoded {
        header,
        origin: (reduced.x0 as usize, reduced.y0 as usize),
        width: reduced.width(),
        height: reduced.height(),
        components,
    })
}

/// Copia una tesela a su plano: desplaza el nivel y recorta (G.1). De más de
/// 16 bits se guardan los altos.
fn paste(plane: &mut Plane, part: &Reconstructed) {
    if part.size.0 == 0 {
        return;
    }
    if plane.data.is_empty() {
        plane.data = Samples::gray(plane.depth, plane.width * plane.height);
    }
    let place = (
        part.origin.0.saturating_sub(plane.origin.0),
        part.origin.1.saturating_sub(plane.origin.1),
        plane.width,
        plane.height,
    );
    let depth = u32::from(plane.depth);
    match &mut plane.data {
        Samples::Byte(out) => copy_part(out, place, part, depth, |v| v as u8),
        Samples::Word(out) => copy_part(out, place, part, depth, |v| v as u16),
    }
}

fn copy_part<T>(
    out: &mut [T],
    (left, top, stride, lines): (usize, usize, usize, usize),
    part: &Reconstructed,
    depth: u32,
    narrow: impl Fn(i64) -> T,
) {
    let half = 1i64 << (depth - 1);
    let max = (1i64 << depth) - 1;
    let shift = depth.saturating_sub(16);
    let level = |v: i64| narrow((v + half).clamp(0, max) >> shift);
    let width = part.size.0;
    let count = width.min(stride.saturating_sub(left));
    for y in 0..part.size.1.min(lines.saturating_sub(top)) {
        let start = (top + y) * stride + left;
        let row = &mut out[start..start + count];
        match &part.values {
            Values::Int(v) => {
                for (slot, &value) in row.iter_mut().zip(&v[y * width..]) {
                    *slot = level(i64::from(value));
                }
            }
            Values::Float(v) => {
                for (slot, &value) in row.iter_mut().zip(&v[y * width..]) {
                    *slot = level(value.round_ties_even() as i64);
                }
            }
        }
    }
}
