//! Celdas con figuras que no son rectángulos: polígonos y curvas.
//!
//! La celda sigue siendo una cuadrícula. Las casillas que un borde inclinado
//! atraviesa llevan sus trapecios exactos (una caja y, a los lados, hasta dos
//! rectas), con la capa visible según la regla de cada relleno. Salen de cortar
//! la celda en franjas horizontales en cada vértice y en cada cruce de bordes:
//! dentro de una franja los bordes no se cruzan y el área es exacta.

use super::model::{Cell, Slot};
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{FillRule, MatrixId, PathId, Scene, Segment};
use std::collections::HashMap;
use std::rc::Rc;

/// Error de aplanado, en píxeles: con 1/160 la cobertura yerra menos de 1/255.
const TOLERANCE: f64 = 1.0 / 160.0;
/// Tramos en que se aplana como mucho una Bézier.
const MAX_STEPS: f64 = 256.0;
/// Veces `MAX_STEPS` que puede pedir una curva antes de rechazarla.
const MAX_EXCESS: f64 = 3.0;
/// Bordes y capas de una celda, como mucho.
pub(super) const MAX_EDGES: usize = 4096;
pub(super) const MAX_LAYERS: usize = 256;
/// Trapecios de una celda, como mucho.
const MAX_TRAPEZOIDS: usize = 1 << 14;
/// Bytes que ocupan como mucho las formas de un modelo: las de la caché, con
/// sus claves, y la copia de cada celda.
const MODEL_BYTES: usize = 1 << 27;
/// Lo que pesa una celda aparte de sus casillas (tablas de sus ejes).
const CELL_BYTES: usize = 4096;
/// Casilla, con su pieza y su dueña.
const SLOT_BYTES: usize = 64;
/// Partes en que se divide cada eje donde hay bordes inclinados. Más fina
/// (32, 64) gasta más en tramos cortos y en casillas que mirar.
const SPLIT: usize = 16;
/// Lados rectos por eje que la cuadrícula sigue al pie de la letra.
const MAX_STRAIGHT: usize = 128;

/// Un borde no horizontal: cubre las alturas `[y0, y1]`.
#[derive(Clone, Copy)]
struct Edge {
    y0: f64,
    y1: f64,
    /// `x = at + slope * y`.
    at: f64,
    slope: f64,
    wind: i32,
    layer: u32,
}

impl Edge {
    #[inline(always)]
    fn x(&self, y: f64) -> f64 {
        self.at + self.slope * y
    }
}

/// Trozo de una casilla: la caja `rect` recortada por las rectas `x = at +
/// slope * y` de su izquierda y su derecha, si la cortan.
#[derive(Clone, Copy)]
pub(super) struct Trapezoid {
    pub rect: [f64; 4],
    pub left: Option<[f64; 2]>,
    pub right: Option<[f64; 2]>,
    pub slot: Slot,
}

impl Cell {
    /// Los trapecios de la casilla mixta `index`.
    pub(super) fn shapes(&self, index: u32) -> &[Trapezoid] {
        let (from, to) = self.ranges[index as usize];
        &self.trapezoids[from as usize..to as usize]
    }

