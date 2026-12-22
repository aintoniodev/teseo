//! El conjunto de baldosas de cada aguja frente a la definición de siempre.

use super::*;
use std::collections::BTreeSet;

/// Definición de referencia: por cada fila de baldosas, el tramo de columnas
/// que cubren las aristas recortadas a la fila. No comparte código con el
/// dibujo para que un atajo no pueda colarse en los dos.
fn oracle(points: &[[f32; 2]], grid: Grid) -> BTreeSet<usize> {
    let mut seen = BTreeSet::new();
    let (columns, rows) = tiles(grid);
    let low = points.iter().fold(f32::INFINITY, |a, p| a.min(p[1]));
    let high = points.iter().fold(f32::NEG_INFINITY, |a, p| a.max(p[1]));
    let side = TILE as f32;
    if high <= 0.0 || low >= grid.height as f32 {
        return seen;
    }
    let last = ((high / side) as usize).min(rows - 1);
    for row in (low.max(0.0) / side) as usize..=last {
        let top = row as f32 * side;
        let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
        for (i, &a) in points.iter().enumerate() {
            let b = points[(i + 1) % points.len()];
            let (y0, y1) = (a[1].min(b[1]), a[1].max(b[1]));
            let (from, to) = (y0.max(top), y1.min(top + side));
            if from > to {
                continue;
            }
            let (x0, x1) = if y1 > y0 {
                let slope = (b[0] - a[0]) / (b[1] - a[1]);
                (a[0] + (from - a[1]) * slope, a[0] + (to - a[1]) * slope)
            } else {
                (a[0], b[0])
            };
            left = left.min(x0.min(x1));
            right = right.max(x0.max(x1));
        }
        if right <= 0.0 || left >= grid.width as f32 || left > right {
            continue;
        }
        let end = ((right / side) as usize).min(columns - 1);
        for column in (left.max(0.0) / side) as usize..=end {
            seen.insert(row * columns + column);
        }
    }
    seen
}

struct Random(u64);

impl Random {
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn within(&mut self, low: f64, high: f64) -> f64 {
        low + self.unit() * (high - low)
    }

    /// Una aguja: punta a `length` de la base en la dirección `angle`.
    fn needle(&mut self, at: (f64, f64), angle: f64, length: f64) -> [Point; 3] {
        let (s, c) = angle.sin_cos();
        let half = self.within(0.01, 0.25);
        [
            Point::new(at.0 + length * c, at.1 + length * s),
            Point::new(at.0 - s * half, at.1 + c * half),
            Point::new(at.0 + s * half, at.1 - c * half),
        ]
    }

    /// Triángulos de cada clase que puede llegar al recuento.
    fn triangle(&mut self, kind: usize) -> [Point; 3] {
        let at = (self.within(-40.0, 200.0), self.within(-40.0, 140.0));
        let turn = self.within(0.0, std::f64::consts::TAU);
        let quarter = std::f64::consts::FRAC_PI_2 * (self.within(0.0, 4.0).floor());
        let tiny = self.within(-1e-3, 1e-3);
        let length = self.within(1.0, 150.0);
        match kind {
            0 => self.needle(at, turn, length),
            // Casi horizontales y casi verticales.
            1 => self.needle(at, quarter + tiny, length),
            // Degenerados: sin área.
            2 => {
                let [a, b, _] = self.needle(at, turn, length);
                [a, b, if self.unit() < 0.5 { a } else { b }]
            }
            // En el borde exacto de una baldosa.
            3 => {
                let mut p = self.needle(at, quarter, length.floor());
                let snap = |v: f64| (v / TILE as f64).round() * TILE as f64;
                p[0] = Point::new(snap(p[0].x), snap(p[0].y));
                p[1] = Point::new(snap(p[1].x), p[1].y);
                p
            }
            // Enormes, donde el redondeo de `f32` engorda el triángulo.
            4 => {
                let far = self.within(1e6, 3e7);
                let (s, c) = turn.sin_cos();
                let start = (at.0 - far * c, at.1 - far * s);
                self.needle(start, turn, far + length)
            }
            // Cualquier triángulo.
            _ => [(); 3].map(|()| Point::new(self.within(-50.0, 210.0), self.within(-50.0, 150.0))),
        }
    }
}

#[test]
fn counting_and_gathering_see_the_tiles_of_every_triangle() {
    let grid = Grid {
        width: 160,
        height: 96,
    };
    // Caso de la revisión: una esquina de la base sobresale del eje.
    let mut cases = vec![[
        Point::new(-27.858812, 48.405178),
        Point::new(0.11448918, 74.41224),
        Point::new(-0.21151833, 74.758545),
    ]];
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for i in 0..60_000 {
        cases.push(random.triangle(i % 6));
    }
    for p in cases {
        let v = p.map(|q| [q.x as f32, q.y as f32]);
        let expected = oracle(&v, grid);
        let mut seen = BTreeSet::new();
        touched(&v, grid, |run| {
            for tile in run {
                assert!(seen.insert(tile), "baldosa repetida en {v:?}");
            }
        });
        assert_eq!(seen, expected, "baldosas de {v:?}");
    }
}

#[test]
fn convex_loops_of_more_sides_see_the_same_tiles() {
    let grid = Grid {
        width: 160,
        height: 96,
    };
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    for i in 0..4_000 {
        let at = (random.within(-20.0, 180.0), random.within(-20.0, 110.0));
        let radius = random.within(0.1, 90.0);
        let v: Vec<[f32; 2]> = (0..4 + i % 5)
            .map(|k| {
                let angle = std::f64::consts::TAU * f64::from(k as u32) / (4 + i % 5) as f64;
                let (s, c) = angle.sin_cos();
                [(at.0 + radius * c) as f32, (at.1 + radius * s) as f32]
            })
            .collect();
        let mut seen = BTreeSet::new();
        touched(&v, grid, |run| seen.extend(run));
        assert_eq!(seen, oracle(&v, grid), "{v:?}");
    }
}
