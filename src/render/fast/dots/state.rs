//! Estado gráfico de la ruta de trazos sueltos: se aplica en el orden del
//! contenido y convierte cada racha de trazos en un encargo de pintado.

use super::fill::{Rough, cover, polygon, rect, rough};
use super::paint::{Canvas, Layer, MIN_RADIUS, SAMPLES, SampleRect, capsule, disc};
use super::parse::{Item, Kind, Op, Parsed, Unsupported};
use super::shapes::{MAX_VERTICES, as_box};
use crate::content::state::DeviceSpace;
use crate::geom::{Matrix, Point};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Medio grosor máximo, en muestras (8 píxeles).
const MAX_RADIUS: f64 = 64.0;
/// Largo máximo de un trazo, en muestras (32 píxeles).
const MAX_LENGTH: f64 = 256.0;
/// Hasta este largo un trazo más fino que la rejilla es un punto.
const TINY: f64 = 2.0;
/// Cambios de color que se guardan.
const MAX_LAYERS: usize = 64;
/// Anidamiento de `q`.
const MAX_SAVED: usize = 256;
/// Lados de recorte distintos que caen fuera de la rejilla.
const MAX_CLIP_SIDES: usize = 1024;
/// Puntos de un trazado abierto.
const MAX_PATH: usize = 4096;

#[derive(Clone, Copy)]
struct Graphics {
    ctm: Matrix,
    width: f64,
    cap: u8,
    space: DeviceSpace,
    color: [f32; 3],
    fill_space: DeviceSpace,
    fill: [f32; 3],
    clip: SampleRect,
}

/// Cómo pintar una racha de trazos.
#[derive(Clone)]
pub(super) struct Spec {
    /// De usuario a muestras.
    to_sample: Matrix,
    radius: f64,
    cap: u8,
    clip: SampleRect,
    layer: Arc<Layer>,
}

#[derive(Default)]
struct Subpath {
    points: Vec<[f64; 2]>,
    closed: bool,
}

pub(super) struct State {
    page_to_pixel: Matrix,
    now: Graphics,
    saved: Vec<Graphics>,
    path: Vec<Subpath>,
    path_points: usize,
    clip_pending: bool,
    /// Lados de recorte visibles que no van por el borde de un píxel.
    pub(super) clip_sides: Vec<Rough>,
    pub(super) layers: Vec<Arc<Layer>>,
}

/// El color inicial de un espacio es negro: en CMYK, con el negro a uno
/// (ISO 32000, 8.6.4).
fn initial_color(space: DeviceSpace) -> [f32; 3] {
    let black = match space {
        DeviceSpace::Cmyk => [0.0, 0.0, 0.0, 1.0],
        DeviceSpace::Gray | DeviceSpace::Rgb => [0.0; 4],
    };
    space.to_rgb(&black[..space.components()])
}

impl Spec {
    fn map(&self, x: f64, y: f64) -> [f64; 2] {
        let m = self.to_sample;
        [m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f]
    }

    /// Pinta una racha de figuras; `false` si alguna no se sabe dibujar.
    pub(super) fn paint(
        &self,
        canvas: &Canvas,
        parsed: &Parsed,
        kind: Kind,
        range: Range<usize>,
    ) -> bool {
        let drawn = match kind {
            Kind::Segment => self.strokes(canvas, &parsed.segments[range]),
            Kind::Box => self.boxes(canvas, &parsed.boxes[range]),
            Kind::Polygon => self.polygons(canvas, parsed, range),
        };
        drawn && !canvas.failed.load(Ordering::Relaxed)
    }

