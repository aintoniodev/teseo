//! Figuras en píxeles y sus intervalos en cada subfila.

use super::polygon::{self, Edge, Polygon};

use crate::geom::{Matrix, Point};
use crate::render::fast::flatten::{self, Line, Region};
use crate::scene::{FillRule, PathId, PathRef, Scene, Segment};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

/// Subfilas de muestreo por píxel; a lo ancho la cobertura es exacta.
pub(super) const SUBROWS: usize = 4;
/// Distancia máxima, en píxeles, entre un trazado y el círculo que lo sustituye.
const CIRCLE_TOLERANCE: f64 = 0.02;
/// Muestras por cada curva al comprobar si es un círculo.
const ARC_SAMPLES: usize = 8;
/// Curvas como mucho de un trazado candidato a círculo.
const MAX_ARCS: usize = 16;

#[derive(Debug, Clone, Copy)]
pub(super) enum Shape {
    Empty,
    /// Rectángulo alineado con los ejes.
    Rect {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
    },
    Circle {
        cx: f64,
        cy: f64,
        r: f64,
    },
    Polygon(Polygon),
    /// Trazado cuyos lados no caben en el programa: se aplana en cada banda.
    Path {
        path: PathId,
        to_device: Matrix,
        rule: FillRule,
    },
}

/// Donde se preparan las figuras: la página y los lados de los polígonos.
pub(super) struct Outlines {
    page: Region,
    lines: Vec<Line>,
    pub edges: Vec<Edge>,
    /// Lados de toda la página, compartido entre quienes la preparan.
    used: Arc<AtomicUsize>,
}

impl Outlines {
    pub fn new(width: u32, height: u32) -> Self {
        Self::sharing(width, height, Arc::default())
    }

    pub fn sharing(width: u32, height: u32, used: Arc<AtomicUsize>) -> Self {
        Self {
            used,
            page: Region {
                x0: 0,
                y0: 0,
                x1: i32::try_from(width).unwrap_or(i32::MAX),
                y1: i32::try_from(height).unwrap_or(i32::MAX),
            },
            lines: Vec::new(),
            edges: Vec::new(),
        }
    }
}

impl Shape {
    pub fn new(
        scene: &Scene,
        path: PathId,
        to_device: &Matrix,
        rule: FillRule,
        outlines: &mut Outlines,
    ) -> Self {
        let Some(data) = scene.paths.get(path) else {
            return Shape::Empty;
        };
        Self::from_ref(data, path, to_device, rule, outlines)
    }

    pub(super) fn from_ref(
        data: PathRef<'_>,
        path: PathId,
        to_device: &Matrix,
        rule: FillRule,
        outlines: &mut Outlines,
    ) -> Self {
        if to_device.invert().is_none() {
            return Shape::Empty;
        }
        if let Some(shape) = circle_ref(data, to_device).or_else(|| rect_ref(data, to_device)) {
            return shape;
        }
        let Outlines {
            page,
            lines,
            edges,
            used,
        } = outlines;
        polygon::build(data, to_device, page, rule, lines, edges, used).map_or(
            Shape::Path {
                path,
                to_device: *to_device,
                rule,
            },
            Shape::Polygon,
        )
    }
}

/// Un solo subtrazado de cuatro lados que alternan horizontal y vertical.
fn rect_ref(data: PathRef<'_>, m: &Matrix) -> Option<Shape> {
    let mut points: Vec<Point> = Vec::with_capacity(5);
    for (i, segment) in data.segments().enumerate() {
        match segment {
            Segment::Move(p) if i == 0 => points.push(m.apply(p)),
            Segment::Line(p) if points.len() < 5 => points.push(m.apply(p)),
            Segment::Close => {}
            _ => return None,
        }
    }
    if points.len() == 5 && points[4] == points[0] {
        points.pop();
    }
    if points.len() != 4 {
        return None;
    }
    let horizontal = |i: usize| points[i].y == points[(i + 1) % 4].y;
    let vertical = |i: usize| points[i].x == points[(i + 1) % 4].x;
    let turns = (0..4).all(|i| {
        if i % 2 == 0 {
            horizontal(i)
        } else {
            vertical(i)
        }
    }) || (0..4).all(|i| {
        if i % 2 == 0 {
            vertical(i)
        } else {
            horizontal(i)
        }
    });
    if !turns {
        return None;
    }
    let (a, b) = (points[0], points[2]);
    Some(Shape::Rect {
        x0: a.x.min(b.x) as f32,
        y0: a.y.min(b.y) as f32,
        x1: a.x.max(b.x) as f32,
        y1: a.y.max(b.y) as f32,
    })
}

