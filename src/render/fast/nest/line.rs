//! Media exacta de un mosaico anidado a lo largo de un segmento.
//!
//! El segmento se recorre casilla a casilla: cada tramo pesa su longitud, sin
//! muestrear. Los tramos sobre un hijo bajan a él mientras el píxel no pase del
//! umbral; al pasar, pesan el color medio.

use super::model::{Cell, STOP_AREA, Slot};

/// Lado de huella, en celdas, a partir del cual se usa el color medio: acota
/// las casillas que cruza una línea y las líneas de un píxel.
const MAX_SIDE: f64 = 64.0;
/// Celdas de distancia al origen a partir de las cuales las coordenadas ya no
/// distinguen una baldosa de la siguiente y el recorrido no avanzaría.
const MAX_TILES: f64 = 1e12;

/// Si desde `from` se puede recorrer el lado `side` de una huella sobre `cell`.
/// Un NaN no pasa ninguna de las comparaciones.
pub(super) fn walkable(cell: &Cell, from: (f64, f64), side: (f64, f64)) -> bool {
    let (w, h) = (side.0 * cell.inv_step_x, side.1 * cell.inv_step_y);
    w * w + h * h <= MAX_SIDE * MAX_SIDE
        && (from.0 * cell.inv_step_x).abs() <= MAX_TILES
        && (from.1 * cell.inv_step_y).abs() <= MAX_TILES
}

/// Si los dos lados de una huella se pueden recorrer y su producto, en celdas,
/// no pasa de cuatro veces el umbral: una huella muy sesgada tiene poca área y
/// los dos lados largos, y cruzaría miles de casillas por píxel.
pub(super) fn affordable(cell: &Cell, one: (f64, f64), other: (f64, f64)) -> bool {
    let square = |(x, y): (f64, f64)| {
        let (w, h) = (x * cell.inv_step_x, y * cell.inv_step_y);
        w * w + h * h
    };
    let limit = 4.0 * STOP_AREA;
    walkable(cell, (0.0, 0.0), one)
        && walkable(cell, (0.0, 0.0), other)
        && square(one) * square(other) <= limit * limit
}

/// Celdas y acumulador de un recorrido.
pub(super) struct Walk<'a> {
    pub cells: &'a [Cell],
    pub sum: [f64; 3],
}

/// Un eje del recorrido: casilla actual y parámetro del siguiente corte.
struct Axis<'a> {
    cuts: &'a [f64],
    index: usize,
    /// Desplazamiento de la baldosa actual.
    off: f64,
    step: f64,
    start: f64,
    inv: f64,
    next: f64,
}

impl<'a> Axis<'a> {
    fn new(
        cuts: &'a [f64],
        (step, inv_step): (f64, f64),
        (start, delta): (f64, f64),
        index: impl Fn(f64) -> usize,
    ) -> Self {
        let off = ((start - cuts[0]) * inv_step).floor() * step;
        let mut axis = Self {
            cuts,
            index: index(start - off),
            off,
            step,
            start,
            inv: if delta == 0.0 { 0.0 } else { 1.0 / delta },
            next: f64::INFINITY,
        };
        axis.aim();
        axis
    }

    #[inline(always)]
    fn aim(&mut self) {
        if self.inv != 0.0 {
            let edge = self.cuts[self.index + usize::from(self.inv > 0.0)];
            self.next = (edge + self.off - self.start) * self.inv;
        }
    }

    /// Pasa a la casilla siguiente en el sentido del recorrido.
    #[inline(always)]
    fn advance(&mut self) {
        let last = self.cuts.len() - 2;
        if self.inv > 0.0 {
            if self.index == last {
                self.index = 0;
                self.off += self.step;
            } else {
                self.index += 1;
            }
        } else if self.index == 0 {
            self.index = last;
            self.off -= self.step;
        } else {
            self.index -= 1;
        }
        self.aim();
    }
}

impl Walk<'_> {
    /// Suma a `sum` el color del segmento `from + t * delta`, `t` en `[0, 1]`,
    /// de la celda `cell`, con peso `weight`. `area` es la de un píxel en
    /// unidades de esa celda.
    pub fn segment(
        &mut self,
        cell: u32,
        area: f64,
        from: (f64, f64),
        delta: (f64, f64),
        weight: f64,
    ) {
        let cells = self.cells;
        let cell = &cells[cell as usize];
        if area > STOP_AREA * cell.area || !walkable(cell, from, delta) {
            self.add(cell.mean, weight);
            return;
        }
        let mut x = Axis::new(
            &cell.xs,
            (cell.step_x, cell.inv_step_x),
            (from.0, delta.0),
            |q| cell.axis_x.index(q),
        );
        let mut y = Axis::new(
            &cell.ys,
            (cell.step_y, cell.inv_step_y),
            (from.1, delta.1),
            |q| cell.axis_y.index(q),
        );
        let nx = cell.xs.len() - 1;
        // Tramo pendiente: casillas seguidas iguales de la misma baldosa.
        let mut run = (cell.slots[y.index * nx + x.index], (x.off, y.off));
        let mut start = 0.0;
        loop {
            let t = x.next.min(y.next);
            if t.is_nan() || t >= 1.0 {
                break;
            }
            if x.next <= y.next {
                x.advance();
            } else {
                y.advance();
            }
            let here = (cell.slots[y.index * nx + x.index], (x.off, y.off));
            let same = here.0 == run.0 && (matches!(run.0, Slot::Solid(_)) || here.1 == run.1);
            if !same {
                let end = t.max(start);
                self.run(cell, area, run, (from, delta), (start, end), weight);
                (run, start) = (here, end);
            }
        }
        self.run(cell, area, run, (from, delta), (start, 1.0), weight);
    }

    fn run(
        &mut self,
        cell: &Cell,
        area: f64,
        (slot, off): (Slot, (f64, f64)),
        (from, delta): ((f64, f64), (f64, f64)),
        (start, end): (f64, f64),
        weight: f64,
    ) {
        let length = end - start;
        if length <= 0.0 {
            return;
        }
        let index = match slot {
            Slot::Solid(color) => return self.add(color, weight * length),
            Slot::Child(index) => index,
        };
        let child = &cell.children[index as usize];
        if area > child.stop_area {
            return self.add(child.mean, weight * length);
        }
        let inv = &child.inv;
        let qx = from.0 + delta.0 * start - off.0;
        let qy = from.1 + delta.1 * start - off.1;
        let (dx, dy) = (delta.0 * length, delta.1 * length);
        self.segment(
            child.cell,
            area * child.det_abs,
            (
                inv.a * qx + inv.c * qy + inv.e,
                inv.b * qx + inv.d * qy + inv.f,
            ),
            (inv.a * dx + inv.c * dy, inv.b * dx + inv.d * dy),
            weight * length,
        );
    }

    #[inline(always)]
    fn add(&mut self, color: [f32; 3], weight: f64) {
        for (total, value) in self.sum.iter_mut().zip(color) {
            *total += f64::from(value) * weight;
        }
    }
}