    fn strokes(&self, canvas: &Canvas, segments: &[[f64; 4]]) -> bool {
        for &[x0, y0, x1, y1] in segments {
            let p = self.map(x0, y0);
            if x0 == x1 && y0 == y1 {
                // Sin largo, solo el extremo redondo pinta (ISO 32000, 8.5.3.2).
                if self.cap == 1 {
                    disc(canvas, &self.layer, self.clip, p, self.radius);
                }
                continue;
            }
            let q = self.map(x1, y1);
            let length = (q[0] - p[0]).hypot(q[1] - p[1]);
            // Una línea más fina que la rejilla saldría a trozos.
            if length > MAX_LENGTH || (self.radius < MIN_RADIUS && length > TINY) {
                return false;
            }
            if self.cap == 1 {
                capsule(canvas, &self.layer, self.clip, p, q, self.radius);
            } else if !self.flat_stroke(canvas, p, q, length) {
                return false;
            }
        }
        true
    }

    /// Segmento con extremo plano o cuadrado: un rectángulo que, con el
    /// cuadrado, sobresale medio grosor por cada punta.
    fn flat_stroke(&self, canvas: &Canvas, p: [f64; 2], q: [f64; 2], length: f64) -> bool {
        let r = self.radius;
        let [ux, uy] = [(q[0] - p[0]) / length, (q[1] - p[1]) / length];
        let out = if self.cap == 2 { r } else { 0.0 };
        let (a, b) = (
            [p[0] - ux * out, p[1] - uy * out],
            [q[0] + ux * out, q[1] + uy * out],
        );
        let (nx, ny) = (-uy * r, ux * r);
        let corners = [
            [a[0] + nx, a[1] + ny],
            [b[0] + nx, b[1] + ny],
            [b[0] - nx, b[1] - ny],
            [a[0] - nx, a[1] - ny],
        ];
        // Un trazo muy corto y ancho queda en una astilla: su cobertura o, sin
        // ningún centro dentro, polvo. Las líneas finas ya se descartaron.
        cover(canvas, &self.layer, self.clip, &corners, false, true)
    }

    fn boxes(&self, canvas: &Canvas, boxes: &[[f64; 4]]) -> bool {
        let m = self.to_sample;
        // Con los ejes a los ejes bastan dos esquinas opuestas.
        let upright = (m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0);
        boxes.iter().all(|&[x0, y0, x1, y1]| {
            let (p, q) = (self.map(x0, y0), self.map(x1, y1));
            // `min` y `max` callan un valor que no es un número.
            if !p.iter().chain(&q).all(|v| v.is_finite()) {
                false
            } else if upright {
                let lo = [p[0].min(q[0]), p[1].min(q[1])];
                let hi = [p[0].max(q[0]), p[1].max(q[1])];
                rect(canvas, &self.layer, self.clip, lo, hi)
            } else {
                let corners = [p, self.map(x1, y0), q, self.map(x0, y1)];
                polygon(canvas, &self.layer, self.clip, &corners, false)
            }
        })
    }

    fn polygons(&self, canvas: &Canvas, parsed: &Parsed, range: Range<usize>) -> bool {
        let mut start = range
            .start
            .checked_sub(1)
            .map_or(0, |i| parsed.polygons[i].0);
        let mut at = [[0.0; 2]; MAX_VERTICES];
        parsed.polygons[range].iter().all(|&(end, even_odd)| {
            let points = &parsed.vertices[std::mem::replace(&mut start, end)..end];
            for (slot, p) in at.iter_mut().zip(points) {
                *slot = self.map(p[0], p[1]);
            }
            polygon(
                canvas,
                &self.layer,
                self.clip,
                &at[..points.len()],
                even_odd,
            )
        })
    }
}

impl State {
    pub(super) fn new(canvas: &Canvas, page_to_pixel: Matrix) -> Self {
        Self {
            page_to_pixel,
            now: Graphics {
                ctm: Matrix::identity(),
                width: 1.0,
                cap: 0,
                space: DeviceSpace::Gray,
                color: [0.0; 3],
                fill_space: DeviceSpace::Gray,
                fill: [0.0; 3],
                clip: canvas.bounds(),
            },
            saved: Vec::new(),
            path: Vec::new(),
            path_points: 0,
            clip_pending: false,
            clip_sides: Vec::new(),
            layers: Vec::new(),
        }
    }

