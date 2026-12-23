//! Trazados cortos con filas densas: el muestreo por sublíneas contra el exacto.

use super::*;
use crate::geom::Point;

struct Random(u64);

impl Random {
    fn next(&mut self, low: f64, high: f64) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        low + (high - low) * ((self.0 >> 11) as f64 / (1u64 << 53) as f64)
    }

    fn point(&mut self, size: f64) -> Point {
        Point::new(self.next(0.0, size), self.next(0.0, size))
    }
}

/// Diferencia media y percentil 99, sobre 255, en los píxeles con tinta.
/// El último valor dice si la cobertura difiere de la del cálculo exacto, o
/// sea, si el trazo se ha muestreado.
fn errors(builder: &PathBuilder, style: &StrokeStyle, region: &Region) -> (f64, f64, bool) {
    let mut store = PathStore::new();
    let id = store.add(builder.clone().finish());
    let path = store.get(id).expect("trazado");
    let matrix = Matrix::identity();
    let mut lines = Vec::new();
    assert_eq!(
        stroke(path, style, &matrix, region, &mut lines).expect("trazo"),
        Tone(1.0)
    );
    let mut cov = Coverage::new();
    Rasterizer::new().fill_stroke(path, &matrix, &lines, region, &mut cov);
    let mut analytic = Coverage::new();
    Rasterizer::new().fill(&lines, FillRule::NonZero, region, &mut analytic);
    let sampled = cov.alphas() != analytic.alphas();
    let width = region.width() as usize;
    let mut ours = vec![0.0; width * region.height() as usize];
    for span in cov.spans() {
        for i in 0..span.len {
            ours[span.y as usize * width + (span.x + i) as usize] =
                f64::from(cov.alpha_of(span, i)) / 65535.0;
        }
    }
    let exact = sample_stroke_exact(builder, style, &matrix, region);
    let mut diffs: Vec<f64> = ours
        .iter()
        .zip(&exact)
        .filter(|(a, b)| **a > 0.0 || **b > 0.0)
        .map(|(a, b)| (a - b).abs() * 255.0)
        .collect();
    diffs.sort_by(f64::total_cmp);
    let mean = diffs.iter().sum::<f64>() / diffs.len().max(1) as f64;
    let p99 = diffs.get(diffs.len() * 99 / 100).copied().unwrap_or(0.0);
    (mean, p99, sampled)
}

#[test]
fn random_dashed_curves_match_exact() {
    let mut random = Random(7);
    let mut sampled_cases = 0;
    for case in 0..12 {
        let mut b = PathBuilder::new();
        b.move_to(random.point(40.0));
        for _ in 0..1 + case % 4 {
            let (c1, c2, p) = (random.point(40.0), random.point(40.0), random.point(40.0));
            b.cubic_to(c1, c2, p);
        }
        let cap = [LineCap::Round, LineCap::Butt, LineCap::Square][case % 3];
        let join = [LineJoin::Round, LineJoin::Miter, LineJoin::Bevel][case % 3];
        let dash = vec![random.next(1.0, 9.0), random.next(0.5, 4.0)];
        let width = random.next(1.5, 7.0);
        let st = style(width, cap, join, 10.0, dash, 0.0);
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 48,
            y1: 48,
        };
        let (mean, p99, sampled) = errors(&b, &st, &region);
        assert!(mean <= 1.0 && p99 <= 8.0, "caso {case}: {mean} {p99}");
        sampled_cases += usize::from(sampled);
    }
    // Sin filas densas la comparación no diría nada del muestreo.
    assert!(sampled_cases >= 3, "muestreados: {sampled_cases}");
}

/// El trazo sigue más allá del borde derecho: las filas densas se rellenan
/// hasta la última columna.
#[test]
fn dense_rows_fill_up_to_the_right_edge() {
    let mut b = PathBuilder::new();
    for i in 0..8 {
        let y = 6.0 + f64::from(i) * 0.3;
        b.move_to(Point::new(2.0, y));
        b.cubic_to(
            Point::new(30.0, y + 9.0),
            Point::new(40.0, y - 9.0),
            Point::new(90.0, y),
        );
    }
    let st = style(5.0, LineCap::Round, LineJoin::Round, 10.0, vec![], 0.0);
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 50,
        y1: 16,
    };
    let (mean, p99, sampled) = errors(&b, &st, &region);
    assert!(
        mean <= 1.0 && p99 <= 8.0 && sampled,
        "{mean} {p99} {sampled}"
    );
}

/// Rectas que repasan la misma fila con guiones de 1 px y puntas redondas:
/// miles de aristas por fila. Con 16 segmentos el trazo se muestrea.
#[test]
fn thousands_of_edges_in_a_row_match_the_analytic_fill() {
    let mut b = PathBuilder::new();
    b.move_to(Point::new(1.0, 4.0));
    for i in 0..15 {
        let x = if i % 2 == 0 { 300.0 } else { 1.0 };
        b.line_to(Point::new(x, 4.0 + f64::from(i) * 0.05));
    }
    let st = style(
        3.0,
        LineCap::Round,
        LineJoin::Round,
        10.0,
        vec![1.0, 1.0],
        0.0,
    );
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 304,
        y1: 8,
    };
    let (mean, p99, _) = errors(&b, &st, &region);
    assert!(mean <= 1.0 && p99 <= 8.0, "{mean} {p99}");
}
