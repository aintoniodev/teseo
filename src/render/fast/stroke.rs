//! Trazo del camino rápido: contornos de ida y vuelta, uniones, extremos y
//! guiones.
//!
//! El contorno se construye en el espacio del trazado y después se transforma
//! con `to_device`, de modo que las uniones y los extremos redondos se
//! deforman igual que el resto de la figura.

use super::flatten::emit_clipped;
pub use super::flatten::{Line, Region};
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::scene::{LineCap, LineJoin, PathRef, Segment, StrokeStyle};

/// Tolerancia radial de los arcos redondos, en píxeles de dispositivo.
mod overlap;
mod rows;

const ARC_TOLERANCE: f64 = 0.004;
/// Error máximo de aplanado de una cúbica de trazo, en píxeles de dispositivo.
const STROKE_TOLERANCE: f64 = super::flatten::FLATTEN_TOLERANCE * 0.25;
/// Giro máximo absoluto entre tramos seguidos de una curva, en radianes.
const MAX_CURVE_TURN: f64 = 0.02;
const MAX_DASHES: usize = 4_000_000;
/// Periodo, en píxeles, por debajo del cual los guiones no se ven y el trazo
/// se dibuja como un tono: ahí el tono difiere de lo exacto menos que la
/// tolerancia estricta.
const FINE_PERIOD: f64 = 1.0 / 16.0;
const MAX_CURVE_SEGMENTS: usize = 1_000_000;

#[derive(Debug, Clone, Copy)]
struct Piece {
    a: Point,
    b: Point,
    /// Dirección de la cuerda; sirve para interpolar y para los tramos rectos.
    dir: Point,
    /// Tangente verdadera de la curva en `a`.
    start_dir: Point,
    /// Tangente verdadera de la curva en `b`.
    end_dir: Point,
    len: f64,
    /// La unión con el tramo siguiente pertenece a la misma curva aplanada.
    curve_next: bool,
}

impl Piece {
    fn new(a: Point, b: Point, curve_next: bool) -> Option<Self> {
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len = dx.hypot(dy);
        if len <= 0.0 || !len.is_finite() {
            return None;
        }
        let dir = Point::new(dx / len, dy / len);
        Some(Self {
            a,
            b,
            dir,
            start_dir: dir,
            end_dir: dir,
            len,
            curve_next,
        })
    }
}

#[derive(Debug, Clone)]
struct Subpath {
    start: Point,
    pieces: Vec<Piece>,
    closed: bool,
    drawn: bool,
}

struct ActiveSubpath {
    start: Point,
    current: Point,
    pieces: Vec<Piece>,
    line_mode: bool,
    drawn: bool,
}

fn materialize_lines(builder: &mut ActiveSubpath, line_buf: &mut Vec<Point>) {
    if !builder.line_mode {
        return;
    }
    for pair in line_buf.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a != b
            && let Some(piece) = Piece::new(a, b, false)
        {
            builder.pieces.push(piece);
        }
    }
    line_buf.clear();
    builder.line_mode = false;
}

fn push_subpath(
    mut builder: ActiveSubpath,
    closed: bool,
    out: &mut Vec<Subpath>,
    to_device: &Matrix,
    region: &Region,
    margin: f64,
    line_buf: &mut Vec<Point>,
) {
    let mut min_x = builder.start.x.min(builder.current.x);
    let mut max_x = builder.start.x.max(builder.current.x);
    let mut min_y = builder.start.y.min(builder.current.y);
    let mut max_y = builder.start.y.max(builder.current.y);
    if builder.line_mode {
        for &p in line_buf.iter() {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
    }
    for piece in &builder.pieces {
        for p in [piece.a, piece.b] {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
    }
    let rect = crate::geom::Rect::new(
        min_x - margin,
        min_y - margin,
        max_x + margin,
        max_y + margin,
    );
    let dev = rect.transform_bbox(to_device);
    let finite = dev.x0().is_finite()
        && dev.y0().is_finite()
        && dev.x1().is_finite()
        && dev.y1().is_finite();
    let intersects = !(dev.x1() < region.x0 as f64
        || dev.x0() > region.x1 as f64
        || dev.y1() < region.y0 as f64
        || dev.y0() > region.y1 as f64);
    if !finite || intersects {
        materialize_lines(&mut builder, line_buf);
        out.push(Subpath {
            start: builder.start,
            pieces: builder.pieces,
            closed,
            drawn: builder.drawn,
        });
    }
}

fn finish_active(
    active: &mut Option<ActiveSubpath>,
    out: &mut Vec<Subpath>,
    to_device: &Matrix,
    region: &Region,
    margin: f64,
    line_buf: &mut Vec<Point>,
) {
    if let Some(builder) = active.take() {
        push_subpath(builder, false, out, to_device, region, margin, line_buf);
    }
}

fn matrix_max_scale(m: &Matrix) -> f64 {
    let col1 = m.a * m.a + m.b * m.b;
    let col2 = m.c * m.c + m.d * m.d;
    let cross = m.a * m.c + m.b * m.d;
    let tr = col1 + col2;
    let disc = ((col1 - col2) * (col1 - col2) + 4.0 * cross * cross).sqrt();
    let value = ((tr + disc) * 0.5).sqrt();
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

#[inline]
fn point_segment_distance_sq(p: Point, a: Point, b: Point) -> f64 {
    let ex = b.x - a.x;
    let ey = b.y - a.y;
    let len_sq = ex * ex + ey * ey;
    if len_sq == 0.0 {
        let dx = p.x - a.x;
        let dy = p.y - a.y;
        return dx * dx + dy * dy;
    }
    let t = (((p.x - a.x) * ex + (p.y - a.y) * ey) / len_sq).clamp(0.0, 1.0);
    let qx = a.x + ex * t;
    let qy = a.y + ey * t;
    let dx = p.x - qx;
    let dy = p.y - qy;
    dx * dx + dy * dy
}

/// Si las direcciones de los tres lados del polígono de control, sin contar
/// los nulos, se separan dos a dos como mucho el ángulo de tangente `tan`,
/// menor que un cuarto de vuelta.
fn turns_at_most(edges: [Point; 3], tan: f64) -> bool {
    let near = |a: Point, b: Point| {
        let null = (a.x == 0.0 && a.y == 0.0) || (b.x == 0.0 && b.y == 0.0);
        null || cross(a, b).abs() <= dot(a, b) * tan && dot(a, b) > 0.0
    };
    let [e0, e1, e2] = edges;
    near(e0, e1) && near(e1, e2) && near(e0, e2)
}

/// Aplana una cúbica de un trazo de forma adaptativa y con la tangente
/// verdadera en los dos extremos.
///
/// El tramo se parte mientras sus puntos de control se alejen de la cuerda más
/// que la tolerancia, o mientras la dirección de la tangente pueda girar más de
/// lo que admite el grosor: en el borde desplazado el error angular se ve
/// multiplicado por el radio.
#[allow(clippy::too_many_arguments)]
fn stroke_cubic_points(
    p0: Point,
    c1: Point,
    c2: Point,
    p3: Point,
    half_width: f64,
    max_scale: f64,
    out: &mut Vec<Point>,
    tangents: &mut Vec<Point>,
    lengths: &mut Vec<f64>,
) {
    out.clear();
    tangents.clear();
    lengths.clear();
    let tol_path = STROKE_TOLERANCE / max_scale.max(f64::MIN_POSITIVE);
    let tol_sq = tol_path * tol_path;
    let radius = half_width * max_scale;
    let max_turn = if radius > 0.0 && radius.is_finite() {
        (2.0 * STROKE_TOLERANCE / radius).min(0.5)
    } else {
        MAX_CURVE_TURN
    };
    let turn_tan = max_turn.tan();
    let mut stack: Vec<(u8, Point, Point, Point, Point)> = Vec::new();
    stack.push((0, p0, c1, c2, p3));
    let mut last = p0;
    let mut leaves = 0usize;
    while let Some((depth, a0, a1, a2, a3)) = stack.pop() {
        let e0 = Point::new(a1.x - a0.x, a1.y - a0.y);
        let e1 = Point::new(a2.x - a1.x, a2.y - a1.y);
        let e2 = Point::new(a3.x - a2.x, a3.y - a2.y);
        let flat = point_segment_distance_sq(a1, a0, a3) <= tol_sq
            && point_segment_distance_sq(a2, a0, a3) <= tol_sq;
        // El giro solo decide cuando el tramo ya es plano.
        let small_turn = flat && turns_at_most([e0, e1, e2], turn_tan);
        let can_split = depth < 48 && leaves.saturating_add(stack.len()) < MAX_CURVE_SEGMENTS;
        if small_turn || !can_split {
            leaves += 1;
            if a3 != last {
                out.push(a3);
                let chord = unit_from(a0, a3).unwrap_or(Point::new(1.0, 0.0));
                let tangent = cubic_end_dir(a0, a1, a2, a3).unwrap_or(chord);
                tangents.push(tangent);
                lengths.push(cubic_leaf_length(a0, a1, a2, a3));
                last = a3;
            }
            continue;
        }
        let p01 = Point::new((a0.x + a1.x) * 0.5, (a0.y + a1.y) * 0.5);
        let p12 = Point::new((a1.x + a2.x) * 0.5, (a1.y + a2.y) * 0.5);
        let p23 = Point::new((a2.x + a3.x) * 0.5, (a2.y + a3.y) * 0.5);
        let p012 = Point::new((p01.x + p12.x) * 0.5, (p01.y + p12.y) * 0.5);
        let p123 = Point::new((p12.x + p23.x) * 0.5, (p12.y + p23.y) * 0.5);
        let mid = Point::new((p012.x + p123.x) * 0.5, (p012.y + p123.y) * 0.5);
        let next = depth + 1;
        stack.push((next, mid, p123, p23, a3));
        stack.push((next, a0, p01, p012, mid));
    }
}

/// Dirección unitaria del vector `to - from`, o `None` si es nulo o no finito.
fn unit_from(from: Point, to: Point) -> Option<Point> {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let len = dx.hypot(dy);
    if len > 0.0 && len.is_finite() {
        Some(Point::new(dx / len, dy / len))
    } else {
        None
    }
}

/// Tangente de una cúbica en `t = 0`, saltando puntos de control repetidos.
fn cubic_start_dir(p0: Point, c1: Point, c2: Point, p3: Point) -> Option<Point> {
    [c1, c2, p3].into_iter().find_map(|p| unit_from(p0, p))
}

/// Tangente de una cúbica en `t = 1`, saltando puntos de control repetidos.
fn cubic_end_dir(p0: Point, c1: Point, c2: Point, p3: Point) -> Option<Point> {
    [c2, c1, p0].into_iter().find_map(|p| unit_from(p, p3))
}

/// Longitud de arco aproximada de una cúbica pequeña por Gauss-Legendre de 3 puntos.
fn cubic_leaf_length(p0: Point, c1: Point, c2: Point, p3: Point) -> f64 {
    let e0 = Point::new(c1.x - p0.x, c1.y - p0.y);
    let e1 = Point::new(c2.x - c1.x, c2.y - c1.y);
    let e2 = Point::new(p3.x - c2.x, p3.y - c2.y);
    let sqrt_3_5 = (3.0f64 / 5.0).sqrt();
    let nodes = [
        (0.5 - 0.5 * sqrt_3_5, 5.0 / 18.0),
        (0.5, 8.0 / 18.0),
        (0.5 + 0.5 * sqrt_3_5, 5.0 / 18.0),
    ];
    let mut length = 0.0;
    for (t, weight) in nodes {
        let u = 1.0 - t;
        let x = 3.0 * (u * u * e0.x + 2.0 * u * t * e1.x + t * t * e2.x);
        let y = 3.0 * (u * u * e0.y + 2.0 * u * t * e1.y + t * t * e2.y);
        length += weight * x.hypot(y);
    }
    length
}

fn build_subpaths(
    path: PathRef<'_>,
    half_width: f64,
    max_scale: f64,
    to_device: &Matrix,
    region: &Region,
    margin: f64,
    cull: bool,
) -> Vec<Subpath> {
    let mut out = Vec::new();
    let mut active: Option<ActiveSubpath> = None;
    let mut pending: Option<Point> = None;
    let mut line_buf: Vec<Point> = Vec::new();
    let mut cubic_points: Vec<Point> = Vec::new();
    let mut cubic_tangents: Vec<Point> = Vec::new();
    let mut cubic_lengths: Vec<f64> = Vec::new();

    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                finish_active(
                    &mut active,
                    &mut out,
                    to_device,
                    region,
                    margin,
                    &mut line_buf,
                );
                pending = None;
                line_buf.clear();
                line_buf.push(p);
                active = Some(ActiveSubpath {
                    start: p,
                    current: p,
                    pieces: Vec::new(),
                    line_mode: true,
                    drawn: false,
                });
            }
            Segment::Line(p) => {
                if active.is_none() {
                    let start = pending.take().unwrap_or(p);
                    line_buf.clear();
                    line_buf.push(start);
                    active = Some(ActiveSubpath {
                        start,
                        current: start,
                        pieces: Vec::new(),
                        line_mode: true,
                        drawn: false,
                    });
                }
                let builder = active.as_mut().expect("subtrazado activo");
                builder.drawn = true;
                if p != builder.current {
                    if builder.line_mode {
                        line_buf.push(p);
                        builder.current = p;
                    } else if let Some(piece) = Piece::new(builder.current, p, false) {
                        builder.pieces.push(piece);
                        builder.current = p;
                    }
                }
            }
            Segment::Cubic(c1, c2, p) => {
                if active.is_none() {
                    let start = pending.take().unwrap_or(p);
                    line_buf.clear();
                    line_buf.push(start);
                    active = Some(ActiveSubpath {
                        start,
                        current: start,
                        pieces: Vec::new(),
                        line_mode: true,
                        drawn: false,
                    });
                }
                let builder = active.as_mut().expect("subtrazado activo");
                builder.drawn = true;
                materialize_lines(builder, &mut line_buf);
                let from = builder.current;
                rows::cubic_points(
                    [from, c1, c2, p],
                    cull.then_some(rows::Rows {
                        to_device,
                        region,
                        margin,
                    }),
                    half_width,
                    max_scale,
                    &mut cubic_points,
                    &mut cubic_tangents,
                    &mut cubic_lengths,
                );
                let first = builder.pieces.len();
                let mut previous_tangent = cubic_start_dir(from, c1, c2, p);
                let mut last_point = from;
                for ((q, tangent), length) in cubic_points
                    .drain(..)
                    .zip(cubic_tangents.drain(..))
                    .zip(cubic_lengths.drain(..))
                {
                    last_point = q;
                    if q != builder.current
                        && let Some(mut piece) = Piece::new(builder.current, q, true)
                    {
                        if let Some(dir) = previous_tangent {
                            piece.start_dir = dir;
                        }
                        piece.end_dir = tangent;
                        if length.is_finite() && length >= piece.len {
                            piece.len = length;
                        }
                        builder.pieces.push(piece);
                        builder.current = q;
                    }
                    previous_tangent = Some(tangent);
                }
                builder.current = last_point;
                if let Some(last) = builder.pieces[first..].last_mut() {
                    last.curve_next = false;
                }
            }
            Segment::Close => {
                if let Some(mut builder) = active.take() {
                    if builder.line_mode {
                        if line_buf.last() != Some(&builder.start) {
                            line_buf.push(builder.start);
                        }
                        builder.current = builder.start;
                        builder.drawn = true;
                    } else if builder.current != builder.start
                        && let Some(piece) = Piece::new(builder.current, builder.start, false)
                    {
                        builder.pieces.push(piece);
                        builder.current = builder.start;
                        builder.drawn = true;
                    } else {
                        builder.drawn = true;
                    }
                    let start = builder.start;
                    push_subpath(
                        builder,
                        true,
                        &mut out,
                        to_device,
                        region,
                        margin,
                        &mut line_buf,
                    );
                    pending = Some(start);
                }
            }
        }
    }
    finish_active(
        &mut active,
        &mut out,
        to_device,
        region,
        margin,
        &mut line_buf,
    );
    out
}