    fn to_sample(&self) -> Matrix {
        let m = self.now.ctm.then(self.page_to_pixel);
        let s = SAMPLES as f64;
        m.then(Matrix {
            a: s,
            b: 0.0,
            c: 0.0,
            d: s,
            e: 0.0,
            f: 0.0,
        })
    }

    /// La capa del color que se va a pintar: la última si es el mismo.
    fn layer(&mut self, canvas: &Canvas, color: [f32; 3]) -> Result<Arc<Layer>, Unsupported> {
        let same = |l: &Arc<Layer>| l.color.map(f32::to_bits) == color.map(f32::to_bits);
        if !self.layers.last().is_some_and(same) {
            if self.layers.len() >= MAX_LAYERS {
                return Err(Unsupported);
            }
            self.layers.push(Arc::new(canvas.layer(color)));
        }
        Ok(Arc::clone(&self.layers[self.layers.len() - 1]))
    }

    /// El encargo para trazar con el estado vigente.
    fn spec(&mut self, canvas: &Canvas) -> Result<Spec, Unsupported> {
        let m = self.to_sample();
        let (u, v) = (m.a * m.a + m.b * m.b, m.c * m.c + m.d * m.d);
        // Solo semejanzas: con otra matriz el extremo redondo es una elipse.
        if !(u.is_finite() && m.e.is_finite() && m.f.is_finite())
            || u <= 0.0
            || (u - v).abs() > u * 1e-9
            || (m.a * m.c + m.b * m.d).abs() > u * 1e-9
        {
            return Err(Unsupported);
        }
        let radius = self.now.width * 0.5 * u.sqrt();
        // El grosor cero es la línea más fina del aparato: otro dibujo.
        if !(radius > 0.0 && radius <= MAX_RADIUS) {
            return Err(Unsupported);
        }
        Ok(Spec {
            to_sample: m,
            radius,
            cap: self.now.cap,
            clip: self.now.clip,
            layer: self.layer(canvas, self.now.color)?,
        })
    }

    /// El encargo para rellenar: vale cualquier matriz.
    fn fill_spec(&mut self, canvas: &Canvas) -> Result<Spec, Unsupported> {
        let m = self.to_sample();
        if ![m.a, m.b, m.c, m.d, m.e, m.f].iter().all(|v| v.is_finite()) {
            return Err(Unsupported);
        }
        Ok(Spec {
            to_sample: m,
            radius: 0.0,
            cap: 0,
            clip: self.now.clip,
            layer: self.layer(canvas, self.now.fill)?,
        })
    }

    /// Recorre un trozo leído y deja en `jobs` las rachas con su encargo.
    pub(super) fn run(
        &mut self,
        canvas: &Canvas,
        parsed: &Parsed,
        jobs: &mut Vec<(Spec, Kind, usize, usize)>,
    ) -> Result<(), Unsupported> {
        for item in &parsed.items {
            match *item {
                Item::Run(kind, mut start, end) => {
                    // La primera puede cerrar un trazado empezado con otros
                    // operadores.
                    if !self.path.is_empty() {
                        self.replay(canvas, parsed, kind, start)?;
                        start += 1;
                    }
                    if self.clip_pending {
                        return Err(Unsupported);
                    }
                    if start < end {
                        let spec = match kind {
                            Kind::Segment => self.spec(canvas)?,
                            Kind::Box | Kind::Polygon => self.fill_spec(canvas)?,
                        };
                        jobs.push((spec, kind, start, end));
                    }
                }
                Item::Op(op) => self.op(canvas, op)?,
            }
        }
        Ok(())
    }

    /// Repite como operadores la figura `i`, que sigue a un trazado abierto.
    fn replay(
        &mut self,
        canvas: &Canvas,
        parsed: &Parsed,
        kind: Kind,
        i: usize,
    ) -> Result<(), Unsupported> {
        match kind {
            Kind::Segment => {
                let [x0, y0, x1, y1] = parsed.segments[i];
                self.op(canvas, Op::Move(x0, y0))?;
                self.op(canvas, Op::Line(x1, y1))?;
                self.op(canvas, Op::Stroke)
            }
            // Un relleno de dos subtrazados depende de sus sentidos.
            Kind::Box | Kind::Polygon => Err(Unsupported),
        }
    }