    /// El contenido único de la caja `[x0, y0, x1, y1]`, que toca las casillas
    /// `ix0..=ix1` × `iy0..=iy1` de una celda con figuras, y hasta dónde llega.
    /// En una casilla mixta vale si la caja cabe en un solo trapecio.
    #[allow(clippy::type_complexity)]
    #[inline(never)]
    pub(super) fn slot_over(
        &self,
        (ix0, ix1): (usize, usize),
        (iy0, iy1): (usize, usize),
        [x0, y0, x1, y1]: [f64; 4],
        work: &mut u32,
    ) -> Option<(Slot, ([f64; 2], [f64; 2]))> {
        let nx = self.xs.len() - 1;
        let mut found = None;
        let mut mixed = false;
        for iy in iy0..=iy1 {
            for ix in ix0..=ix1 {
                let slot = match self.slots[iy * nx + ix] {
                    Slot::Mixed(k) => {
                        mixed = true;
                        let part = [
                            x0.max(self.xs[ix]),
                            y0.max(self.ys[iy]),
                            x1.min(self.xs[ix + 1]),
                            y1.min(self.ys[iy + 1]),
                        ];
                        let shapes = self.shapes(k);
                        let at = shapes.iter().position(|t| t.holds(part));
                        let looked = at.map_or(shapes.len(), |at| at + 1);
                        *work = work.saturating_sub(1 + (looked / 4) as u32);
                        shapes[at?].slot
                    }
                    slot => slot,
                };
                if *found.get_or_insert(slot) != slot {
                    return None;
                }
            }
        }
        // Junto a un borde inclinado el tramo no se alarga. Sin él, llega
        // hasta donde la pieza de casillas iguales.
        let room = if mixed {
            ([x0, y0], [x1, y1])
        } else {
            let piece = self.owner[iy0 * nx + ix0];
            if piece == self.owner[iy1 * nx + ix1] {
                let [a, b, c, d] = self.pieces[piece as usize].rect;
                ([a, b], [c, d])
            } else {
                let low = [self.xs[ix0], self.ys[iy0]];
                (low, [self.xs[ix1 + 1], self.ys[iy1 + 1]])
            }
        };
        Some((found?, room))
    }
}

#[cfg(test)]
#[path = "tests_layouts.rs"]
mod tests;

/// Una capa: sus contornos ya en coordenadas de la celda.
pub(super) struct Outline {
    pub contours: Vec<Vec<Point>>,
    pub rule: FillRule,
}

/// La forma de una celda, sin colores: en sus casillas y trapecios, el
/// contenido `Slot::Child(k)` es la capa `k`. Los niveles de un mosaico anidado
/// suelen repetir las figuras, así que se calcula una vez.
struct Layout {
    xs: Vec<f64>,
    ys: Vec<f64>,
    slots: Vec<Slot>,
    trapezoids: Vec<Trapezoid>,
    ranges: Vec<(u32, u32)>,
    /// Parte de la celda que se ve de cada capa.
    shares: Vec<f64>,
}

impl Layout {
    fn bytes(&self) -> usize {
        CELL_BYTES
            + self.slots.len() * SLOT_BYTES
            + std::mem::size_of_val(self.trapezoids.as_slice())
            + std::mem::size_of_val(self.ranges.as_slice())
    }
}

/// Resta `units` de `left`; si no llegan, lo agota.
fn spend(left: &mut usize, units: usize) -> Option<()> {
    let rest = left.checked_sub(units);
    *left = rest.unwrap_or(0);
    rest.map(drop)
}

/// Las formas ya calculadas y las operaciones que quedan para las demás.
pub(super) struct Layouts {
    seen: HashMap<Vec<u64>, Option<Rc<Layout>>>,
    work: usize,
    /// Bytes que quedan por repartir.
    room: usize,
}

impl Layouts {
    pub fn new(work: usize) -> Self {
        Self {
            seen: HashMap::new(),
            work,
            room: MODEL_BYTES,
        }
    }

    /// Si ya no queda para ninguna figura más.
    pub fn exhausted(&self) -> bool {
        self.work == 0 || self.room == 0
    }

