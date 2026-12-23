//! Figuras de cualquier forma como lista de lados en píxeles de la página.
//!
//! Se aplanan una sola vez. Cada banda mira primero si algún lado toca lo que
//! sigue vivo: si ninguno lo hace, la figura lo contiene entero o no lo toca.

use super::shape::inside;
use crate::geom::{Matrix, Point};
use crate::render::fast::flatten::{self, Line, Region};
use crate::scene::{FillRule, PathBuilder, PathData, PathRef, Segment};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Lados guardados como mucho por página (unos 80 MB). Si no caben todos, no
/// se guarda ninguno y cada figura se aplana en cada banda.
pub(super) const MAX_EDGES: usize = 1 << 22;
/// Lados por tramos vivos a partir de los que el cruce, que es su producto,
/// sale más caro que ordenar los cortes de cada subfila.
pub(super) const MAX_WORK: usize = 1 << 18;
/// Separación máxima de un control respecto a la cuerda, en unidades del
/// trazado al cuadrado y relativa a su longitud, para tomar la curva por recta.
const STRAIGHT: f64 = 1.0e-18;

/// Un lado no horizontal: cubre `[y0, y1)` y en `y0` está en `x0`.
#[derive(Debug, Clone, Copy)]
pub(super) struct Edge {
    pub y0: f32,
    pub y1: f32,
    pub x0: f32,
    pub slope: f32,
    pub dir: i32,
}

/// Los lados de una figura, su regla de relleno y su caja.
#[derive(Debug, Clone, Copy)]
pub(super) struct Polygon {
    pub start: u32,
    pub len: u32,
    pub rule: FillRule,
    pub bbox: [f32; 4],
}

/// Caja de lo vivo: `[left, right]` a lo ancho y las alturas de la primera y
/// la última subfila.
#[derive(Debug, Clone, Copy)]
pub(super) struct LiveBox {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

/// Lo que se sabe de una figura respecto a la caja viva.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Relation {
    Covers,
    Misses,
    Crosses,
}

impl Edge {
    #[inline]
    pub fn at(&self, y: f32) -> f32 {
        self.x0 + (y - self.y0) * self.slope
    }
}

/// Indica si el control `c` cae sobre la cuerda de `a` a `b`.
fn on_chord(a: Point, b: Point, c: Point) -> bool {
    let (d, e) = (b - a, c - a);
    // Una curva que acaba donde empieza solo es recta si no se mueve.
    if d.x == 0.0 && d.y == 0.0 {
        return e.x == 0.0 && e.y == 0.0;
    }
    let length = d.x * d.x + d.y * d.y;
    let cross = d.x * e.y - d.y * e.x;
    let along = d.x * e.x + d.y * e.y;
    cross * cross <= STRAIGHT * length * length && along >= 0.0 && along <= length
}

/// El trazado con las curvas que son rectas escritas como rectas: aplanarlas
/// daría decenas de tramos en línea.
fn straighten(data: PathRef<'_>) -> PathData {
    let mut builder = PathBuilder::new();
    let (mut current, mut start) = (None, None);
    for segment in data.segments() {
        match segment {
            Segment::Move(p) => {
                builder.move_to(p);
                (current, start) = (Some(p), Some(p));
            }
            Segment::Line(p) => {
                builder.line_to(p);
                current = Some(p);
            }
            Segment::Cubic(c1, c2, p) => {
                match current {
                    Some(a) if on_chord(a, p, c1) && on_chord(a, p, c2) => builder.line_to(p),
                    _ => builder.cubic_to(c1, c2, p),
                };
                current = Some(p);
            }
            Segment::Close => {
                builder.close();
                current = start;
            }
        }
    }
    builder.finish()
}

