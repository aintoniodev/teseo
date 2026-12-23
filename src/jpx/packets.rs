//! Paquetes (ISO/IEC 15444-1, B.9 y B.10): cabeceras, segmentos y datos.

use super::block::{BYPASS, Segment, TERMINATE_ALL};
use super::codestream::TileData;
use super::geometry::{CodeBlock, Group, Rect, Tile, TileParams};
use super::markers::{Change, Size};
use super::progression::{self, Precinct};
use super::tagtree::Bits;

/// Flags de `Scod`.
const SOP: u8 = 2;
const EPH: u8 = 4;

/// Paquetes visitados como mucho, contando los que se saltan.
const MAX_VISITS: u64 = 1 << 24;
/// Segmentos y planos a cero como mucho.
const MAX_SEGMENTS: usize = 1 << 12;
const MAX_ZERO_PLANES: u32 = 80;

struct Stream<'a> {
    body: &'a [u8],
    /// Cabeceras aparte (`PPM`/`PPT`).
    packed: Option<&'a [u8]>,
    flags: u8,
}

/// Lo que un paquete añade a un bloque: bloque, segmento y bytes.
type Chunk = (usize, usize, usize);

/// Lee todos los paquetes de la tesela. Para en el primero que no se entienda
/// y lo leído queda en los bloques.
pub(crate) fn read(
    size: &Size,
    (tile, area): (&mut Tile, Rect),
    params: &TileParams,
    data: &TileData,
) {
    let mut stream = Stream {
        body: &data.body,
        packed: data.headers.as_deref(),
        flags: params.coding.flags,
    };
    let all = progression::precincts(size, tile, area);
    let mut next: Vec<Vec<Vec<u16>>> = tile
        .components
        .iter()
        .map(|c| {
            c.resolutions
                .iter()
                .map(|r| vec![0; r.precincts.len()])
                .collect()
        })
        .collect();
    let mut visits = 0;
    for volume in progression::volumes(&params.changes, params.coding.order, params.coding.layers) {
        let list = progression::ordered(&all, &volume);
        let layers = volume.layers.min(params.coding.layers);
        let walked = walk(&list, &volume, layers, &mut |p, layer| {
            visits += 1;
            let done = &mut next[p.component][p.resolution][p.index];
            if layer == *done {
                *done += 1;
                let style = params.components[p.component].style.modes;
                packet(&mut stream, tile, (p, layer, style))?;
            }
            (visits < MAX_VISITS).then_some(())
        });
        if walked.is_none() {
            return;
        }
    }
}

/// Llama a `each` por cada paquete del volumen, en su orden (B.12.1).
fn walk(
    list: &[Precinct],
    volume: &Change,
    layers: u16,
    each: &mut impl FnMut(&Precinct, u16) -> Option<()>,
) -> Option<()> {
    match volume.order {
        0 => {
            for layer in 0..layers {
                list.iter().try_for_each(|p| each(p, layer))?;
            }
        }
        1 => {
            for group in list.chunk_by(|a, b| a.resolution == b.resolution) {
                for layer in 0..layers {
                    group.iter().try_for_each(|p| each(p, layer))?;
                }
            }
        }
        _ => {
            for p in list {
                (0..layers).try_for_each(|layer| each(p, layer))?;
            }
        }
    }
    Some(())
}

