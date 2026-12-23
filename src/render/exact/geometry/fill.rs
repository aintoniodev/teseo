//! Relleno de un trazado en el modo exacto.

use super::index::BoxIndex;
use super::path::{flatten_cubic_points, flatten_tolerance, path_bbox};
use super::{Run, Scratch};
use crate::error::Error;
use crate::geom::{Point, Rect};
use crate::scene::{FillRule, Segment};
use std::ops::Range;

#[derive(Debug, Clone, Copy)]
struct Edge {
    a: Point,
    b: Point,
}

/// Relleno de un trazado.
#[derive(Debug, Clone)]
pub struct FillShape {
    edges: Vec<Edge>,
    index: BoxIndex,
}

impl FillShape {
    /// Construye la forma de relleno.
    ///
    /// Las cúbicas se aplanan en el espacio del trazado con un error máximo de
    /// `2e-6` veces la diagonal de la caja del trazado. Los subtrazados abiertos
    /// se cierran para rellenar.
    pub fn new(segments: impl Iterator<Item = Segment>) -> Result<Self, Error> {
        let segments: Vec<Segment> = segments.collect();
        let bbox = path_bbox(&segments);
        let tolerance = flatten_tolerance(bbox);
        let mut edges: Vec<Edge> = Vec::new();
        let mut active: Option<(Point, Point)> = None;
        let mut pending: Option<Point> = None;
        let mut cubic_points: Vec<Point> = Vec::new();

        let finish_open = |active: &mut Option<(Point, Point)>, edges: &mut Vec<Edge>| {
            if let Some((start, current)) = active.take()
                && current != start
            {
                edges.push(Edge {
                    a: current,
                    b: start,
                });
            }
        };

        for segment in segments {
            match segment {
                Segment::Move(p) => {
                    finish_open(&mut active, &mut edges);
                    pending = None;
                    active = Some((p, p));
                }
                Segment::Line(p) => {
                    if active.is_none() {
                        let start = pending.take().unwrap_or(p);
                        active = Some((start, start));
                    }
                    if let Some((_, current)) = active.as_mut()
                        && *current != p
                    {
                        edges.push(Edge { a: *current, b: p });
                        *current = p;
                    }
                }
                Segment::Cubic(c1, c2, p) => {
                    if active.is_none() {
                        let start = pending.take().unwrap_or(p);
                        active = Some((start, start));
                    }
                    let (_, current) = active.as_mut().expect("subtrazado activo");
                    let from = *current;
                    cubic_points.clear();
                    flatten_cubic_points(from, c1, c2, p, tolerance, &mut cubic_points);
                    for q in cubic_points.drain(..) {
                        if q != *current {
                            edges.push(Edge { a: *current, b: q });
                            *current = q;
                        }
                    }
                }
                Segment::Close => {
                    if let Some((start, current)) = active.take() {
                        if current != start {
                            edges.push(Edge {
                                a: current,
                                b: start,
                            });
                        }
                        pending = Some(start);
                    }
                }
            }
        }
        finish_open(&mut active, &mut edges);

        let boxes: Vec<Rect> = edges.iter().map(|e| Rect::from_points(e.a, e.b)).collect();
        let index = BoxIndex::new(&boxes);
        Ok(Self { edges, index })
    }

    /// Escribe en `out` (vaciándolo antes) los tramos de índices de muestra que están dentro:
    /// ordenados, disjuntos y no vacíos.
    pub fn cover(
        &self,
        run: &Run<'_>,
        rule: FillRule,
        scratch: &mut Scratch,
        out: &mut Vec<Range<usize>>,
    ) {
        out.clear();
        let n = run.t.len();
        if n == 0 {
            return;
        }
        // Siempre a cero entre llamadas: así cada una solo toca lo suyo, y
        // un trazado pequeño no paga el ancho de la fila.
        if scratch.crossings.len() < n {
            scratch.crossings.resize(n, 0);
        }
        let (mut first, mut past) = (n, 0);
        let last_t = run.t[n - 1];
        let ox = run.origin.x;
        let oy = run.origin.y;
        let dx = run.dir.x;
        let dy = run.dir.y;
        let inv_dir_sq = 1.0 / (dx * dx + dy * dy);
        let edges = &self.edges;
        let t = run.t;
        {
            let diffs = &mut scratch.crossings;
            let side = |p: Point| dx * (p.y - oy) - dy * (p.x - ox);
            self.index.query(
                run.origin,
                run.dir,
                f64::NEG_INFINITY,
                last_t,
                |edge_index| {
                    let edge = edges[edge_index];
                    let sa = side(edge.a);
                    let sb = side(edge.b);
                    let sa_positive = sa >= 0.0;
                    let sb_positive = sb >= 0.0;
                    if sa_positive == sb_positive {
                        return;
                    }
                    let sign: i32 = if sa_positive { 1 } else { -1 };
                    // El cruce se calcula con los mismos lados que deciden que lo hay:
                    // con signos opuestos, `s` queda en [0, 1] y el punto pertenece a la arista.
                    let s = sa / (sa - sb);
                    let px = edge.a.x + s * (edge.b.x - edge.a.x);
                    let py = edge.a.y + s * (edge.b.y - edge.a.y);
                    let crossing_t = ((px - ox) * dx + (py - oy) * dy) * inv_dir_sq;
                    let index = first_greater(t, crossing_t);
                    if index < n {
                        diffs[index] += sign;
                        first = first.min(index);
                        past = past.max(index + 1);
                    }
                },
            );
        }

        let mut winding = 0i32;
        let mut inside = false;
        let mut start = 0usize;
        let touched = scratch
            .crossings
            .iter_mut()
            .enumerate()
            .take(past)
            .skip(first);
        for (i, delta) in touched {
            winding += std::mem::take(delta);
            let now = match rule {
                FillRule::NonZero => winding != 0,
                FillRule::EvenOdd => winding & 1 != 0,
            };
            if now && !inside {
                start = i;
                inside = true;
            } else if !now && inside {
                out.push(start..i);
                inside = false;
            }
        }
        if inside {
            out.push(start..n);
        }
    }
}

/// Primera posición con `t[i] > x`; devuelve `t.len()` si ninguna lo supera.
///
/// `partition_point` hace una búsqueda binaria sin ramas sobre el corte
/// ordenado, que es lo que importa cuando llegan cientos de miles de cruces
/// en orden arbitrario.
#[inline(always)]
fn first_greater(t: &[f64], x: f64) -> usize {
    t.partition_point(|&v| v <= x)
}
