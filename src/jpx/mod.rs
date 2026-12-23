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

/// Píxeles a partir de los cuales se descartan niveles de resolución.
const REDUCE_ABOVE: u64 = 1 << 23;
/// Muestras de todos los componentes como mucho, ya reducidas.
const MAX_SAMPLES: u64 = 1 << 26;
/// Muestras por pasada de bloque como mucho en toda la imagen.
const MAX_WORK: u64 = 1 << 32;
/// Celdas de geometría que se montan como mucho entre todas las teselas.
const MAX_BUILT: usize = 1 << 22;

fn bad(what: &str) -> Error {
    Error::Invalid(format!("JPX: {what}"))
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
    pub data: Vec<u16>,
}

pub(crate) struct Decoded {
    pub header: Header,
    /// Esquina y tamaño de la imagen en la rejilla de referencia reducida.
    pub origin: (usize, usize),
    pub width: usize,
    pub height: usize,
    pub components: Vec<Plane>,
}

pub(crate) fn decode(data: &[u8]) -> Result<Decoded, Error> {
    let (header, stream) = boxes::split(data)?;
    let mut stream = Codestream::parse(stream)?;
    let reduce = reduction(&stream)?;
    let tiles = stream.tiles();
    let mut image = blank(&stream.size, header, reduce)?;
    let mut work = MAX_WORK;
    let mut built = 0;
    let mut drawn = false;
    let mut failure = None;
    for (index, data) in tiles.iter().enumerate() {
        if data.body.is_empty() || built > MAX_BUILT {
            continue;
        }
        match decode_tile(&stream, (index, data), (reduce, &mut work)) {
            Ok((components, cells)) => {
                built += cells;
                for (plane, part) in image.components.iter_mut().zip(&components) {
                    paste(plane, part);
                }
                drawn = true;
            }
            Err(error) => failure = Some(error),
        }
    }
    if !drawn {
        return Err(failure.unwrap_or_else(|| bad("sin datos de imagen")));
    }
    Ok(image)
}

fn decode_tile(
    stream: &Codestream<'_>,
    (index, data): (usize, &TileData),
    (reduce, work): (u32, &mut u64),
) -> Result<(Vec<Reconstructed>, usize), Error> {
    let size = &stream.size;
    let params = geometry::params(&stream.main, &data.markers, size.components.len())?;
    let mut tile = geometry::build(size, index, &params)?;
    let area = geometry::tile_rect(size, index);
    packets::read(size, (&mut tile, area), &params, data);
    let cells = tile.blocks.len();
    Ok((tile::decode(size, &tile, &params, (reduce, work)), cells))
}

/// Niveles que se descartan de una imagen enorme: se dibuja mucho más
/// pequeña y no compensa reconstruirla entera.
fn reduction(stream: &Codestream<'_>) -> Result<u32, Error> {
    let size = &stream.size;
    let main = &stream.main;
    let levels = main
        .styles
        .iter()
        .map(|(_, s)| s.levels)
        .chain(main.coding.iter().map(|(_, s)| s.levels))
        .min()
        .unwrap_or(0);
    let pixels = |d: u32| {
        u64::from((size.x1 - size.x0).div_ceil(1 << d))
            * u64::from((size.y1 - size.y0).div_ceil(1 << d))
    };
    let samples = |d: u32| {
        size.components
            .iter()
            .map(|c| pixels(d) / (u64::from(c.dx) * u64::from(c.dy)) + 1)
            .sum::<u64>()
    };
    let mut reduce = 0;
    while reduce < u32::from(levels).min(24)
        && (pixels(reduce) > REDUCE_ABOVE || samples(reduce) > MAX_SAMPLES)
    {
        reduce += 1;
    }
    if samples(reduce) > MAX_SAMPLES {
        return Err(bad("imagen demasiado grande"));
    }
    Ok(reduce)
}

/// Los planos de la imagen, en gris medio donde no llegue ninguna tesela.
fn blank(size: &Size, header: Header, reduce: u32) -> Result<Decoded, Error> {
    let area = geometry::Rect {
        x0: size.x0,
        y0: size.y0,
        x1: size.x1,
        y1: size.y1,
    };
    let reduced = area.reduced(reduce);
    if reduced.area() == 0 {
        return Err(bad("imagen vacía"));
    }
    let components = size
        .components
        .iter()
        .map(|info| {
            let rect = geometry::component_rect(area, info.dx, info.dy).reduced(reduce);
            let gray = 1u32 << (info.depth.min(16) - 1);
            Plane {
                depth: info.depth,
                dx: info.dx,
                dy: info.dy,
                origin: (rect.x0 as usize, rect.y0 as usize),
                width: rect.width(),
                height: rect.height(),
                data: vec![gray as u16; rect.area()],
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
    let depth = u32::from(plane.depth);
    let half = 1i64 << (depth - 1);
    let max = (1i64 << depth) - 1;
    let shift = depth.saturating_sub(16);
    let level = |v: i64| ((v + half).clamp(0, max) >> shift) as u16;
    let (width, _) = part.size;
    if width == 0 {
        return;
    }
    let left = part.origin.0.saturating_sub(plane.origin.0);
    let top = part.origin.1.saturating_sub(plane.origin.1);
    let count = width.min(plane.width.saturating_sub(left));
    let rows = part.size.1.min(plane.height.saturating_sub(top));
    for y in 0..rows {
        let start = (top + y) * plane.width + left;
        let out = &mut plane.data[start..start + count];
        match &part.values {
            Values::Int(v) => {
                for (slot, &value) in out.iter_mut().zip(&v[y * width..]) {
                    *slot = level(i64::from(value));
                }
            }
            Values::Float(v) => {
                for (slot, &value) in out.iter_mut().zip(&v[y * width..]) {
                    *slot = level(value.round_ties_even() as i64);
                }
            }
        }
    }
}