#[derive(Debug, Clone)]
struct DashPattern {
    period: f64,
    phase: f64,
    on: Vec<(f64, f64)>,
    /// Posiciones de los guiones de longitud cero dentro del periodo, ya
    /// desplazadas como `on`. Solo hay alguno con extremo redondo o cuadrado.
    dots: Vec<f64>,
}

impl DashPattern {
    #[inline]
    fn is_on(&self, arc: f64) -> bool {
        let local = (arc + self.phase).rem_euclid(self.period);
        let idx = self.on.partition_point(|iv| iv.0 <= local);
        if idx == 0 {
            return false;
        }
        let (a, b) = self.on[idx - 1];
        local >= a && local < b
    }

    /// Estado justo antes de `arc`: verdadero si el punto cae en `(a, b]`.
    #[inline]
    fn state_left(&self, arc: f64) -> bool {
        let local = (arc + self.phase).rem_euclid(self.period);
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

    /// Longitud que sigue encendida desde `arc` hasta el próximo hueco.
    #[inline]
    fn on_remaining(&self, arc: f64) -> f64 {
        let local = (arc + self.phase).rem_euclid(self.period);
        let idx = self.on.partition_point(|iv| iv.0 <= local);
        if idx == 0 {
            return 0.0;
        }
        let (a, b) = self.on[idx - 1];
        if local >= a && local < b {
            b - local
        } else {
            0.0
        }
    }

    /// Longitud que lleva encendida justo antes de `arc` desde su inicio.
    #[inline]
    fn on_elapsed(&self, arc: f64) -> f64 {
        let local = (arc + self.phase).rem_euclid(self.period);
        if local == 0.0 {
            if let Some(&(a, b)) = self.on.last()
                && b >= self.period
            {
                return self.period - a;
            }
            return 0.0;
        }
        let idx = self.on.partition_point(|iv| iv.0 <= local);
        if idx == 0 {
            return 0.0;
        }
        let (a, b) = self.on[idx - 1];
        if local > a && local <= b {
            local - a
        } else {
            0.0
        }
    }
}

enum BuiltPattern {
    Solid,
    Dashed(DashPattern),
}

fn build_pattern(style: &StrokeStyle) -> Result<BuiltPattern, Error> {
    let width = style.width;
    if !width.is_finite() || width < 0.0 {
        return Err(Error::Invalid("ancho de trazo no válido".into()));
    }
    let raw = &style.dash;
    if raw.is_empty() {
        return Ok(BuiltPattern::Solid);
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
    let mut raw_dots: Vec<f64> = Vec::new();
    let mut intervals: Vec<(f64, f64)> = Vec::new();
    let mut cursor = 0.0f64;
    let mut on_start: Option<f64> = None;
    let mut first_gap_start = None;
    let mut first_gap_len = 0.0f64;
    for pair in values.as_chunks::<2>().0 {
        let on = pair[0];
        let off = pair[1];
        if on > 0.0 {
            if on_start.is_none() {
                on_start = Some(cursor);
            }
            cursor += on;
        } else if style.cap != LineCap::Butt {
            raw_dots.push(cursor);
        }
        if off > 0.0 {
            if let Some(start) = on_start.take() {
                intervals.push((start, cursor));
            }
            if first_gap_start.is_none() {
                first_gap_start = Some(cursor);
                first_gap_len = off;
            }
            cursor += off;
        }
    }
    if let Some(start) = on_start.take() {
        intervals.push((start, cursor));
    }
    let Some(gap_start) = first_gap_start else {
        return Ok(BuiltPattern::Solid);
    };
    let base = gap_start + first_gap_len * 0.5;
    let mut shifted: Vec<(f64, f64)> = Vec::with_capacity(intervals.len());
    for (a, b) in intervals {
        let len = b - a;
        let start = (a - base).rem_euclid(period);
        let mut end = start + len;
        if end > period {
            end = period;
        }
        if end > start {
            shifted.push((start, end));
        }
    }
    shifted.sort_by(|x, y| x.0.total_cmp(&y.0));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(shifted.len());
    for (a, b) in shifted {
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
    let phase = (style.dash_phase - base).rem_euclid(period);
    let mut dots: Vec<f64> = raw_dots
        .into_iter()
        .map(|c| (c - base).rem_euclid(period))
        .collect();
    dots.sort_by(f64::total_cmp);
    dots.dedup();
    Ok(BuiltPattern::Dashed(DashPattern {
        period,
        phase,
        on: merged,
        dots,
    }))
}

struct ArcConfig {
    r: f64,
    tol: f64,
    /// Coseno de un giro algo menor que el paso de un arco: por encima, el
    /// arco es un solo tramo y no hace falta medir el ángulo.
    one_step: f64,
}

impl ArcConfig {
    fn new(r: f64, tol: f64) -> Self {
        let max_step = 2.0 * (1.0 - tol / r).clamp(-1.0, 1.0).acos();
        let one_step = if r > tol && tol > 0.0 && max_step < 1.0 {
            (max_step * 0.999).cos()
        } else {
            f64::INFINITY
        };
        Self { r, tol, one_step }
    }

    fn segments(&self, angle: f64) -> usize {
        let a = angle.abs();
        if a <= 1e-12 {
            return 0;
        }
        if self.r <= self.tol || self.tol <= 0.0 {
            return 1;
        }
        let c = (1.0 - self.tol / self.r).clamp(-1.0, 1.0);
        let max_step = 2.0 * c.acos();
        if max_step <= 0.0 {
            return 1;
        }
        let n = (a / max_step).ceil();
        if !n.is_finite() || n <= 1.0 {
            1
        } else if n > 1_000_000.0 {
            1_000_000
        } else {
            n as usize
        }
    }

    fn circle_segments(&self) -> usize {
        if self.r <= self.tol || self.tol <= 0.0 {
            return 8;
        }
        let c = (1.0 - self.tol / self.r).clamp(-1.0, 1.0);
        let max_step = 2.0 * c.acos();
        if max_step <= 0.0 {
            return 8;
        }
        let n = (std::f64::consts::TAU / max_step).ceil();
        if !n.is_finite() || n <= 3.0 {
            3
        } else if n > 1_000_000.0 {
            1_000_000
        } else {
            n as usize
        }
    }
}

#[inline]
fn cross(a: Point, b: Point) -> f64 {
    a.x * b.y - a.y * b.x
}

#[inline]
fn dot(a: Point, b: Point) -> f64 {
    a.x * b.x + a.y * b.y
}

#[inline]
fn push_point(out: &mut Vec<Point>, p: Point) {
    if out.last() != Some(&p) {
        out.push(p);
    }
}

#[inline]
fn offset_point(vertex: Point, dir: Point, side: f64, r: f64) -> Point {
    Point::new(vertex.x - dir.y * r * side, vertex.y + dir.x * r * side)
}

#[allow(clippy::too_many_arguments)]
fn append_join(
    out: &mut Vec<Point>,
    prev: &Piece,
    cur: &Piece,
    vertex: Point,
    side: f64,
    r: f64,
    style: &StrokeStyle,
    arc: &ArcConfig,
    extra_rounds: &mut Vec<(Point, Point)>,
    closing: bool,
    collect_extra: bool,
) {
    let join = if prev.curve_next {
        LineJoin::Round
    } else {
        style.join
    };
    let (d1, d2) = if join == LineJoin::Miter {
        (prev.end_dir, cur.start_dir)
    } else {
        (prev.dir, cur.dir)
    };
    let turn = cross(d1, d2);
    let cos_turn = dot(d1, d2);
    let u1 = Point::new(-d1.y * side, d1.x * side);
    let o1 = Point::new(vertex.x + u1.x * r, vertex.y + u1.y * r);
    let o2 = offset_point(vertex, d2, side, r);
    if turn == 0.0 {
        if cos_turn > 0.0 {
            if !closing {
                push_point(out, o2);
            }
            return;
        }
        if join == LineJoin::Round && collect_extra {
            extra_rounds.push((vertex, d1));
        }
        push_point(out, vertex);
        if !closing {
            push_point(out, o2);
        }
        return;
    }
    let outer = if turn > 0.0 { side < 0.0 } else { side > 0.0 };
    if !outer {
        push_point(out, vertex);
        if !closing {
            push_point(out, o2);
        }
        return;
    }
    match join {
        LineJoin::Bevel => {
            if !closing {
                push_point(out, o2);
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
                cos_half > 0.0 && ratio <= style.miter_limit && denom > 0.0 && denom.is_finite();
            if can_miter {
                let tip = Point::new(
                    vertex.x + ((o1.x - vertex.x) + (o2.x - vertex.x)) / denom,
                    vertex.y + ((o1.y - vertex.y) + (o2.y - vertex.y)) / denom,
                );
                if tip.x.is_finite() && tip.y.is_finite() {
                    push_point(out, tip);
                    if !closing {
                        push_point(out, o2);
                    }
                    return;
                }
            }
            if !closing {
                push_point(out, o2);
            }
        }
        LineJoin::Round => {
            let u2 = Point::new(-d2.y * side, d2.x * side);
            if dot(u1, u2) > arc.one_step {
                if !closing {
                    push_point(out, o2);
                }
                return;
            }
            let delta = cross(u1, u2).atan2(dot(u1, u2));
            let n = arc.segments(delta);
            let count = if closing { n.saturating_sub(1) } else { n };
            let a0 = u1.y.atan2(u1.x);
            for k in 1..=count {
                if !closing && k == n {
                    push_point(out, o2);
                } else {
                    let ang = a0 + delta * (k as f64) / (n.max(1) as f64);
                    push_point(
                        out,
                        Point::new(vertex.x + r * ang.cos(), vertex.y + r * ang.sin()),
                    );
                }
            }
            if n == 0 && !closing {
                push_point(out, o2);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_open_side(
    pieces: &[Piece],
    side: f64,
    r: f64,
    style: &StrokeStyle,
    arc: &ArcConfig,
    out: &mut Vec<Point>,
    extra_rounds: &mut Vec<(Point, Point)>,
    collect_extra: bool,
) {
    out.clear();
    if pieces.is_empty() {
        return;
    }
    push_point(out, offset_point(pieces[0].a, pieces[0].dir, side, r));
    for (i, piece) in pieces.iter().enumerate() {
        if i > 0 {
            append_join(
                out,
                &pieces[i - 1],
                piece,
                piece.a,
                side,
                r,
                style,
                arc,
                extra_rounds,
                false,
                collect_extra,
            );
        }
        push_point(out, offset_point(piece.b, piece.dir, side, r));
    }
}

#[allow(clippy::too_many_arguments)]
fn build_closed_side(
    pieces: &[Piece],
    side: f64,
    r: f64,
    style: &StrokeStyle,
    arc: &ArcConfig,
    out: &mut Vec<Point>,
    extra_rounds: &mut Vec<(Point, Point)>,
    collect_extra: bool,
) {
    out.clear();
    if pieces.is_empty() {
        return;
    }
    push_point(out, offset_point(pieces[0].a, pieces[0].dir, side, r));
    push_point(out, offset_point(pieces[0].b, pieces[0].dir, side, r));
    for i in 1..pieces.len() {
        append_join(
            out,
            &pieces[i - 1],
            &pieces[i],
            pieces[i].a,
            side,
            r,
            style,
            arc,
            extra_rounds,
            false,
            collect_extra,
        );
        push_point(out, offset_point(pieces[i].b, pieces[i].dir, side, r));
    }
    append_join(
        out,
        pieces.last().expect("subtrazado con tramos"),
        &pieces[0],
        pieces[0].a,
        side,
        r,
        style,
        arc,
        extra_rounds,
        true,
        collect_extra,
    );
}

fn append_end_cap(contour: &mut Vec<Point>, piece: &Piece, r: f64, cap: LineCap, arc: &ArcConfig) {
    let b = piece.b;
    let d = piece.end_dir;
    let n = Point::new(-d.y, d.x);
    match cap {
        LineCap::Butt => {}
        LineCap::Square => {
            push_point(
                contour,
                Point::new(b.x + n.x * r + d.x * r, b.y + n.y * r + d.y * r),
            );
            push_point(
                contour,
                Point::new(b.x - n.x * r + d.x * r, b.y - n.y * r + d.y * r),
            );
        }
        LineCap::Round => {
            let delta = if cross(n, d) >= 0.0 {
                std::f64::consts::PI
            } else {
                -std::f64::consts::PI
            };
            let nseg = arc.segments(delta);
            let a0 = n.y.atan2(n.x);
            for k in 1..nseg {
                let ang = a0 + delta * (k as f64) / (nseg as f64);
                push_point(
                    contour,
                    Point::new(b.x + r * ang.cos(), b.y + r * ang.sin()),
                );
            }
        }
    }
}

fn append_start_cap(
    contour: &mut Vec<Point>,
    piece: &Piece,
    r: f64,
    cap: LineCap,
    arc: &ArcConfig,
) {
    let a = piece.a;
    let d = piece.start_dir;
    let n = Point::new(-d.y, d.x);
    match cap {
        LineCap::Butt => {}
        LineCap::Square => {
            push_point(
                contour,
                Point::new(a.x - n.x * r - d.x * r, a.y - n.y * r - d.y * r),
            );
            push_point(
                contour,
                Point::new(a.x + n.x * r - d.x * r, a.y + n.y * r - d.y * r),
            );
        }
        LineCap::Round => {
            let u_start = Point::new(-n.x, -n.y);
            let back = Point::new(-d.x, -d.y);
            let delta = if cross(u_start, back) >= 0.0 {
                std::f64::consts::PI
            } else {
                -std::f64::consts::PI
            };
            let nseg = arc.segments(delta);
            let a0 = u_start.y.atan2(u_start.x);
            for k in 1..nseg {
                let ang = a0 + delta * (k as f64) / (nseg as f64);
                push_point(
                    contour,
                    Point::new(a.x + r * ang.cos(), a.y + r * ang.sin()),
                );
            }
        }
    }
}

fn emit_polygon(poly: &[Point], to_device: &Matrix, region: &Region, out: &mut Vec<Line>) {
    let n = poly.len();
    if n < 3 {
        return;
    }
    let mut previous = to_device.apply(poly[n - 1]);
    for &point in poly {
        let current = to_device.apply(point);
        emit_clipped(previous, current, region, out);
        previous = current;
    }
}

fn append_circle(points: &mut Vec<Point>, center: Point, r: f64, arc: &ArcConfig) {
    let n = arc.circle_segments();
    for k in 0..n {
        let angle = -std::f64::consts::TAU * (k as f64) / (n as f64);
        points.push(Point::new(
            center.x + r * angle.cos(),
            center.y + r * angle.sin(),
        ));
    }
}

fn emit_circle(
    center: Point,
    r: f64,
    arc: &ArcConfig,
    poly: &mut Vec<Point>,
    to_device: &Matrix,
    region: &Region,
    out: &mut Vec<Line>,
) {
    poly.clear();
    append_circle(poly, center, r, arc);
    emit_polygon(poly, to_device, region, out);
}

/// Medio disco hacia `dir`, con la misma orientación horaria que `append_circle`.
fn append_half_disk(points: &mut Vec<Point>, center: Point, dir: Point, r: f64, arc: &ArcConfig) {
    let n = Point::new(-dir.y, dir.x);
    let start = n.y.atan2(n.x);
    let segments = arc.segments(std::f64::consts::PI).max(2);
    for k in 0..=segments {
        let angle = start - std::f64::consts::PI * (k as f64) / (segments as f64);
        points.push(Point::new(
            center.x + r * angle.cos(),
            center.y + r * angle.sin(),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_half_disk(
    center: Point,
    dir: Point,
    r: f64,
    arc: &ArcConfig,
    poly: &mut Vec<Point>,
    to_device: &Matrix,
    region: &Region,
    out: &mut Vec<Line>,
) {
    poly.clear();
    append_half_disk(poly, center, dir, r, arc);
    emit_polygon(poly, to_device, region, out);
}

struct StrokeContext<'a> {
    style: &'a StrokeStyle,
    to_device: &'a Matrix,
    region: &'a Region,
    r: f64,
    arc: ArcConfig,
    out: &'a mut Vec<Line>,
    poly: Vec<Point>,
    side_a: Vec<Point>,
    side_b: Vec<Point>,
    extra: Vec<(Point, Point)>,
}

impl<'a> StrokeContext<'a> {
    fn stroke_open(&mut self, pieces: &[Piece]) {
        if pieces.is_empty() {
            return;
        }
        self.extra.clear();
        build_open_side(
            pieces,
            1.0,
            self.r,
            self.style,
            &self.arc,
            &mut self.side_a,
            &mut self.extra,
            true,
        );
        build_open_side(
            pieces,
            -1.0,
            self.r,
            self.style,
            &self.arc,
            &mut self.side_b,
            &mut self.extra,
            false,
        );
        if self.side_a.len() < 2 || self.side_b.len() < 2 {
            return;
        }
        let contour = &mut self.poly;
        contour.clear();
        contour.extend_from_slice(&self.side_a);
        let last = pieces.last().expect("tramos");
        append_end_cap(contour, last, self.r, self.style.cap, &self.arc);
        contour.extend(self.side_b.iter().rev().copied());
        let first = &pieces[0];
        append_start_cap(contour, first, self.r, self.style.cap, &self.arc);
        emit_polygon(contour, self.to_device, self.region, self.out);
        let extras = std::mem::take(&mut self.extra);
        for &(center, dir) in &extras {
            emit_half_disk(
                center,
                dir,
                self.r,
                &self.arc,
                &mut self.poly,
                self.to_device,
                self.region,
                self.out,
            );
        }
        self.extra = extras;
    }

    fn stroke_closed(&mut self, pieces: &[Piece]) {
        if pieces.is_empty() {
            return;
        }
        self.extra.clear();
        build_closed_side(
            pieces,
            1.0,
            self.r,
            self.style,
            &self.arc,
            &mut self.side_a,
            &mut self.extra,
            true,
        );
        build_closed_side(
            pieces,
            -1.0,
            self.r,
            self.style,
            &self.arc,
            &mut self.side_b,
            &mut self.extra,
            false,
        );
        emit_polygon(&self.side_a, self.to_device, self.region, self.out);
        let reversed = &mut self.poly;
        reversed.clear();
        reversed.extend(self.side_b.iter().rev().copied());
        emit_polygon(reversed, self.to_device, self.region, self.out);
        let extras = std::mem::take(&mut self.extra);
        for &(center, dir) in &extras {
            emit_half_disk(
                center,
                dir,
                self.r,
                &self.arc,
                &mut self.poly,
                self.to_device,
                self.region,
                self.out,
            );
        }
        self.extra = extras;
    }

    /// Cuadrado del ancho del trazo con un lado paralelo a `dir`, con el mismo
    /// sentido que los contornos de `stroke_open`.
    fn stroke_square(&mut self, center: Point, dir: Point) {
        let n = Point::new(-dir.y * self.r, dir.x * self.r);
        let d = Point::new(dir.x * self.r, dir.y * self.r);
        self.poly.clear();
        for (sn, sd) in [(1.0, -1.0), (1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0)] {
            self.poly.push(Point::new(
                center.x + sn * n.x + sd * d.x,
                center.y + sn * n.y + sd * d.y,
            ));
        }
        emit_polygon(&self.poly, self.to_device, self.region, self.out);
    }

    fn stroke_dot(&mut self, center: Point) {
        emit_circle(
            center,
            self.r,
            &self.arc,
            &mut self.poly,
            self.to_device,
            self.region,
            self.out,
        );
    }
}

/// Segmento recortado a un rectángulo en coordenadas de dispositivo,
/// devolviendo los parámetros `[t0, t1]` dentro del tramo.
#[allow(clippy::too_many_arguments)]
fn clip_segment_params(
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
) -> Option<(f64, f64)> {
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    let dx = x1 - x0;
    let dy = y1 - y0;
    let checks = [
        (-dx, x0 - left),
        (dx, right - x0),
        (-dy, y0 - top),
        (dy, bottom - y0),
    ];
    for (p, q) in checks {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    if t0 <= t1 { Some((t0, t1)) } else { None }
}

fn extract_dash_pieces(
    pieces: &[Piece],
    cumulative: &[f64],
    s0: f64,
    s1: f64,
    out: &mut Vec<Piece>,
) {
    for (i, piece) in pieces.iter().enumerate() {
        let start = cumulative[i];
        let end = cumulative[i + 1];
        if end <= s0 {
            continue;
        }
        if start >= s1 {
            break;
        }
        let u0 = (s0 - start).max(0.0);
        let u1 = (s1 - start).min(piece.len);
        if u1 <= u0 {
            continue;
        }
        let dx = piece.b.x - piece.a.x;
        let dy = piece.b.y - piece.a.y;
        let t0 = u0 / piece.len;
        let t1 = u1 / piece.len;
        let a = Point::new(piece.a.x + dx * t0, piece.a.y + dy * t0);
        let b = Point::new(piece.a.x + dx * t1, piece.a.y + dy * t1);
        let length = u1 - u0;
        if length > 0.0 {
            let full = u0 <= 1e-12 && u1 >= piece.len - 1e-12;
            let at = |t: f64| {
                let x = piece.start_dir.x + (piece.end_dir.x - piece.start_dir.x) * t;
                let y = piece.start_dir.y + (piece.end_dir.y - piece.start_dir.y) * t;
                let len = x.hypot(y);
                if len > 0.0 && len.is_finite() {
                    Point::new(x / len, y / len)
                } else {
                    piece.start_dir
                }
            };
            let (dir, start_dir, end_dir) = if full {
                (piece.dir, piece.start_dir, piece.end_dir)
            } else {
                let cut_dir = if t0 <= 1e-12 {
                    at(t1)
                } else if t1 >= 1.0 - 1e-12 {
                    at(t0)
                } else {
                    at(0.5 * (t0 + t1))
                };
                (cut_dir, at(t0), at(t1))
            };
            let curve_next = piece.curve_next && u1 >= piece.len - 1e-12;
            out.push(Piece {
                a,
                b,
                dir,
                start_dir,
                end_dir,
                len: length,
                curve_next,
            });
        }
    }
}

/// Lo que comparten todos los pasos de un trazo ya reducido a subtrazados.
struct Frame<'a> {
    style: &'a StrokeStyle,
    to_device: &'a Matrix,
    region: &'a Region,
    r: f64,
    max_scale: f64,
    /// Píxeles por unidad de los guiones: difiere de `max_scale` en los trazos
    /// de ancho cero, que ya están en el dispositivo.
    dash_scale: f64,
}

/// Factor de opacidad con el que hay que pintar el contorno que devuelve
/// `stroke`. Es un tipo propio para que `stroke(…)?;` avise si se descarta.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone(pub f32);

/// Traza un camino con el estilo dado y añade a `out` los tramos del contorno
/// del trazo, ya transformados y recortados a la región. Devuelve el factor de
/// opacidad con el que hay que pintarlo: 1, salvo en los guiones de periodo de
/// 1/16 de píxel o menos, que se dibujan como un trazo continuo con la
/// proporción de guion como tono (el modelo de `ref_guiones` en
/// `medir/referencia.py` de pdf-arena).
pub fn stroke(
    path: PathRef<'_>,
    style: &StrokeStyle,
    to_device: &Matrix,
    region: &Region,
    out: &mut Vec<Line>,
) -> Result<Tone, Error> {
    out.clear();
    let built = build_pattern(style)?;
    if region.is_empty() {
        return Ok(Tone(1.0));
    }
    let max_scale = matrix_max_scale(to_device);
    if style.width == 0.0 {
        return stroke_hairline(path, style, &built, to_device, region, out);
    }
    let r = style.width * 0.5;
    let local_margin = r * style.miter_limit.abs().max(2.0)
        + STROKE_TOLERANCE / max_scale.max(f64::MIN_POSITIVE)
        + 1e-9;
    // Con guiones cuenta el largo exacto de cada curva: no se abrevia ninguna.
    let cull = matches!(built, BuiltPattern::Solid);
    let subpaths = build_subpaths(path, r, max_scale, to_device, region, local_margin, cull);
    let frame = Frame {
        style,
        to_device,
        region,
        r,
        max_scale,
        dash_scale: max_scale,
    };
    draw_subpaths(&frame, &subpaths, &built, out)
}

/// Dirección unitaria de un vector, o `None` si es nulo o no finito.
fn unit_vector(v: Point) -> Option<Point> {
    unit_from(Point::new(0.0, 0.0), v)
}

/// Lleva un tramo al dispositivo conservando su longitud de espacio de usuario,
/// que es la que mide los guiones.
fn piece_to_device(piece: &Piece, m: &Matrix) -> Option<Piece> {
    let a = m.apply(piece.a);
    let b = m.apply(piece.b);
    if a == b {
        return None;
    }
    Some(Piece {
        a,
        b,
        dir: unit_vector(m.apply_vector(piece.dir))?,
        start_dir: unit_vector(m.apply_vector(piece.start_dir))?,
        end_dir: unit_vector(m.apply_vector(piece.end_dir))?,
        len: piece.len,
        curve_next: piece.curve_next,
    })
}

/// Trazo de ancho cero: un píxel de dispositivo en cualquier dirección
/// (ISO 32000-1, 8.4.3.2). El contorno se construye ya en el dispositivo, con
/// radio medio píxel, y los guiones siguen medidos en el espacio de usuario.
fn stroke_hairline(
    path: PathRef<'_>,
    style: &StrokeStyle,
    built: &BuiltPattern,
    to_device: &Matrix,
    region: &Region,
    out: &mut Vec<Line>,
) -> Result<Tone, Error> {
    let max_scale = matrix_max_scale(to_device);
    if !max_scale.is_finite() || max_scale <= 0.0 {
        return Ok(Tone(1.0));
    }
    let miter = if style.miter_limit.is_finite() {
        style.miter_limit.abs().clamp(2.0, 1e4)
    } else {
        1e4
    };
    let pad = (0.5 * miter).ceil() as i32 + 2;
    let wide = Region {
        x0: region.x0.saturating_sub(pad),
        y0: region.y0.saturating_sub(pad),
        x1: region.x1.saturating_add(pad),
        y1: region.y1.saturating_add(pad),
    };
    let margin = STROKE_TOLERANCE / max_scale + 1e-9;
    let half = 0.5 / max_scale;
    let user = build_subpaths(path, half, max_scale, to_device, &wide, margin, false);
    let device: Vec<Subpath> = user
        .iter()
        .map(|sub| Subpath {
            start: to_device.apply(sub.start),
            pieces: sub
                .pieces
                .iter()
                .filter_map(|piece| piece_to_device(piece, to_device))
                .collect(),
            closed: sub.closed,
            drawn: sub.drawn,
        })
        .collect();
    let identity = Matrix::identity();
    let frame = Frame {
        style,
        to_device: &identity,
        region,
        r: 0.5,
        max_scale: 1.0,
        dash_scale: max_scale,
    };
    draw_subpaths(&frame, &device, built, out)
}

fn draw_subpaths(
    frame: &Frame<'_>,
    subpaths: &[Subpath],
    built: &BuiltPattern,
    out: &mut Vec<Line>,
) -> Result<Tone, Error> {
    let mut ctx = StrokeContext {
        style: frame.style,
        to_device: frame.to_device,
        region: frame.region,
        r: frame.r,
        arc: ArcConfig::new(frame.r, ARC_TOLERANCE / frame.max_scale),
        out,
        poly: Vec::new(),
        side_a: Vec::new(),
        side_b: Vec::new(),
        extra: Vec::new(),
    };
    match built {
        BuiltPattern::Solid => {
            stroke_solid(&mut ctx, subpaths, frame.style);
        }
        // Se decide por el periodo, antes de contar: todas las bandas de un
        // mismo trazo hacen lo mismo. Con subtrazados solapados el tono se
        // queda corto y se cortan los guiones de verdad. Límite conocido: un
        // solo subtrazado que vuelve sobre sí mismo sí lleva tono.
        BuiltPattern::Dashed(pattern)
            if pattern.period * frame.dash_scale <= FINE_PERIOD
                && !subpaths_overlap(frame, subpaths) =>
        {
            stroke_solid(&mut ctx, subpaths, frame.style);
            let r = frame.r * frame.max_scale / frame.dash_scale;
            let tone = dash_tone(pattern, frame.style.cap, r);
            return Ok(Tone(tone.clamp(0.0, 1.0) as f32));
        }
        BuiltPattern::Dashed(pattern) => {
            let mut dasher = Dasher {
                bounds: DashBounds::new(frame),
                ctx: &mut ctx,
                frame,
                pattern,
                scratch: DashScratch::default(),
            };
            for subpath in subpaths {
                dasher.subpath(subpath)?;
            }
        }
    }
    Ok(Tone(1.0))
}

/// ¿Hay subtrazados cuyas cajas de tinta se pisan?
fn subpaths_overlap(frame: &Frame<'_>, subpaths: &[Subpath]) -> bool {
    let pad = frame.r * frame.max_scale;
    let mut boxes: Vec<overlap::Bounds> = subpaths
        .iter()
        .filter(|sub| !sub.pieces.is_empty())
        .map(|sub| {
            let mut b = [f64::INFINITY, f64::INFINITY, -f64::INFINITY, -f64::INFINITY];
            for piece in &sub.pieces {
                for p in [piece.a, piece.b] {
                    let p = frame.to_device.apply(p);
                    b = [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)];
                }
            }
            [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad]
        })
        .collect();
    overlap::any_overlap(&mut boxes)
}

/// Caja de dispositivo que decide qué guiones merece la pena construir.
struct DashBounds {
    margin: f64,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl DashBounds {
    fn new(frame: &Frame<'_>) -> Self {
        let miter_margin = if frame.style.miter_limit.is_finite() {
            frame.style.miter_limit.max(1.0)
        } else {
            f64::INFINITY
        };
        let margin = if miter_margin.is_finite() {
            frame.r * frame.max_scale * miter_margin + super::flatten::FLATTEN_TOLERANCE + 2.0
        } else {
            f64::INFINITY
        };
        Self {
            margin,
            left: f64::from(frame.region.x0) - margin,
            top: f64::from(frame.region.y0) - margin,
            right: f64::from(frame.region.x1) + margin,
            bottom: f64::from(frame.region.y1) + margin,
        }
    }
}

#[derive(Default)]
struct DashScratch {
    pieces: Vec<Piece>,
    cumulative: Vec<f64>,
    candidates: Vec<(f64, f64)>,
    merged: Vec<(f64, f64)>,
    ranges: Vec<(f64, f64)>,
    dots: Vec<f64>,
    total_dashes: usize,
}

struct Dasher<'a, 'b> {
    ctx: &'b mut StrokeContext<'a>,
    frame: &'b Frame<'a>,
    pattern: &'b DashPattern,
    bounds: DashBounds,
    scratch: DashScratch,
}

impl Dasher<'_, '_> {
    fn subpath(&mut self, subpath: &Subpath) -> Result<(), Error> {
        let style = self.frame.style;
        if subpath.pieces.is_empty() {
            if subpath.drawn && style.cap == LineCap::Round && self.pattern.is_on(0.0) {
                self.ctx.stroke_dot(subpath.start);
            }
            return Ok(());
        }
        let cumulative = &mut self.scratch.cumulative;
        cumulative.clear();
        cumulative.push(0.0);
        let mut total = 0.0;
        for piece in &subpath.pieces {
            total += piece.len;
            cumulative.push(total);
        }
        if total <= 0.0 {
            return Ok(());
        }
        // Un solo guion que cubre todo el perímetro se traza como cerrado.
        if subpath.closed && self.pattern.is_on(0.0) && self.pattern.on_remaining(0.0) >= total {
            self.ctx.stroke_closed(&subpath.pieces);
            return Ok(());
        }
        if !self.find_visible(subpath, total) {
            return Ok(());
        }
        self.collect_ranges(total)?;
        self.collect_dots(total, subpath.closed)?;
        self.emit_dashes(subpath, total);
        for k in 0..self.scratch.dots.len() {
            self.emit_dot(subpath, self.scratch.dots[k]);
        }
        Ok(())
    }

    /// Rellena `merged` con los tramos de arco que tocan la región; falso si no hay.
    fn find_visible(&mut self, subpath: &Subpath, total: f64) -> bool {
        let to_device = self.frame.to_device;
        let bounds = &self.bounds;
        let scratch = &mut self.scratch;
        scratch.candidates.clear();
        if !bounds.margin.is_finite() {
            scratch.candidates.push((0.0, total));
        } else {
            for (i, piece) in subpath.pieces.iter().enumerate() {
                let a = to_device.apply(piece.a);
                let b = to_device.apply(piece.b);
                if let Some((t0, t1)) = clip_segment_params(
                    a.x,
                    a.y,
                    b.x,
                    b.y,
                    bounds.left,
                    bounds.top,
                    bounds.right,
                    bounds.bottom,
                ) {
                    let base = scratch.cumulative[i];
                    let lo = (base + t0 * piece.len).max(0.0);
                    let hi = (base + t1 * piece.len).min(total);
                    if hi >= lo {
                        scratch.candidates.push((lo, hi));
                    }
                }
            }
        }
        if scratch.candidates.is_empty() {
            return false;
        }
        scratch.candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        scratch.merged.clear();
        for &(a, b) in &scratch.candidates {
            if let Some(last) = scratch.merged.last_mut()
                && a <= last.1 + 1e-12
            {
                if b > last.1 {
                    last.1 = b;
                }
            } else {
                scratch.merged.push((a, b));
            }
        }
        true
    }

    /// Guiones de longitud positiva, como rangos de arco dentro de `[0, total]`.
    fn collect_ranges(&mut self, total: f64) -> Result<(), Error> {
        let pattern = self.pattern;
        let scratch = &mut self.scratch;
        scratch.ranges.clear();
        let phase = pattern.phase;
        let period = pattern.period;
        let mut upper_total: u128 = 0;
        for &(lo, hi) in &scratch.merged {
            let k_min = ((lo + phase - period) / period).floor() as i64 - 1;
            let k_max = ((hi + phase) / period).ceil() as i64 + 1;
            let periods = (k_max - k_min + 1).max(0) as u128;
            upper_total =
                upper_total.saturating_add(periods.saturating_mul(pattern.on.len() as u128));
            if upper_total > MAX_DASHES as u128 * 2 {
                return Err(too_many_dashes());
            }
            for k in k_min..=k_max {
                let offset = k as f64 * period;
                for &(a, b) in &pattern.on {
                    let s0 = a - phase + offset;
                    let s1 = b - phase + offset;
                    if s1 <= lo || s0 >= hi {
                        continue;
                    }
                    let c0 = s0.max(0.0);
                    let c1 = s1.min(total);
                    if c1 > c0 {
                        scratch.ranges.push((c0, c1));
                    }
                }
            }
        }
        scratch
            .ranges
            .sort_by(|x, y| x.0.total_cmp(&y.0).then_with(|| x.1.total_cmp(&y.1)));
        scratch.ranges.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        scratch.total_dashes += scratch.ranges.len();
        if scratch.total_dashes > MAX_DASHES {
            return Err(too_many_dashes());
        }
        Ok(())
    }

    /// Guiones de longitud cero: posiciones de arco visibles. En un subtrazado
    /// cerrado el final coincide con el principio y no se repite.
    fn collect_dots(&mut self, total: f64, closed: bool) -> Result<(), Error> {
        let pattern = self.pattern;
        let scratch = &mut self.scratch;
        scratch.dots.clear();
        if pattern.dots.is_empty() {
            return Ok(());
        }
        let (phase, period) = (pattern.phase, pattern.period);
        for &(lo, hi) in &scratch.merged {
            let k_min = ((lo + phase - period) / period).floor() as i64 - 1;
            let k_max = ((hi + phase) / period).ceil() as i64 + 1;
            let periods = (k_max - k_min + 1).max(0) as u128;
            let count = periods.saturating_mul(pattern.dots.len() as u128);
            if count.saturating_add(scratch.total_dashes as u128) > MAX_DASHES as u128 {
                return Err(too_many_dashes());
            }
            for k in k_min..=k_max {
                for &p in &pattern.dots {
                    let s = p - phase + k as f64 * period;
                    let inside = s >= 0.0 && (s < total || (!closed && s == total));
                    if inside && s >= lo && s <= hi {
                        scratch.dots.push(s);
                    }
                }
            }
        }
        scratch.dots.sort_by(f64::total_cmp);
        scratch.dots.dedup();
        scratch.total_dashes += scratch.dots.len();
        if scratch.total_dashes > MAX_DASHES {
            return Err(too_many_dashes());
        }
        Ok(())
    }

    fn emit_dashes(&mut self, subpath: &Subpath, total: f64) {
        let pattern = self.pattern;
        // Si el guion cruza el cierre, las dos partes son un solo guion unido
        // con la unión normal en el vértice de cierre, sin extremos.
        let head_end = pattern.on_remaining(0.0);
        let tail_start = total - pattern.on_elapsed(total);
        let wrap = subpath.closed
            && pattern.is_on(0.0)
            && pattern.state_left(total)
            && tail_start > 0.0
            && tail_start < total
            && head_end > 0.0
            && head_end < total;
        let scratch = &mut self.scratch;
        for &(s0, s1) in &scratch.ranges {
            if wrap && (s0 <= 0.0 || s1 >= total) {
                continue;
            }
            scratch.pieces.clear();
            extract_dash_pieces(
                &subpath.pieces,
                &scratch.cumulative,
                s0,
                s1,
                &mut scratch.pieces,
            );
            if !scratch.pieces.is_empty() {
                self.ctx.stroke_open(&scratch.pieces);
            }
        }
        if wrap {
            let visible = scratch
                .merged
                .iter()
                .any(|&(a, b)| (b > tail_start && a < total) || (b > 0.0 && a < head_end));
            if visible {
                scratch.pieces.clear();
                let cumulative = &scratch.cumulative;
                let joined = &mut scratch.pieces;
                extract_dash_pieces(&subpath.pieces, cumulative, tail_start, total, joined);
                extract_dash_pieces(&subpath.pieces, cumulative, 0.0, head_end, joined);
                if !joined.is_empty() {
                    self.ctx.stroke_open(joined);
                }
            }
        }
    }

    /// Un guion de longitud cero en el arco `s`: un círculo o un cuadrado del
    /// ancho del trazo, este orientado por la tangente (ISO 32000-1, 8.4.3.5).
    fn emit_dot(&mut self, subpath: &Subpath, s: f64) {
        let cumulative = &self.scratch.cumulative;
        let index = cumulative
            .partition_point(|&c| c <= s)
            .saturating_sub(1)
            .min(subpath.pieces.len() - 1);
        let piece = &subpath.pieces[index];
        let t = ((s - cumulative[index]) / piece.len).clamp(0.0, 1.0);
        let center = Point::new(
            piece.a.x + (piece.b.x - piece.a.x) * t,
            piece.a.y + (piece.b.y - piece.a.y) * t,
        );
        match self.frame.style.cap {
            LineCap::Round => self.ctx.stroke_dot(center),
            LineCap::Square => self.ctx.stroke_square(center, blend_dir(piece, t)),
            LineCap::Butt => {}
        }
    }
}

/// Tangente del tramo en el parámetro `t`, interpolada entre sus dos extremos.
fn blend_dir(piece: &Piece, t: f64) -> Point {
    let x = piece.start_dir.x + (piece.end_dir.x - piece.start_dir.x) * t;
    let y = piece.start_dir.y + (piece.end_dir.y - piece.start_dir.y) * t;
    unit_vector(Point::new(x, y)).unwrap_or(piece.start_dir)
}

/// Pasa por el trazo de cada subtrazado como si no tuviera guiones.
fn stroke_solid(ctx: &mut StrokeContext<'_>, subpaths: &[Subpath], style: &StrokeStyle) {
    for subpath in subpaths {
        if subpath.pieces.is_empty() {
            if subpath.drawn && style.cap == LineCap::Round {
                ctx.stroke_dot(subpath.start);
            }
            continue;
        }
        if subpath.closed {
            ctx.stroke_closed(&subpath.pieces);
        } else {
            ctx.stroke_open(&subpath.pieces);
        }
    }
}

fn too_many_dashes() -> Error {
    Error::Unsupported("demasiados guiones visibles".into())
}

/// Parte del periodo cubierta por los guiones con los extremos del trazo.
/// Con extremos redondos el alargamiento depende de la distancia al eje,
/// `√(r² − t²)`, y se promedia con ocho puntos sobre el ancho. `r` es medio
/// ancho en las unidades de los guiones.
fn dash_tone(pattern: &DashPattern, cap: LineCap, r: f64) -> f64 {
    match cap {
        LineCap::Butt => union_fraction(pattern, 0.0),
        LineCap::Square => union_fraction(pattern, r),
        LineCap::Round => {
            const POINTS: usize = 8;
            let sum: f64 = (0..POINTS)
                .map(|j| {
                    let t = r * (j as f64 + 0.5) / POINTS as f64;
                    union_fraction(pattern, (r * r - t * t).max(0.0).sqrt())
                })
                .sum();
            sum / POINTS as f64
        }
    }
}

/// Fracción del periodo que cubre la unión cíclica de los guiones alargados
/// `extension` por cada extremo.
fn union_fraction(pattern: &DashPattern, extension: f64) -> f64 {
    let period = pattern.period;
    let mut spans: Vec<(f64, f64)> =
        Vec::with_capacity(3 * (pattern.on.len() + pattern.dots.len()));
    for shift in [-period, 0.0, period] {
        for &(a, b) in &pattern.on {
            spans.push((a - extension + shift, b + extension + shift));
        }
        // Los guiones de longitud cero solo aportan sus extremos.
        for &p in &pattern.dots {
            spans.push((p - extension + shift, p + extension + shift));
        }
    }
    spans.sort_by(|x, y| x.0.total_cmp(&y.0));
    let (mut covered, mut end) = (0.0, f64::NEG_INFINITY);
    for (a, b) in spans {
        let (a, b) = (a.max(0.0).max(end), b.min(period));
        if b > a {
            covered += b - a;
        }
        end = end.max(b);
    }
    covered / period
}

#[cfg(test)]
mod tests {
    mod dense;
    use super::*;
    use crate::render::exact::geometry::{Run, Scratch, StrokeShape};
    use crate::render::fast::coverage::{Coverage, Rasterizer};
    use crate::scene::{FillRule, PathBuilder, PathStore};

    fn style(
        width: f64,
        cap: LineCap,
        join: LineJoin,
        miter_limit: f64,
        dash: Vec<f64>,
        dash_phase: f64,
    ) -> StrokeStyle {
        StrokeStyle {
            width,
            cap,
            join,
            miter_limit,
            dash,
            dash_phase,
        }
    }

    fn make_path(points: &[Vec<Point>], closed: bool) -> PathBuilder {
        let mut b = PathBuilder::new();
        for poly in points {
            if poly.is_empty() {
                continue;
            }
            b.move_to(poly[0]);
            for &p in &poly[1..] {
                b.line_to(p);
            }
            if closed {
                b.close();
            }
        }
        b
    }

    fn render_stroke(
        builder: &PathBuilder,
        style: &StrokeStyle,
        matrix: &Matrix,
        region: &Region,
    ) -> Result<Vec<u16>, Error> {
        let mut store = PathStore::new();
        let id = store.add(builder.clone().finish());
        let path = store.get(id).expect("trazado");
        let mut lines = Vec::new();
        assert_eq!(stroke(path, style, matrix, region, &mut lines)?, Tone(1.0));
        let mut rasterizer = Rasterizer::new();
        let mut cov = Coverage::new();
        rasterizer.fill(&lines, FillRule::NonZero, region, &mut cov);
        let width = region.width() as u32;
        let height = region.height() as u32;
        let mut grid = vec![0u16; (width * height) as usize];
        for span in cov.spans() {
            for i in 0..span.len {
                let x = span.x + i;
                let y = span.y;
                grid[(y * width + x) as usize] = cov.alpha_of(span, i);
            }
        }
        Ok(grid)
    }

    fn sample_stroke_exact(
        builder: &PathBuilder,
        style: &StrokeStyle,
        matrix: &Matrix,
        region: &Region,
    ) -> Vec<f64> {
        let data = builder.clone().finish();
        let shape = StrokeShape::new(data.segments(), style).expect("trazo exacto");
        let inv = matrix.invert().expect("invertible");
        let width = region.width() as usize;
        let height = region.height() as usize;
        let samples = 1024usize;
        let mut counts = vec![0u32; width * height];
        let mut scratch = Scratch::default();
        let mut ranges = Vec::new();
        let mut ts = vec![0.0f64; width];
        let n = samples as f64;
        for row in 0..height {
            let row_abs = region.y0 as f64 + row as f64;
            let jitter_y = ((row as f64 + 1.0) * 0.7548776662466927).fract();
            for s in 0..samples {
                let y = row_abs + (((s as f64 + 0.5) / n) + jitter_y).fract();
                let radical = f64::from((s as u32).reverse_bits()) / 4_294_967_296.0;
                for (col, t) in ts.iter_mut().enumerate() {
                    let jitter_x = ((col as f64 + 1.0) * 0.5698402909980532).fract();
                    *t = region.x0 as f64 + col as f64 + (radical + jitter_x).fract();
                }
                let run_device = Run {
                    origin: Point::new(0.0, y),
                    dir: Point::new(1.0, 0.0),
                    t: &ts,
                };
                let run = run_device.transform(&inv);
                shape.cover(&run, &mut scratch, &mut ranges);
                for r in &ranges {
                    for col in r.clone() {
                        counts[row * width + col] += 1;
                    }
                }
            }
        }
        counts
            .into_iter()
            .map(|c| c as f64 / samples as f64)
            .collect()
    }

    fn compare_with_exact(
        builder: &PathBuilder,
        style: &StrokeStyle,
        matrix: &Matrix,
        region: &Region,
        label: &str,
    ) {
        let ours = render_stroke(builder, style, matrix, region).expect("trazo");
        let reference = sample_stroke_exact(builder, style, matrix, region);
        let mut total = 0.0;
        let mut max_diff = 0.0f64;
        for (&g, &r) in ours.iter().zip(reference.iter()) {
            let diff = (f64::from(g) / 65535.0 - r).abs();
            total += diff;
            max_diff = max_diff.max(diff);
        }
        let mean = total / reference.len() as f64;
        assert!(
            mean * 255.0 <= 0.5 && max_diff * 255.0 <= 3.0,
            "{label}: media {} máximo {} (sobre 255)",
            mean * 255.0,
            max_diff * 255.0
        );
    }

    #[test]
    fn stroke_errors_like_exact() {
        let b = make_path(&[vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)]], false);
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 12,
            y1: 4,
        };
        let path_store = {
            let mut st = PathStore::new();
            st.add(b.clone().finish());
            st
        };
        let check = |st: &StrokeStyle| {
            let mut out = Vec::new();
            stroke(
                path_store.get(crate::scene::PathId(0)).unwrap(),
                st,
                &Matrix::identity(),
                &region,
                &mut out,
            )
        };
        assert!(
            check(&style(
                0.0,
                LineCap::Butt,
                LineJoin::Miter,
                10.0,
                vec![],
                0.0
            ))
            .is_ok()
        );
        assert!(matches!(
            check(&style(
                -1.0,
                LineCap::Butt,
                LineJoin::Miter,
                10.0,
                vec![],
                0.0
            )),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            check(&style(
                1.0,
                LineCap::Butt,
                LineJoin::Miter,
                10.0,
                vec![-1.0, 2.0],
                0.0
            )),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            check(&style(
                1.0,
                LineCap::Butt,
                LineJoin::Miter,
                10.0,
                vec![0.0, 0.0],
                0.0
            )),
            Err(Error::Invalid(_))
        ));
        assert!(
            check(&style(
                1.0,
                LineCap::Round,
                LineJoin::Miter,
                10.0,
                vec![0.0, 2.0],
                0.0
            ))
            .is_ok()
        );
        assert!(
            check(&style(
                2.0,
                LineCap::Butt,
                LineJoin::Miter,
                10.0,
                vec![1.0, 0.0],
                0.0
            ))
            .is_ok()
        );
    }

    #[test]
    fn stroke_caps_and_joins_basic() {
        let region = Region {
            x0: -2,
            y0: -3,
            x1: 13,
            y1: 13,
        };
        let b = make_path(&[vec![Point::new(0.0, 0.0), Point::new(10.0, 0.0)]], false);
        for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
            let st = style(2.0, cap, LineJoin::Miter, 10.0, vec![], 0.0);
            compare_with_exact(&b, &st, &Matrix::identity(), &region, "cap");
        }
        let l = make_path(
            &[vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
            ]],
            false,
        );
        for (join, limit) in [
            (LineJoin::Miter, 10.0),
            (LineJoin::Miter, 1.2),
            (LineJoin::Bevel, 10.0),
            (LineJoin::Round, 10.0),
        ] {
            let st = style(2.0, LineCap::Butt, join, limit, vec![], 0.0);
            compare_with_exact(&l, &st, &Matrix::identity(), &region, "join");
        }
    }

    #[test]
    fn stroke_zero_length_and_closed() {
        let region = Region {
            x0: -2,
            y0: -2,
            x1: 8,
            y1: 8,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(2.0, 3.0));
        b.line_to(Point::new(2.0, 3.0));
        for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
            let st = style(2.0, cap, LineJoin::Miter, 10.0, vec![], 0.0);
            compare_with_exact(&b, &st, &Matrix::identity(), &region, "zero");
        }
        let closed = make_path(
            &[vec![
                Point::new(1.0, 1.0),
                Point::new(6.0, 1.0),
                Point::new(6.0, 6.0),
                Point::new(1.0, 6.0),
            ]],
            true,
        );
        for join in [LineJoin::Miter, LineJoin::Bevel, LineJoin::Round] {
            let st = style(1.5, LineCap::Butt, join, 10.0, vec![], 0.0);
            compare_with_exact(&closed, &st, &Matrix::identity(), &region, "closed");
        }
    }

    #[test]
    fn stroke_dashes_and_transform() {
        let region = Region {
            x0: -2,
            y0: -2,
            x1: 14,
            y1: 14,
        };
        let b = make_path(
            &[vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 8.0),
            ]],
            false,
        );
        let st = style(
            1.5,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![3.0, 2.0],
            1.5,
        );
        compare_with_exact(&b, &st, &Matrix::identity(), &region, "dash");
        let odd = style(
            1.5,
            LineCap::Round,
            LineJoin::Miter,
            10.0,
            vec![2.0, 1.0, 1.0],
            0.0,
        );
        compare_with_exact(&b, &odd, &Matrix::identity(), &region, "odd");
        let matrix = Matrix::new(1.3, 0.25, -0.4, 0.9, 2.0, 1.0);
        compare_with_exact(&b, &st, &matrix, &region, "dash matrix");
    }

    #[test]
    fn stroke_curve_matches_exact() {
        let region = Region {
            x0: -3,
            y0: -3,
            x1: 14,
            y1: 14,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(1.0, 1.0));
        b.cubic_to(
            Point::new(2.0, 12.0),
            Point::new(9.0, 12.0),
            Point::new(11.0, 2.0),
        );
        let st = style(2.0, LineCap::Round, LineJoin::Round, 10.0, vec![], 0.0);
        compare_with_exact(&b, &st, &Matrix::identity(), &region, "curve");
        let matrix = Matrix::new(1.2, 0.1, -0.3, 0.9, 1.0, 2.0);
        compare_with_exact(&b, &st, &matrix, &region, "curve matrix");
    }
    #[test]
    fn stroke_random_cases_match_exact() {
        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn unit(&mut self) -> f64 {
                (self.next() >> 11) as f64 / ((1u64 << 53) as f64)
            }
            fn range(&mut self, lo: f64, hi: f64) -> f64 {
                lo + (hi - lo) * self.unit()
            }
            fn index(&mut self, n: usize) -> usize {
                (self.next() as usize) % n
            }
        }
        let caps = [LineCap::Butt, LineCap::Round, LineCap::Square];
        let joins = [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel];
        let region = Region {
            x0: -1,
            y0: -1,
            x1: 13,
            y1: 13,
        };
        let mut rng = Rng(0x51a7_c0de_f00d_1111);
        let mut means = Vec::new();
        for case in 0..70 {
            let mut builder = PathBuilder::new();
            let subpaths = 1 + rng.index(2);
            for _ in 0..subpaths {
                let count = if case % 17 == 0 { 1 } else { 2 + rng.index(4) };
                let closed = count >= 2 && rng.index(3) == 0;
                let mut points = Vec::new();
                for _ in 0..count {
                    points.push(Point::new(rng.range(0.5, 11.5), rng.range(0.5, 11.5)));
                }
                builder.move_to(points[0]);
                for &p in &points[1..] {
                    builder.line_to(p);
                }
                if closed {
                    builder.close();
                }
            }
            let width = rng.range(0.2, 2.6);
            let cap = caps[rng.index(3)];
            let join = joins[rng.index(3)];
            let miter_limit = [1.0, 1.5, 2.0, 4.0, 10.0][rng.index(5)];
            let (dash, phase) = match case % 4 {
                0 => (Vec::new(), 0.0),
                1 => (
                    vec![rng.range(0.5, 3.0), rng.range(0.5, 3.0)],
                    rng.range(0.0, 4.0),
                ),
                2 => (
                    vec![
                        rng.range(0.5, 2.5),
                        rng.range(0.3, 2.0),
                        rng.range(0.5, 2.5),
                    ],
                    rng.range(0.0, 4.0),
                ),
                _ => (
                    vec![
                        rng.range(0.4, 2.0),
                        rng.range(0.3, 1.5),
                        rng.range(0.4, 2.0),
                        rng.range(0.3, 1.5),
                    ],
                    rng.range(-3.0, 3.0),
                ),
            };
            let style = style(width, cap, join, miter_limit, dash, phase);
            let matrix = if case % 3 == 0 {
                Matrix::identity()
            } else {
                let angle = case as f64 * 0.31;
                let (s, c) = angle.sin_cos();
                Matrix::new(1.0 * c, 1.0 * s, -0.6 * s, 0.8 * c, 0.5, 0.25)
            };
            let ours = render_stroke(&builder, &style, &matrix, &region).expect("trazo");
            let reference = sample_stroke_exact(&builder, &style, &matrix, &region);
            let mut sum = 0.0;
            let mut max_diff = 0.0f64;
            for (&g, &r) in ours.iter().zip(reference.iter()) {
                let diff = (f64::from(g) / 65535.0 - r).abs();
                sum += diff;
                max_diff = max_diff.max(diff);
            }
            let mean = sum / reference.len() as f64;
            means.push(mean);
            assert!(
                mean * 255.0 <= 0.5 && max_diff * 255.0 <= 3.0,
                "caso {case}: media {} máximo {} (sobre 255), estilo {style:?}, matriz {matrix:?}",
                mean * 255.0,
                max_diff * 255.0
            );
        }
        let overall: f64 = means.iter().sum::<f64>() / means.len() as f64;
        assert!(overall * 255.0 <= 0.5, "media global {}", overall * 255.0);
    }

    #[test]
    fn stroke_dashes_culling_and_limit() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 6,
            y1: 4,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(0.0, 2.0));
        b.line_to(Point::new(1.0e9, 2.0));
        let st = style(
            1.0,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![0.5, 0.5],
            0.0,
        );
        let grid = render_stroke(&b, &st, &Matrix::identity(), &region).expect("culling");
        assert!(grid.iter().any(|&v| v > 0));
        // Un patrón más fino que el píxel con millones de guiones dentro de la
        // región se dibuja como un trazo continuo con el tono del guion.
        let mut dense = PathBuilder::new();
        dense.move_to(Point::new(0.0, 2.0));
        dense.line_to(Point::new(200_000.0, 2.0));
        let tiny = style(
            0.5,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![0.01, 0.01],
            0.0,
        );
        let mut store = PathStore::new();
        let id = store.add(dense.finish());
        let path = store.get(id).unwrap();
        let wide = Region {
            x0: 0,
            y0: 0,
            x1: 200_001,
            y1: 4,
        };
        let mut out = Vec::new();
        let Tone(tone) = stroke(path, &tiny, &Matrix::identity(), &wide, &mut out).unwrap();
        assert!((tone - 0.5).abs() < 1e-6, "{tone}");
        assert!(!out.is_empty());
        // Con extremos cuadrados cada guion suma su ancho: todo queda cubierto.
        let square = style(
            0.5,
            LineCap::Square,
            LineJoin::Miter,
            10.0,
            vec![0.01, 0.01],
            0.0,
        );
        let Tone(tone) = stroke(path, &square, &Matrix::identity(), &wide, &mut out).unwrap();
        assert_eq!(tone, 1.0);
    }

