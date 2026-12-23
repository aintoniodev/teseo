//! Orden de los paquetes (ISO/IEC 15444-1, B.12).

use super::geometry::{Rect, Tile};
use super::markers::{Change, Size};

/// Un recinto con las claves por las que se ordenan sus paquetes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Precinct {
    pub component: usize,
    pub resolution: usize,
    pub index: usize,
    /// Posición en la rejilla de referencia que lo dispara (B.12.1.3).
    x: u64,
    y: u64,
}

pub(crate) fn precincts(size: &Size, tile: &Tile, area: Rect) -> Vec<Precinct> {
    let mut out = Vec::new();
    for (c, component) in tile.components.iter().enumerate() {
        let info = &size.components[c];
        let levels = component.resolutions.len() - 1;
        for (r, resolution) in component.resolutions.iter().enumerate() {
            let shift = (levels - r).min(32);
            let (ppx, ppy) = resolution.precinct;
            let first = (resolution.rect.x0 >> ppx, resolution.rect.y0 >> ppy);
            for index in 0..resolution.precincts.len() {
                let across = resolution.across.max(1);
                let (i, j) = ((index % across) as u64, (index / across) as u64);
                let at = |k: u64, exponent: u32, step: u32, low: u32| {
                    let span = (1u64 << exponent).saturating_mul(1u64 << shift);
                    k.saturating_mul(span)
                        .saturating_mul(u64::from(step))
                        .max(u64::from(low))
                };
                out.push(Precinct {
                    component: c,
                    resolution: r,
                    index,
                    x: at(u64::from(first.0) + i, ppx, info.dx, area.x0),
                    y: at(u64::from(first.1) + j, ppy, info.dy, area.y0),
                });
            }
        }
    }
    out
}

/// Los volúmenes a recorrer: los de `POC`, o uno con todo.
pub(crate) fn volumes(changes: &[Change], order: u8, layers: u16) -> Vec<Change> {
    if changes.is_empty() {
        return vec![Change {
            resolutions: (0, u8::MAX),
            components: (0, usize::MAX),
            layers,
            order,
        }];
    }
    changes.to_vec()
}

/// Los recintos de un volumen, en el orden en que salen sus paquetes. En las
/// dos primeras progresiones las capas envuelven a los recintos.
pub(crate) fn ordered(all: &[Precinct], volume: &Change) -> Vec<Precinct> {
    let (r0, r1) = volume.resolutions;
    let (c0, c1) = volume.components;
    let mut list: Vec<Precinct> = all
        .iter()
        .filter(|p| {
            p.resolution >= usize::from(r0)
                && p.resolution < usize::from(r1)
                && p.component >= c0
                && p.component < c1
        })
        .copied()
        .collect();
    match volume.order {
        0 | 1 => list.sort_by_key(|p| (p.resolution, p.component, p.index)),
        2 => list.sort_by_key(|p| (p.resolution, p.y, p.x, p.component)),
        3 => list.sort_by_key(|p| (p.y, p.x, p.component, p.resolution)),
        _ => list.sort_by_key(|p| (p.component, p.y, p.x, p.resolution)),
    }
    list
}
