//! Teselas, resoluciones, sub-bandas, recintos y bloques (ISO/IEC 15444-1,
//! anexo B).

use super::bad;
use super::block::{BandKind, Segment};
use super::markers::{Change, Coding, Markers, Quant, Size, Style};
use super::tagtree::TagTree;
use crate::error::Error;

/// Bloques y recintos de una tesela como mucho.
const MAX_BLOCKS: usize = 1 << 20;
const MAX_PRECINCTS: usize = 1 << 18;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Rect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Rect {
    pub(crate) fn width(&self) -> usize {
        self.x1.saturating_sub(self.x0) as usize
    }

    pub(crate) fn height(&self) -> usize {
        self.y1.saturating_sub(self.y0) as usize
    }

    pub(crate) fn area(&self) -> usize {
        self.width() * self.height()
    }

    /// Los límites divididos por `2^shift`, hacia arriba (B-14).
    pub(crate) fn reduced(&self, shift: u32) -> Self {
        let f = |v: u32| ceil_shift(v, shift);
        Self {
            x0: f(self.x0),
            y0: f(self.y0),
            x1: f(self.x1),
            y1: f(self.y1),
        }
    }
}

fn ceil_shift(value: u32, shift: u32) -> u32 {
    let shift = shift.min(40);
    ((u64::from(value) + (1u64 << shift) - 1) >> shift) as u32
}

/// Rectángulo de la tesela `index` en la rejilla de referencia.
pub(crate) fn tile_rect(size: &Size, index: usize) -> Rect {
    let across = size.tiles_across() as usize;
    let (p, q) = ((index % across) as u64, (index / across) as u64);
    let span = |start: u32, step: u32, i: u64, low: u32, high: u32| {
        let at = |i: u64| (u64::from(start) + i * u64::from(step)).min(u64::from(high)) as u32;
        (at(i).max(low), at(i + 1))
    };
    let (x0, x1) = span(size.tile_x0, size.tile_width, p, size.x0, size.x1);
    let (y0, y1) = span(size.tile_y0, size.tile_height, q, size.y0, size.y1);
    Rect { x0, y0, x1, y1 }
}

/// El rectángulo de un componente submuestreado (B-12).
pub(crate) fn component_rect(r: Rect, dx: u32, dy: u32) -> Rect {
    Rect {
        x0: r.x0.div_ceil(dx),
        y0: r.y0.div_ceil(dy),
        x1: r.x1.div_ceil(dx),
        y1: r.y1.div_ceil(dy),
    }
}

#[derive(Debug)]
pub(crate) struct ComponentParams {
    pub style: Style,
    pub quant: Quant,
    pub roi: u8,
}

#[derive(Debug)]
pub(crate) struct TileParams {
    pub coding: Coding,
    pub components: Vec<ComponentParams>,
    pub changes: Vec<Change>,
}

fn find<T>(list: &[(usize, T)], component: usize) -> Option<&T> {
    list.iter()
        .rev()
        .find(|(c, _)| *c == component)
        .map(|p| &p.1)
}

/// Junta la cabecera principal y la de la tesela (A.6): manda la de la
/// tesela, y en cada una el marcador de componente sobre el general.
pub(crate) fn params(main: &Markers, tile: &Markers, count: usize) -> Result<TileParams, Error> {
    let coding = tile.coding.as_ref().or(main.coding.as_ref());
    let (coding, _) = coding.ok_or_else(|| bad("falta COD"))?;
    let components = (0..count)
        .map(|c| {
            let style = find(&tile.styles, c)
                .or(tile.coding.as_ref().map(|p| &p.1))
                .or(find(&main.styles, c))
                .or(main.coding.as_ref().map(|p| &p.1))
                .ok_or_else(|| bad("falta COD"))?;
            let quant = find(&tile.quants, c)
                .or(tile.quant.as_ref())
                .or(find(&main.quants, c))
                .or(main.quant.as_ref())
                .ok_or_else(|| bad("falta QCD"))?;
            let roi = find(&tile.roi, c).or(find(&main.roi, c));
            Ok(ComponentParams {
                style: style.clone(),
                quant: quant.clone(),
                roi: roi.copied().unwrap_or(0),
            })
        })
        .collect::<Result<_, Error>>()?;
    let changes = if tile.changes.is_empty() {
        main.changes.clone()
    } else {
        tile.changes.clone()
    };
    Ok(TileParams {
        coding: *coding,
        components,
        changes,
    })
}

