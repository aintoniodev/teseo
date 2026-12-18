//! Trazo analítico de un trazado, con extremos, uniones y guiones.

use super::index::BoxIndex;
use super::path::{flatten_cubic_points, flatten_tolerance, path_bbox};
use super::{Run, Scratch, cross, dot};
use crate::error::Error;
use crate::geom::{Point, Rect};
use crate::scene::{LineCap, LineJoin, Segment, StrokeStyle};
use std::ops::Range;

/// Puntos de control de una unión o extremo cuadrangular; el máximo es 4.
#[derive(Debug, Clone, Copy)]
struct Poly {
    points: [Point; 4],
    len: u8,
}

/// Primitiva convexa del trazo sólido.
#[derive(Debug, Clone, Copy)]
enum Primitive {
    Poly(Poly),
    Circle {
        center: Point,
        radius: f64,
    },
    /// Disco cortado por dos semiplanos que pasan por el centro:
    /// `dot(p - center, normal) >= 0` para los dos normales.
    Sector {
        center: Point,
        radius: f64,
        normal1: Point,
        normal2: Point,
    },
}

impl Poly {
    fn new(points: &[Point]) -> Option<Self> {
        let len = points.len();
        if !(3..=4).contains(&len) {
            return None;
        }
        let origin = points[0];
        let mut area = 0.0;
        for i in 0..len {
            let a = points[i];
            let b = points[(i + 1) % len];
            let ax = a.x - origin.x;
            let ay = a.y - origin.y;
            let bx = b.x - origin.x;
            let by = b.y - origin.y;
            area += ax * by - ay * bx;
        }
        if area == 0.0 || !area.is_finite() {
            return None;
        }
        let mut out = [Point::default(); 4];
        if area > 0.0 {
            out[..len].copy_from_slice(&points[..len]);
        } else {
            for i in 0..len {
                out[i] = points[len - 1 - i];
            }
        }
        Some(Poly {
            points: out,
            len: len as u8,
        })
    }
}

impl Primitive {
    fn poly(points: &[Point]) -> Option<Self> {
        Poly::new(points).map(Primitive::Poly)
    }

    fn bbox(&self) -> Rect {
        match *self {
            Primitive::Poly(poly) => {
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for p in &poly.points[..poly.len as usize] {
                    min_x = min_x.min(p.x);
                    min_y = min_y.min(p.y);
                    max_x = max_x.max(p.x);
                    max_y = max_y.max(p.y);
                }
                Rect::new(min_x, min_y, max_x, max_y)
            }
            Primitive::Circle { center, radius } | Primitive::Sector { center, radius, .. } => {
                Rect::new(
                    center.x - radius,
                    center.y - radius,
                    center.x + radius,
                    center.y + radius,
                )
            }
        }
    }

    /// Intervalo de `t` en el que la recta cae dentro de la primitiva.
    fn clip(
        &self,
        ox: f64,
        oy: f64,
        dx: f64,
        dy: f64,
        t_min: f64,
        t_max: f64,
    ) -> Option<(f64, f64)> {
        match *self {
            Primitive::Poly(poly) => clip_polygon(&poly, ox, oy, dx, dy, t_min, t_max),
            Primitive::Circle { center, radius } => {
                clip_disk(center, radius, ox, oy, dx, dy, t_min, t_max)
            }
            Primitive::Sector {
                center,
                radius,
                normal1,
                normal2,
            } => {
                let (mut lo, mut hi) = clip_disk(center, radius, ox, oy, dx, dy, t_min, t_max)?;
                for normal in [normal1, normal2] {
                    let rel_x = ox - center.x;
                    let rel_y = oy - center.y;
                    let c0 = rel_x * normal.x + rel_y * normal.y;
                    let c1 = dx * normal.x + dy * normal.y;
                    if c1 > 0.0 {
                        lo = lo.max(-c0 / c1);
                    } else if c1 < 0.0 {
                        hi = hi.min(-c0 / c1);
                    } else if c0 < 0.0 {
                        return None;
                    }
                    if lo > hi {
                        return None;
                    }
                }
                Some((lo, hi))
            }
        }
    }

    /// Prueba de punto único con la misma aritmética que `clip` en `t_min == t_max == t`.
    #[inline(always)]
    fn clip_point(&self, ox: f64, oy: f64, dx: f64, dy: f64, t: f64) -> bool {
        match *self {
            Primitive::Poly(poly) => clip_polygon_point(&poly, ox, oy, dx, dy, t),
            _ => self.clip(ox, oy, dx, dy, t, t).is_some(),
        }
    }
}

