//! Baldosas que cruza el eje de una aguja, sin recorrer sus tres lados.
//!
//! Una aguja mide cientos de píxeles y como mucho medio de base: las baldosas
//! que toca son las de su eje, ensanchado en esa media base.

use super::Grid;
use super::zones::TILE;
use crate::geom::Point;

/// Holgura, en píxeles y en el eje menor, que cubre la media base a 45°.
const PAD: f64 = 0.36;

/// Llama a `f` con cada baldosa del segmento `a`–`b` ensanchado.
pub(super) fn along(a: Point, b: Point, grid: Grid, mut f: impl FnMut(usize)) {
    let columns = grid.width.div_ceil(TILE);
    let steep = (b.y - a.y).abs() > (b.x - a.x).abs();
    let (mut a, mut b) = if steep {
        ((a.y, a.x), (b.y, b.x))
    } else {
        ((a.x, a.y), (b.x, b.y))
    };
    if a.0 > b.0 {
        (a, b) = (b, a);
    }
    let (major, minor) = if steep {
        (grid.height, grid.width)
    } else {
        (grid.width, grid.height)
    };
    let (from, to) = (a.0.max(0.0), b.0.min(major as f64));
    // También descarta los extremos que no son números.
    if !(from <= to && from < major as f64) {
        return;
    }
    let slope = if b.0 > a.0 {
        (b.1 - a.1) / (b.0 - a.0)
    } else {
        0.0
    };
    let side = TILE as f64;
    let inverse = 1.0 / side;
    let top = (minor.div_ceil(TILE) - 1) as i64;
    let last = (((to * inverse) as usize).min(major.div_ceil(TILE) - 1)) as i64;
    let mut u = from;
    let mut v = a.1 + (u - a.0) * slope;
    for cell in (from * inverse) as i64..=last {
        let next = (((cell + 1) as f64) * side).min(to);
        let w = v + (next - u) * slope;
        let (low, high) = (v.min(w) - PAD, v.max(w) + PAD);
        if high >= 0.0 && low < minor as f64 {
            let first = ((low * inverse) as i64).max(0);
            let end = ((high * inverse) as i64).min(top);
            for across in first..=end {
                let (column, row) = if steep {
                    (across, cell)
                } else {
                    (cell, across)
                };
                f(row as usize * columns + column as usize);
            }
        }
        (u, v) = (next, w);
    }
}

/// ¿Pasa el segmento `a`–`b` ensanchado por la baldosa de centro `center`?
/// Con los ejes separadores del cuadrado y de la recta, sin recorrerlo.
pub(super) fn passes(a: Point, b: Point, center: Point) -> bool {
    let reach = TILE as f64 / 2.0 + 2.0 * PAD;
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    a.x.min(b.x) <= center.x + reach
        && a.x.max(b.x) >= center.x - reach
        && a.y.min(b.y) <= center.y + reach
        && a.y.max(b.y) >= center.y - reach
        && (dx * (center.y - a.y) - dy * (center.x - a.x)).abs() <= reach * (dx.abs() + dy.abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn walked(a: (f64, f64), b: (f64, f64)) -> BTreeSet<usize> {
        let grid = Grid {
            width: 160,
            height: 96,
        };
        let mut seen = BTreeSet::new();
        along(Point::new(a.0, a.1), Point::new(b.0, b.1), grid, |t| {
            assert!(t < 60);
            assert!(seen.insert(t), "baldosa repetida");
        });
        seen
    }

    /// Las baldosas de muchos puntos del segmento están todas en el recorrido.
    #[test]
    fn covers_every_point_of_the_segment_once() {
        let ends = [
            ((3.0, 5.0), (150.0, 40.0)),
            ((150.0, 90.0), (10.0, 2.0)),
            ((40.0, -50.0), (55.0, 200.0)),
            ((-30.0, 50.0), (500.0, 50.0)),
            ((17.0, 17.0), (17.0, 17.0)),
        ];
        for (a, b) in ends {
            let seen = walked(a, b);
            for i in 0..=1000 {
                let s = f64::from(i) / 1000.0;
                let (x, y) = (a.0 + (b.0 - a.0) * s, a.1 + (b.1 - a.1) * s);
                if (0.0..160.0).contains(&x) && (0.0..96.0).contains(&y) {
                    let tile = y as usize / TILE * 10 + x as usize / TILE;
                    assert!(seen.contains(&tile), "{a:?} {b:?} falta {tile}");
                }
            }
        }
    }

    /// Toda baldosa que sale en el recorrido la acepta también `passes`.
    #[test]
    fn the_quick_test_accepts_every_walked_tile() {
        let ends = [
            ((3.0, 5.0), (150.0, 40.0)),
            ((150.0, 90.0), (10.0, 2.0)),
            ((40.0, -50.0), (55.0, 200.0)),
            ((-30.0, 50.0), (500.0, 50.0)),
            ((17.0, 17.0), (17.0, 17.0)),
            ((15.9, 0.0), (15.9, 95.0)),
        ];
        for (a, b) in ends {
            let (p, q) = (Point::new(a.0, a.1), Point::new(b.0, b.1));
            let center = |t: usize| {
                let side = TILE as f64;
                Point::new(
                    ((t % 10) as f64 + 0.5) * side,
                    ((t / 10) as f64 + 0.5) * side,
                )
            };
            for tile in walked(a, b) {
                assert!(passes(p, q, center(tile)), "{a:?} {b:?} {tile}");
            }
        }
        let far = Point::new(8.0, 88.0);
        assert!(!passes(Point::new(3.0, 5.0), Point::new(150.0, 40.0), far));
    }

    #[test]
    fn stays_out_of_segments_that_miss_the_page() {
        assert!(walked((-90.0, -5.0), (-1.0, 500.0)).is_empty());
        assert!(walked((200.0, 5.0), (300.0, 9.0)).is_empty());
        assert!(walked((5.0, 120.0), (100.0, 140.0)).is_empty());
        assert!(walked((f64::NAN, 1.0), (4.0, 1.0)).is_empty());
    }
}