    /// Compila las capas sobre la celda `bbox`. `paint` da el contenido de cada
    /// capa y `color`, el de cada contenido (el medio, si es un hijo). `None`
    /// si queda algún hueco sin pintar o no cabe en los topes.
    pub fn grid(
        &mut self,
        bbox: Rect,
        mut layers: Vec<Outline>,
        paint: &[Slot],
        color: impl Fn(Slot) -> [f32; 3],
    ) -> Option<Grid> {
        if self.exhausted() {
            return None;
        }
        let key = key(&bbox, &mut layers);
        let layout = match self.seen.get(&key) {
            Some(layout) => layout.clone(),
            None => {
                let layout = layout(bbox, &layers, &mut self.work).map(Rc::new);
                // Lo que no cabe no se guarda; el fallo también ocupa su clave.
                let bytes = layout.as_ref().map_or(0, |l| l.bytes());
                spend(&mut self.room, size_of_val(key.as_slice()) + bytes)?;
                self.seen.insert(key, layout.clone());
                layout
            }
        }?;
        spend(&mut self.room, layout.bytes())?;
        let painted = |slot: Slot| match slot {
            Slot::Child(layer) => paint[layer as usize],
            other => other,
        };
        let mut mean = [0.0; 3];
        for (share, &slot) in layout.shares.iter().zip(paint) {
            for (total, value) in mean.iter_mut().zip(color(slot)) {
                *total += share * f64::from(value);
            }
        }
        Some(Grid {
            xs: layout.xs.clone(),
            ys: layout.ys.clone(),
            slots: layout.slots.iter().map(|&s| painted(s)).collect(),
            trapezoids: layout
                .trapezoids
                .iter()
                .map(|t| Trapezoid {
                    slot: painted(t.slot),
                    ..*t
                })
                .collect(),
            ranges: layout.ranges.clone(),
            mean,
        })
    }
}

/// La geometría de una celda, igual se escriban en el orden que se escriban los
/// subtrazados de cada capa: para el número de vueltas es lo mismo.
fn key(bbox: &Rect, layers: &mut [Outline]) -> Vec<u64> {
    let mut out = vec![bbox.x0(), bbox.y0(), bbox.x1(), bbox.y1()]
        .into_iter()
        .map(f64::to_bits)
        .collect::<Vec<_>>();
    let bits = |p: &Point| [p.x.to_bits(), p.y.to_bits()];
    for layer in layers {
        layer
            .contours
            .sort_by(|a, b| a.iter().map(bits).cmp(b.iter().map(bits)));
        out.push(u64::from(layer.rule == FillRule::EvenOdd));
        out.push(layer.contours.len() as u64);
        for contour in &layer.contours {
            out.push(contour.len() as u64);
            out.extend(contour.iter().flat_map(bits));
        }
    }
    out
}

/// La cuadrícula de una celda con figuras.
pub(super) struct Grid {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    pub slots: Vec<Slot>,
    /// Trapecios de cada casilla mixta: `Slot::Mixed(k)` son los de `ranges[k]`.
    pub trapezoids: Vec<Trapezoid>,
    pub ranges: Vec<(u32, u32)>,
    /// Color medio exacto.
    pub mean: [f64; 3],
}

/// Contornos de un trazado en las coordenadas de la celda, con las curvas
/// aplanadas a `tolerance`.
pub(super) fn contours(
    scene: &Scene,
    path: PathId,
    to_node: MatrixId,
    tolerance: f64,
) -> Option<Vec<Vec<Point>>> {
    let matrix: &Matrix = scene.matrices.get(to_node.index())?;
    matrix.invert()?;
    let mut out: Vec<Vec<Point>> = Vec::new();
    let mut current: Vec<Point> = Vec::new();
    let mut total = 0;
    let mut start = None;
    for segment in scene.paths.get(path)?.segments() {
        if total > MAX_EDGES {
            return None;
        }
        match segment {
            Segment::Move(point) => {
                flush(&mut out, &mut current);
                let point = matrix.apply(point);
                start = Some(point);
                current.push(point);
            }
            Segment::Line(point) => {
                reopen(&mut current, start)?;
                current.push(matrix.apply(point));
                total += 1;
            }
            Segment::Cubic(one, two, end) => {
                reopen(&mut current, start)?;
                let from = *current.last()?;
                let control = [one, two, end].map(|p| matrix.apply(p));
                total += flatten(&mut current, from, control, tolerance)?;
            }
            Segment::Close => flush(&mut out, &mut current),
        }
    }
    flush(&mut out, &mut current);
    (total <= MAX_EDGES).then_some(out)
}

