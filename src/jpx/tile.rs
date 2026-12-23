//! Decodificación de una tesela: bloques en paralelo, cuantización (anexo E),
//! ondículas, transformada de color (anexo G) y desplazamiento de nivel.

use std::sync::{Mutex, PoisonError};

use super::block::{self, BandKind, BlockInput};
use super::dwt;
use super::geometry::{
    CodeBlock, ComponentParams, Rect, Resolution, Tile, TileComponent, TileParams,
};
use super::markers::Size;
use crate::pool;

/// Muestras de todos los componentes a partir de las cuales se reconstruyen
/// de uno en uno, para no tenerlos todos a la vez.
const TOGETHER: usize = 1 << 24;
/// Bloques que se decodifican antes de colocarlos y soltarlos.
const BATCH: usize = 256;

/// Coeficientes de una tesela: enteros con la ondícula 5/3, reales con 9/7.
pub(crate) enum Values {
    Int(Vec<i32>),
    Float(Vec<f32>),
}

impl Values {
    fn zeros(reversible: bool, count: usize) -> Self {
        if reversible {
            Self::Int(vec![0; count])
        } else {
            Self::Float(vec![0.0; count])
        }
    }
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

/// Segmentos que hay que decodificar: hasta el último que trae datos.
fn used_segments(block: &CodeBlock) -> usize {
    let last = block.segments.iter().rposition(|s| !s.data.is_empty());
    last.map_or(0, |i| i + 1)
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
        segments: &block.segments[..used_segments(block)],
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

/// Copia la resolución anterior a las posiciones pares de la siguiente.
fn interleave<T: Copy>(next: &mut [T], rect: Rect, current: &[T], low: Rect) {
    let width = rect.width();
    for (y, row) in current.chunks_exact(low.width().max(1)).enumerate() {
        let v = 2 * (low.y0 as usize + y) - rect.y0 as usize;
        for (x, &value) in row.iter().enumerate() {
            next[v * width + 2 * (low.x0 as usize + x) - rect.x0 as usize] = value;
        }
    }
}

/// Copia un bloque a su sitio entrelazado (F.3.3).
fn place<T: Copy>(out: &mut [T], resolution: &Resolution, block: &CodeBlock, values: &[T]) {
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

/// Lo que hace falta para reconstruir las teselas de una imagen.
struct Job<'a> {
    size: &'a Size,
    tile: &'a Tile,
    params: &'a TileParams,
    reduce: u32,
}

impl Job<'_> {
    /// La resolución `r` del componente `c`, con la anterior ya entrelazada.
    fn level(&self, c: usize, r: usize, current: &Values) -> Values {
        let resolutions = &self.tile.components[c].resolutions;
        let rect = resolutions[r].rect;
        let mut next = Values::zeros(self.params.components[c].style.reversible, rect.area());
        if r > 0 {
            let low = resolutions[r - 1].rect;
            match (&mut next, current) {
                (Values::Int(n), Values::Int(old)) => interleave(n, rect, old, low),
                (Values::Float(n), Values::Float(old)) => interleave(n, rect, old, low),
                _ => {}
            }
        }
        next
    }

    /// Los bloques de la resolución `r` de `components` que caben en el
    /// trabajo que queda.
    fn blocks(&self, components: &[usize], r: usize, work: &mut u64) -> Vec<(usize, usize)> {
        let mut jobs = Vec::new();
        for (slot, &c) in components.iter().enumerate() {
            let Some(resolution) = self.tile.components[c].resolutions.get(r) else {
                continue;
            };
            if r > kept(&self.tile.components[c], self.reduce) {
                continue;
            }
            for group in resolution.precincts.iter().flatten() {
                let range = group.first..group.first + group.count;
                for (index, block) in range.clone().zip(&self.tile.blocks[range]) {
                    let passes: u32 = block.segments[..used_segments(block)]
                        .iter()
                        .map(|s| s.passes)
                        .sum();
                    let cost = block.rect.area() as u64 * u64::from(passes.min(200));
                    if cost > 0 && cost <= *work {
                        *work -= cost;
                        jobs.push((slot, index));
                    }
                }
            }
        }
        jobs
    }

    /// Decodifica en paralelo y coloca los bloques `jobs` de la resolución `r`.
    fn fill(&self, components: &[usize], r: usize, jobs: &[(usize, usize)], out: &mut [Values]) {
        for batch in jobs.chunks(BATCH) {
            let decoded = pool::parallel_map(batch.len(), |j| {
                let block = &self.tile.blocks[batch[j].1];
                let c = block.home.0;
                let depth = self.size.components[c].depth;
                coefficients(self.tile, &self.params.components[c], block, depth)
            });
            for (&(slot, index), values) in batch.iter().zip(decoded) {
                let resolution = &self.tile.components[components[slot]].resolutions[r];
                let block = &self.tile.blocks[index];
                match (&mut out[slot], &values) {
                    (Values::Int(o), Values::Int(v)) => place(o, resolution, block, v),
                    (Values::Float(o), Values::Float(v)) => place(o, resolution, block, v),
                    _ => {}
                }
            }
        }
    }

    /// Reconstruye `components` a la vez, nivel a nivel.
    fn synthesize(&self, components: &[usize], work: &mut u64) -> Vec<Reconstructed> {
        let parts = &self.tile.components;
        let keep: Vec<usize> = components
            .iter()
            .map(|&c| kept(&parts[c], self.reduce))
            .collect();
        let mut current: Vec<Values> = components.iter().map(|_| Values::Int(Vec::new())).collect();
        for r in 0..=keep.iter().copied().max().unwrap_or(0) {
            for (slot, &c) in components.iter().enumerate() {
                if r <= keep[slot] {
                    current[slot] = self.level(c, r, &current[slot]);
                }
            }
            let jobs = self.blocks(components, r, work);
            self.fill(components, r, &jobs, &mut current);
            if r == 0 {
                continue;
            }
            let locked: Vec<Mutex<&mut Values>> = current.iter_mut().map(Mutex::new).collect();
            pool::parallel_map(components.len(), |slot| {
                if r > keep[slot] {
                    return;
                }
                let component = &parts[components[slot]];
                let rect = component.resolutions[r].rect;
                let (size, origin) = (
                    (rect.width(), rect.height()),
                    (rect.x0 as usize, rect.y0 as usize),
                );
                let mut values = locked[slot].lock().unwrap_or_else(PoisonError::into_inner);
                match &mut **values {
                    Values::Int(v) => dwt::inverse(v, size, origin),
                    Values::Float(v) => dwt::inverse(v, size, origin),
                }
            });
        }
        components
            .iter()
            .zip(current)
            .zip(keep)
            .map(|((&c, values), keep)| self.finish(c, keep, values))
            .collect()
    }

    fn finish(&self, c: usize, keep: usize, values: Values) -> Reconstructed {
        let component = &self.tile.components[c];
        let rect = component.resolutions[keep].rect;
        let full = Reconstructed {
            origin: (rect.x0 as usize, rect.y0 as usize),
            size: (rect.width(), rect.height()),
            values,
        };
        // Una tesela con menos niveles que la reducción: se submuestrea.
        let extra = self
            .reduce
            .saturating_sub(component.resolutions.len() as u32 - 1);
        if extra == 0 {
            full
        } else {
            subsample(&full, component, self.reduce, extra)
        }
    }
}

/// Reconstruye la tesela y entrega cada componente a `sink` en cuanto está.
pub(crate) fn decode(
    size: &Size,
    tile: &Tile,
    params: &TileParams,
    (reduce, work): (u32, &mut u64),
    sink: &mut dyn FnMut(usize, &Reconstructed),
) {
    let job = Job {
        size,
        tile,
        params,
        reduce,
    };
    let count = tile.components.len();
    let total: usize = tile.components.iter().map(|c| c.rect.area()).sum();
    let groups: Vec<Vec<usize>> = if total <= TOGETHER {
        vec![(0..count).collect()]
    } else if params.coding.transform && count >= 3 {
        let rest = (3..count).map(|c| vec![c]);
        std::iter::once(vec![0, 1, 2]).chain(rest).collect()
    } else {
        (0..count).map(|c| vec![c]).collect()
    };
    for group in groups {
        let mut parts = job.synthesize(&group, work);
        if params.coding.transform && group.first() == Some(&0) {
            color_transform(&mut parts);
        }
        // Se sueltan según se pegan.
        for (c, part) in group.into_iter().zip(parts) {
            sink(c, &part);
        }
    }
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
