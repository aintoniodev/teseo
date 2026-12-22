//! El eje de una aguja celda a celda: el bucle en el que se va casi todo el
//! tiempo del modelo, porque una aguja mide cientos de píxeles.

use std::ops::Range;

/// Eje de una aguja: `v(u)` y el área por celda `weight − u·fall`.
#[derive(Clone, Copy)]
pub(super) struct Line {
    pub(super) v: f64,
    pub(super) slope: f64,
    pub(super) weight: f64,
    pub(super) fall: f64,
}

impl Line {
    /// Celda `column` cubierta solo en el tramo `[a, b]` del eje mayor.
    pub(super) fn partial(
        self,
        cells: &mut [u32],
        a: f64,
        b: f64,
        column: usize,
        major: usize,
        minor: usize,
    ) {
        let mid = 0.5 * (a + b);
        let row = ((self.v + mid * self.slope).max(0.0) as usize).min(minor - 1);
        let amount = (self.weight - mid * self.fall) * (b - a);
        let cell = &mut cells[row * major + column];
        *cell = cell.saturating_add((amount + 0.5) as u32);
    }

    /// Celdas enteras de `columns`, en punto fijo.
    pub(super) fn run(self, cells: &mut [u32], columns: Range<usize>, major: usize, minor: usize) {
        const FRAC: f64 = 4_294_967_296.0;
        let start = columns.start as f64 + 0.5;
        let v = ((self.v + start * self.slope) * FRAC) as i64;
        let dv = (self.slope * FRAC) as i64;
        let fall = (self.fall * 65536.0) as i64;
        // La celda cubre `v ± dv/2`: si cruza un borde de fila, el área se
        // reparte entre las dos filas en proporción al tramo de cada una.
        let half = dv.abs() >> 1;
        let span = Span {
            dv,
            half,
            fall,
            // `2^48 / (2 · half)`, para repartir sin dividir en cada celda.
            recip: (1u64 << 48) / (2 * half as u64).max(1),
            last: (minor - 1) as i64,
            major,
        };
        // La recta solo se sale de la rejilla por las puntas: el interior se
        // recorre sin recortar las filas.
        let inside = |k: usize| {
            let at = v + k as i64 * dv;
            at - half >= 0 && (at + half) >> 32 <= span.last
        };
        let (mut from, mut to) = (0, columns.len());
        while from < to && !inside(from) {
            from += 1;
        }
        while to > from && !inside(to - 1) {
            to -= 1;
        }
        let first = columns.start;
        for (range, edge) in [
            (0..from, true),
            (from..to, false),
            (to..columns.len(), true),
        ] {
            let v = v + range.start as i64 * dv;
            let weight = (((self.weight - start * self.fall).max(0.0) + 0.5) * 65536.0) as i64
                - range.start as i64 * fall;
            let range = first + range.start..first + range.end;
            if edge {
                span.walk::<true>(cells, range, v, weight);
            } else {
                span.walk::<false>(cells, range, v, weight);
            }
        }
    }
}

/// Lo que no cambia a lo largo de una aguja, en punto fijo.
struct Span {
    dv: i64,
    half: i64,
    fall: i64,
    recip: u64,
    last: i64,
    major: usize,
}

impl Span {
    /// Celdas `columns` desde la altura `v` y el área `weight`; `EDGE` recorta
    /// las filas a la rejilla.
    #[inline(always)]
    fn walk<const EDGE: bool>(
        &self,
        cells: &mut [u32],
        columns: Range<usize>,
        mut v: i64,
        mut weight: i64,
    ) {
        let &Span {
            dv,
            half,
            fall,
            recip,
            last,
            major,
        } = self;
        let row = |r: i64| if EDGE { r.clamp(0, last) } else { r } as usize;
        for column in columns {
            let (low, high) = ((v - half) >> 32, (v + half) >> 32);
            let amount = weight.max(0) >> 16;
            if low == high || EDGE && low < 0 && high <= 0 {
                if let Some(cell) = cells.get_mut(row(high) * major + column) {
                    *cell = cell.saturating_add(amount as u32);
                }
            } else {
                let edge = (v + half) & !0xffff_ffff;
                let share = ((v + half - edge) as u64 * recip) >> 32;
                let upper = (amount * share as i64) >> 16;
                if let Some(cell) = cells.get_mut(row(high) * major + column) {
                    *cell = cell.saturating_add(upper as u32);
                }
                if let Some(cell) = cells.get_mut(row(low) * major + column) {
                    *cell = cell.saturating_add((amount - upper) as u32);
                }
            }
            v += dv;
            weight -= fall;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAJOR: usize = 40;
    const MINOR: usize = 12;

    /// Lo mismo que `run`, recortando las filas en todas las columnas.
    fn clamped(line: Line, columns: Range<usize>) -> Vec<u32> {
        const FRAC: f64 = 4_294_967_296.0;
        let start = columns.start as f64 + 0.5;
        let dv = (line.slope * FRAC) as i64;
        let half = dv.abs() >> 1;
        let span = Span {
            dv,
            half,
            fall: (line.fall * 65536.0) as i64,
            recip: (1u64 << 48) / (2 * half as u64).max(1),
            last: MINOR as i64 - 1,
            major: MAJOR,
        };
        let v = ((line.v + start * line.slope) * FRAC) as i64;
        let weight = (((line.weight - start * line.fall).max(0.0) + 0.5) * 65536.0) as i64;
        let mut cells = vec![0; MAJOR * MINOR];
        span.walk::<true>(&mut cells, columns, v, weight);
        cells
    }

    /// Rectas que entran y salen por arriba y por abajo, rozan un borde o no
    /// tocan la rejilla.
    #[test]
    fn the_unclamped_interior_adds_the_same_cells() {
        let heights = [-30.0, -0.5, -0.01, 0.0, 0.3, 5.5, 11.0, 11.7, 12.0, 40.0];
        let slopes = [-1.0, -0.37, -0.001, 0.0, 0.001, 0.29, 1.0];
        for v in heights {
            for slope in slopes {
                let line = Line {
                    v,
                    slope,
                    weight: 900.0,
                    fall: 17.0,
                };
                for columns in [0..MAJOR, 7..8, 3..29] {
                    let mut cells = vec![0; MAJOR * MINOR];
                    line.run(&mut cells, columns.clone(), MAJOR, MINOR);
                    assert_eq!(cells, clamped(line, columns), "v={v} slope={slope}");
                }
            }
        }
    }
}