/// Tras un `h`, lo siguiente arranca en el comienzo del subtrazado cerrado.
fn reopen(current: &mut Vec<Point>, start: Option<Point>) -> Option<()> {
    if current.is_empty() {
        current.push(start?);
    }
    Some(())
}

fn flush(out: &mut Vec<Vec<Point>>, current: &mut Vec<Point>) {
    if current.len() > 2 {
        out.push(std::mem::take(current));
    }
    current.clear();
}

/// Aplana la Bézier que sale de `from`; los tramos salen de la cota de Wang.
fn flatten(
    out: &mut Vec<Point>,
    from: Point,
    [one, two, end]: [Point; 3],
    tolerance: f64,
) -> Option<usize> {
    let bend = |a: Point, b: Point, c: Point| (a.x - 2.0 * b.x + c.x).hypot(a.y - 2.0 * b.y + c.y);
    let worst = bend(from, one, two).max(bend(one, two, end));
    let steps = (0.75 * worst / tolerance).sqrt().ceil();
    // Recortar de más deja el borde lejos: con hasta `MAX_EXCESS` veces el
    // máximo, el error crece su cuadrado, a 9/160 de píxel como mucho.
    if !steps.is_finite() || steps > MAX_EXCESS * MAX_STEPS {
        return None;
    }
    let steps = steps.clamp(1.0, MAX_STEPS) as usize;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let u = 1.0 - t;
        let weights = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
        let points = [from, one, two, end];
        let mix = |f: fn(Point) -> f64| (0..4).map(|k| weights[k] * f(points[k])).sum();
        out.push(if i == steps {
            end
        } else {
            Point::new(mix(|p| p.x), mix(|p| p.y))
        });
    }
    Some(steps)
}

/// Error de aplanado en unidades de una celda de lado `side` que mide
/// `pixels` píxeles (infinito si no se sabe: 2048). El tamaño se redondea a la
/// potencia de dos de encima; una curva que así pida demasiados tramos se
/// rechaza.
pub(super) fn tolerance(side: f64, pixels: f64) -> f64 {
    let pixels = if pixels.is_finite() { pixels } else { 2048.0 };
    let pixels = pixels.clamp(8.0, 65536.0).log2().ceil().exp2();
    TOLERANCE * side / pixels
}

fn layout(bbox: Rect, layers: &[Outline], work: &mut usize) -> Option<Layout> {
    if layers.len() > MAX_LAYERS {
        return None;
    }
    let edges = edges(layers)?;
    let size = bbox.width().max(bbox.height());
    let eps = 1e-9 * size;
    let xs = cuts(layers, &bbox, 0);
    let ys = cuts(layers, &bbox, 1);
    let breaks = breaks(&edges, &bbox, &ys, eps, work)?;
    let nx = xs.len() - 1;
    let mut casillas: Vec<Vec<Trapezoid>> = vec![Vec::new(); nx * (ys.len() - 1)];
    let mut shares = vec![0.0; layers.len()];
    let area = bbox.width() * bbox.height();
    let mut sweep = Sweep {
        layers,
        winding: vec![0; layers.len()],
        active: Vec::new(),
        next: 0,
        eps,
    };
    // Trozos que caben: los de las casillas mixtas y uno por casilla lisa.
    let mut room = MAX_TRAPEZOIDS + casillas.len();
    let mut row = 0;
    for slab in breaks.windows(2) {
        let (low, high) = (slab[0], slab[1]);
        while row + 2 < ys.len() && ys[row + 1] <= low + eps {
            row += 1;
        }
        for span in sweep.spans(&edges, &bbox, (low, high), work)? {
            if let Slot::Child(layer) = span.slot {
                shares[layer as usize] += (high - low) * span.width / area;
            }
            let cells = &mut casillas[row * nx..(row + 1) * nx];
            scatter(&span, (low, high), &xs, cells, eps, (&mut *work, &mut room))?;
        }
    }
    let mut out = Layout {
        slots: Vec::with_capacity(casillas.len()),
        trapezoids: Vec::new(),
        ranges: Vec::new(),
        shares,
        xs,
        ys,
    };
    for (index, pieces) in casillas.into_iter().enumerate() {
        let (ix, iy) = (index % nx, index / nx);
        let whole = [out.xs[ix], out.ys[iy], out.xs[ix + 1], out.ys[iy + 1]];
        out.slots.push(match pieces.as_slice() {
            [only] if only.covers(whole, eps) => only.slot,
            _ => {
                let from = out.trapezoids.len() as u32;
                out.trapezoids.extend(pieces);
                if out.trapezoids.len() > MAX_TRAPEZOIDS {
                    return None;
                }
                out.ranges.push((from, out.trapezoids.len() as u32));
                Slot::Mixed(out.ranges.len() as u32 - 1)
            }
        });
    }
    Some(out)
}