/// Muestras de un único subtrazado cerrado hecho solo de curvas.
fn arc_samples_ref(data: PathRef<'_>, m: &Matrix, out: &mut Vec<Point>) -> Option<()> {
    let mut current = None;
    let mut arcs = 0;
    for segment in data.segments() {
        match segment {
            Segment::Move(p) if current.is_none() => current = Some(m.apply(p)),
            Segment::Cubic(c1, c2, p) if arcs < MAX_ARCS => {
                let p0 = current?;
                let (c1, c2, p) = (m.apply(c1), m.apply(c2), m.apply(p));
                for k in 0..ARC_SAMPLES {
                    let t = k as f64 / ARC_SAMPLES as f64;
                    let u = 1.0 - t;
                    out.push(
                        p0 * (u * u * u)
                            + c1 * (3.0 * u * u * t)
                            + c2 * (3.0 * u * t * t)
                            + p * (t * t * t),
                    );
                }
                current = Some(p);
                arcs += 1;
            }
            Segment::Close => {}
            _ => return None,
        }
    }
    let end = current?;
    let start = *out.first()?;
    ((end - start).x.abs() <= CIRCLE_TOLERANCE && (end - start).y.abs() <= CIRCLE_TOLERANCE)
        .then_some(())
}

/// Centro de la circunferencia que pasa por tres puntos.
fn circumcenter(a: Point, b: Point, c: Point) -> Option<Point> {
    let (b, c) = (b - a, c - a);
    let d = 2.0 * (b.x * c.y - b.y * c.x);
    let (bb, cc) = (b.x * b.x + b.y * b.y, c.x * c.x + c.y * c.y);
    let center = Point::new((c.y * bb - b.y * cc) / d, (b.x * cc - c.x * bb) / d);
    (center.x.is_finite() && center.y.is_finite()).then(|| a + center)
}

/// El trazado, si no se aparta de un círculo y le da una sola vuelta.
fn circle_ref(data: PathRef<'_>, m: &Matrix) -> Option<Shape> {
    let mut samples = Vec::new();
    arc_samples_ref(data, m, &mut samples)?;
    let n = samples.len();
    let center = circumcenter(samples[0], samples[n / 3], samples[2 * n / 3])?;
    let r = (samples[0] - center).x.hypot((samples[0] - center).y);
    if !r.is_finite() || r <= 0.0 || r > 1.0e6 {
        return None;
    }
    let r2 = r * r;
    let mut turn = 0.0;
    for i in 0..n {
        let a = samples[i] - center;
        let b = samples[(i + 1) % n] - center;
        if ((a.x * a.x + a.y * a.y).sqrt() - r).abs() > CIRCLE_TOLERANCE {
            return None;
        }
        // Seno del paso: basta para contar vueltas si los pasos son cortos.
        // Un paso largo dejaría curva sin comprobar entre dos muestras.
        let step = (a.x * b.y - a.y * b.x) / r2;
        if step.abs() > 0.3 || a.x * b.x + a.y * b.y <= 0.0 {
            return None;
        }
        turn += step;
    }
    ((turn.abs() - std::f64::consts::TAU).abs() < 0.1).then_some(Shape::Circle {
        cx: center.x,
        cy: center.y,
        r,
    })
}

/// Intervalos de una figura en las subfilas de una banda.
#[derive(Default)]
pub(super) struct Spans {
    pub rows: Vec<Vec<(f32, f32)>>,
    crossings: Vec<Vec<(f32, i32)>>,
    lines: Vec<Line>,
}

/// Altura en píxeles del centro de una subfila.
#[inline]
pub(super) fn sample_y(top: usize, row: usize) -> f64 {
    top as f64 + (row as f64 + 0.5) / SUBROWS as f64
}

