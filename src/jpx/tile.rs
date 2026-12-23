//! Decodificación de una tesela: bloques en paralelo, cuantización (anexo E),
//! ondículas, transformada de color (anexo G) y desplazamiento de nivel.

use super::block::{self, BandKind, BlockInput};
use super::dwt;
use super::geometry::{CodeBlock, ComponentParams, Tile, TileComponent, TileParams};
use super::markers::Size;
use crate::pool;

/// Coeficientes de una tesela: enteros con la ondícula 5/3, reales con 9/7.
pub(crate) enum Values {
    Int(Vec<i32>),
    Float(Vec<f32>),
}

/// Un componente reconstruido; `origin` es su esquina en la resolución
/// pedida.
pub(crate) struct Reconstructed {
    pub origin: (usize, usize),
    pub size: (usize, usize),
    pub values: Values,
}

/// Niveles que se reconstruyen de un componente al quitar `reduce`.
fn kept(component: &TileComponent, reduce: u32) -> usize {
    (component.resolutions.len() - 1).saturating_sub(reduce as usize)
}

/// Decodifica los bloques que hacen falta, sin pasar de `work` muestras por
/// pasada, que va restando.
fn decode_blocks(
    size: &Size,
    tile: &Tile,
    params: &TileParams,
    (reduce, work): (u32, &mut u64),
) -> Vec<Values> {
    let jobs: Vec<usize> = (0..tile.blocks.len())
        .filter(|&i| {
            let block = &tile.blocks[i];
            let (c, r, _) = block.home;
            if block.passes == 0 || r > kept(&tile.components[c], reduce) {
                return false;
            }
            let cost = block.rect.area() as u64 * u64::from(block.passes.min(200));
            let fits = cost <= *work;
            *work = work.saturating_sub(cost);
            fits
        })
        .collect();
    let decoded = pool::parallel_map(jobs.len(), |j| {
        let block = &tile.blocks[jobs[j]];
        let c = block.home.0;
        coefficients(tile, &params.components[c], block, size.components[c].depth)
    });
    let mut out: Vec<Values> = Vec::new();
    out.resize_with(tile.blocks.len(), || Values::Int(Vec::new()));
    for (index, values) in jobs.into_iter().zip(decoded) {
        out[index] = values;
    }
    out
}

/// Los coeficientes de un bloque, ya sin cuantizar.
fn coefficients(tile: &Tile, coded: &ComponentParams, block: &CodeBlock, depth: u8) -> Values {
    let (c, r, b) = block.home;
    let band = &tile.components[c].resolutions[r].bands[b];
    let (exponent, mantissa) = band.step;
    let roi = u32::from(coded.roi);
    let magnitude = (u32::from(coded.quant.guard) + u32::from(exponent)).saturating_sub(1);
    let mut values = block::decode(&BlockInput {
        width: block.rect.width(),
        height: block.rect.height(),
        band: band.kind,
        style: coded.style.modes,
        planes: (magnitude + roi).saturating_sub(block.zero_planes),
        segments: &block.segments,
    });
    if roi > 0 {
        // Desplazamiento máximo (anexo H): lo que llega a `2^s` es la región.
        let threshold = 1i64 << (roi + 1).min(62);
        for v in &mut values {
            if v.abs() >= threshold {
                *v = v.signum() * (v.abs() >> roi.min(62));
            }
        }
    }
    let limit = i64::from(i32::MAX >> 4);
    if coded.style.reversible {
        let exact = |v: i64| (v.signum() * (v.abs() >> 1)).clamp(-limit, limit) as i32;
        return Values::Int(values.into_iter().map(exact).collect());
    }
    let gain = match band.kind {
        BandKind::Ll => 0,
        BandKind::Hl | BandKind::Lh => 1,
        BandKind::Hh => 2,
    };
    let step = 2f32.powi(i32::from(depth) + gain - i32::from(exponent))
        * (1.0 + f32::from(mantissa) / 2048.0);
    let half = step * 0.5;
    Values::Float(values.into_iter().map(|v| v as f32 * half).collect())
}

/// Los bloques decodificados del tipo de muestra `T`.
pub(crate) trait Coefficient: dwt::Sample {
    fn slice(values: &Values) -> &[Self];
    fn wrap(values: Vec<Self>) -> Values;
}

impl Coefficient for i32 {
    fn slice(values: &Values) -> &[i32] {
        match values {
            Values::Int(v) => v,
            Values::Float(_) => &[],
        }
    }

    fn wrap(values: Vec<i32>) -> Values {
        Values::Int(values)
    }
}

impl Coefficient for f32 {
    fn slice(values: &Values) -> &[f32] {
        match values {
            Values::Float(v) => v,
            Values::Int(_) => &[],
        }
    }

    fn wrap(values: Vec<f32>) -> Values {
        Values::Float(values)
    }
}