impl Trapezoid {
    /// Si la caja `[x0, y0, x1, y1]` cae entera dentro.
    #[inline(always)]
    pub fn holds(&self, [x0, y0, x1, y1]: [f64; 4]) -> bool {
        let [a, b, c, d] = self.rect;
        let at = |[at, slope]: [f64; 2], y: f64| at + slope * y;
        x0 >= a
            && y0 >= b
            && x1 <= c
            && y1 <= d
            && self.left.is_none_or(|l| x0 >= at(l, y0) && x0 >= at(l, y1))
            && self
                .right
                .is_none_or(|r| x1 <= at(r, y0) && x1 <= at(r, y1))
    }

    /// Si la caja seguro que no lo toca.
    #[inline(always)]
    pub fn misses(&self, [x0, y0, x1, y1]: [f64; 4]) -> bool {
        let [a, b, c, d] = self.rect;
        let at = |[at, slope]: [f64; 2], y: f64| at + slope * y;
        x1 <= a
            || y1 <= b
            || x0 >= c
            || y0 >= d
            || self
                .left
                .is_some_and(|l| x1 <= at(l, y0.max(b)) && x1 <= at(l, y1.min(d)))
            || self
                .right
                .is_some_and(|r| x0 >= at(r, y0.max(b)) && x0 >= at(r, y1.min(d)))
    }

    fn covers(&self, whole: [f64; 4], eps: f64) -> bool {
        self.left.is_none()
            && self.right.is_none()
            && self
                .rect
                .iter()
                .zip(whole)
                .all(|(a, b)| (a - b).abs() <= eps)
    }
}

/// Los bordes de todas las capas, ordenados por donde empiezan.
fn edges(layers: &[Outline]) -> Option<Vec<Edge>> {
    let mut out = Vec::new();
    for (layer, outline) in layers.iter().enumerate() {
        for contour in &outline.contours {
            let mut from = *contour.last()?;
            for &to in contour {
                if !(to.x.is_finite() && to.y.is_finite()) {
                    return None;
                }
                if from.y != to.y {
                    let slope = (to.x - from.x) / (to.y - from.y);
                    out.push(Edge {
                        y0: from.y.min(to.y),
                        y1: from.y.max(to.y),
                        at: from.x - slope * from.y,
                        slope,
                        wind: if to.y > from.y { 1 } else { -1 },
                        layer: layer as u32,
                    });
                }
                from = to;
            }
        }
    }
    out.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    (out.len() <= MAX_EDGES && out.iter().all(|e| e.at.is_finite())).then_some(out)
}