impl Spans {
    /// Calcula en `rows` los intervalos de `shape` dentro de `[0, width]`.
    pub fn compute(&mut self, scene: &Scene, edges: &[Edge], shape: &Shape, region: &Region) {
        let top = region.y0 as usize;
        let count = region.height() as usize * SUBROWS;
        let width = region.x1 as f32;
        self.rows.resize_with(count, Vec::new);
        for row in &mut self.rows {
            row.clear();
        }
        match *shape {
            Shape::Empty => {}
            Shape::Rect { x0, y0, x1, y1 } => {
                let (x0, x1) = (x0.max(0.0), x1.min(width));
                for (i, row) in self.rows.iter_mut().enumerate() {
                    let y = sample_y(top, i) as f32;
                    if y >= y0 && y < y1 && x0 < x1 {
                        row.push((x0, x1));
                    }
                }
            }
            Shape::Circle { cx, cy, r } => {
                for (i, row) in self.rows.iter_mut().enumerate() {
                    let dy = sample_y(top, i) - cy;
                    let half = (r * r - dy * dy).sqrt();
                    let x0 = ((cx - half) as f32).max(0.0);
                    let x1 = ((cx + half) as f32).min(width);
                    if half > 0.0 && x0 < x1 {
                        row.push((x0, x1));
                    }
                }
            }
            Shape::Polygon(polygon) => {
                self.start(count);
                for edge in polygon.edges(edges) {
                    let slope = edge.slope;
                    let (y0, y1) = (edge.y0 - top as f32, edge.y1 - top as f32);
                    self.cross(count, (edge.x0, y0), y1, slope, edge.dir);
                }
                self.close(width, polygon.rule);
            }
            Shape::Path {
                path,
                to_device,
                rule,
            } => {
                if let Some(data) = scene.paths.get(path) {
                    flatten::flatten(data, &to_device, region, &mut self.lines);
                    self.start(count);
                    for i in 0..self.lines.len() {
                        let line = self.lines[i];
                        if line.y0 == line.y1 {
                            continue;
                        }
                        let slope = (line.x1 - line.x0) / (line.y1 - line.y0);
                        let (top, bottom, dir) = if line.y1 > line.y0 {
                            ((line.x0, line.y0), line.y1, 1)
                        } else {
                            ((line.x1, line.y1), line.y0, -1)
                        };
                        self.cross(count, top, bottom, slope, dir);
                    }
                    self.close(width, rule);
                }
            }
        }
    }

    fn start(&mut self, count: usize) {
        self.crossings.resize_with(count, Vec::new);
        for row in &mut self.crossings {
            row.clear();
        }
    }

    /// Apunta los cortes de un lado que baja de `(x0, y0)` hasta `y1` con las
    /// subfilas de la banda.
    fn cross(&mut self, count: usize, (x0, y0): (f32, f32), y1: f32, slope: f32, dir: i32) {
        let scale = SUBROWS as f32;
        let first = (y0 * scale - 0.5).ceil().max(0.0) as usize;
        let last = ((y1 * scale - 0.5).ceil().max(0.0) as usize).min(count);
        let rows = self.crossings.iter_mut().enumerate();
        for (i, row) in rows.take(last).skip(first) {
            let y = (i as f32 + 0.5) / scale;
            row.push((x0 + (y - y0) * slope, dir));
        }
    }

    /// Aplica la regla de relleno. Un tramo que sigue abierto al final llega
    /// hasta el borde: los lados de más a la derecha no se guardan.
    fn close(&mut self, width: f32, rule: FillRule) {
        for (cross, row) in self.crossings.iter_mut().zip(&mut self.rows) {
            cross.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0i32;
            let mut start = 0.0;
            for &(x, dir) in cross.iter() {
                let before = inside(winding, rule);
                winding += dir;
                match (before, inside(winding, rule)) {
                    (false, true) => start = x,
                    (true, false) if x > start => row.push((start, x)),
                    _ => {}
                }
            }
            if inside(winding, rule) && width > start {
                row.push((start, width));
            }
        }
    }
}

pub(super) fn inside(winding: i32, rule: FillRule) -> bool {
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => winding & 1 != 0,
    }
}
