//! Geometría provisional del modo exacto (por fuerza bruta).
//!
//! Este archivo se sustituirá entero por el definitivo. Solo reproduce las
//! firmas de la interfaz acordada.

use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{FillRule, LineCap, Segment, StrokeStyle};
use crate::shading::MeshVertex;
use std::ops::Range;

/// Muestras sobre una recta: punto_i = origin + dir * t[i], con t creciente.
#[derive(Clone, Copy)]
pub struct Run<'a> {
    pub origin: Point,
    pub dir: Point,
    pub t: &'a [f64],
}

impl<'a> Run<'a> {
    pub fn point(&self, i: usize) -> Point {
        Point::new(
            self.origin.x + self.dir.x * self.t[i],
            self.origin.y + self.dir.y * self.t[i],
        )
    }

    /// La misma serie de muestras vista en otro espacio. `t` no cambia.
    pub fn transform(&self, m: &Matrix) -> Run<'a> {
        Run {
            origin: m.apply(self.origin),
            dir: m.apply_vector(self.dir),
            t: self.t,
        }
    }

    pub fn slice(&self, range: Range<usize>) -> Run<'a> {
        Run {
            origin: self.origin,
            dir: self.dir,
            t: &self.t[range],
        }
    }
}

/// Índice espacial de cajas. Provisional: recorrido lineal de todas las cajas.
pub struct BoxIndex {
    boxes: Vec<Rect>,
}

impl BoxIndex {
    pub fn new(boxes: &[Rect]) -> Self {
        Self {
            boxes: boxes.to_vec(),
        }
    }

    pub fn query(
        &self,
        origin: Point,
        dir: Point,
        t_min: f64,
        t_max: f64,
        mut visit: impl FnMut(usize),
    ) {
        for (i, rect) in self.boxes.iter().enumerate() {
            if let Some((a, b)) = line_rect_interval(origin, dir, rect, true)
                && a <= t_max
                && b >= t_min
            {
                visit(i);
            }
        }
    }
}

fn line_rect_interval(origin: Point, dir: Point, rect: &Rect, pad: bool) -> Option<(f64, f64)> {
    let margin = if pad {
        1e-9 * (1.0
            + rect.x0().abs()
            + rect.y0().abs()
            + rect.x1().abs()
            + rect.y1().abs()
            + origin.x.abs()
            + origin.y.abs())
    } else {
        0.0
    };
    let (x0, x1) = (rect.x0() - margin, rect.x1() + margin);
    let (y0, y1) = (rect.y0() - margin, rect.y1() + margin);
    let mut t0 = f64::NEG_INFINITY;
    let mut t1 = f64::INFINITY;
    if dir.x == 0.0 {
        if origin.x < x0 || origin.x > x1 {
            return None;
        }
    } else {
        let a = (x0 - origin.x) / dir.x;
        let b = (x1 - origin.x) / dir.x;
        let (mn, mx) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(mn);
        t1 = t1.min(mx);
    }
    if dir.y == 0.0 {
        if origin.y < y0 || origin.y > y1 {
            return None;
        }
    } else {
        let a = (y0 - origin.y) / dir.y;
        let b = (y1 - origin.y) / dir.y;
        let (mn, mx) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(mn);
        t1 = t1.min(mx);
    }
    if t0 > t1 { None } else { Some((t0, t1)) }
}

