//! Recortes de cualquier forma mientras la banda tiene un solo color.
//!
//! `Simple` admite polígonos mientras cada subfila siga siendo un intervalo.
//! En cuanto una se parte, `Multi` lleva la lista plana de tramos vivos. Lo que
//! sale de un recorte ya no vuelve y toma su color en ese momento.

use super::{Pixels, Rgb, Simple};
use crate::render::fast::shrink::polygon::{
    Cut, Edge, LiveBox, MAX_WORK, Marks, Polygon, Relation,
};
use crate::render::fast::shrink::shape::Shape;

/// Memoria de trabajo de los recortes poligonales de una banda.
#[derive(Default)]
pub(super) struct Scratch {
    near: Vec<Edge>,
    turns: Vec<(f32, i32)>,
    marks: Marks,
    pieces: Vec<(f32, f32)>,
}

impl Scratch {
    pub(super) fn relate(&mut self, polygon: &Polygon, edges: &[Edge], live: &LiveBox) -> Relation {
        polygon.relate(edges, live, &mut self.near, &mut self.turns)
    }
}

impl Simple {
    /// Caja de lo vivo. No vale con la banda vacía.
    pub(super) fn live(&self, ys: &[f32]) -> LiveBox {
        LiveBox {
            left: self.left,
            right: self.right,
            top: ys[self.first],
            bottom: ys[self.end - 1],
        }
    }

    /// Recorta con un polígono; falso si hay que ir por filas, porque alguna
    /// subfila quedaría partida o el cruce sale caro. Entonces no ha cambiado
    /// nada.
    pub(super) fn polygon_clip(
        &mut self,
        polygon: &Polygon,
        edges: &[Edge],
        ys: &[f32],
        work: &mut Scratch,
        pixels: &mut Pixels,
    ) -> bool {
        let range = self.first..self.end;
        match work.relate(polygon, edges, &self.live(ys)) {
            Relation::Covers => return true,
            Relation::Misses => {
                self.next_lo[range.clone()].copy_from_slice(&self.lo[range.clone()]);
                self.next_hi[range.clone()].copy_from_slice(&self.lo[range]);
            }
            Relation::Crosses => {
                if work.near.len() * range.len() > MAX_WORK {
                    return false;
                }
                let (lo, hi) = (&self.lo[range.clone()], &self.hi[range.clone()]);
                work.marks.scan(&work.near, &ys[range.clone()], lo, hi);
                if work.marks.untouched(lo, hi, polygon.rule) {
                    return true;
                }
                for (k, i) in range.enumerate() {
                    let cut = work.marks.cut(
                        k,
                        (self.lo[i], self.hi[i]),
                        ys[i],
                        &work.near,
                        polygon.rule,
                        &mut work.pieces,
                    );
                    let Cut::One(a, b) = cut else {
                        return false;
                    };
                    (self.next_lo[i], self.next_hi[i]) = (a, b);
                }
            }
        }
        self.commit(pixels);
        true
    }
}

/// Tramos vivos, no vacíos y en orden de subfila y de `x`.
#[derive(Default)]
struct Segments {
    ys: Vec<f32>,
    row: Vec<u32>,
    lo: Vec<f32>,
    hi: Vec<f32>,
}

impl Segments {
    fn clear(&mut self) {
        self.ys.clear();
        self.row.clear();
        self.lo.clear();
        self.hi.clear();
    }

    fn push(&mut self, y: f32, row: u32, lo: f32, hi: f32) {
        self.ys.push(y);
        self.row.push(row);
        self.lo.push(lo);
        self.hi.push(hi);
    }
}

pub(super) struct Multi {
    live: Segments,
    next: Segments,
    pub(super) color: Rgb,
    left: f32,
    right: f32,
}

