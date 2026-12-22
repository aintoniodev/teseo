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
        // Con valores no finitos las comparaciones fallan y se aplana entera.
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
    use super::*;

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
}