#[derive(Clone, Copy)]
struct Edge {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

fn add_edge(edges: &mut Vec<Edge>, a: Point, b: Point) {
    if a.x == b.x && a.y == b.y {
        return;
    }
    edges.push(Edge {
        x0: a.x,
        y0: a.y,
        x1: b.x,
        y1: b.y,
    });
}

const CUBIC_STEPS: usize = 32;

fn flatten_cubic(edges: &mut Vec<Edge>, p0: Point, c1: Point, c2: Point, p3: Point) {
    let mut prev = p0;
    for step in 1..=CUBIC_STEPS {
        let t = step as f64 / CUBIC_STEPS as f64;
        let u = 1.0 - t;
        let x =
            u * u * u * p0.x + 3.0 * u * u * t * c1.x + 3.0 * u * t * t * c2.x + t * t * t * p3.x;
        let y =
            u * u * u * p0.y + 3.0 * u * u * t * c1.y + 3.0 * u * t * t * c2.y + t * t * t * p3.y;
        let p = Point::new(x, y);
        add_edge(edges, prev, p);
        prev = p;
    }
}

/// Relleno de un trazado.
pub struct FillShape {
    edges: Vec<Edge>,
}

impl FillShape {
    pub fn new(segments: impl Iterator<Item = Segment>) -> Result<Self, Error> {
        let mut edges = Vec::new();
        let mut start = Point::default();
        let mut current = Point::default();
        let mut open = false;
        for segment in segments {
            match segment {
                Segment::Move(p) => {
                    if open {
                        add_edge(&mut edges, current, start);
                    }
                    start = p;
                    current = p;
                    open = true;
                }
                Segment::Line(p) => {
                    if !open {
                        start = current;
                        open = true;
                    }
                    add_edge(&mut edges, current, p);
                    current = p;
                }
                Segment::Cubic(c1, c2, p) => {
                    if !open {
                        start = current;
                        open = true;
                    }
                    flatten_cubic(&mut edges, current, c1, c2, p);
                    current = p;
                }
                Segment::Close => {
                    if open {
                        add_edge(&mut edges, current, start);
                        current = start;
                    }
                }
            }
        }
        if open {
            add_edge(&mut edges, current, start);
        }
        Ok(Self { edges })
    }