#[derive(Debug)]
pub(crate) struct Band {
    pub kind: BandKind,
    pub rect: Rect,
    /// Exponente y mantisa del paso de cuantización.
    pub step: (u8, u16),
}

/// Los bloques de una sub-banda dentro de un recinto.
#[derive(Debug)]
pub(crate) struct Group {
    pub first: usize,
    pub across: usize,
    pub count: usize,
    pub inclusion: TagTree,
    pub zeros: TagTree,
}

#[derive(Debug)]
pub(crate) struct Resolution {
    pub rect: Rect,
    /// Exponentes del recinto.
    pub precinct: (u32, u32),
    pub across: usize,
    pub bands: Vec<Band>,
    /// Un grupo por sub-banda de cada recinto, en orden.
    pub precincts: Vec<Vec<Group>>,
}

#[derive(Debug)]
pub(crate) struct TileComponent {
    pub rect: Rect,
    pub resolutions: Vec<Resolution>,
}

#[derive(Debug, Default)]
pub(crate) struct CodeBlock {
    pub rect: Rect,
    /// Componente, resolución y sub-banda.
    pub home: (usize, usize, usize),
    pub included: bool,
    pub zero_planes: u32,
    pub length_bits: u32,
    pub passes: u32,
    pub segments: Vec<Segment>,
}

#[derive(Debug)]
pub(crate) struct Tile {
    pub components: Vec<TileComponent>,
    pub blocks: Vec<CodeBlock>,
    precincts: usize,
}

/// Resta `count` de lo que queda por montar en toda la imagen.
fn charge(left: &mut usize, count: usize) -> Result<(), Error> {
    *left = left
        .checked_sub(count)
        .ok_or_else(|| bad("demasiados recintos y bloques"))?;
    Ok(())
}

/// Monta la tesela `index`; lo que gasta de `left` cuenta aunque falle.
pub(crate) fn build(
    size: &Size,
    index: usize,
    params: &TileParams,
    left: &mut usize,
) -> Result<Tile, Error> {
    let area = tile_rect(size, index);
    let mut tile = Tile {
        components: Vec::with_capacity(size.components.len()),
        blocks: Vec::new(),
        precincts: 0,
    };
    for (c, (info, coded)) in size.components.iter().zip(&params.components).enumerate() {
        let rect = component_rect(area, info.dx, info.dy);
        let levels = u32::from(coded.style.levels);
        let mut resolutions = Vec::with_capacity(levels as usize + 1);
        for r in 0..=levels {
            resolutions.push(tile.resolution(rect, coded, (c, r), left)?);
        }
        tile.components.push(TileComponent { rect, resolutions });
    }
    Ok(tile)
}

/// Exponente y mantisa de la sub-banda `band` de la resolución `r` (E.1).
fn step_of(quant: &Quant, levels: u32, r: u32, band: usize) -> (u8, u16) {
    let index = if r == 0 {
        0
    } else {
        3 * (r as usize - 1) + band + 1
    };
    if quant.style == 1 {
        let (exponent, mantissa) = quant.steps[0];
        let depth = if r == 0 { 0 } else { (r - 1).min(levels) };
        return (exponent.saturating_sub(depth as u8), mantissa);
    }
    let last = quant.steps.len() - 1;
    quant.steps[index.min(last)]
}

fn band_rect(rect: Rect, n: u32, kind: BandKind) -> Rect {
    if n == 0 {
        return rect;
    }
    let n = n.min(32);
    let high_x = matches!(kind, BandKind::Hl | BandKind::Hh);
    let high_y = matches!(kind, BandKind::Lh | BandKind::Hh);
    let f = |v: u32, high: bool| {
        let offset = if high { 1u64 << (n - 1) } else { 0 };
        ((u64::from(v) + (1u64 << n) - 1 - offset) >> n) as u32
    };
    Rect {
        x0: f(rect.x0, high_x),
        y0: f(rect.y0, high_y),
        x1: f(rect.x1, high_x),
        y1: f(rect.y1, high_y),
    }
}

/// Recintos a lo ancho o alto de un intervalo (B-16).
fn precinct_count(low: u32, high: u32, exponent: u32) -> usize {
    if high <= low {
        return 0;
    }
    (ceil_shift(high, exponent) - (low >> exponent)) as usize
}