/// Cortes de un eje (0 = x): los bordes de la celda, los lados rectos y, donde
/// hay bordes inclinados, una subdivisión pareja para que las casillas mixtas
/// sean pocas y con pocos trapecios.
fn cuts(layers: &[Outline], bbox: &Rect, axis: usize) -> Vec<f64> {
    let (lo, hi) = if axis == 0 {
        (bbox.x0(), bbox.x1())
    } else {
        (bbox.y0(), bbox.y1())
    };
    let mut straight = vec![lo, hi];
    let mut slanted = [false; SPLIT];
    for contour in layers.iter().flat_map(|layer| &layer.contours) {
        let Some(&last) = contour.last() else {
            continue;
        };
        let mut from = last;
        for &to in contour {
            let (a, b) = match axis {
                0 => (from.x, to.x),
                _ => (from.y, to.y),
            };
            if a == b && a > lo && a < hi {
                straight.push(a);
            } else if from.x != to.x && from.y != to.y {
                let at =
                    |v: f64| ((v - lo) / (hi - lo) * SPLIT as f64).clamp(0.0, SPLIT as f64 - 1.0);
                let (first, last) = (at(a.min(b)) as usize, at(a.max(b)) as usize);
                slanted[first..=last].fill(true);
            }
            from = to;
        }
    }
    straight.sort_by(f64::total_cmp);
    straight.dedup();
    // Demasiados lados rectos no caben: los sobrantes van por trapecios.
    if straight.len() > MAX_STRAIGHT {
        straight = vec![lo, hi];
        slanted = [true; SPLIT];
    }
    let near = 1e-9 * (hi - lo);
    let step = (hi - lo) / SPLIT as f64;
    for k in 1..SPLIT {
        let cut = lo + k as f64 * step;
        if (slanted[k] || slanted[k - 1]) && straight.iter().all(|&v| (v - cut).abs() > near) {
            straight.push(cut);
        }
    }
    straight.sort_by(f64::total_cmp);
    straight
}

/// Ordena las alturas y junta las que distan `eps` o menos.
fn merge(out: &mut Vec<f64>, eps: f64) {
    out.sort_by(f64::total_cmp);
    out.dedup_by(|b, a| *b - *a <= eps);
}

/// Alturas en que se corta la celda: cortes de la cuadrícula, extremos de
/// bordes, cruces entre bordes y cruces con los lados de la celda.
fn breaks(edges: &[Edge], bbox: &Rect, ys: &[f64], eps: f64, work: &mut usize) -> Option<Vec<f64>> {
    let (lo, hi) = (bbox.y0(), bbox.y1());
    let mut out = ys.to_vec();
    for (i, a) in edges.iter().enumerate() {
        out.extend([a.y0, a.y1].into_iter().filter(|&y| y > lo && y < hi));
        if a.slope != 0.0 {
            let sides = [bbox.x0(), bbox.x1()].map(|x| (x - a.at) / a.slope);
            out.extend(
                sides
                    .into_iter()
                    .filter(|&y| y > a.y0 && y < a.y1 && y > lo && y < hi),
            );
        }
        for b in edges[i + 1..].iter().take_while(|b| b.y0 < a.y1) {
            spend(work, 1)?;
            let (from, to) = (b.y0.max(lo), a.y1.min(b.y1).min(hi));
            let y = (b.at - a.at) / (a.slope - b.slope);
            if y > from + eps && y < to - eps {
                out.push(y);
            }
        }
        // Se junta lo repetido de tarde en tarde y se cuenta lo que queda.
        if out.len() > 8 * MAX_EDGES {
            merge(&mut out, eps);
            if out.len() > 4 * MAX_EDGES {
                return None;
            }
        }
    }
    merge(&mut out, eps);
    if out.len() > 4 * MAX_EDGES {
        return None;
    }
    // El borde de la celda se conserva exacto.
    *out.last_mut()? = hi;
    Some(out)
}

/// Tramo de una franja con una sola capa visible, entre dos rectas.
#[derive(Clone, Copy)]
struct Span {
    left: [f64; 2],
    right: [f64; 2],
    /// Ancho a media altura.
    width: f64,
    slot: Slot,
}

struct Sweep<'a> {
    layers: &'a [Outline],
    winding: Vec<i32>,
    active: Vec<Edge>,
    next: usize,
    eps: f64,
}