/// Un paquete: `None` si los datos se acaban o no se entienden.
fn packet(
    stream: &mut Stream<'_>,
    tile: &mut Tile,
    (p, layer, style): (&Precinct, u16, u8),
) -> Option<()> {
    if stream.flags & SOP != 0 && stream.body.starts_with(&[0xFF, 0x91]) {
        stream.body = stream.body.get(6..)?;
    }
    let source = stream.packed.unwrap_or(stream.body);
    let mut bits = Bits::new(source);
    let mut chunks = Vec::new();
    if bits.bit()? == 1 {
        let resolution = &mut tile.components[p.component].resolutions[p.resolution];
        for group in &mut resolution.precincts[p.index] {
            header(
                &mut bits,
                group,
                &mut tile.blocks,
                (layer, style),
                &mut chunks,
            )?;
        }
    }
    let mut used = bits.finish();
    if stream.flags & EPH != 0 && source.get(used..)?.starts_with(&[0xFF, 0x92]) {
        used += 2;
    }
    let rest = source.get(used..)?;
    match stream.packed.as_mut() {
        Some(packed) => *packed = rest,
        None => stream.body = rest,
    }
    for (block, segment, length) in chunks {
        let take = length.min(stream.body.len());
        let (data, rest) = stream.body.split_at(take);
        tile.blocks[block].segments[segment]
            .data
            .extend_from_slice(data);
        stream.body = rest;
        // Cortado a media: lo que hay ya está guardado.
        if take < length {
            return None;
        }
    }
    Some(())
}

/// La parte de la cabecera de una sub-banda (B.10.3 a B.10.7).
fn header(
    bits: &mut Bits<'_>,
    group: &mut Group,
    blocks: &mut [CodeBlock],
    (layer, style): (u16, u8),
    chunks: &mut Vec<Chunk>,
) -> Option<()> {
    for j in 0..group.count {
        let at = (j % group.across, j / group.across);
        let block = &mut blocks[group.first + j];
        let present = if block.included {
            bits.bit()? == 1
        } else {
            group.inclusion.below(at, u32::from(layer) + 1, bits)?
        };
        if !present {
            continue;
        }
        if !block.included {
            let mut planes = 1;
            while !group.zeros.below(at, planes, bits)? {
                planes += 1;
                if planes > MAX_ZERO_PLANES {
                    return None;
                }
            }
            block.zero_planes = planes - 1;
            block.included = true;
        }
        let passes = pass_count(bits)?;
        while bits.bit()? == 1 {
            block.length_bits += 1;
        }
        lengths(bits, block, (group.first + j, passes, style), chunks)?;
    }
    Some(())
}

/// Número de pasadas nuevas (tabla B.4).
fn pass_count(bits: &mut Bits<'_>) -> Option<u32> {
    if bits.bit()? == 0 {
        return Some(1);
    }
    if bits.bit()? == 0 {
        return Some(2);
    }
    let two = bits.number(2)?;
    if two < 3 {
        return Some(3 + two);
    }
    let five = bits.number(5)?;
    if five < 31 {
        return Some(6 + five);
    }
    Some(37 + bits.number(7)?)
}

/// Pasadas que caben en el segmento que empieza en la pasada `first` (D.6).
fn segment_room(style: u8, first: u32) -> u32 {
    if style & TERMINATE_ALL != 0 {
        1
    } else if style & BYPASS == 0 {
        u32::MAX
    } else if first < 10 {
        10 - first
    } else if first % 3 == 1 {
        2
    } else {
        1
    }
}

/// Las longitudes de los segmentos que reciben las pasadas nuevas (B.10.7).
fn lengths(
    bits: &mut Bits<'_>,
    block: &mut CodeBlock,
    (index, mut passes, style): (usize, u32, u8),
    chunks: &mut Vec<Chunk>,
) -> Option<()> {
    while passes > 0 {
        let open = block
            .segments
            .last()
            .is_some_and(|last| last.passes < segment_room(style, block.passes - last.passes));
        if !open {
            if block.segments.len() >= MAX_SEGMENTS {
                return None;
            }
            block.segments.push(Segment::default());
        }
        let number = block.segments.len() - 1;
        let segment = &mut block.segments[number];
        let room = segment_room(style, block.passes - segment.passes) - segment.passes;
        let added = passes.min(room);
        let width = block.length_bits + added.ilog2();
        if width > 32 {
            return None;
        }
        let length = bits.number(width)? as usize;
        segment.passes += added;
        block.passes = block.passes.saturating_add(added);
        passes -= added;
        chunks.push((index, number, length));
    }
    Some(())
}
