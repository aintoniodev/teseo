//! Copias de un nivel que no se pisan.
//!
//! `over` supone que dos coberturas parciales se reparten el píxel al azar: en
//! la junta de dos copias pegadas, mitad y mitad, deja 0,75 en vez de 1, y lo
//! que falta se arrastra y crece nivel a nivel. Si las copias no se solapan sus
//! áreas se suman: cada una se compone sobre el mismo fondo y se suman sus
//! diferencias, sea cual sea su modo de fusión. Solo importa si se tocan:
//! separadas, `over` ya da lo mismo y sale más barato.

use super::super::plan::TemplateOp;
use crate::geom::{Point, Rect};

/// Solape o hueco que se admite como contacto, en lados del `BBox`: lo que
/// dejan las cifras redondeadas de una matriz.
const TOUCH: f64 = 1e-3;

/// Para cada colocación de `template`, si se suma con las anteriores. Una tanda
/// son colocaciones seguidas que no se solapan; solo se suma si en ella alguna
/// toca a otra.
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
    let mut joins = vec![false; quads.len()];
    let mut run: Vec<usize> = Vec::new();
    let mut touching = false;
    for (i, quad) in quads.iter().enumerate() {
        // Las transparentes no pintan: ni entran en la tanda ni la cortan.
        if template[i].state.alpha <= 0.0 {
            continue;
        }
        let gap_to = |&j: &usize| match (&quads[j], quad) {
            (Some(a), Some(b)) => gap(a, b),
            _ => f64::NEG_INFINITY,
        };
        let gaps: Vec<f64> = run.iter().map(gap_to).collect();
        if gaps.iter().any(|&g| g < -tolerance) {
            keep_if(touching, &run, &mut joins);
            run.clear();
            touching = false;
        } else {
            touching |= gaps.iter().any(|&g| g <= tolerance);
        }
        run.push(i);
    }
    keep_if(touching, &run, &mut joins);
    joins
}

/// Marca la tanda `run` para sumarse si `touching`.
fn keep_if(touching: bool, run: &[usize], joins: &mut [bool]) {
    if touching {
        for &i in run.iter().skip(1) {
            joins[i] = true;
        }
    }
}

/// Hueco entre `a` y `b` sobre el mejor eje de separación (los lados: son
/// paralelogramos, bastan dos de cada uno); negativo si se solapan.
fn gap(a: &[Point; 4], b: &[Point; 4]) -> f64 {
    let sides = [(a[0], a[1]), (a[1], a[2]), (b[0], b[1]), (b[1], b[2])];
    sides
        .iter()
        .filter_map(|&(from, to)| {
            let (nx, ny) = (from.y - to.y, to.x - from.x);
            let length = nx.hypot(ny);
            (length > 0.0).then_some(())?;
            let span = |quad: &[Point; 4]| {
                quad.iter()
                    .map(|p| (p.x * nx + p.y * ny) / length)
                    .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                        (lo.min(v), hi.max(v))
                    })
            };
            let ((a0, a1), (b0, b1)) = (span(a), span(b));
            Some(a0.max(b0) - a1.min(b1))
        })
        .fold(f64::NEG_INFINITY, f64::max)
}

#[cfg(test)]
#[path = "disjoint_tests.rs"]
mod tests;