impl Sweep<'_> {
    /// Los tramos de la franja `[low, high]`, de izquierda a derecha.
    fn spans(
        &mut self,
        edges: &[Edge],
        bbox: &Rect,
        (low, high): (f64, f64),
        work: &mut usize,
    ) -> Option<Vec<Span>> {
        let middle = 0.5 * (low + high);
        while self.next < edges.len() && edges[self.next].y0 < middle {
            self.active.push(edges[self.next]);
            self.next += 1;
        }
        self.active.retain(|e| e.y1 > middle);
        self.active
            .sort_by(|a, b| a.x(middle).total_cmp(&b.x(middle)));
        spend(work, 1 + self.active.len() * (1 + self.layers.len() / 8))?;
        self.winding.fill(0);
        let mut out: Vec<Span> = Vec::new();
        let (mut from, mut line) = (bbox.x0(), [bbox.x0(), 0.0]);
        let end = Edge {
            y0: low,
            y1: high,
            at: bbox.x1(),
            slope: 0.0,
            wind: 0,
            layer: 0,
        };
        for edge in self.active.iter().chain(std::iter::once(&end)) {
            let x = edge.x(middle).clamp(bbox.x0(), bbox.x1());
            let right = if edge.x(middle) > bbox.x1() {
                [bbox.x1(), 0.0]
            } else if edge.x(middle) < bbox.x0() {
                [bbox.x0(), 0.0]
            } else {
                [edge.at, edge.slope]
            };
            if x - from > self.eps {
                let slot = self.top()?;
                match out.last_mut() {
                    Some(last) if last.slot == slot => {
                        last.right = right;
                        last.width += x - from;
                    }
                    _ => out.push(Span {
                        left: line,
                        right,
                        width: x - from,
                        slot,
                    }),
                }
            }
            (from, line) = (x, right);
            self.winding[edge.layer as usize] += edge.wind;
        }
        Some(out)
    }

    /// La capa de más arriba que cubre el punto actual.
    fn top(&self) -> Option<Slot> {
        self.layers
            .iter()
            .zip(&self.winding)
            .enumerate()
            .rev()
            .find(|(_, (layer, winding))| match layer.rule {
                FillRule::NonZero => **winding != 0,
                FillRule::EvenOdd => **winding % 2 != 0,
            })
            .map(|(layer, _)| Slot::Child(layer as u32))
    }
}

/// Reparte un tramo entre las casillas de su fila.
fn scatter(
    span: &Span,
    (low, high): (f64, f64),
    xs: &[f64],
    row: &mut [Vec<Trapezoid>],
    eps: f64,
    (work, room): (&mut usize, &mut usize),
) -> Option<()> {
    let ends = |[at, slope]: [f64; 2]| {
        let (a, b) = (at + slope * low, at + slope * high);
        (a.min(b), a.max(b))
    };
    let (left, right) = (ends(span.left), ends(span.right));
    let first = xs.partition_point(|&x| x <= left.0 + eps).saturating_sub(1);
    for (ix, pieces) in row.iter_mut().enumerate().skip(first) {
        let (x0, x1) = (xs[ix], xs[ix + 1]);
        if x0 >= right.1 - eps {
            break;
        }
        spend(work, 1)?;
        let rect = [x0.max(left.0), low, x1.min(right.1), high];
        if rect[2] - rect[0] <= eps {
            continue;
        }
        let piece = Trapezoid {
            rect,
            left: (left.1 > rect[0] + eps).then_some(span.left),
            right: (right.0 < rect[2] - eps).then_some(span.right),
            slot: span.slot,
        };
        // Junta con el de la franja de abajo si es la misma figura.
        let same = |p: &Trapezoid| {
            p.slot == piece.slot
                && p.left == piece.left
                && p.right == piece.right
                && p.rect[0] == rect[0]
                && p.rect[2] == rect[2]
                && (p.rect[3] - low).abs() <= eps
        };
        match pieces.iter_mut().rev().take(8).find(|p| same(p)) {
            Some(below) => below.rect[3] = high,
            None => {
                *room = room.checked_sub(1)?;
                pieces.push(piece);
            }
        }
    }
    Some(())
}