    /// Fracción del periodo cubierta, por muestreo fino, con alargamiento
    /// `extension(t)` según la distancia `t` al eje.
    fn brute_tone(pattern: &DashPattern, r: f64, extension: impl Fn(f64) -> f64) -> f64 {
        const ALONG: usize = 20_000;
        const ACROSS: usize = 16;
        let mut covered = 0usize;
        for j in 0..ACROSS {
            let e = extension(r * (j as f64 + 0.5) / ACROSS as f64);
            for i in 0..ALONG {
                let x = (i as f64 + 0.5) / ALONG as f64 * pattern.period;
                let hit = pattern.on.iter().any(|&(a, b)| {
                    [-pattern.period, 0.0, pattern.period]
                        .iter()
                        .any(|&k| x >= a - e + k && x < b + e + k)
                });
                covered += usize::from(hit);
            }
        }
        covered as f64 / (ALONG * ACROSS) as f64
    }

    #[test]
    fn dash_tone_counts_overlapping_caps_once() {
        let dash = vec![0.1, 0.01, 0.1, 0.79];
        for (cap, width) in [
            (LineCap::Butt, 0.1),
            (LineCap::Square, 0.1),
            (LineCap::Round, 0.1),
        ] {
            let st = style(width, cap, LineJoin::Miter, 10.0, dash.clone(), 0.0);
            let BuiltPattern::Dashed(pattern) = build_pattern(&st).unwrap() else {
                panic!("debe tener guiones");
            };
            let r = 0.5 * width;
            let expected = match cap {
                LineCap::Butt => brute_tone(&pattern, r, |_| 0.0),
                LineCap::Square => brute_tone(&pattern, r, |_| r),
                LineCap::Round => brute_tone(&pattern, r, |t| (r * r - t * t).sqrt()),
            };
            let tone = dash_tone(&pattern, cap, r);
            assert!(
                (tone - expected).abs() < 0.01,
                "{cap:?}: {tone} contra {expected}"
            );
        }
        // Extremos cuadrados: la unión es 0,31, no los 0,40 de sumar los extremos.
        let st = style(0.1, LineCap::Square, LineJoin::Miter, 10.0, dash, 0.0);
        let BuiltPattern::Dashed(pattern) = build_pattern(&st).unwrap() else {
            panic!("debe tener guiones");
        };
        assert!((dash_tone(&pattern, LineCap::Square, 0.05) - 0.31).abs() < 1e-9);
    }

