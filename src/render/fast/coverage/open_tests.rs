//! Figuras que siguen más allá del borde derecho: deben salir igual que las
//! primeras columnas de una región en la que caben enteras.

use super::{Coverage, Line, Rasterizer, Region};
use crate::scene::FillRule;

/// Rectángulos anchos apilados y escalonados, algunos al revés.
fn figure(count: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    for i in 0..count {
        let x = 1.0 + (i % 17) as f32 * 0.9;
        let y = 1.0 + (i % 7) as f32 * 0.31;
        let mut corners = [(x, y), (90.0, y), (90.0, y + 6.3), (x, y + 6.3)];
        if i % 5 == 4 {
            corners.reverse();
        }
        for k in 0..4 {
            let (a, b) = (corners[k], corners[(k + 1) % 4]);
            lines.push(Line {
                x0: a.0,
                y0: a.1,
                x1: b.0,
                y1: b.1,
            });
        }
    }
    lines
}

fn grid(lines: &[Line], rule: FillRule, width: i32, shape: bool) -> Vec<u16> {
    let region = Region {
        x0: 0,
        y0: 0,
        x1: width,
        y1: 12,
    };
    let mut cov = Coverage::new();
    if shape {
        Rasterizer::new().fill_shape(lines, rule, &region, &mut cov);
    } else {
        Rasterizer::new().fill(lines, rule, &region, &mut cov);
    }
    let width = width as usize;
    let mut out = vec![0; width * 12];
    for span in cov.spans() {
        for i in 0..span.len {
            out[span.y as usize * width + (span.x + i) as usize] = cov.alpha_of(span, i);
        }
    }
    out
}

#[test]
fn figures_past_the_right_edge_fill_to_the_last_column() {
    for count in [3, 12, 24, 60, 200, 1500, 9000] {
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let lines = figure(count);
            for shape in [false, true] {
                let cut = grid(&lines, rule, 40, shape);
                let full = grid(&lines, rule, 100, shape);
                let worst = (0..12 * 40)
                    .map(|i| cut[i].abs_diff(full[i / 40 * 100 + i % 40]))
                    .max()
                    .unwrap_or(0);
                assert!(
                    worst <= 2 * 257,
                    "{count} {rule:?} {shape}: {}",
                    worst / 257
                );
            }
        }
    }
}