impl Tile {
    fn resolution(
        &mut self,
        component: Rect,
        coded: &ComponentParams,
        (c, r): (usize, u32),
        left: &mut usize,
    ) -> Result<Resolution, Error> {
        let style = &coded.style;
        let levels = u32::from(style.levels);
        let rect = component.reduced(levels - r);
        let (ppx, ppy) = style.precincts.get(r as usize).copied().unwrap_or((15, 15));
        let precinct = (u32::from(ppx), u32::from(ppy));
        let across = precinct_count(rect.x0, rect.x1, precinct.0);
        let down = precinct_count(rect.y0, rect.y1, precinct.1);
        let kinds: &[BandKind] = if r == 0 {
            &[BandKind::Ll]
        } else {
            &[BandKind::Hl, BandKind::Lh, BandKind::Hh]
        };
        let n = if r == 0 { levels } else { levels - r + 1 };
        let bands: Vec<Band> = kinds
            .iter()
            .enumerate()
            .map(|(b, &kind)| Band {
                kind,
                rect: band_rect(component, n, kind),
                step: step_of(&coded.quant, levels, r, b),
            })
            .collect();
        let total = across.saturating_mul(down);
        self.precincts = self.precincts.saturating_add(total);
        if self.precincts > MAX_PRECINCTS {
            return Err(bad("demasiados recintos"));
        }
        charge(left, total.saturating_add(1))?;
        // En las sub-bandas, el recinto mide la mitad (B.6).
        let shrink = u32::from(r > 0);
        let cell = (
            precinct.0.saturating_sub(shrink),
            precinct.1.saturating_sub(shrink),
        );
        let block = (
            u32::from(style.block.0).min(cell.0),
            u32::from(style.block.1).min(cell.1),
        );
        let first = (rect.x0 >> precinct.0, rect.y0 >> precinct.1);
        let mut precincts = Vec::with_capacity(total);
        for p in 0..total {
            let at = (first.0 + (p % across) as u32, first.1 + (p / across) as u32);
            let groups = bands
                .iter()
                .enumerate()
                .map(|(b, band)| self.group(band.rect, (at, cell, block), (c, r as usize, b), left))
                .collect::<Result<_, _>>()?;
            precincts.push(groups);
        }
        Ok(Resolution {
            rect,
            precinct,
            across,
            bands,
            precincts,
        })
    }

    fn group(
        &mut self,
        band: Rect,
        (at, cell, block): ((u32, u32), (u32, u32), (u32, u32)),
        home: (usize, usize, usize),
        left: &mut usize,
    ) -> Result<Group, Error> {
        let clip = |i: u32, exponent: u32, low: u32, high: u32| {
            let edge = |i: u32| (u64::from(i) << exponent).clamp(u64::from(low), u64::from(high));
            (edge(i) as u32, edge(i + 1) as u32)
        };
        let (x0, x1) = clip(at.0, cell.0, band.x0, band.x1);
        let (y0, y1) = clip(at.1, cell.1, band.y0, band.y1);
        let span = |low: u32, high: u32, exponent: u32| {
            if high <= low {
                (0, 0)
            } else {
                (low >> exponent, ceil_shift(high, exponent))
            }
        };
        let (bx0, bx1) = span(x0, x1, block.0);
        let (by0, by1) = span(y0, y1, block.1);
        let empty = x1 <= x0 || y1 <= y0;
        let across = if empty { 0 } else { (bx1 - bx0) as usize };
        let down = if empty { 0 } else { (by1 - by0) as usize };
        let count = across * down;
        let first = self.blocks.len();
        if count > MAX_BLOCKS - first {
            return Err(bad("demasiados bloques"));
        }
        charge(left, count)?;
        for j in 0..count {
            let (i, k) = (bx0 + (j % across) as u32, by0 + (j / across) as u32);
            let (left, right) = clip(i, block.0, x0, x1);
            let (top, bottom) = clip(k, block.1, y0, y1);
            self.blocks.push(CodeBlock {
                rect: Rect {
                    x0: left,
                    y0: top,
                    x1: right,
                    y1: bottom,
                },
                home,
                length_bits: 3,
                ..CodeBlock::default()
            });
        }
        Ok(Group {
            first,
            across,
            count,
            inclusion: TagTree::new(across, down),
            zeros: TagTree::new(across, down),
        })
    }
}