/// Deshace las ondículas del componente `c` hasta la resolución `keep`.
fn synthesize<T: Coefficient>(tile: &Tile, c: usize, keep: usize, blocks: &[Values]) -> Vec<T> {
    let component = &tile.components[c];
    let mut current: Vec<T> = Vec::new();
    for (r, resolution) in component.resolutions.iter().enumerate().take(keep + 1) {
        let rect = resolution.rect;
        let (width, height) = (rect.width(), rect.height());
        let mut next = vec![T::default(); width * height];
        if r > 0 {
            let low = component.resolutions[r - 1].rect;
            for (y, row) in current.chunks_exact(low.width().max(1)).enumerate() {
                let v = 2 * (low.y0 as usize + y) - rect.y0 as usize;
                for (x, &value) in row.iter().enumerate() {
                    next[v * width + 2 * (low.x0 as usize + x) - rect.x0 as usize] = value;
                }
            }
        }
        let groups = resolution.precincts.iter().flat_map(|p| p.iter());
        for group in groups {
            for index in group.first..group.first + group.count {
                place(
                    &mut next,
                    resolution,
                    &tile.blocks[index],
                    T::slice(&blocks[index]),
                );
            }
        }
        if r > 0 {
            let origin = (rect.x0 as usize, rect.y0 as usize);
            dwt::inverse(&mut next, (width, height), origin);
        }
        current = next;
    }
    current
}

/// Copia un bloque a su sitio entrelazado (F.3.3).
fn place<T: Copy>(
    out: &mut [T],
    resolution: &super::geometry::Resolution,
    block: &CodeBlock,
    values: &[T],
) {
    let (_, r, b) = block.home;
    let kind = resolution.bands[b].kind;
    let (step, odd_x, odd_y) = if r == 0 {
        (1, 0, 0)
    } else {
        let x = usize::from(matches!(kind, BandKind::Hl | BandKind::Hh));
        let y = usize::from(matches!(kind, BandKind::Lh | BandKind::Hh));
        (2, x, y)
    };
    let rect = resolution.rect;
    let stride = rect.width();
    for (j, row) in values.chunks_exact(block.rect.width().max(1)).enumerate() {
        let v = step * (block.rect.y0 as usize + j) + odd_y - rect.y0 as usize;
        let u = step * block.rect.x0 as usize + odd_x - rect.x0 as usize;
        for (i, &value) in row.iter().enumerate() {
            out[v * stride + u + step * i] = value;
        }
    }
}

/// Reconstruye todos los componentes de la tesela.
pub(crate) fn decode(
    size: &Size,
    tile: &Tile,
    params: &TileParams,
    (reduce, work): (u32, &mut u64),
) -> Vec<Reconstructed> {
    let blocks = decode_blocks(size, tile, params, (reduce, work));
    let mut out = pool::parallel_map(tile.components.len(), |c| {
        let component = &tile.components[c];
        let keep = kept(component, reduce);
        let values = if params.components[c].style.reversible {
            i32::wrap(synthesize::<i32>(tile, c, keep, &blocks))
        } else {
            f32::wrap(synthesize::<f32>(tile, c, keep, &blocks))
        };
        let rect = component.resolutions[keep].rect;
        let full = Reconstructed {
            origin: (rect.x0 as usize, rect.y0 as usize),
            size: (rect.width(), rect.height()),
            values,
        };
        // Una tesela con menos niveles que la reducción: se submuestrea.
        let extra = reduce.saturating_sub(component.resolutions.len() as u32 - 1);
        if extra == 0 {
            full
        } else {
            subsample(&full, component, reduce, extra)
        }
    });
    if params.coding.transform {
        color_transform(&mut out);
    }
    out
}

fn subsample(
    full: &Reconstructed,
    component: &TileComponent,
    reduce: u32,
    extra: u32,
) -> Reconstructed {
    let rect = component.rect.reduced(reduce);
    let pick = |x: usize, low: u32, origin: usize, len: usize| {
        (((low as usize + x) << extra.min(20)).saturating_sub(origin)).min(len.saturating_sub(1))
    };
    let take = |index: usize| {
        let (x, y) = (index % rect.width(), index / rect.width());
        let sx = pick(x, rect.x0, full.origin.0, full.size.0);
        let sy = pick(y, rect.y0, full.origin.1, full.size.1);
        sy * full.size.0 + sx
    };
    let count = if full.size.0 * full.size.1 == 0 {
        0
    } else {
        rect.area()
    };
    let values = match &full.values {
        Values::Int(v) => Values::Int((0..count).map(|i| v[take(i)]).collect()),
        Values::Float(v) => Values::Float((0..count).map(|i| v[take(i)]).collect()),
    };
    Reconstructed {
        origin: (rect.x0 as usize, rect.y0 as usize),
        size: (rect.width(), rect.height()),
        values,
    }
}

/// RCT o ICT sobre los tres primeros componentes, si miden lo mismo (G.2, G.3).
fn color_transform(components: &mut [Reconstructed]) {
    let [first, second, third, ..] = components else {
        return;
    };
    if first.size != second.size || first.size != third.size {
        return;
    }
    match (&mut first.values, &mut second.values, &mut third.values) {
        (Values::Int(a), Values::Int(b), Values::Int(c)) => {
            for ((y0, y1), y2) in a.iter_mut().zip(b).zip(c) {
                let g = y0.wrapping_sub(y2.wrapping_add(*y1) >> 2);
                let (r, blue) = (y2.wrapping_add(g), y1.wrapping_add(g));
                (*y0, *y1, *y2) = (r, g, blue);
            }
        }
        (Values::Float(a), Values::Float(b), Values::Float(c)) => {
            for ((y0, y1), y2) in a.iter_mut().zip(b).zip(c) {
                let (y, cb, cr) = (*y0, *y1, *y2);
                *y0 = y + 1.402 * cr;
                *y1 = y - 0.344_13 * cb - 0.714_14 * cr;
                *y2 = y + 1.772 * cb;
            }
        }
        _ => {}
    }
}
