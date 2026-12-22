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

/// Solape o hueco que se admite como contacto, en anchos de la copia menor: lo
/// que dejan las cifras redondeadas de una matriz.
const TOUCH: f64 = 1e-3;
/// Copias a partir de las cuales no se junta nada: comparar cada una con su
/// tanda es cuadrático. Cabe una rejilla de 64 × 64.
const MOST_COPIES: usize = 4096;

/// Una colocación en el espacio del nodo.
struct Placed {
    quad: [Point; 4],
    low: Point,
    high: Point,
    /// Su dimensión menor: área entre el lado mayor.
    width: f64,
}

impl Placed {
    fn new(bbox: &Rect, op: &TemplateOp) -> Option<Self> {
        let matrix = op.inv.invert()?;
        let corner = |x, y| matrix.apply(Point::new(x, y));
        let quad = [
            corner(bbox.x0(), bbox.y0()),
            corner(bbox.x1(), bbox.y0()),
            corner(bbox.x1(), bbox.y1()),
            corner(bbox.x0(), bbox.y1()),
        ];
        let side = |from: Point, to: Point| (to.x - from.x, to.y - from.y);
        let ((ax, ay), (bx, by)) = (side(quad[0], quad[1]), side(quad[1], quad[2]));
        let longest = ax.hypot(ay).max(bx.hypot(by));
        let fold = |pick: fn(f64, f64) -> f64| {
            Point::new(
                quad.iter().map(|p| p.x).fold(quad[0].x, pick),
                quad.iter().map(|p| p.y).fold(quad[0].y, pick),
            )
        };
        Some(Self {
            quad,
            low: fold(f64::min),
            high: fold(f64::max),
            width: (ax * by - ay * bx).abs() / longest,
        })
    }
}

/// Cómo quedan dos copias entre sí.
#[derive(PartialEq)]
enum Meet {
    Apart,
    Touch,
    Overlap,
}

fn meet(a: &Placed, b: &Placed) -> Meet {
    let tolerance = TOUCH * a.width.min(b.width);
    // Las cajas separadas lo resuelven casi todo sin mirar los lados.
    if a.low.x > b.high.x + tolerance
        || b.low.x > a.high.x + tolerance
        || a.low.y > b.high.y + tolerance
        || b.low.y > a.high.y + tolerance
    {
        return Meet::Apart;
    }
    let gap = gap(&a.quad, &b.quad);
    if gap < -tolerance {
        Meet::Overlap
    } else if gap <= tolerance {
        Meet::Touch
    } else {
        Meet::Apart
    }
}

/// Para cada colocación de `template`, si se suma con las anteriores. Una tanda
/// son colocaciones seguidas que no se solapan; solo se suma si en ella alguna
/// toca a otra.
pub(in super::super) fn joins(bbox: &Rect, template: &[TemplateOp]) -> Vec<bool> {
    let mut joins = vec![false; template.len()];
    if template.len() > MOST_COPIES {
        return joins;
    }
    let copies: Vec<Option<Placed>> = template.iter().map(|op| Placed::new(bbox, op)).collect();
    let mut run: Vec<usize> = Vec::new();
    let mut touching = false;
    for (i, copy) in copies.iter().enumerate() {
        // Las transparentes no pintan: ni entran en la tanda ni la cortan.
        if template[i].state.alpha <= 0.0 {
            continue;
        }
        let mut touches = false;
        let overlaps = run.iter().any(|&j| {
            let met = match (&copies[j], copy) {
                (Some(a), Some(b)) => meet(a, b),
                _ => Meet::Overlap,
            };
            touches |= met == Meet::Touch;
            met == Meet::Overlap
        });
        if overlaps {
            keep_if(touching, &run, &mut joins);
            run.clear();
            touching = false;
        } else {
            touching |= touches;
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