/// Añade a `edges` los lados del trazado recortados a la página. `None` si la
/// página entera, cuyos lados cuenta `used`, pasa del tope.
pub(super) fn build(
    data: PathRef<'_>,
    to_device: &Matrix,
    page: &Region,
    rule: FillRule,
    lines: &mut Vec<Line>,
    edges: &mut Vec<Edge>,
    used: &AtomicUsize,
) -> Option<Polygon> {
    if used.load(Ordering::Relaxed) > MAX_EDGES {
        return None;
    }
    flatten::flatten(straighten(data).path_ref(), to_device, page, lines);
    let count = lines.iter().filter(|l| l.y0 != l.y1).count();
    if used.fetch_add(count, Ordering::Relaxed) + count > MAX_EDGES {
        return None;
    }
    let start = edges.len();
    for line in lines.iter().filter(|l| l.y0 != l.y1) {
        let (top, bottom, dir) = if line.y1 > line.y0 {
            ((line.x0, line.y0), (line.x1, line.y1), 1)
        } else {
            ((line.x1, line.y1), (line.x0, line.y0), -1)
        };
        edges.push(Edge {
            y0: top.1,
            y1: bottom.1,
            x0: top.0,
            slope: (bottom.0 - top.0) / (bottom.1 - top.1),
            dir,
        });
    }
    Some(Polygon {
        start: u32::try_from(start).ok()?,
        len: u32::try_from(edges.len() - start).ok()?,
        rule,
        bbox: bounds(data, to_device),
    })
}

/// Caja de los puntos del trazado, que contiene a la de la figura. No vale la
/// de los lados: los que caen a la derecha de la página no se guardan.
fn bounds(data: PathRef<'_>, to_device: &Matrix) -> [f32; 4] {
    let mut bbox = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut add = |p: Point| {
        let q = to_device.apply(p);
        bbox[0] = bbox[0].min(q.x as f32);
        bbox[1] = bbox[1].min(q.y as f32);
        bbox[2] = bbox[2].max(q.x as f32);
        bbox[3] = bbox[3].max(q.y as f32);
    };
    for segment in data.segments() {
        match segment {
            Segment::Move(p) | Segment::Line(p) => add(p),
            Segment::Cubic(c1, c2, p) => {
                add(c1);
                add(c2);
                add(p);
            }
            Segment::Close => {}
        }
    }
    bbox
}

impl Polygon {
    pub fn edges<'a>(&self, all: &'a [Edge]) -> &'a [Edge] {
        &all[self.start as usize..][..self.len as usize]
    }

    /// Relación con lo vivo. `near` recibe los lados que pueden contar: los
    /// que alcanzan sus alturas y no quedan enteros a su derecha.
    ///
    /// Si ningún lado entra en la caja, las vueltas solo pueden cambiar de una
    /// altura a otra por los que quedan a la izquierda: `turns` recoge dónde
    /// empiezan y acaban, y en cada altura se tienen que compensar.
    pub fn relate(
        &self,
        all: &[Edge],
        live: &LiveBox,
        near: &mut Vec<Edge>,
        turns: &mut Vec<(f32, i32)>,
    ) -> Relation {
        near.clear();
        turns.clear();
        let [x0, y0, x1, y1] = self.bbox;
        if x0 >= live.right || x1 <= live.left || y0 > live.bottom || y1 <= live.top {
            return Relation::Misses;
        }
        let mut touched = false;
        let mut winding = 0;
        for edge in self.edges(all) {
            if edge.y1 <= live.top || edge.y0 > live.bottom {
                continue;
            }
            let a = edge.at(edge.y0.max(live.top));
            let b = edge.at(edge.y1.min(live.bottom));
            if a.min(b) >= live.right {
                continue;
            }
            near.push(*edge);
            if a.max(b) >= live.left {
                touched = true;
                continue;
            }
            if edge.y0 <= live.top {
                winding += edge.dir;
            } else {
                turns.push((edge.y0, edge.dir));
            }
            if edge.y1 <= live.bottom {
                turns.push((edge.y1, -edge.dir));
            }
        }
        match (touched || !balanced(turns), inside(winding, self.rule)) {
            (true, _) => Relation::Crosses,
            (false, true) => Relation::Covers,
            (false, false) => Relation::Misses,
        }
    }
}

/// Indica si en cada altura los lados que empiezan y acaban se compensan.
fn balanced(turns: &mut [(f32, i32)]) -> bool {
    turns.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    turns
        .chunk_by(|a, b| a.0 == b.0)
        .all(|level| level.iter().map(|t| t.1).sum::<i32>() == 0)
}

/// Lo que los lados hacen en cada tramo vivo.
#[derive(Default)]
pub(super) struct Marks {
    /// Vueltas acumuladas a la izquierda del tramo.
    winding: Vec<i32>,
    /// Lados que lo cortan por dentro, y el último de ellos.
    cuts: Vec<i32>,
    at: Vec<f32>,
    dir: Vec<i32>,
    crossings: Vec<(f32, i32)>,
}