    /// Rellena el trazado abierto: un solo subtrazado de pocos vértices.
    fn fill(&mut self, canvas: &Canvas, even_odd: bool) -> Result<(), Unsupported> {
        let spec = match &self.path[..] {
            [] => return Ok(()),
            [sub] if (3..=MAX_VERTICES).contains(&sub.points.len()) => self.fill_spec(canvas)?,
            _ => return Err(Unsupported),
        };
        let sub = &self.path[0].points;
        // La misma figura se pinta igual leída suelta o por operadores, que
        // es lo que toca si el texto se cortó en medio de ella.
        let drawn = if let Some(found) = as_box(sub) {
            spec.boxes(canvas, &[found])
        } else {
            let points: Vec<[f64; 2]> = sub.iter().map(|p| spec.map(p[0], p[1])).collect();
            polygon(canvas, &spec.layer, spec.clip, &points, even_odd)
        };
        (drawn && !canvas.failed.load(Ordering::Relaxed))
            .then_some(())
            .ok_or(Unsupported)
    }

    fn op(&mut self, canvas: &Canvas, op: Op) -> Result<(), Unsupported> {
        match op {
            Op::Save => {
                if self.saved.len() >= MAX_SAVED {
                    return Err(Unsupported);
                }
                self.saved.push(self.now);
            }
            Op::Restore => self.now = self.saved.pop().ok_or(Unsupported)?,
            Op::Concat([a, b, c, d, e, f]) => {
                self.now.ctm = Matrix { a, b, c, d, e, f }.then(self.now.ctm);
            }
            Op::Width(w) => self.now.width = w,
            Op::Cap(cap) => self.now.cap = cap,
            Op::StrokeSpace(space) => {
                self.now.space = space;
                self.now.color = initial_color(space);
            }
            Op::StrokeColor(comps, count) => {
                if usize::from(count) != self.now.space.components() {
                    return Err(Unsupported);
                }
                self.now.color = self.now.space.to_rgb(&comps[..usize::from(count)]);
            }
            Op::StrokeDevice(space, comps) => {
                self.now.space = space;
                self.now.color = space.to_rgb(&comps[..space.components()]);
            }
            Op::FillSpace(space) => {
                self.now.fill_space = space;
                self.now.fill = initial_color(space);
            }
            Op::FillColor(comps, count) => {
                if usize::from(count) != self.now.fill_space.components() {
                    return Err(Unsupported);
                }
                self.now.fill = self.now.fill_space.to_rgb(&comps[..usize::from(count)]);
            }
            Op::FillDevice(space, comps) => {
                self.now.fill_space = space;
                self.now.fill = space.to_rgb(&comps[..space.components()]);
            }
            Op::Fill(even_odd) => {
                self.fill(canvas, even_odd)?;
                self.end_path()?;
            }
            Op::Move(x, y) => self.push_subpath(vec![[x, y]], false)?,
            Op::Line(x, y) => {
                let sub = self
                    .path
                    .last_mut()
                    .filter(|s| !s.closed)
                    .ok_or(Unsupported)?;
                sub.points.push([x, y]);
                self.grow(1)?;
            }
            Op::Close => self.path.last_mut().ok_or(Unsupported)?.closed = true,
            Op::Rect(x, y, w, h) => {
                let corners = vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
                self.push_subpath(corners, true)?;
            }
            Op::Clip => self.clip_pending = true,
            Op::EndPath => self.end_path()?,
            Op::Stroke => {
                self.stroke(canvas)?;
                self.end_path()?;
            }
        }
        Ok(())
    }

