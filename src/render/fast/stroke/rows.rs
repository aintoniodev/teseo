//! Curvas de un trazo que no tocan las filas que se dibujan.
//!
//! La cobertura de una fila solo depende de los bordes que la cruzan. Un trazo
//! se expande una vez por franja, y una curva cuya envolvente (con el grosor y
//! la punta de la unión) queda entera por encima o por debajo puede quedarse en
//! su cuerda: conserva los extremos y sus tangentes, así que las uniones con las
//! vecinas no cambian, y todo lo que se aparta queda fuera de la franja.

use super::{cubic_end_dir, cubic_leaf_length, stroke_cubic_points, unit_from};
use crate::geom::{Matrix, Point, Rect};
use crate::render::fast::coverage::Region;

/// Filas de la franja y lo que el trazo sobresale de su eje.
#[derive(Clone, Copy)]
pub(super) struct Rows<'a> {
    pub(super) to_device: &'a Matrix,
    pub(super) region: &'a Region,
    /// En unidades del trazado.
    pub(super) margin: f64,
}

impl Rows<'_> {
    /// La envolvente de `points`, ensanchada, no llega a ninguna fila.
    fn misses(&self, points: [Point; 4]) -> bool {
        // `min` y `max` ignoran los NaN: con uno, la curva se aplana entera.
        if points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
            return false;
        }
        let [first, rest @ ..] = points;
        let (mut low, mut high) = (first, first);
        for p in rest {
            low = Point::new(low.x.min(p.x), low.y.min(p.y));
            high = Point::new(high.x.max(p.x), high.y.max(p.y));
        }
        let device = Rect::new(
            low.x - self.margin,
            low.y - self.margin,
            high.x + self.margin,
            high.y + self.margin,
        )
        .transform_bbox(self.to_device);
        // Si la matriz da valores no finitos, las comparaciones fallan.
        device.y1() < self.region.y0 as f64 || device.y0() > self.region.y1 as f64
    }
}

/// Como `stroke_cubic_points`, salvo que la curva ajena a las filas de `rows`
/// sale como un solo tramo.
#[allow(clippy::too_many_arguments)]
pub(super) fn cubic_points(
    [p0, c1, c2, p3]: [Point; 4],
    rows: Option<Rows<'_>>,
    half_width: f64,
    max_scale: f64,
    out: &mut Vec<Point>,
    tangents: &mut Vec<Point>,
    lengths: &mut Vec<f64>,
) {
    if !rows.is_some_and(|rows| rows.misses([p0, c1, c2, p3])) {
        stroke_cubic_points(
            p0, c1, c2, p3, half_width, max_scale, out, tangents, lengths,
        );
        return;
    }
    out.clear();
    tangents.clear();
    lengths.clear();
    if p3 != p0 {
        let chord = unit_from(p0, p3).unwrap_or(Point::new(1.0, 0.0));
        out.push(p3);
        tangents.push(cubic_end_dir(p0, c1, c2, p3).unwrap_or(chord));
        lengths.push(cubic_leaf_length(p0, c1, c2, p3));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        BuiltPattern, Frame, STROKE_TOLERANCE, Subpath, build_subpaths, draw_subpaths,
        matrix_max_scale, stroke,
    };
    use super::*;
    use crate::scene::{LineCap, LineJoin, PathBuilder, PathData, Scene, StrokeStyle};

    /// Puntos en que se aplana un cuarto de vuelta para las filas `y0..y1`.
    fn flattened(y0: i32, y1: i32) -> Vec<Point> {
        let region = Region {
            x0: 0,
            y0,
            x1: 200,
            y1,
        };
        let rows = Rows {
            to_device: &Matrix::identity(),
            region: &region,
            margin: 2.0,
        };
        let curve = [
            Point::new(10.0, 10.0),
            Point::new(65.0, 10.0),
            Point::new(110.0, 55.0),
            Point::new(110.0, 110.0),
        ];
        let (mut out, mut tangents, mut lengths) = (Vec::new(), Vec::new(), Vec::new());
        cubic_points(
            curve,
            Some(rows),
            1.0,
            1.0,
            &mut out,
            &mut tangents,
            &mut lengths,
        );
        assert_eq!(out.len(), tangents.len());
        assert_eq!(out.len(), lengths.len());
        out
    }

    #[test]
    fn a_curve_off_the_rows_is_left_as_its_chord() {
        assert_eq!(flattened(150, 160), [Point::new(110.0, 110.0)]);
        assert_eq!(flattened(0, 4), [Point::new(110.0, 110.0)]);
        // Con la envolvente dentro, o a menos del margen, se aplana entera.
        assert!(flattened(40, 56).len() > 4);
        assert!(flattened(111, 127).len() > 4);
    }

    fn star() -> PathData {
        let mut builder = PathBuilder::new();
        builder.move_to(Point::new(40.0, 40.0));
        for k in 0..7 {
            let turn = f64::from(k) * std::f64::consts::TAU / 7.0;
            let at = |r: f64, a: f64| Point::new(100.0 + r * a.cos(), 100.0 + r * a.sin());
            builder.cubic_to(at(95.0, turn), at(20.0, turn + 1.3), at(70.0, turn + 0.9));
        }
        builder.close();
        builder.finish()
    }

    /// Cada franja recibe los mismos tramos, bit a bit, con las curvas ajenas
    /// en su cuerda que aplanando todas: la imagen no puede cambiar.
    #[test]
    fn a_stroke_in_bands_is_the_same_with_and_without_chords() {
        let mut scene = Scene::new();
        let id = scene.add_path(star());
        let path = scene.paths.get(id).expect("trazado");
        let to_device = Matrix::new(0.9, 0.2, -0.2, 0.9, 25.0, -5.0);
        let max_scale = matrix_max_scale(&to_device);
        let mut abbreviated = false;
        for join in [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel] {
            let style = StrokeStyle {
                width: 3.0,
                cap: LineCap::Butt,
                join,
                miter_limit: 10.0,
                dash: Vec::new(),
                dash_phase: 0.0,
            };
            for y0 in (0..200).step_by(4) {
                let region = Region {
                    x0: -100,
                    y0,
                    x1: 300,
                    y1: y0 + 4,
                };
                let (mut with, mut without) = (Vec::new(), Vec::new());
                let tone = stroke(path, &style, &to_device, &region, &mut with).expect("trazo");
                let margin = 15.0 + STROKE_TOLERANCE / max_scale + 1e-9;
                let flat =
                    |cull| build_subpaths(path, 1.5, max_scale, &to_device, &region, margin, cull);
                let pieces = |subs: &[Subpath]| subs.iter().map(|s| s.pieces.len()).sum::<usize>();
                let whole = flat(false);
                abbreviated |= pieces(&flat(true)) < pieces(&whole);
                let frame = Frame {
                    style: &style,
                    to_device: &to_device,
                    region: &region,
                    r: 1.5,
                    max_scale,
                    dash_scale: max_scale,
                };
                let flat_tone = draw_subpaths(&frame, &whole, &BuiltPattern::Solid, &mut without);
                assert!(
                    tone == flat_tone.expect("trazo") && with == without,
                    "franja {y0}, unión {join:?}"
                );
            }
        }
        assert!(abbreviated);
    }
}
