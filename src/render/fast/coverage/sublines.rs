//! Filas densas de un trazo por sublíneas.
//!
//! El contorno de un trazo se cruza consigo mismo en cada unión y en cada
//! guion corto: cortar la fila en cada cruce cuesta millones de instrucciones.
//! Aquí la fila se muestrea en `SUBLINES` líneas horizontales y en cada una la
//! cobertura en `x` es exacta. El error máximo está en los bordes casi
//! horizontales y es de media sublínea, 4 niveles de 255.

use super::{Coverage, RowEdge, open};
use crate::geom::{Matrix, Point};
use crate::scene::{FillRule, PathRef, Segment};

const SUBLINES: usize = 32;
/// Desplazamientos por arista que se toleran al ordenar por inserción.
const SHIFTS: usize = 8;
/// Segmentos de un trazado corto como mucho.
const SHORT_PATH: usize = 16;
/// Lado de la caja de un trazado pequeño como mucho, en píxeles.
const SMALL_SIDE: f64 = 384.0;

/// El muestreo compensa en los trazos cortos y pequeños: son los de miles de
/// guiones y curvas sueltos. Uno largo o que cruza la página conserva el
/// cálculo exacto. No depende de la franja, así que tampoco de los hilos.
pub(super) fn applies(path: PathRef<'_>, to_device: &Matrix) -> bool {
    if path.segments().nth(SHORT_PATH).is_some() {
        return false;
    }
    let mut low = Point::new(f64::INFINITY, f64::INFINITY);
    let mut high = Point::new(f64::NEG_INFINITY, f64::NEG_INFINITY);
    let mut add = |p: Point| {
        let p = to_device.apply_vector(p);
        low = Point::new(low.x.min(p.x), low.y.min(p.y));
        high = Point::new(high.x.max(p.x), high.y.max(p.y));
    };
    for segment in path.segments() {
        match segment {
            Segment::Move(p) | Segment::Line(p) => add(p),
            Segment::Cubic(a, b, p) => [a, b, p].into_iter().for_each(&mut add),
            Segment::Close => {}
        }
    }
    high.x - low.x <= SMALL_SIDE && high.y - low.y <= SMALL_SIDE
}

/// Memoria reutilizable entre filas.
#[derive(Default)]
pub(super) struct Sublines {
    /// `x` de cada arista en la sublínea actual y su índice, ordenado.
    order: Vec<(f64, u32)>,
    /// Cobertura parcial de cada columna.
    area: Vec<f64>,
    /// Cambio de la cobertura llena al entrar en cada columna.
    step: Vec<f64>,
    events: Vec<(f64, i32)>,
}

impl Sublines {
    /// Emite la fila `y` con la cobertura de `edges`, recortada a `width`.
    pub(super) fn row(
        &mut self,
        edges: &[RowEdge],
        y: u32,
        rule: FillRule,
        width: usize,
        out: &mut Coverage,
    ) {
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        for e in edges {
            low = low.min(e.xmin);
            high = high.max(e.xmax);
        }
        let first = low.floor().clamp(0.0, width as f64) as usize;
        let spans = edges.iter().map(|e| (e.ya, e.yb, e.dir));
        let last = if open::right_open(&mut self.events, spans) {
            width
        } else {
            high.ceil().clamp(0.0, width as f64) as usize
        };
        if last <= first {
            return;
        }
        let ncols = last - first;
        self.area.clear();
        self.area.resize(ncols + 1, 0.0);
        self.step.clear();
        self.step.resize(ncols + 1, 0.0);
        self.order.clear();
        self.order.extend((0..edges.len() as u32).map(|i| (0.0, i)));
        for k in 0..SUBLINES {
            self.sort_at(edges, (k as f64 + 0.5) / SUBLINES as f64, k == 0);
            self.walk(
                edges,
                (k as f64 + 0.5) / SUBLINES as f64,
                rule,
                first,
                ncols,
            );
        }
        let mut running = 0.0;
        let scale = 1.0 / SUBLINES as f64;
        for c in 0..ncols {
            running += self.step[c];
            self.area[c] = (self.area[c] + running) * scale;
        }
        out.push_dense_row(y, first as u32, &self.area[..ncols]);
    }

    /// Ordena por `x` en la altura `ys`. De una sublínea a la siguiente el
    /// orden casi no cambia y la inserción es lineal; la primera vez, o si los
    /// desplazamientos pasan de `SHIFTS` por arista, ordena entero.
    fn sort_at(&mut self, edges: &[RowEdge], ys: f64, first: bool) {
        for slot in &mut self.order {
            let e = &edges[slot.1 as usize];
            // `max` y `min` y no `clamp`: con un NaN no hay pánico.
            slot.0 = (e.xa + (ys - e.ya) * e.slope).max(e.xmin).min(e.xmax);
        }
        if !first && self.insert(self.order.len() * SHIFTS) {
            return;
        }
        self.order.sort_by(|a, b| a.0.total_cmp(&b.0));
    }

    /// Ordena por inserción; falso si haría más de `budget` desplazamientos.
    fn insert(&mut self, mut budget: usize) -> bool {
        for i in 1..self.order.len() {
            let v = self.order[i];
            let mut j = i;
            while j > 0 && self.order[j - 1].0 > v.0 {
                self.order[j] = self.order[j - 1];
                j -= 1;
            }
            self.order[j] = v;
            let Some(left) = budget.checked_sub(i - j) else {
                return false;
            };
            budget = left;
        }
        true
    }

    /// Suma los intervalos interiores de la sublínea `ys`.
    fn walk(&mut self, edges: &[RowEdge], ys: f64, rule: FillRule, first: usize, ncols: usize) {
        let inside = |winding: i32| match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => winding & 1 != 0,
        };
        let mut winding = 0;
        let mut start = 0.0;
        for k in 0..self.order.len() {
            let (x, i) = self.order[k];
            let e = &edges[i as usize];
            if ys < e.ya || ys >= e.yb {
                continue;
            }
            let was = inside(winding);
            winding += e.dir;
            if !was && inside(winding) {
                start = x;
            } else if was && !inside(winding) {
                self.add(start - first as f64, x - first as f64, ncols);
            }
        }
        if inside(winding) {
            self.add(start - first as f64, ncols as f64, ncols);
        }
    }

    fn add(&mut self, a: f64, b: f64, ncols: usize) {
        let a = a.max(0.0).min(ncols as f64);
        let b = b.max(0.0).min(ncols as f64);
        if b <= a {
            return;
        }
        let (ia, ib) = (a as usize, b as usize);
        if ia == ib {
            self.area[ia] += b - a;
            return;
        }
        self.area[ia] += (ia + 1) as f64 - a;
        self.step[ia + 1] += 1.0;
        self.step[ib] -= 1.0;
        self.area[ib] += b - ib as f64;
    }
}