    pub fn cover(
        &self,
        run: &Run<'_>,
        rule: FillRule,
        _scratch: &mut Scratch,
        out: &mut Vec<Range<usize>>,
    ) {
        out.clear();
        let n = run.t.len();
        let mut range_start: Option<usize> = None;
        for i in 0..n {
            let p = run.point(i);
            let inside = self.contains(p, rule);
            match (inside, range_start) {
                (true, None) => range_start = Some(i),
                (false, Some(s)) => {
                    out.push(s..i);
                    range_start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = range_start {
            out.push(s..n);
        }
    }

    fn contains(&self, p: Point, rule: FillRule) -> bool {
        let mut winding = 0i32;
        let mut crossings = 0i32;
        for e in &self.edges {
            let crosses = (e.y0 <= p.y && e.y1 > p.y) || (e.y1 <= p.y && e.y0 > p.y);
            if !crosses {
                continue;
            }
            let x = e.x0 + (p.y - e.y0) * (e.x1 - e.x0) / (e.y1 - e.y0);
            if x > p.x {
                if e.y1 > e.y0 {
                    winding += 1;
                } else {
                    winding -= 1;
                }
                crossings += 1;
            }
        }
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => crossings % 2 != 0,
        }
    }
}

/// Trazo de un trazado, en el espacio del objeto (el grosor también está en ese espacio).
pub struct StrokeShape {
    segments: Vec<(Point, Point)>,
    half_width: f64,
}

impl StrokeShape {
    pub fn new(
        segments: impl Iterator<Item = Segment>,
        style: &StrokeStyle,
    ) -> Result<Self, Error> {
        if !style.dash.is_empty() {
            return Err(Error::Unsupported("trazo con guiones".into()));
        }
        if style.cap != LineCap::Butt {
            return Err(Error::Unsupported("extremo de trazo no Butt".into()));
        }
        let mut out = Vec::new();
        let mut start = Point::default();
        let mut current = Point::default();
        let mut open = false;
        for segment in segments {
            match segment {
                Segment::Move(p) => {
                    start = p;
                    current = p;
                    open = true;
                }
                Segment::Line(p) => {
                    if !open {
                        start = current;
                        open = true;
                    }
                    out.push((current, p));
                    current = p;
                }
                Segment::Cubic(c1, c2, p) => {
                    if !open {
                        start = current;
                        open = true;
                    }
                    let mut prev = current;
                    for step in 1..=CUBIC_STEPS {
                        let t = step as f64 / CUBIC_STEPS as f64;
                        let u = 1.0 - t;
                        let x = u * u * u * current.x
                            + 3.0 * u * u * t * c1.x
                            + 3.0 * u * t * t * c2.x
                            + t * t * t * p.x;
                        let y = u * u * u * current.y
                            + 3.0 * u * u * t * c1.y
                            + 3.0 * u * t * t * c2.y
                            + t * t * t * p.y;
                        let q = Point::new(x, y);
                        out.push((prev, q));
                        prev = q;
                    }
                    current = p;
                }
                Segment::Close => {
                    if open {
                        out.push((current, start));
                        current = start;
                    }
                }
            }
        }
        Ok(Self {
            segments: out,
            half_width: style.width.abs() * 0.5,
        })
    }

    pub fn cover(&self, run: &Run<'_>, _scratch: &mut Scratch, out: &mut Vec<Range<usize>>) {
        out.clear();
        let n = run.t.len();
        if self.half_width <= 0.0 {
            return;
        }
        let mut range_start: Option<usize> = None;
        for i in 0..n {
            let p = run.point(i);
            let inside = self.segments.iter().any(|&(a, b)| {
                let dx = b.x - a.x;
                let dy = b.y - a.y;
                let len2 = dx * dx + dy * dy;
                if len2 == 0.0 {
                    return false;
                }
                let u = ((p.x - a.x) * dx + (p.y - a.y) * dy) / len2;
                if !(0.0..=1.0).contains(&u) {
                    return false;
                }
                let qx = a.x + u * dx;
                let qy = a.y + u * dy;
                let d2 = (p.x - qx) * (p.x - qx) + (p.y - qy) * (p.y - qy);
                d2 <= self.half_width * self.half_width
            });
            match (inside, range_start) {
                (true, None) => range_start = Some(i),
                (false, Some(s)) => {
                    out.push(s..i);
                    range_start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = range_start {
            out.push(s..n);
        }
    }
}

/// Malla de Gouraud en retícula (sombreado tipo 5).
pub struct MeshShape {
    triangles: Vec<[usize; 3]>,
}

impl MeshShape {
    pub fn new(columns: u32, rows: u32, vertices: &[MeshVertex]) -> Result<Self, Error> {
        let columns = columns as usize;
        let rows = rows as usize;
        if columns == 0 || rows == 0 {
            return Err(Error::Invalid("malla con columnas o filas nulas".into()));
        }
        let expected = columns
            .checked_mul(rows)
            .ok_or_else(|| Error::Invalid("malla demasiado grande".into()))?;
        if vertices.len() != expected {
            return Err(Error::Invalid(format!(
                "la malla tiene {} vértices y se esperaban {expected}",
                vertices.len()
            )));
        }
        let mut triangles = Vec::new();
        if columns >= 2 && rows >= 2 {
            for r in 0..rows - 1 {
                for c in 0..columns - 1 {
                    let i00 = r * columns + c;
                    let i01 = r * columns + c + 1;
                    let i10 = (r + 1) * columns + c;
                    let i11 = (r + 1) * columns + c + 1;
                    triangles.push([i00, i01, i11]);
                    triangles.push([i00, i11, i10]);
                }
            }
        }
        Ok(Self { triangles })
    }

    pub fn color(
        &self,
        vertices: &[MeshVertex],
        run: &Run<'_>,
        _scratch: &mut Scratch,
        out: &mut [Option<[f32; 3]>],
    ) {
        out.fill(None);
        for (i, slot) in out.iter_mut().enumerate().take(run.t.len()) {
            let p = run.point(i);
            for tri in &self.triangles {
                let v0 = vertices[tri[0]];
                let v1 = vertices[tri[1]];
                let v2 = vertices[tri[2]];
                let x0 = f64::from(v0.x);
                let y0 = f64::from(v0.y);
                let x1 = f64::from(v1.x);
                let y1 = f64::from(v1.y);
                let x2 = f64::from(v2.x);
                let y2 = f64::from(v2.y);
                let denom = (y1 - y2) * (x0 - x2) + (x2 - x1) * (y0 - y2);
                if denom == 0.0 {
                    continue;
                }
                let w0 = ((y1 - y2) * (p.x - x2) + (x2 - x1) * (p.y - y2)) / denom;
                let w1 = ((y2 - y0) * (p.x - x2) + (x0 - x2) * (p.y - y2)) / denom;
                let w2 = 1.0 - w0 - w1;
                const EPS: f64 = 1e-9;
                if w0 >= -EPS && w1 >= -EPS && w2 >= -EPS {
                    let mut color = [0.0f32; 3];
                    for ch in 0..3 {
                        let c0 = f32::from(v0.color[ch]) / 255.0;
                        let c1 = f32::from(v1.color[ch]) / 255.0;
                        let c2 = f32::from(v2.color[ch]) / 255.0;
                        let value = (w0 as f32) * c0 + (w1 as f32) * c1 + (w2 as f32) * c2;
                        color[ch] = value.clamp(0.0, 1.0);
                    }
                    *slot = Some(color);
                    break;
                }
            }
        }
    }
}

/// Memoria de trabajo reutilizable, una por hilo.
#[derive(Default)]
pub struct Scratch;