    /// Guiones de longitud cero con periodo de 1/50 de píxel: solo cuentan sus
    /// extremos, también en un trazo de ancho cero muy ampliado.
    #[test]
    fn fine_zero_length_dashes_give_the_tone_of_their_caps() {
        let mut b = PathBuilder::new();
        b.move_to(Point::new(0.0, 8.0));
        b.line_to(Point::new(100.0, 8.0));
        let mut store = PathStore::new();
        let id = store.add(b.finish());
        let path = store.get(id).unwrap();
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 100,
            y1: 16,
        };
        let mut out = Vec::new();
        let mut tone = |width: f64, cap: LineCap, period: f64| {
            let st = style(width, cap, LineJoin::Miter, 10.0, vec![0.0, period], 0.0);
            let Tone(tone) = stroke(path, &st, &Matrix::identity(), &region, &mut out).unwrap();
            tone
        };
        assert!((tone(0.01, LineCap::Square, 0.02) - 0.5).abs() < 1e-6);
        // Ancho cero es un píxel: los extremos tapan todo el periodo.
        assert_eq!(tone(0.0, LineCap::Square, 0.02), 1.0);
        assert!(tone(0.0, LineCap::Round, 0.02) > 0.9);
    }

    #[test]
    fn many_visible_dashes_are_unsupported_not_a_tone() {
        // 20 000 rayas de 1000 px con guiones de 2 px: cinco millones de guiones
        // bien visibles. Antes salían como una raya gris.
        let mut b = PathBuilder::new();
        for _ in 0..20_000 {
            b.move_to(Point::new(0.0, 8.0));
            b.line_to(Point::new(1000.0, 8.0));
        }
        let st = style(
            2.0,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![2.0, 2.0],
            0.0,
        );
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 1000,
            y1: 16,
        };
        assert!(render_stroke(&b, &st, &Matrix::identity(), &region).is_err());
    }

    #[test]
    fn overlapping_subpaths_give_up_the_tone() {
        let st = style(
            1.0,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![1.0 / 40.0, 1.0 / 40.0],
            0.0,
        );
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 64,
            y1: 64,
        };
        let tone = |starts: &[(f64, f64)]| {
            let mut b = PathBuilder::new();
            for &(x, y) in starts {
                b.move_to(Point::new(x, y));
                b.line_to(Point::new(x + 40.0, y));
            }
            let mut store = PathStore::new();
            let id = store.add(b.finish());
            let path = store.get(id).unwrap();
            let mut out = Vec::new();
            let Tone(tone) = stroke(path, &st, &Matrix::identity(), &region, &mut out).unwrap();
            tone
        };
        assert!((tone(&[(4.0, 8.0), (4.0, 20.0)]) - 0.5).abs() < 1e-6);
        // Desfasados un cuarto de periodo, uno encima del otro.
        assert_eq!(tone(&[(4.0, 8.0), (4.0125, 8.0)]), 1.0);
    }

    #[test]
    fn fine_period_decides_by_period_in_every_band() {
        // Periodo de 1/32 de píxel: el mismo tono en toda banda y sin contar.
        let mut b = PathBuilder::new();
        b.move_to(Point::new(0.0, 8.0));
        b.line_to(Point::new(1000.0, 8.0));
        let st = style(
            2.0,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![1.0 / 64.0, 1.0 / 64.0],
            0.0,
        );
        let mut store = PathStore::new();
        let id = store.add(b.finish());
        let path = store.get(id).unwrap();
        let mut out = Vec::new();
        for (x0, x1) in [(0, 100), (400, 500), (900, 1000)] {
            let region = Region {
                x0,
                y0: 0,
                x1,
                y1: 16,
            };
            let Tone(tone) = stroke(path, &st, &Matrix::identity(), &region, &mut out).unwrap();
            assert!((tone - 0.5).abs() < 1e-9, "{tone}");
        }
    }

    #[test]
    fn stroke_closed_single_point_and_dashed_closed() {
        let region = Region {
            x0: -2,
            y0: -2,
            x1: 8,
            y1: 8,
        };
        let mut b = PathBuilder::new();
        b.move_to(Point::new(2.0, 3.0));
        b.close();
        for dash in [Vec::new(), vec![3.0, 5.0]] {
            for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
                let st = style(2.0, cap, LineJoin::Miter, 10.0, dash.clone(), 0.0);
                compare_with_exact(&b, &st, &Matrix::identity(), &region, "punto cerrado");
            }
        }
        let square = make_path(
            &[vec![
                Point::new(1.0, 1.0),
                Point::new(9.0, 1.0),
                Point::new(9.0, 9.0),
                Point::new(1.0, 9.0),
            ]],
            true,
        );
        let st = style(
            1.5,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![2.0, 2.0],
            0.0,
        );
        compare_with_exact(
            &square,
            &st,
            &Matrix::identity(),
            &region,
            "cuadrado discontinuo",
        );
    }

    #[test]
    fn stroke_thin_line_is_not_thickened() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 12,
            y1: 4,
        };
        let b = make_path(&[vec![Point::new(1.0, 1.5), Point::new(11.0, 1.5)]], false);
        let st = style(0.01, LineCap::Butt, LineJoin::Miter, 10.0, vec![], 0.0);
        let grid = render_stroke(&b, &st, &Matrix::identity(), &region).unwrap();
        let width = region.width() as usize;
        // Un píxel interior de la fila 1 (y en [1,2]) tiene cobertura 0.01.
        let interior = grid[width + 5];
        assert!(interior.abs_diff(655) <= 3, "cobertura interior {interior}");
        let total: u64 = grid.iter().map(|&v| u64::from(v)).sum();
        let expected = 0.01 * 10.0 * 65535.0;
        assert!(
            (total as f64 - expected).abs() <= 65535.0 * 0.002 + 10.0,
            "área total {total} contra {expected}"
        );
    }

    #[test]
    fn stroke_negative_determinant_and_extreme_coordinates() {
        let region = Region {
            x0: -2,
            y0: -2,
            x1: 8,
            y1: 8,
        };
        let b = make_path(
            &[vec![
                Point::new(1.0, 1.0),
                Point::new(6.0, 1.0),
                Point::new(6.0, 6.0),
                Point::new(1.0, 6.0),
            ]],
            true,
        );
        let st = style(1.5, LineCap::Round, LineJoin::Round, 10.0, vec![], 0.0);
        let matrix = Matrix::new(-1.0, 0.2, 0.1, 1.0, 7.0, 1.0);
        compare_with_exact(&b, &st, &matrix, &region, "determinante negativo");
        let open = make_path(
            &[vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
            ]],
            false,
        );
        let dash = style(
            1.2,
            LineCap::Square,
            LineJoin::Miter,
            4.0,
            vec![3.0, 2.0],
            0.5,
        );
        compare_with_exact(
            &open,
            &dash,
            &matrix,
            &region,
            "determinante negativo con guiones",
        );

        // Coordenadas enormes y diminutas: no debe pánico ni salida no finita.
        let huge_region = Region {
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 4,
        };
        let huge = make_path(
            &[vec![
                Point::new(1e150, 1e150),
                Point::new(1e150 + 1e140, 1e150),
            ]],
            false,
        );
        let st_huge = style(4e139, LineCap::Butt, LineJoin::Miter, 10.0, vec![], 0.0);
        let mut store = PathStore::new();
        let id = store.add(huge.finish());
        let mut out = Vec::new();
        let res = stroke(
            store.get(id).unwrap(),
            &st_huge,
            &Matrix::identity(),
            &huge_region,
            &mut out,
        );
        assert!(res.is_ok());
        assert!(
            out.iter().all(|l| l.x0.is_finite()
                && l.y0.is_finite()
                && l.x1.is_finite()
                && l.y1.is_finite())
        );

        let tiny = make_path(
            &[vec![
                Point::new(1.5e-150, 1.5e-150),
                Point::new(2.5e-150, 1.5e-150),
            ]],
            false,
        );
        let st_tiny = style(
            1e-150,
            LineCap::Round,
            LineJoin::Round,
            10.0,
            vec![0.5e-150, 0.5e-150],
            0.0,
        );
        let mut store = PathStore::new();
        let id = store.add(tiny.finish());
        let mut out = Vec::new();
        let res = stroke(
            store.get(id).unwrap(),
            &st_tiny,
            &Matrix::identity(),
            &huge_region,
            &mut out,
        );
        assert!(res.is_ok());
    }

    fn alpha(value: f64) -> u16 {
        (value * 65535.0 + 0.5) as u16
    }

    #[test]
    fn closed_inner_join_passes_through_vertex() {
        // Cuadrado diminuto con trazo ancho: la intersección de las dos
        // rectas interiores de cada vértice cae fuera de los tramos.
        let b = make_path(
            &[vec![
                Point::new(0.0, 0.0),
                Point::new(0.5, 0.0),
                Point::new(0.5, 0.5),
                Point::new(0.0, 0.5),
            ]],
            true,
        );
        let st = style(2.0, LineCap::Butt, LineJoin::Miter, 10.0, vec![], 0.0);
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 2,
            y1: 2,
        };
        let grid = render_stroke(&b, &st, &Matrix::identity(), &region).expect("trazo");
        // El cuadrado exterior [-1, 1.5]² cubre por completo el centro:
        // el píxel (1,1) tiene 0.25 de área dentro de la región.
        assert!(grid[3].abs_diff(alpha(0.25)) <= 1, "centro {}", grid[3]);
        let total: f64 = grid.iter().map(|&v| f64::from(v)).sum::<f64>() / 65535.0;
        assert!((total - 2.25).abs() < 0.01, "área {total}");
    }

    #[test]
    fn closed_side_keeps_first_piece_end() {
        // Cuadrado de lado 2 con trazo de ancho 1: anillo entre [-0.5, 2.5]²
        // y [0.5, 1.5]²; dentro de la región [0,3]² queda 5.25.
        let b = make_path(
            &[vec![
                Point::new(0.0, 0.0),
                Point::new(2.0, 0.0),
                Point::new(2.0, 2.0),
                Point::new(0.0, 2.0),
            ]],
            true,
        );
        let st = style(1.0, LineCap::Butt, LineJoin::Miter, 10.0, vec![], 0.0);
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 3,
            y1: 3,
        };
        let grid = render_stroke(&b, &st, &Matrix::identity(), &region).expect("trazo");
        assert!(grid[0].abs_diff(alpha(0.75)) <= 1, "esquina {}", grid[0]);
        assert!(grid[4].abs_diff(alpha(0.75)) <= 1, "hueco {}", grid[4]);
        let total: f64 = grid.iter().map(|&v| f64::from(v)).sum::<f64>() / 65535.0;
        // Dentro de la región [0,3]²: [0,2.5]² menos el hueco [0.5,1.5]².
        assert!((total - 5.25).abs() < 0.01, "área {total}");
    }

    #[test]
    fn closed_dash_crossing_closure_joins_without_caps() {
        let b = make_path(
            &[vec![
                Point::new(0.0, 0.0),
                Point::new(4.0, 0.0),
                Point::new(4.0, 4.0),
                Point::new(0.0, 4.0),
            ]],
            true,
        );
        // Perímetro 16: un guion de longitud 10 cruza el cierre en (0,0).
        let st = style(
            1.0,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![10.0, 6.0],
            8.0,
        );
        let region = Region {
            x0: -1,
            y0: -1,
            x1: 1,
            y1: 1,
        };
        let grid = render_stroke(&b, &st, &Matrix::identity(), &region).expect("trazo");
        // La esquina exterior del inglete cubre [-0.5, 0]² dentro del píxel.
        assert!(grid[0].abs_diff(alpha(0.25)) <= 1, "inglete {}", grid[0]);
    }

    #[test]
    fn closed_dash_covering_perimeter_is_stroked_closed() {
        let b = make_path(
            &[vec![
                Point::new(0.0, 0.0),
                Point::new(4.0, 0.0),
                Point::new(4.0, 4.0),
                Point::new(0.0, 4.0),
            ]],
            true,
        );
        let st = style(
            1.0,
            LineCap::Butt,
            LineJoin::Miter,
            10.0,
            vec![20.0, 4.0],
            0.0,
        );
        let region = Region {
            x0: -1,
            y0: -1,
            x1: 1,
            y1: 1,
        };
        let grid = render_stroke(&b, &st, &Matrix::identity(), &region).expect("trazo");
        assert!(grid[0].abs_diff(alpha(0.25)) <= 1, "inglete {}", grid[0]);
    }

    #[test]
    fn cubic_tangents_skip_repeated_control_points() {
        let start = cubic_start_dir(
            Point::new(0.0, 0.0),
            Point::new(0.0, 0.0),
            Point::new(0.0, 3.0),
            Point::new(4.0, 3.0),
        )
        .expect("tangente inicial");
        assert!(start.x.abs() < 1e-12 && (start.y - 1.0).abs() < 1e-12);
        let end = cubic_end_dir(
            Point::new(0.0, 0.0),
            Point::new(0.0, 0.0),
            Point::new(0.0, 3.0),
            Point::new(4.0, 3.0),
        )
        .expect("tangente final");
        assert!((end.x - 1.0).abs() < 1e-12 && end.y.abs() < 1e-12);
    }

    #[test]
    fn sharp_cubic_stroke_matches_exact() {
        let mut b = PathBuilder::new();
        b.move_to(Point::new(1.0, 1.0));
        b.cubic_to(
            Point::new(12.0, 12.0),
            Point::new(-5.0, 9.0),
            Point::new(6.0, 1.0),
        );
        let region = Region {
            x0: -2,
            y0: -2,
            x1: 13,
            y1: 13,
        };
        let st = style(
            1.5,
            LineCap::Round,
            LineJoin::Round,
            10.0,
            vec![2.0, 1.5],
            0.3,
        );
        compare_with_exact(&b, &st, &Matrix::identity(), &region, "curva aguda");
    }
}