impl Multi {
    pub(super) fn from_simple(simple: &Simple, ys: &[f32]) -> Self {
        let mut live = Segments::default();
        for i in simple.first..simple.end {
            let (lo, hi) = (simple.lo[i], simple.hi[i]);
            if lo < hi {
                live.push(ys[i], i as u32, lo, hi);
            }
        }
        Self {
            live,
            next: Segments::default(),
            color: simple.color,
            left: simple.left,
            right: simple.right,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.live.ys.len()
    }

    /// Los tramos vivos: subfila y extremos.
    pub(super) fn segments(&self) -> impl Iterator<Item = (usize, f32, f32)> {
        let live = &self.live;
        let ends = live.lo.iter().zip(&live.hi);
        live.row
            .iter()
            .zip(ends)
            .map(|(&row, (&lo, &hi))| (row as usize, lo, hi))
    }

    pub(super) fn live(&self) -> Option<LiveBox> {
        Some(LiveBox {
            left: self.left,
            right: self.right,
            top: *self.live.ys.first()?,
            bottom: *self.live.ys.last()?,
        })
    }

    /// Recorta; falso si la figura hay que dibujarla por filas.
    pub(super) fn clip(
        &mut self,
        shape: &Shape,
        edges: &[Edge],
        work: &mut Scratch,
        pixels: &mut Pixels,
    ) -> bool {
        let Some(live) = self.live() else {
            return true;
        };
        match *shape {
            Shape::Empty => self.rebuild(pixels, |_, _, _| (0.0, 0.0)),
            Shape::Rect { x0, y0, x1, y1 } => self.rebuild(pixels, |_, y, (lo, hi)| {
                if y >= y0 && y < y1 {
                    (lo.max(x0), hi.min(x1))
                } else {
                    (lo, lo)
                }
            }),
            Shape::Circle { cx, cy, r } => {
                let (cx, r2, cy) = (cx as f32, (r * r) as f32, cy as f32);
                self.rebuild(pixels, |_, y, (lo, hi)| {
                    let square = r2 - (y - cy) * (y - cy);
                    let half = square.max(0.0).sqrt();
                    if square > 0.0 {
                        (lo.max(cx - half), hi.min(cx + half))
                    } else {
                        (lo, lo)
                    }
                });
            }
            Shape::Polygon(polygon) => match work.relate(&polygon, edges, &live) {
                Relation::Covers => {}
                Relation::Misses => self.rebuild(pixels, |_, _, _| (0.0, 0.0)),
                Relation::Crosses if work.near.len().saturating_mul(self.len()) > MAX_WORK => {
                    return false;
                }
                Relation::Crosses => self.cross(&polygon, work, pixels),
            },
            Shape::Path { .. } => return false,
        }
        true
    }

    /// Sustituye cada tramo por el que devuelve `keep`, contenido en él.
    fn rebuild(
        &mut self,
        pixels: &mut Pixels,
        mut keep: impl FnMut(usize, f32, (f32, f32)) -> (f32, f32),
    ) {
        self.begin();
        for i in 0..self.len() {
            let ends = (self.live.lo[i], self.live.hi[i]);
            let kept = keep(i, self.live.ys[i], ends);
            self.replace(i, &[kept], pixels);
        }
        std::mem::swap(&mut self.live, &mut self.next);
    }

    /// Recorta con los intervalos ya calculados de cada subfila, en una sola
    /// pasada por los de ambos.
    pub(super) fn clip_rows(
        &mut self,
        rows: &[Vec<(f32, f32)>],
        work: &mut Scratch,
        pixels: &mut Pixels,
    ) {
        self.begin();
        let (mut row, mut next) = (usize::MAX, 0);
        for i in 0..self.len() {
            if row != self.live.row[i] as usize {
                (row, next) = (self.live.row[i] as usize, 0);
            }
            let (lo, hi) = (self.live.lo[i], self.live.hi[i]);
            let spans = &rows[row];
            while spans.get(next).is_some_and(|s| s.1 <= lo) {
                next += 1;
            }
            let inside = spans[next..].iter().take_while(|s| s.0 < hi);
            work.pieces.clear();
            work.pieces
                .extend(inside.map(|s| (s.0.max(lo), s.1.min(hi))));
            self.replace(i, &work.pieces, pixels);
        }
        std::mem::swap(&mut self.live, &mut self.next);
    }

    fn cross(&mut self, polygon: &Polygon, work: &mut Scratch, pixels: &mut Pixels) {
        let Scratch {
            near,
            marks,
            pieces,
            ..
        } = work;
        marks.scan(near, &self.live.ys, &self.live.lo, &self.live.hi);
        if marks.untouched(&self.live.lo, &self.live.hi, polygon.rule) {
            return;
        }
        self.begin();
        for i in 0..self.len() {
            let ends = (self.live.lo[i], self.live.hi[i]);
            match marks.cut(i, ends, self.live.ys[i], near, polygon.rule, pieces) {
                Cut::One(a, b) => self.replace(i, &[(a, b)], pixels),
                Cut::Many => self.replace(i, pieces, pixels),
            }
        }
        std::mem::swap(&mut self.live, &mut self.next);
    }

    fn begin(&mut self) {
        self.next.clear();
        (self.left, self.right) = (f32::MAX, f32::MIN);
    }

    /// El tramo `i` se queda en `pieces`; el resto toma su color.
    fn replace(&mut self, i: usize, pieces: &[(f32, f32)], pixels: &mut Pixels) {
        let (y, row) = (self.live.ys[i], self.live.row[i]);
        let (mut from, hi) = (self.live.lo[i], self.live.hi[i]);
        for &(a, b) in pieces.iter().filter(|p| p.0 < p.1) {
            if a > from {
                pixels.add(row as usize, from, a, self.color);
            }
            self.next.push(y, row, a, b);
            self.left = self.left.min(a);
            self.right = self.right.max(b);
            from = b;
        }
        if hi > from {
            pixels.add(row as usize, from, hi, self.color);
        }
    }
}