/// Igual que `clip_polygon` con `t_min == t_max == t`, sin mantener el intervalo.
#[inline(always)]
fn clip_polygon_point(poly: &Poly, ox: f64, oy: f64, dx: f64, dy: f64, t: f64) -> bool {
    let n = poly.len as usize;
    for i in 0..n {
        let p = poly.points[i];
        let q = poly.points[(i + 1) % n];
        let ex = q.x - p.x;
        let ey = q.y - p.y;
        let c0 = ex * (oy - p.y) - ey * (ox - p.x);
        let c1 = ex * dy - ey * dx;
        if c1 > 0.0 {
            if -c0 / c1 > t {
                return false;
            }
        } else if c1 < 0.0 {
            if -c0 / c1 < t {
                return false;
            }
        } else if c0 < 0.0 {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn clip_disk(
    center: Point,
    radius: f64,
    ox: f64,
    oy: f64,
    dx: f64,
    dy: f64,
    t_min: f64,
    t_max: f64,
) -> Option<(f64, f64)> {
    let mx = ox - center.x;
    let my = oy - center.y;
    let a = dx * dx + dy * dy;
    if a == 0.0 {
        if mx * mx + my * my <= radius * radius {
            return Some((t_min, t_max));
        }
        return None;
    }
    let b = 2.0 * (mx * dx + my * dy);
    let c = mx * mx + my * my - radius * radius;
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let sqrt = disc.sqrt();
    let (t1, t2) = if sqrt == 0.0 {
        let t = -b / (2.0 * a);
        (t, t)
    } else {
        let q = -0.5 * (b + if b >= 0.0 { sqrt } else { -sqrt });
        let r1 = q / a;
        let r2 = c / q;
        if r1 <= r2 { (r1, r2) } else { (r2, r1) }
    };
    let lo = t1.max(t_min);
    let hi = t2.min(t_max);
    if lo <= hi { Some((lo, hi)) } else { None }
}

fn clip_polygon(
    poly: &Poly,
    ox: f64,
    oy: f64,
    dx: f64,
    dy: f64,
    t_min: f64,
    t_max: f64,
) -> Option<(f64, f64)> {
    let mut lo = t_min;
    let mut hi = t_max;
    let n = poly.len as usize;
    for i in 0..n {
        let p = poly.points[i];
        let q = poly.points[(i + 1) % n];
        let ex = q.x - p.x;
        let ey = q.y - p.y;
        let c0 = ex * (oy - p.y) - ey * (ox - p.x);
        let c1 = ex * dy - ey * dx;
        if c1 > 0.0 {
            let t = -c0 / c1;
            if t > lo {
                lo = t;
            }
        } else if c1 < 0.0 {
            let t = -c0 / c1;
            if t < hi {
                hi = t;
            }
        } else if c0 < 0.0 {
            return None;
        }
        if lo > hi {
            return None;
        }
    }
    Some((lo, hi))
}

#[derive(Debug, Clone)]
struct RawPiece {
    a: Point,
    b: Point,
    dir: Point,
    len: f64,
    same_curve_next: bool,
}

impl RawPiece {
    fn new(a: Point, b: Point, same_curve_next: bool) -> Self {
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len = dx.hypot(dy);
        Self {
            a,
            b,
            dir: Point::new(dx / len, dy / len),
            len,
            same_curve_next,
        }
    }
}

#[derive(Debug, Clone)]
struct RawSubpath {
    start: Point,
    pieces: Vec<RawPiece>,
    closed: bool,
    drawn: bool,
}

struct ActiveSubpath {
    start: Point,
    current: Point,
    pieces: Vec<RawPiece>,
    drawn: bool,
}

fn finish_active(active: &mut Option<ActiveSubpath>, out: &mut Vec<RawSubpath>) {
    if let Some(builder) = active.take() {
        out.push(RawSubpath {
            start: builder.start,
            pieces: builder.pieces,
            closed: false,
            drawn: builder.drawn,
        });
    }
}

fn build_subpaths(segments: &[Segment], tolerance: f64) -> Vec<RawSubpath> {
    let mut out = Vec::new();
    let mut active: Option<ActiveSubpath> = None;
    let mut pending: Option<Point> = None;
    let mut cubic_points: Vec<Point> = Vec::new();

    for segment in segments {
        match *segment {
            Segment::Move(p) => {
                finish_active(&mut active, &mut out);
                pending = None;
                active = Some(ActiveSubpath {
                    start: p,
                    current: p,
                    pieces: Vec::new(),
                    drawn: false,
                });
            }
            Segment::Line(p) => {
                if active.is_none() {
                    let start = pending.take().unwrap_or(p);
                    active = Some(ActiveSubpath {
                        start,
                        current: start,
                        pieces: Vec::new(),
                        drawn: false,
                    });
                }
                let builder = active.as_mut().expect("subtrazado activo");
                builder.drawn = true;
                if p != builder.current {
                    let piece = RawPiece::new(builder.current, p, false);
                    builder.pieces.push(piece);
                    builder.current = p;
                }
            }
            Segment::Cubic(c1, c2, p) => {
                if active.is_none() {
                    let start = pending.take().unwrap_or(p);
                    active = Some(ActiveSubpath {
                        start,
                        current: start,
                        pieces: Vec::new(),
                        drawn: false,
                    });
                }
                let builder = active.as_mut().expect("subtrazado activo");
                builder.drawn = true;
                cubic_points.clear();
                flatten_cubic_points(builder.current, c1, c2, p, tolerance, &mut cubic_points);
                let first_piece = builder.pieces.len();
                for q in cubic_points.drain(..) {
                    if q != builder.current {
                        let piece = RawPiece::new(builder.current, q, true);
                        builder.pieces.push(piece);
                        builder.current = q;
                    }
                }
                if let Some(last) = builder.pieces[first_piece..].last_mut() {
                    last.same_curve_next = false;
                }
            }
            Segment::Close => {
                if let Some(mut builder) = active.take() {
                    if builder.current != builder.start {
                        let piece = RawPiece::new(builder.current, builder.start, false);
                        builder.pieces.push(piece);
                        builder.current = builder.start;
                    }
                    let start = builder.start;
                    out.push(RawSubpath {
                        start,
                        pieces: builder.pieces,
                        closed: true,
                        // Cerrar sin tramos deja un subtrazado de un punto cerrado:
                        // ISO 32000, 8.5.3.2 lo pinta con extremo redondo.
                        drawn: true,
                    });
                    pending = Some(start);
                }
            }
        }
    }
    finish_active(&mut active, &mut out);
    out
}

fn add_segment_rect(primitives: &mut Vec<Primitive>, a: Point, b: Point, dir: Point, r: f64) {
    let nx = -dir.y * r;
    let ny = dir.x * r;
    let p0 = Point::new(a.x + nx, a.y + ny);
    let p1 = Point::new(b.x + nx, b.y + ny);
    let p2 = Point::new(b.x - nx, b.y - ny);
    let p3 = Point::new(a.x - nx, a.y - ny);
    if let Some(prim) = Primitive::poly(&[p0, p1, p2, p3]) {
        primitives.push(prim);
    }
}

fn add_cap(primitives: &mut Vec<Primitive>, vertex: Point, dir_out: Point, r: f64, cap: LineCap) {
    match cap {
        LineCap::Butt => {}
        LineCap::Round => primitives.push(Primitive::Circle {
            center: vertex,
            radius: r,
        }),
        LineCap::Square => {
            let nx = -dir_out.y * r;
            let ny = dir_out.x * r;
            let tip_x = vertex.x + dir_out.x * r;
            let tip_y = vertex.y + dir_out.y * r;
            let pts = [
                Point::new(vertex.x + nx, vertex.y + ny),
                Point::new(tip_x + nx, tip_y + ny),
                Point::new(tip_x - nx, tip_y - ny),
                Point::new(vertex.x - nx, vertex.y - ny),
            ];
            if let Some(prim) = Primitive::poly(&pts) {
                primitives.push(prim);
            }
        }
    }
}

fn zero_dot(point: Point, r: f64, cap: LineCap) -> Option<Primitive> {
    match cap {
        LineCap::Butt | LineCap::Square => None,
        LineCap::Round => Some(Primitive::Circle {
            center: point,
            radius: r,
        }),
    }
}

fn add_join(
    primitives: &mut Vec<Primitive>,
    vertex: Point,
    d1: Point,
    d2: Point,
    r: f64,
    join: LineJoin,
    miter_limit: f64,
) {
    let turn = cross(d1, d2);
    let cos_turn = dot(d1, d2);
    if turn == 0.0 {
        if cos_turn > 0.0 {
            return;
        }
        // Giro de 180 grados: el redondo añade medio disco hacia el lado de
        // `d1`; el bisel y el inglete no tienen zona exterior que rellenar.
        if join == LineJoin::Round {
            primitives.push(Primitive::Sector {
                center: vertex,
                radius: r,
                normal1: d1,
                normal2: d1,
            });
        }
        return;
    }
    let n1 = Point::new(-d1.y, d1.x);
    let n2 = Point::new(-d2.y, d2.x);
    let side = if turn > 0.0 { -1.0 } else { 1.0 };
    let outer1 = Point::new(vertex.x + n1.x * r * side, vertex.y + n1.y * r * side);
    let outer2 = Point::new(vertex.x + n2.x * r * side, vertex.y + n2.y * r * side);
    match join {
        // Solo el sector exterior entre los dos bordes. El resto del disco ya
        // lo cubren los rectángulos de los dos tramos cuando son largos, y no
        // debe asomar por detrás de un extremo ni en un hueco de guion.
        LineJoin::Round => primitives.push(Primitive::Sector {
            center: vertex,
            radius: r,
            normal1: d1,
            normal2: Point::new(-d2.x, -d2.y),
        }),
        LineJoin::Bevel => {
            if let Some(prim) = Primitive::poly(&[vertex, outer1, outer2]) {
                primitives.push(prim);
            }
        }
        LineJoin::Miter => {
            let cos_half = ((1.0 + cos_turn) * 0.5).max(0.0).sqrt();
            let ratio = if cos_half > 0.0 {
                1.0 / cos_half
            } else {
                f64::INFINITY
            };
            let denom = 1.0 + cos_turn;
            let can_miter =
                cos_half > 0.0 && ratio <= miter_limit && denom > 0.0 && denom.is_finite();
            if can_miter {
                let sx = (outer1.x - vertex.x) + (outer2.x - vertex.x);
                let sy = (outer1.y - vertex.y) + (outer2.y - vertex.y);
                let tip = Point::new(vertex.x + sx / denom, vertex.y + sy / denom);
                if tip.x.is_finite()
                    && tip.y.is_finite()
                    && let Some(prim) = Primitive::poly(&[vertex, outer1, tip, outer2])
                {
                    primitives.push(prim);
                    return;
                }
            }
            if let Some(prim) = Primitive::poly(&[vertex, outer1, outer2]) {
                primitives.push(prim);
            }
        }
    }
}

fn build_solid(
    subpaths: &[RawSubpath],
    r: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
) -> (Vec<Primitive>, BoxIndex) {
    let mut primitives: Vec<Primitive> = Vec::new();
    for subpath in subpaths {
        if subpath.pieces.is_empty() {
            if subpath.drawn
                && let Some(prim) = zero_dot(subpath.start, r, cap)
            {
                primitives.push(prim);
            }
            continue;
        }
        let pieces = &subpath.pieces;
        for piece in pieces {
            add_segment_rect(&mut primitives, piece.a, piece.b, piece.dir, r);
        }
        for i in 1..pieces.len() {
            let prev = &pieces[i - 1];
            let cur = &pieces[i];
            let kind = if prev.same_curve_next {
                LineJoin::Round
            } else {
                join
            };
            add_join(
                &mut primitives,
                cur.a,
                prev.dir,
                cur.dir,
                r,
                kind,
                miter_limit,
            );
        }
        if subpath.closed {
            let last = pieces.last().expect("subtrazado con tramos");
            let first = &pieces[0];
            add_join(
                &mut primitives,
                first.a,
                last.dir,
                first.dir,
                r,
                join,
                miter_limit,
            );
        } else {
            let first = &pieces[0];
            add_cap(
                &mut primitives,
                first.a,
                Point::new(-first.dir.x, -first.dir.y),
                r,
                cap,
            );
            let last = pieces.last().expect("subtrazado con tramos");
            add_cap(&mut primitives, last.b, last.dir, r, cap);
        }
    }
    let boxes: Vec<Rect> = primitives.iter().map(Primitive::bbox).collect();
    let index = BoxIndex::new(&boxes);
    (primitives, index)
}

/// Reduce `x` módulo `period` al intervalo `[0, period)`.
#[inline]
fn reduce_mod(x: f64, period: f64) -> f64 {
    let mut r = x % period;
    if r < 0.0 {
        r += period;
    }
    if r >= period {
        r = 0.0;
    }
    if r == 0.0 { 0.0 } else { r }
}

#[inline]
fn add_mod(a: f64, b: f64, period: f64) -> f64 {
    let mut s = a + b;
    if s >= period {
        s -= period;
    }
    if s >= period {
        s = 0.0;
    }
    if s == 0.0 { 0.0 } else { s }
}

/// Patrón de guiones normalizado a un periodo con intervalos de encendido.
#[derive(Debug, Clone)]
struct DashPattern {
    period: f64,
    offset: f64,
    on: Vec<(f64, f64)>,
    starts: Vec<f64>,
    ends: Vec<f64>,
}

enum PatternBuild {
    Solid,
    Dashed(DashPattern),
}

fn build_pattern(style: &StrokeStyle) -> Result<PatternBuild, Error> {
    let width = style.width;
    if width == 0.0 {
        return Err(Error::Unsupported("trazo de ancho cero".into()));
    }
    if !width.is_finite() || width <= 0.0 {
        return Err(Error::Invalid("ancho de trazo no válido".into()));
    }
    let raw = &style.dash;
    if raw.is_empty() {
        return Ok(PatternBuild::Solid);
    }
    if raw.iter().any(|&v| v < 0.0 || !v.is_finite()) {
        return Err(Error::Invalid(
            "el patrón de guiones tiene un valor negativo o no finito".into(),
        ));
    }
    if raw.iter().all(|&v| v == 0.0) {
        return Err(Error::Invalid(
            "todos los elementos del patrón de guiones son cero".into(),
        ));
    }
    if !style.dash_phase.is_finite() {
        return Err(Error::Invalid("fase de guiones no válida".into()));
    }
    let mut values = raw.clone();
    if values.len() % 2 == 1 {
        values.extend_from_slice(raw);
    }
    let period: f64 = values.iter().sum();
    if !period.is_finite() || period <= 0.0 {
        return Err(Error::Invalid("periodo de guiones no válido".into()));
    }
    if style.cap != LineCap::Butt && values.as_chunks::<2>().0.iter().any(|pair| pair[0] == 0.0) {
        return Err(Error::Unsupported(
            "guion de longitud cero con extremo redondo o cuadrado".into(),
        ));
    }
    let mut intervals: Vec<(f64, f64)> = Vec::new();
    let mut cursor = 0.0;
    let mut on_start: Option<f64> = None;
    let mut first_gap: Option<f64> = None;
    for pair in values.as_chunks::<2>().0 {
        let on = pair[0];
        let off = pair[1];
        if on > 0.0 {
            if on_start.is_none() {
                on_start = Some(cursor);
            }
            cursor += on;
        }
        if off > 0.0 {
            if let Some(a) = on_start.take() {
                intervals.push((a, cursor));
            }
            if first_gap.is_none() {
                first_gap = Some(cursor);
            }
            cursor += off;
        }
    }
    if let Some(a) = on_start {
        intervals.push((a, cursor));
    }
    let Some(gap_start) = first_gap else {
        return Ok(PatternBuild::Solid);
    };
    // Desplazamos el origen del patrón al centro de un hueco para que ningún
    // intervalo de encendido cruce el corte del periodo.
    let gap_len = values
        .as_chunks::<2>()
        .0
        .iter()
        .find_map(|pair| if pair[1] > 0.0 { Some(pair[1]) } else { None })
        .unwrap_or(0.0);
    let center = gap_start + gap_len * 0.5;
    let mut rotated: Vec<(f64, f64)> = Vec::with_capacity(intervals.len());
    for &(a, b) in &intervals {
        let len = b - a;
        let start = reduce_mod(a - center, period);
        let mut end = start + len;
        if end > period {
            end = period;
        }
        if end > start {
            rotated.push((start, end));
        }
    }
    rotated.sort_by(|x, y| x.0.total_cmp(&y.0));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(rotated.len());
    for (a, b) in rotated {
        if let Some(last) = merged.last_mut()
            && a <= last.1
        {
            if b > last.1 {
                last.1 = b;
            }
        } else {
            merged.push((a, b));
        }
    }
    let mut starts = Vec::with_capacity(merged.len());
    let mut ends = Vec::with_capacity(merged.len());
    for &(a, b) in &merged {
        starts.push(a);
        ends.push(if b >= period { 0.0 } else { b });
    }
    starts.sort_by(|x, y| x.total_cmp(y));
    ends.sort_by(|x, y| x.total_cmp(y));
    let offset = reduce_mod(reduce_mod(style.dash_phase, period) - center, period);
    Ok(PatternBuild::Dashed(DashPattern {
        period,
        offset,
        on: merged,
        starts,
        ends,
    }))
}

impl DashPattern {
    #[inline]
    fn local_at(&self, base_mod: f64, u: f64) -> f64 {
        add_mod(base_mod, reduce_mod(u, self.period), self.period)
    }

    #[inline]
    fn base_at_arc(&self, arc: f64) -> f64 {
        add_mod(
            reduce_mod(reduce_mod(arc, self.period), self.period),
            self.offset,
            self.period,
        )
    }

    #[inline]
    fn on_local(&self, local: f64) -> bool {
        let idx = self.on.partition_point(|iv| iv.0 <= local);
        if idx == 0 {
            return false;
        }
        let (a, b) = self.on[idx - 1];
        local >= a && local < b
    }

    #[inline]
    fn on_segment(&self, base_mod: f64, u: f64) -> bool {
        self.on_local(self.local_at(base_mod, u))
    }

    #[inline]
    fn on_arc(&self, arc: f64) -> bool {
        let local = add_mod(reduce_mod(arc, self.period), self.offset, self.period);
        self.on_local(local)
    }

    /// Estado justo antes de `local`: verdadero si `local` es (a, b].
    fn state_left_local(&self, local: f64) -> bool {
        if local == 0.0
            && let Some(&(_, b)) = self.on.last()
            && b >= self.period
        {
            return true;
        }
        let idx = self.on.partition_point(|iv| iv.0 <= local);
        if idx == 0 {
            return false;
        }
        let (a, b) = self.on[idx - 1];
        local > a && local <= b
    }

    fn state_left_arc(&self, arc: f64) -> bool {
        let local = add_mod(reduce_mod(arc, self.period), self.offset, self.period);
        self.state_left_local(local)
    }

    #[inline]
    fn next_event(&self, events: &[f64], base_mod: f64, x: f64) -> f64 {
        if events.is_empty() {
            return f64::INFINITY;
        }
        let local = self.local_at(base_mod, x);
        let idx = events.partition_point(|&v| v < local);
        if idx < events.len() {
            x + (events[idx] - local)
        } else {
            x + (self.period - local + events[0])
        }
    }

    #[inline]
    fn prev_event(&self, events: &[f64], base_mod: f64, x: f64) -> f64 {
        if events.is_empty() {
            return f64::NEG_INFINITY;
        }
        let local = self.local_at(base_mod, x);
        let idx = events.partition_point(|&v| v <= local);
        if idx > 0 {
            x - (local - events[idx - 1])
        } else {
            x - (local + self.period - events[events.len() - 1])
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DashSegment {
    a: Point,
    dir: Point,
    len: f64,
    base_mod: f64,
    open_start_on: bool,
    open_end_on: bool,
}

#[derive(Debug, Clone, Copy)]
struct ActivePrimitive {
    prim: Primitive,
    active: bool,
}

#[derive(Debug, Clone)]
enum Geometry {
    Solid {
        primitives: Vec<Primitive>,
        index: BoxIndex,
    },
    Dashed {
        pattern: DashPattern,
        segments: Vec<DashSegment>,
        joins: Vec<ActivePrimitive>,
        dots: Vec<ActivePrimitive>,
        index: BoxIndex,
    },
}

/// Rejilla de cajas de primitivas para consultar un punto sin recorrer el árbol.
#[derive(Debug, Clone)]
struct PointGrid {
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    inv_dx: f64,
    inv_dy: f64,
    nx: usize,
    ny: usize,
    boxes: Vec<Rect>,
    occupied: Vec<u64>,
    offsets: Vec<u32>,
    entries: Vec<u32>,
}

impl PointGrid {
    fn build(primitives: &[Primitive]) -> Option<Self> {
        if primitives.is_empty() {
            return None;
        }
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        let mut boxes: Vec<Rect> = primitives
            .iter()
            .map(|prim| {
                let rect = prim.bbox();
                x0 = x0.min(rect.x0());
                y0 = y0.min(rect.y0());
                x1 = x1.max(rect.x1());
                y1 = y1.max(rect.y1());
                rect
            })
            .collect();
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return None;
        }
        let span = (x1 - x0).max(y1 - y0).max(1.0);
        let pad = span * 1e-9;
        x0 -= pad;
        y0 -= pad;
        x1 += pad;
        y1 += pad;
        let width = x1 - x0;
        let height = y1 - y0;
        let target = (primitives.len() * 8).clamp(4096, 1_048_576) as f64;
        let nx = ((target * width / height).sqrt().round().clamp(1.0, 1024.0)) as usize;
        let ny = ((target * height / width).sqrt().round().clamp(1.0, 1024.0)) as usize;
        let inv_dx = nx as f64 / width;
        let inv_dy = ny as f64 / height;
        let total = nx * ny;
        let mut counts = vec![0u32; total];
        let cell_of = |pos: f64, origin: f64, inv: f64, cells: usize| -> usize {
            if cells <= 1 {
                return 0;
            }
            let scaled = ((pos - origin) * inv).floor();
            if scaled <= 0.0 {
                0
            } else if scaled >= (cells - 1) as f64 {
                cells - 1
            } else {
                scaled as usize
            }
        };
        for rect in &boxes {
            let ix0 = cell_of(rect.x0() - pad, x0, inv_dx, nx);
            let ix1 = cell_of(rect.x1() + pad, x0, inv_dx, nx);
            let iy0 = cell_of(rect.y0() - pad, y0, inv_dy, ny);
            let iy1 = cell_of(rect.y1() + pad, y0, inv_dy, ny);
            for iy in iy0.min(iy1)..=iy0.max(iy1) {
                for slot in counts
                    .iter_mut()
                    .take(iy * nx + ix0.max(ix1) + 1)
                    .skip(iy * nx + ix0.min(ix1))
                {
                    *slot += 1;
                }
            }
        }
        let mut offsets = Vec::with_capacity(total + 1);
        let mut acc = 0u32;
        for &count in &counts {
            offsets.push(acc);
            acc += count;
        }
        offsets.push(acc);
        let mut cursor = offsets[..total].to_vec();
        let mut entries = vec![0u32; acc as usize];
        for (raw, rect) in boxes.iter().enumerate() {
            let ix0 = cell_of(rect.x0() - pad, x0, inv_dx, nx);
            let ix1 = cell_of(rect.x1() + pad, x0, inv_dx, nx);
            let iy0 = cell_of(rect.y0() - pad, y0, inv_dy, ny);
            let iy1 = cell_of(rect.y1() + pad, y0, inv_dy, ny);
            for iy in iy0.min(iy1)..=iy0.max(iy1) {
                for slot in cursor
                    .iter_mut()
                    .take(iy * nx + ix0.max(ix1) + 1)
                    .skip(iy * nx + ix0.min(ix1))
                {
                    let pos = *slot as usize;
                    entries[pos] = raw as u32;
                    *slot += 1;
                }
            }
        }
        let mut occupied = vec![0u64; total.div_ceil(64)];
        for cell in 0..total {
            if offsets[cell + 1] > offsets[cell] {
                occupied[cell >> 6] |= 1u64 << (cell & 63);
            }
        }
        for rect in &mut boxes {
            *rect = Rect::new(
                rect.x0() - pad,
                rect.y0() - pad,
                rect.x1() + pad,
                rect.y1() + pad,
            );
        }
        Some(Self {
            x0,
            x1,
            y0,
            y1,
            inv_dx,
            inv_dy,
            nx,
            ny,
            boxes,
            occupied,
            offsets,
            entries,
        })
    }

    #[inline]
    fn contains_point(&self, px: f64, py: f64) -> bool {
        px >= self.x0 && px <= self.x1 && py >= self.y0 && py <= self.y1
    }

    #[inline]
    fn query_at(
        &self,
        primitives: &[Primitive],
        origin: Point,
        dir: Point,
        t: f64,
        px: f64,
        py: f64,
    ) -> bool {
        let ix = (((px - self.x0) * self.inv_dx) as usize).min(self.nx - 1);
        let iy = (((py - self.y0) * self.inv_dy) as usize).min(self.ny - 1);
        let cell = iy * self.nx + ix;
        if self.occupied[cell >> 6] & (1u64 << (cell & 63)) == 0 {
            return false;
        }
        let start = self.offsets[cell] as usize;
        let end = self.offsets[cell + 1] as usize;
        for &raw in &self.entries[start..end] {
            let rect = self.boxes[raw as usize];
            if px < rect.x0() || px > rect.x1() || py < rect.y0() || py > rect.y1() {
                continue;
            }
            if primitives[raw as usize].clip_point(origin.x, origin.y, dir.x, dir.y, t) {
                return true;
            }
        }
        false
    }
}

/// Trazo de un trazado, en el espacio del objeto (el grosor también está en ese espacio).
#[derive(Debug, Clone)]
pub struct StrokeShape {
    geometry: Geometry,
    half_width: f64,
    cap: LineCap,
    point_grid: Option<PointGrid>,
}

impl StrokeShape {
    /// Construye la forma del trazo.
    ///
    /// Las cúbicas se aplanan en el espacio del trazado con el mismo límite de
    /// error que el relleno: `2e-6` veces la diagonal de la caja del trazado.
    pub fn new(
        segments: impl Iterator<Item = Segment>,
        style: &StrokeStyle,
    ) -> Result<Self, Error> {
        let segments: Vec<Segment> = segments.collect();
        let bbox = path_bbox(&segments);
        // El trazo necesita algo más de precisión que el relleno: la dirección
        // de un tramo aplanado fija la orientación de extremos y uniones, y su
        // error angular va como la raíz de la tolerancia, no como la tolerancia.
        let tolerance = flatten_tolerance(bbox) * 0.04;
        Self::new_with_tolerance(segments.into_iter(), style, tolerance)
    }

    /// Construye la forma del trazo con una tolerancia de aplanado dada.
    pub fn new_with_tolerance(
        segments: impl Iterator<Item = Segment>,
        style: &StrokeStyle,
        tolerance: f64,
    ) -> Result<Self, Error> {
        let pattern_build = build_pattern(style)?;
        let segments: Vec<Segment> = segments.collect();
        let subpaths = build_subpaths(&segments, tolerance);
        let r = style.width * 0.5;
        let geometry = match pattern_build {
            PatternBuild::Solid => {
                let (primitives, index) =
                    build_solid(&subpaths, r, style.cap, style.join, style.miter_limit);
                Geometry::Solid { primitives, index }
            }
            PatternBuild::Dashed(pattern) => build_dashed(
                &subpaths,
                r,
                style.cap,
                style.join,
                style.miter_limit,
                pattern,
            ),
        };
        let point_grid = match &geometry {
            Geometry::Solid { primitives, .. } => PointGrid::build(primitives),
            Geometry::Dashed { .. } => None,
        };
        Ok(Self {
            geometry,
            half_width: r,
            cap: style.cap,
            point_grid,
        })
    }

    /// Caja que contiene todos los primitivos del trazo sólido.
    pub(crate) fn bounds(&self) -> Option<Rect> {
        if !matches!(self.geometry, Geometry::Solid { .. }) {
            return None;
        }
        let grid = self.point_grid.as_ref()?;
        Some(Rect::new(grid.x0, grid.y0, grid.x1, grid.y1))
    }

    /// Indica si la caja conservadora queda dentro de la rejilla del trazo sólido.
    pub(crate) fn grid_inside(&self, bb: &[f64; 4]) -> bool {
        let Geometry::Solid { .. } = &self.geometry else {
            return false;
        };
        let Some(grid) = &self.point_grid else {
            return false;
        };
        bb[0] >= grid.x0 && bb[1] <= grid.x1 && bb[2] >= grid.y0 && bb[3] <= grid.y1
    }

    /// Indica si la muestra única de `run` cae dentro del trazo.
    pub(crate) fn point_covered(
        &self,
        run: &Run<'_>,
        scratch: &mut Scratch,
        out: &mut Vec<Range<usize>>,
    ) -> bool {
        if run.t.len() != 1 {
            self.cover(run, scratch, out);
            return !out.is_empty();
        }
        match &self.geometry {
            Geometry::Solid { primitives, index } => {
                let t = run.t[0];
                if let Some(grid) = &self.point_grid {
                    let px = run.origin.x + run.dir.x * t;
                    let py = run.origin.y + run.dir.y * t;
                    return grid.contains_point(px, py)
                        && grid.query_at(primitives, run.origin, run.dir, t, px, py);
                }
                solid_cover(primitives, index, run, scratch, out);
                !out.is_empty()
            }
            Geometry::Dashed { .. } => {
                self.cover(run, scratch, out);
                !out.is_empty()
            }
        }
    }

    /// Como `point_covered` para un solo punto de cada carril activo de `mask`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn point_covered_many(
        &self,
        points: &[crate::geom::Point],
        origins: &[crate::geom::Point],
        dir: crate::geom::Point,
        xs: &[f64],
        mask: [u64; 2],
        scratch: &mut Scratch,
        out: &mut Vec<Range<usize>>,
    ) -> [u64; 2] {
        let mut result = [0u64; 2];
        let mut bits = [(mask[0], 0usize), (mask[1], 64usize)];
        for (word, base_lane) in &mut bits {
            let mut m = *word;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                m &= m - 1;
                let lane = *base_lane + bit;
                let origin = origins[lane];
                let t = xs[lane];
                let px = points[lane].x;
                let py = points[lane].y;
                let mut hit = false;
                match &self.geometry {
                    Geometry::Solid { primitives, .. } => {
                        if let Some(grid) = &self.point_grid {
                            if grid.contains_point(px, py) {
                                let ix = (((px - grid.x0) * grid.inv_dx) as usize).min(grid.nx - 1);
                                let iy = (((py - grid.y0) * grid.inv_dy) as usize).min(grid.ny - 1);
                                let cell = iy * grid.nx + ix;
                                if grid.occupied[cell >> 6] & (1u64 << (cell & 63)) != 0 {
                                    let start = grid.offsets[cell] as usize;
                                    let end = grid.offsets[cell + 1] as usize;
                                    for &raw in &grid.entries[start..end] {
                                        let rect = grid.boxes[raw as usize];
                                        if px < rect.x0()
                                            || px > rect.x1()
                                            || py < rect.y0()
                                            || py > rect.y1()
                                        {
                                            continue;
                                        }
                                        if primitives[raw as usize]
                                            .clip(origin.x, origin.y, dir.x, dir.y, t, t)
                                            .is_some()
                                        {
                                            hit = true;
                                            break;
                                        }
                                    }
                                }
                            }
                        } else {
                            let local = [t];
                            let run = Run {
                                origin,
                                dir,
                                t: &local,
                            };
                            if self.point_covered(&run, scratch, out) {
                                hit = true;
                            }
                        }
                    }
                    Geometry::Dashed { .. } => {
                        let local = [t];
                        let run = Run {
                            origin,
                            dir,
                            t: &local,
                        };
                        if self.point_covered(&run, scratch, out) {
                            hit = true;
                        }
                    }
                }
                if hit {
                    result[lane >> 6] |= 1u64 << (lane & 63);
                }
            }
        }
        result
    }

    /// Como `point_covered_many` para los primeros `points.len()` carriles contiguos.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn point_covered_all(
        &self,
        points: &[crate::geom::Point],
        origins: &[crate::geom::Point],
        dir: crate::geom::Point,
        xs: &[f64],
        inside: bool,
        scratch: &mut Scratch,
        out: &mut Vec<Range<usize>>,
    ) -> [u64; 2] {
        let mut result = [0u64; 2];
        if let Geometry::Solid { primitives, .. } = &self.geometry
            && let Some(grid) = &self.point_grid
        {
            if inside {
                let nx = grid.nx;
                let ny = grid.ny;
                let n = points.len();
                for lane in 0..n {
                    let p = points[lane];
                    let ix = (((p.x - grid.x0) * grid.inv_dx) as usize).min(nx - 1);
                    let iy = (((p.y - grid.y0) * grid.inv_dy) as usize).min(ny - 1);
                    let cell = iy * nx + ix;
                    if grid.occupied[cell >> 6] & (1u64 << (cell & 63)) == 0 {
                        continue;
                    }
                    let start = grid.offsets[cell] as usize;
                    let end = grid.offsets[cell + 1] as usize;
                    let origin = origins[lane];
                    let t = xs[lane];
                    let mut hit = false;
                    for &raw in &grid.entries[start..end] {
                        let rect = grid.boxes[raw as usize];
                        if p.x < rect.x0() || p.x > rect.x1() || p.y < rect.y0() || p.y > rect.y1()
                        {
                            continue;
                        }
                        if primitives[raw as usize].clip_point(origin.x, origin.y, dir.x, dir.y, t)
                        {
                            hit = true;
                            break;
                        }
                    }
                    if hit {
                        result[lane >> 6] |= 1u64 << (lane & 63);
                    }
                }
                return result;
            }
            let nx = grid.nx;
            let inv_dx = grid.inv_dx;
            let inv_dy = grid.inv_dy;
            let gx0 = grid.x0;
            let gy0 = grid.y0;
            let gx1 = grid.x1;
            let gy1 = grid.y1;
            let occupied = &grid.occupied;
            let offsets = &grid.offsets;
            let entries = &grid.entries;
            let boxes = &grid.boxes;
            let n = points.len();
            let mut i = 0usize;
            while i < n {
                let p0 = points[i];
                let p1 = points[(i + 1).min(n - 1)];
                let cells = crate::sys::grid_cells2(
                    [(p0.x, p0.y), (p1.x, p1.y)],
                    gx0,
                    gx1,
                    gy0,
                    gy1,
                    inv_dx,
                    inv_dy,
                    nx,
                    grid.ny,
                    false,
                );
                let count = if i + 1 < n { 2 } else { 1 };
                for (k, &cellu) in cells.iter().enumerate().take(count) {
                    if cellu == u64::MAX {
                        continue;
                    }
                    let lane = i + k;
                    let px = points[lane].x;
                    let py = points[lane].y;
                    let cell = cellu as usize;
                    if occupied[cell >> 6] & (1u64 << (cell & 63)) == 0 {
                        continue;
                    }
                    let start = offsets[cell] as usize;
                    let end = offsets[cell + 1] as usize;
                    let origin = origins[lane];
                    let t = xs[lane];
                    let mut hit = false;
                    for &raw in &entries[start..end] {
                        let rect = boxes[raw as usize];
                        if px < rect.x0() || px > rect.x1() || py < rect.y0() || py > rect.y1() {
                            continue;
                        }
                        if primitives[raw as usize].clip_point(origin.x, origin.y, dir.x, dir.y, t)
                        {
                            hit = true;
                            break;
                        }
                    }
                    if hit {
                        result[lane >> 6] |= 1u64 << (lane & 63);
                    }
                }
                i += 2;
            }
            return result;
        }
        for lane in 0..points.len() {
            let local = [xs[lane]];
            let run = Run {
                origin: origins[lane],
                dir,
                t: &local,
            };
            if self.point_covered(&run, scratch, out) {
                result[lane >> 6] |= 1u64 << (lane & 63);
            }
        }
        result
    }

    /// Escribe en `out` (vaciándolo antes) los tramos de índices de muestra que están dentro:
    /// ordenados, disjuntos y no vacíos.
    pub fn cover(&self, run: &Run<'_>, scratch: &mut Scratch, out: &mut Vec<Range<usize>>) {
        out.clear();
        let n = run.t.len();
        if n == 0 {
            return;
        }
        match &self.geometry {
            Geometry::Solid { primitives, index } => {
                solid_cover(primitives, index, run, scratch, out);
            }
            Geometry::Dashed {
                pattern,
                segments,
                joins,
                dots,
                index,
            } => {
                dashed_cover(
                    pattern,
                    segments,
                    joins,
                    dots,
                    index,
                    self.half_width,
                    self.cap,
                    run,
                    scratch,
                    out,
                );
            }
        }
    }
}

fn solid_cover(
    primitives: &[Primitive],
    index: &BoxIndex,
    run: &Run<'_>,
    scratch: &mut Scratch,
    out: &mut Vec<Range<usize>>,
) {
    let t = run.t;
    let n = t.len();
    let t_first = t[0];
    let t_last = t[n - 1];
    let ox = run.origin.x;
    let oy = run.origin.y;
    let dx = run.dir.x;
    let dy = run.dir.y;
    scratch.intervals.clear();
    {
        let intervals = &mut scratch.intervals;
        index.query(run.origin, run.dir, t_first, t_last, |index| {
            if let Some(interval) = primitives[index].clip(ox, oy, dx, dy, t_first, t_last) {
                intervals.push(interval);
            }
        });
    }
    let intervals = &mut scratch.intervals;
    intervals.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut write = 0usize;
    for read in 0..intervals.len() {
        let (a, b) = intervals[read];
        if write > 0 && a <= intervals[write - 1].1 {
            if b > intervals[write - 1].1 {
                intervals[write - 1].1 = b;
            }
        } else {
            intervals[write] = (a, b);
            write += 1;
        }
    }
    intervals.truncate(write);
    for &(a, b) in intervals.iter() {
        let start = t.partition_point(|&x| x < a);
        let end = t.partition_point(|&x| x <= b);
        if end > start {
            push_range(out, start..end);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dashed_cover(
    pattern: &DashPattern,
    segments: &[DashSegment],
    joins: &[ActivePrimitive],
    dots: &[ActivePrimitive],
    index: &BoxIndex,
    r: f64,
    cap: LineCap,
    run: &Run<'_>,
    scratch: &mut Scratch,
    out: &mut Vec<Range<usize>>,
) {
    if pattern.on.is_empty() {
        return;
    }
    let t = run.t;
    let n = t.len();
    let t_first = t[0];
    let t_last = t[n - 1];
    let ox = run.origin.x;
    let oy = run.origin.y;
    let dx = run.dir.x;
    let dy = run.dir.y;
    let ext = if cap == LineCap::Butt { 0.0 } else { r };
    scratch.candidates.clear();
    {
        let candidates = &mut scratch.candidates;
        index.query(Point::new(ox, oy), run.dir, t_first, t_last, |i| {
            candidates.push(i as u32);
        });
    }
    scratch.covered.clear();
    scratch.covered.resize(n, 0);
    let segment_count = segments.len();
    let join_count = joins.len();
    for &candidate in &scratch.candidates {
        let ci = candidate as usize;
        if ci < segment_count {
            let seg = &segments[ci];
            if let Some((a, b)) =
                clip_segment_extended(seg, r, ext, ox, oy, dx, dy, t_first, t_last)
            {
                let start = t.partition_point(|&x| x < a);
                let end = t.partition_point(|&x| x <= b);
                for sample in start..end {
                    if scratch.covered[sample] == 0 {
                        let p = Point::new(ox + dx * t[sample], oy + dy * t[sample]);
                        if dash_segment_covers(seg, pattern, cap, r, p) {
                            scratch.covered[sample] = 1;
                        }
                    }
                }
            }
        } else if ci < segment_count + join_count {
            let join = &joins[ci - segment_count];
            if join.active
                && let Some((a, b)) = join.prim.clip(ox, oy, dx, dy, t_first, t_last)
            {
                mark_samples(&mut scratch.covered, t, a, b);
            }
        } else {
            let dot = &dots[ci - segment_count - join_count];
            if dot.active
                && let Some((a, b)) = dot.prim.clip(ox, oy, dx, dy, t_first, t_last)
            {
                mark_samples(&mut scratch.covered, t, a, b);
            }
        }
    }
    let covered = &scratch.covered;
    let mut start = 0usize;
    while start < n {
        if covered[start] == 0 {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < n && covered[end] != 0 {
            end += 1;
        }
        push_range(out, start..end);
        start = end;
    }
}

#[inline]
fn mark_samples(covered: &mut [u8], t: &[f64], a: f64, b: f64) {
    let start = t.partition_point(|&x| x < a);
    let end = t.partition_point(|&x| x <= b);
    for slot in &mut covered[start..end] {
        *slot = 1;
    }
}

#[inline]
fn push_range(out: &mut Vec<Range<usize>>, range: Range<usize>) {
    if let Some(last) = out.last_mut()
        && last.end >= range.start
    {
        if range.end > last.end {
            last.end = range.end;
        }
    } else {
        out.push(range);
    }
}

fn segment_bbox(seg: &DashSegment, r: f64, ext: f64) -> Rect {
    let nx = -seg.dir.y * r;
    let ny = seg.dir.x * r;
    let back_x = seg.a.x - seg.dir.x * ext;
    let back_y = seg.a.y - seg.dir.y * ext;
    let front_x = seg.a.x + seg.dir.x * (seg.len + ext);
    let front_y = seg.a.y + seg.dir.y * (seg.len + ext);
    Rect::new(
        back_x.min(front_x) - nx.abs(),
        back_y.min(front_y) - ny.abs(),
        back_x.max(front_x) + nx.abs(),
        back_y.max(front_y) + ny.abs(),
    )
}

fn segment_polygon(seg: &DashSegment, r: f64, ext: f64) -> Option<Poly> {
    let nx = -seg.dir.y * r;
    let ny = seg.dir.x * r;
    let back_x = seg.a.x - seg.dir.x * ext;
    let back_y = seg.a.y - seg.dir.y * ext;
    let front_x = seg.a.x + seg.dir.x * (seg.len + ext);
    let front_y = seg.a.y + seg.dir.y * (seg.len + ext);
    let pts = [
        Point::new(back_x + nx, back_y + ny),
        Point::new(back_x - nx, back_y - ny),
        Point::new(front_x - nx, front_y - ny),
        Point::new(front_x + nx, front_y + ny),
    ];
    Poly::new(&pts)
}

#[allow(clippy::too_many_arguments)]
fn clip_segment_extended(
    seg: &DashSegment,
    r: f64,
    ext: f64,
    ox: f64,
    oy: f64,
    dx: f64,
    dy: f64,
    t_min: f64,
    t_max: f64,
) -> Option<(f64, f64)> {
    let poly = segment_polygon(seg, r, ext)?;
    clip_polygon(&poly, ox, oy, dx, dy, t_min, t_max)
}

/// Indica si una muestra cae dentro de la parte con guion de un tramo recto.
#[inline]
fn dash_segment_covers(
    seg: &DashSegment,
    pattern: &DashPattern,
    cap: LineCap,
    r: f64,
    p: Point,
) -> bool {
    let rel_x = p.x - seg.a.x;
    let rel_y = p.y - seg.a.y;
    let u = rel_x * seg.dir.x + rel_y * seg.dir.y;
    let v = seg.dir.x * rel_y - seg.dir.y * rel_x;
    if v.abs() > r {
        return false;
    }
    if u >= 0.0 && u <= seg.len && pattern.on_segment(seg.base_mod, u) {
        return true;
    }
    if cap == LineCap::Butt {
        return false;
    }
    let allowed = match cap {
        LineCap::Round => {
            let rem = r * r - v * v;
            if rem < 0.0 {
                return false;
            }
            rem.sqrt()
        }
        LineCap::Square => r,
        LineCap::Butt => 0.0,
    };
    let start_threshold = if u > 0.0 { u } else { 0.0 };
    let next_start = pattern.next_event(&pattern.starts, seg.base_mod, start_threshold);
    if next_start <= seg.len && next_start - u <= allowed {
        return true;
    }
    if seg.open_start_on && u <= 0.0 && -u <= allowed {
        return true;
    }
    let end_threshold = if u < seg.len { u } else { seg.len };
    let prev_end = pattern.prev_event(&pattern.ends, seg.base_mod, end_threshold);
    if prev_end >= 0.0 && u - prev_end <= allowed {
        return true;
    }
    if seg.open_end_on && u >= seg.len && u - seg.len <= allowed {
        return true;
    }
    false
}

fn build_dashed(
    subpaths: &[RawSubpath],
    r: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    pattern: DashPattern,
) -> Geometry {
    let ext = if cap == LineCap::Butt { 0.0 } else { r };
    let mut segments: Vec<DashSegment> = Vec::new();
    let mut joins: Vec<ActivePrimitive> = Vec::new();
    let mut dots: Vec<ActivePrimitive> = Vec::new();
    let mut join_buffer: Vec<Primitive> = Vec::new();

    for subpath in subpaths {
        if subpath.pieces.is_empty() {
            if subpath.drawn
                && let Some(prim) = zero_dot(subpath.start, r, cap)
            {
                let active = pattern.on_arc(0.0);
                dots.push(ActivePrimitive { prim, active });
            }
            continue;
        }
        let pieces = &subpath.pieces;
        let total_len: f64 = pieces.iter().map(|piece| piece.len).sum();
        let mut arc = 0.0;
        for (index, piece) in pieces.iter().enumerate() {
            let open_start_on = index == 0
                && pattern.on_arc(0.0)
                && !(subpath.closed && pattern.state_left_arc(total_len));
            let open_end_on = index + 1 == pieces.len()
                && pattern.state_left_arc(total_len)
                && !(subpath.closed && pattern.on_arc(0.0));
            let base_mod = pattern.base_at_arc(arc);
            let seg = DashSegment {
                a: piece.a,
                dir: piece.dir,
                len: piece.len,
                base_mod,
                open_start_on,
                open_end_on,
            };
            segments.push(seg);
            arc += piece.len;
        }
        let mut outgoing_arc = 0.0;
        for i in 0..pieces.len() {
            if i > 0 {
                let prev = &pieces[i - 1];
                let cur = &pieces[i];
                let kind = if prev.same_curve_next {
                    LineJoin::Round
                } else {
                    join
                };
                join_buffer.clear();
                add_join(
                    &mut join_buffer,
                    cur.a,
                    prev.dir,
                    cur.dir,
                    r,
                    kind,
                    miter_limit,
                );
                // La unión solo se pinta si el guion está activo a ambos lados
                // del vértice; si empieza o acaba justo ahí, son extremos de guion.
                let active = pattern.state_left_arc(outgoing_arc) && pattern.on_arc(outgoing_arc);
                for prim in join_buffer.drain(..) {
                    joins.push(ActivePrimitive { prim, active });
                }
            }
            outgoing_arc += pieces[i].len;
        }
        if subpath.closed {
            let last = pieces.last().expect("subtrazado con tramos");
            let first = &pieces[0];
            join_buffer.clear();
            add_join(
                &mut join_buffer,
                first.a,
                last.dir,
                first.dir,
                r,
                join,
                miter_limit,
            );
            let active = pattern.state_left_arc(total_len) && pattern.on_arc(0.0);
            for prim in join_buffer.drain(..) {
                joins.push(ActivePrimitive { prim, active });
            }
        }
    }
    let mut boxes: Vec<Rect> = Vec::with_capacity(segments.len() + joins.len() + dots.len());
    for seg in &segments {
        boxes.push(segment_bbox(seg, r, ext));
    }
    for join in &joins {
        boxes.push(join.prim.bbox());
    }
    for dot in &dots {
        boxes.push(dot.prim.bbox());
    }
    let index = BoxIndex::new(&boxes);
    Geometry::Dashed {
        pattern,
        segments,
        joins,
        dots,
        index,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Point;
    use crate::scene::{LineCap, LineJoin, Segment, StrokeStyle};

    fn style(width: f64, cap: LineCap, join: LineJoin, dash: Vec<f64>, phase: f64) -> StrokeStyle {
        StrokeStyle {
            width,
            cap,
            join,
            miter_limit: 10.0,
            dash,
            dash_phase: phase,
        }
    }

    fn segments(points: &[Point], closed: bool) -> Vec<Segment> {
        let mut out = vec![Segment::Move(points[0])];
        for &p in &points[1..] {
            out.push(Segment::Line(p));
        }
        if closed {
            out.push(Segment::Close);
        }
        out
    }

    fn covered(shape: &StrokeShape, p: Point) -> bool {
        let run = Run {
            origin: p,
            dir: Point::new(1.0, 0.0),
            t: &[0.0],
        };
        let mut scratch = Scratch::default();
        let mut ranges = Vec::new();
        shape.cover(&run, &mut scratch, &mut ranges);
        !ranges.is_empty()
    }

    #[test]
    fn round_join_is_the_outer_sector_only() {
        // Tramo entrante muy corto (0.2) y saliente más largo, con extremos
        // Butt y unión redonda de radio 1.
        let path = segments(
            &[
                Point::new(0.0, 0.0),
                Point::new(0.2, 0.0),
                Point::new(2.1, 1.0),
            ],
            false,
        );
        let shape = StrokeShape::new(
            path.into_iter(),
            &style(2.0, LineCap::Butt, LineJoin::Round, vec![], 0.0),
        )
        .expect("trazo");
        // Detrás del extremo Butt, dentro del disco de la unión pero fuera
        // del sector exterior: no debe pintarse.
        assert!(!covered(&shape, Point::new(-0.3, 0.2)));
        // Dentro del sector exterior de la unión redonda: debe pintarse.
        assert!(covered(&shape, Point::new(0.45, -0.6)));
    }

    struct GridRng(u64);

    impl GridRng {
        fn new(seed: u64) -> Self {
            Self(seed.max(1) ^ 0x9E37_79B9_7F4A_7C15)
        }

        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn grid_rosette_path() -> Vec<Segment> {
        let mut path = Vec::new();
        let center = Point::new(500.0, 500.0);
        path.push(Segment::Move(Point::new(500.0, 500.0)));
        for i in 0..40 {
            let a0 = std::f64::consts::TAU * (2.0 * i as f64) / 40.0;
            let a1 = std::f64::consts::TAU * (2.0 * i as f64 + 1.0) / 40.0;
            let p1 = Point::new(center.x + 120.0 * a1.cos(), center.y + 120.0 * a1.sin());
            let c = Point::new(center.x + 300.0 * a0.cos(), center.y + 300.0 * a0.sin());
            let c2 = Point::new(center.x + 220.0 * a1.cos(), center.y + 220.0 * a1.sin());
            path.push(Segment::Cubic(c, c2, p1));
        }
        path.push(Segment::Close);
        path
    }

    #[test]
    fn point_grid_matches_direct_cover() {
        let path = grid_rosette_path();
        let style = style(0.8, LineCap::Butt, LineJoin::Round, vec![], 0.0);
        let shape = StrokeShape::new(path.iter().copied(), &style).expect("trazo");
        let mut rng = GridRng::new(11);
        let mut sample_points: Vec<Point> = Vec::with_capacity(4000);
        if let Geometry::Solid { primitives, .. } = &shape.geometry {
            for prim in primitives.iter().take(1000) {
                let r = prim.bbox();
                sample_points.push(Point::new((r.x0() + r.x1()) * 0.5, (r.y0() + r.y1()) * 0.5));
            }
            for prim in primitives.iter().skip(1000).take(1000) {
                let r = prim.bbox();
                sample_points.push(Point::new(r.x0(), r.y0()));
            }
        }
        for seg in &path {
            if let Segment::Cubic(c1, c2, p) = *seg {
                sample_points.push(p);
                sample_points.push(Point::new((c1.x + c2.x) * 0.5, (c1.y + c2.y) * 0.5));
            }
        }
        let mut covered = 0usize;
        let mut out_direct = Vec::new();
        let mut out_fast = Vec::new();
        let mut scratch_direct = Scratch::default();
        let mut scratch_fast = Scratch::default();
        for index in 0..100_000usize {
            let (p, origin, dir, t) = if index < sample_points.len() {
                let p = sample_points[index];
                (p, p, Point::new(1.0, 0.0), 0.0)
            } else {
                let p = Point::new(-50.0 + rng.unit() * 1100.0, -50.0 + rng.unit() * 1100.0);
                let angle = rng.unit() * std::f64::consts::TAU;
                let dir = Point::new(angle.cos(), angle.sin());
                let t = if index % 3 == 0 { 0.0 } else { rng.unit() };
                let origin = Point::new(p.x - dir.x * t, p.y - dir.y * t);
                (p, origin, dir, t)
            };
            let run = Run {
                origin,
                dir,
                t: &[t],
            };
            shape.cover(&run, &mut scratch_direct, &mut out_direct);
            let direct = !out_direct.is_empty();
            let fast = shape.point_covered(&run, &mut scratch_fast, &mut out_fast);
            assert_eq!(
                fast, direct,
                "punto {p:?} origen {origin:?} dir {dir:?} t {t}"
            );
            if direct {
                covered += 1;
            }
        }
        assert!(covered > 100, "pocos puntos cubiertos: {covered}");
    }

    #[test]
    fn dash_endpoints_at_closed_closure_have_caps() {
        let square = [
            Point::new(0.0, 0.0),
            Point::new(4.0, 0.0),
            Point::new(4.0, 4.0),
            Point::new(0.0, 4.0),
        ];
        // Perímetro 16, periodo 7 con guion [3, 4].
        // Fase 1.5: encendido en el arco 0 y apagado justo antes del final:
        // el guion empieza en el cierre y lleva extremo cuadrado.
        let start_cap = StrokeShape::new(
            segments(&square, true).into_iter(),
            &style(1.0, LineCap::Square, LineJoin::Miter, vec![3.0, 4.0], 1.5),
        )
        .expect("trazo");
        assert!(covered(&start_cap, Point::new(-0.25, 0.1)));

        // Fase 6.5: apagado en el arco 0 y encendido justo antes del final:
        // el guion termina en el cierre y lleva extremo cuadrado.
        let end_cap = StrokeShape::new(
            segments(&square, true).into_iter(),
            &style(1.0, LineCap::Square, LineJoin::Miter, vec![3.0, 4.0], 6.5),
        )
        .expect("trazo");
        assert!(covered(&end_cap, Point::new(0.1, -0.25)));
    }
}
