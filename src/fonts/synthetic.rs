//! Negrita y cursiva sintéticas sobre un contorno en em, con los contornos
//! exteriores en sentido horario, como los de TrueType.

use crate::geom::Point;
use crate::scene::{PathData, VERB_CLOSE, VERB_CUBIC, VERB_MOVE};

/// Medio engrosado en horizontal (astas) y en vertical (barras), en em.
const BOLD: (f64, f64) = (0.027, 0.012);
/// Tangente de los 12° de Helvetica-Oblique.
const SLANT: f64 = 0.2126;
/// Acota el inglete en las esquinas muy agudas.
const MIN_MITER: f64 = 0.5;

/// Desplaza cada punto, también los de control, hacia fuera de su contorno.
/// Los huecos van en sentido contrario y por eso encogen.
pub fn embolden(path: &mut PathData) {
    let mut start = 0;
    let mut at = 0;
    for &verb in &path.verbs {
        match verb {
            VERB_MOVE => {
                offset_contour(&mut path.points[start..at]);
                start = at;
                at += 1;
            }
            VERB_CLOSE => {}
            VERB_CUBIC => at += 3,
            _ => at += 1,
        }
    }
    offset_contour(&mut path.points[start..at]);
}

/// Normal unitaria hacia fuera del tramo `a`→`b`.
fn normal(a: Point, b: Point) -> Option<(f64, f64)> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length = dx.hypot(dy);
    (length > 1e-9).then(|| (-dy / length, dx / length))
}

fn offset_contour(points: &mut [Point]) {
    let original = points.to_vec();
    let count = original.len();
    for (i, point) in points.iter_mut().enumerate() {
        let here = original[i];
        // El vecino distinto más próximo en cada sentido.
        let towards = |step: usize| {
            (1..count.min(8)).find_map(|k| {
                let other = original[(i + k * step) % count];
                normal(here, other).map(|_| other)
            })
        };
        let (Some(next), Some(prev)) = (towards(1), towards(count - 1)) else {
            continue;
        };
        let (Some(a), Some(b)) = (normal(prev, here), normal(here, next)) else {
            continue;
        };
        let denominator = (1.0 + a.0 * b.0 + a.1 * b.1).max(MIN_MITER);
        point.x += BOLD.0 * (a.0 + b.0) / denominator;
        point.y += BOLD.1 * (a.1 + b.1) / denominator;
    }
}

/// Ajusta la anchura del glifo, lo mueve y, si es cursiva, lo inclina.
pub fn place(path: &mut PathData, scale: f64, shift: f64, italic: bool) {
    let slant = if italic { SLANT } else { 0.0 };
    for point in &mut path.points {
        point.x = point.x * scale + shift + slant * point.y;
    }
}
