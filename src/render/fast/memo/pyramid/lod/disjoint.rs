//! Copias de un nivel que no se pisan.
//!
//! `over` supone que dos coberturas parciales se reparten el píxel al azar: en
//! la junta de dos copias pegadas, mitad y mitad, deja 0,75 en vez de 1, y lo
//! que falta se arrastra y crece nivel a nivel. Si las copias no se solapan sus
//! áreas se suman: cada una se compone sobre el mismo fondo y se suman sus
//! diferencias, sea cual sea su modo de fusión.

use super::super::plan::TemplateOp;
use crate::geom::{Point, Rect};

/// Solape que se admite como contacto, en lados del `BBox`: menos que un texel
/// de la textura mayor.
const TOUCH: f64 = 1e-4;

/// Para cada colocación de `template`, si se suma con las anteriores: no se
/// solapa con ninguna desde la primera de su tanda.
pub(super) fn joins(bbox: &Rect, template: &[TemplateOp]) -> Vec<bool> {
    let tolerance = TOUCH * bbox.width().min(bbox.height());
    let quads: Vec<Option<[Point; 4]>> = template
        .iter()
        .map(|op| {
            let matrix = op.inv.invert()?;
            let corner = |x, y| matrix.apply(Point::new(x, y));
            Some([
                corner(bbox.x0(), bbox.y0()),
                corner(bbox.x1(), bbox.y0()),
                corner(bbox.x1(), bbox.y1()),
                corner(bbox.x0(), bbox.y1()),
            ])
        })
        .collect();
    // Las transparentes no pintan: ni entran en la tanda ni la cortan.
    let mut run: Vec<usize> = Vec::new();
    (0..quads.len())
        .map(|i| {
            if template[i].state.alpha <= 0.0 {
                return false;
            }
            let apart = |&j: &usize| {
                matches!((&quads[j], &quads[i]), (Some(a), Some(b)) if apart(a, b, tolerance))
            };
            let joined = !run.is_empty() && run.iter().all(apart);
            if !joined {
                run.clear();
            }
            run.push(i);
            joined
        })
        .collect()
}

/// Si una recta paralela a un lado de `a` o de `b` los separa (ejes de
/// separación): son paralelogramos, bastan dos lados de cada uno.
fn apart(a: &[Point; 4], b: &[Point; 4], tolerance: f64) -> bool {
    let sides = [(a[0], a[1]), (a[1], a[2]), (b[0], b[1]), (b[1], b[2])];
    sides.iter().any(|&(from, to)| {
        let (nx, ny) = (from.y - to.y, to.x - from.x);
        let length = nx.hypot(ny);
        if length.is_nan() || length <= 0.0 {
            return false;
        }
        let span = |quad: &[Point; 4]| {
            quad.iter()
                .map(|p| (p.x * nx + p.y * ny) / length)
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                    (lo.min(v), hi.max(v))
                })
        };
        let ((a0, a1), (b0, b1)) = (span(a), span(b));
        a1.min(b1) - a0.max(b0) <= tolerance
    })
}

#[cfg(test)]
#[path = "disjoint_tests.rs"]
mod tests;