    fn push_subpath(&mut self, points: Vec<[f64; 2]>, closed: bool) -> Result<(), Unsupported> {
        let count = points.len();
        self.path.push(Subpath { points, closed });
        self.grow(count)
    }

    fn grow(&mut self, count: usize) -> Result<(), Unsupported> {
        self.path_points += count;
        (self.path_points <= MAX_PATH)
            .then_some(())
            .ok_or(Unsupported)
    }

    /// Traza el trazado abierto: solo subtrazados sin uniones. Se pinta aquí,
    /// en el hilo que lleva el estado, porque son pocos.
    fn stroke(&mut self, canvas: &Canvas) -> Result<(), Unsupported> {
        let mut segments = Vec::new();
        for sub in &self.path {
            match sub.points[..] {
                // Un solo punto pinta solo si el subtrazado está cerrado.
                [p] if sub.closed => segments.push([p[0], p[1], p[0], p[1]]),
                [_] => {}
                [p, q] if !sub.closed || p == q => segments.push([p[0], p[1], q[0], q[1]]),
                _ => return Err(Unsupported),
            }
        }
        if segments.is_empty() {
            return Ok(());
        }
        let spec = self.spec(canvas)?;
        (spec.strokes(canvas, &segments) && !canvas.failed.load(Ordering::Relaxed))
            .then_some(())
            .ok_or(Unsupported)
    }

    /// Fin del trazado, con el recorte pendiente si lo hay.
    fn end_path(&mut self) -> Result<(), Unsupported> {
        if std::mem::take(&mut self.clip_pending) {
            let (rect, [a, b]) = self.path_rect().ok_or(Unsupported)?;
            self.note_clip([a, [b[0], a[1]], b, [a[0], b[1]]])?;
            self.now.clip = self.now.clip.intersect(rect);
        }
        self.path.clear();
        self.path_points = 0;
        Ok(())
    }

    /// Apunta los lados imprecisos de un recorte nuevo, sin repetirlos: se
    /// cobran al final, donde haya algo pintado junto a ellos.
    fn note_clip(&mut self, corners: [[f64; 2]; 4]) -> Result<(), Unsupported> {
        for (i, &from) in corners.iter().enumerate() {
            if let Some(side) = rough(self.now.clip, from, corners[(i + 1) % 4])
                && !self.clip_sides.contains(&side)
            {
                if self.clip_sides.len() >= MAX_CLIP_SIDES {
                    return Err(Unsupported);
                }
                self.clip_sides.push(side);
            }
        }
        Ok(())
    }

    /// El trazado, si es un rectángulo recto en la imagen: en muestras, las
    /// que quedan dentro y dos esquinas opuestas sin redondear.
    fn path_rect(&self) -> Option<(SampleRect, [[f64; 2]; 2])> {
        let [sub] = &self.path[..] else {
            return None;
        };
        let mut points = &sub.points[..];
        if points.len() == 5 && points[0] == points[4] {
            points = &points[..4];
        }
        let m = self.to_sample();
        let at: Vec<Point> = points
            .iter()
            .map(|p| m.apply(Point { x: p[0], y: p[1] }))
            .collect();
        if at.len() != 4 {
            return None;
        }
        let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
        let across_first = near(at[0].y, at[1].y);
        let aligned = (0..4).all(|i| {
            let (a, b) = (at[i], at[(i + 1) % 4]);
            if (i % 2 == 0) == across_first {
                near(a.y, b.y)
            } else {
                near(a.x, b.x)
            }
        });
        if !aligned {
            return None;
        }
        // Dentro, las muestras con el centro en [lo, hi).
        let first = |v: f64| (v - 0.5).ceil() as i64;
        let (a, b) = (at[0], at[2]);
        let inside = SampleRect {
            x0: first(a.x.min(b.x)),
            y0: first(a.y.min(b.y)),
            x1: first(a.x.max(b.x)),
            y1: first(a.y.max(b.y)),
        };
        Some((inside, [[a.x, a.y], [b.x, b.y]]))
    }
}