/// Cómo queda un tramo.
pub(super) enum Cut {
    /// Un solo trozo, vacío si `lo >= hi`.
    One(f32, f32),
    /// Varios trozos, que están en `pieces`.
    Many,
}

impl Marks {
    /// Cruza cada lado con los tramos `[lo, hi]` de alturas `ys`, que van en
    /// orden: cada lado solo recorre los de sus alturas, así que muchos lados
    /// cortos no cuestan por cada tramo. El bucle no tiene saltos y va en
    /// vectores.
    pub fn scan(&mut self, edges: &[Edge], ys: &[f32], lo: &[f32], hi: &[f32]) {
        let n = ys.len();
        for values in [&mut self.winding, &mut self.cuts, &mut self.dir] {
            values.clear();
            values.resize(n, 0);
        }
        self.at.clear();
        self.at.resize(n, 0.0);
        let (lo, hi) = (&lo[..n], &hi[..n]);
        for edge in edges {
            let first = ys.partition_point(|&y| y < edge.y0);
            let end = first + ys[first..].partition_point(|&y| y < edge.y1);
            let ys = &ys[first..end];
            let (lo, hi) = (&lo[first..end], &hi[first..end]);
            let winding = &mut self.winding[first..end];
            let cuts = &mut self.cuts[first..end];
            let at = &mut self.at[first..end];
            let dir = &mut self.dir[first..end];
            for i in 0..ys.len() {
                let x = edge.x0 + (ys[i] - edge.y0) * edge.slope;
                let before = x <= lo[i];
                let within = (x > lo[i]) & (x < hi[i]);
                winding[i] += if before { edge.dir } else { 0 };
                cuts[i] += i32::from(within);
                at[i] = if within { x } else { at[i] };
                dir[i] = if within { edge.dir } else { dir[i] };
            }
        }
    }

    /// Indica si ningún tramo vivo cambia: ningún lado lo corta y está dentro.
    pub fn untouched(&self, lo: &[f32], hi: &[f32], rule: FillRule) -> bool {
        let marks = self.winding.iter().zip(&self.cuts);
        let ends = lo.iter().zip(hi);
        marks
            .zip(ends)
            .all(|((&winding, &cuts), (&lo, &hi))| lo >= hi || (cuts == 0 && inside(winding, rule)))
    }

    /// Resultado del tramo `i`, que iba de `lo` a `hi` a la altura `y`.
    #[inline]
    pub fn cut(
        &mut self,
        i: usize,
        (lo, hi): (f32, f32),
        y: f32,
        edges: &[Edge],
        rule: FillRule,
        pieces: &mut Vec<(f32, f32)>,
    ) -> Cut {
        let before = inside(self.winding[i], rule);
        match self.cuts[i] {
            0 if before => Cut::One(lo, hi),
            0 => Cut::One(lo, lo),
            1 => match (before, inside(self.winding[i] + self.dir[i], rule)) {
                (true, true) => Cut::One(lo, hi),
                (true, false) => Cut::One(lo, self.at[i]),
                (false, true) => Cut::One(self.at[i], hi),
                (false, false) => Cut::One(lo, lo),
            },
            _ => self.split(i, (lo, hi), y, edges, rule, pieces),
        }
    }

    /// Caso de varios cortes: se ordenan y se recorren.
    fn split(
        &mut self,
        i: usize,
        (lo, hi): (f32, f32),
        y: f32,
        edges: &[Edge],
        rule: FillRule,
        pieces: &mut Vec<(f32, f32)>,
    ) -> Cut {
        self.crossings.clear();
        for edge in edges.iter().filter(|e| y >= e.y0 && y < e.y1) {
            let x = edge.at(y);
            if x > lo && x < hi {
                self.crossings.push((x, edge.dir));
            }
        }
        self.crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        pieces.clear();
        let mut winding = self.winding[i];
        let mut from = lo;
        for &(x, dir) in &self.crossings {
            let before = inside(winding, rule);
            winding += dir;
            match (before, inside(winding, rule)) {
                (false, true) => from = x,
                (true, false) if x > from => pieces.push((from, x)),
                _ => {}
            }
        }
        if inside(winding, rule) && hi > from {
            pieces.push((from, hi));
        }
        match pieces[..] {
            [] => Cut::One(lo, lo),
            [(a, b)] => Cut::One(a, b),
            _ => Cut::Many,
        }
    }
}
