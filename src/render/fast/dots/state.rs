//! Estado gráfico de la ruta de trazos sueltos: se aplica en el orden del
//! contenido y convierte cada racha de trazos en un encargo de pintado.

use super::paint::{Canvas, Layer, SAMPLES, SampleRect, capsule, disc};
use super::parse::{Item, Op, Parsed, Unsupported};
use crate::content::state::DeviceSpace;
use crate::geom::{Matrix, Point};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Medio grosor mínimo, en muestras: con media diagonal de su celda (0,708)
/// todo disco cubre al menos un centro.
const MIN_RADIUS: f64 = 0.71;
/// Medio grosor máximo, en muestras (8 píxeles).
const MAX_RADIUS: f64 = 64.0;
/// Largo máximo de un trazo, en muestras (32 píxeles).
const MAX_LENGTH: f64 = 256.0;
/// Cambios de color que se guardan.
const MAX_LAYERS: usize = 64;
/// Anidamiento de `q`.
const MAX_SAVED: usize = 256;
/// Puntos de un trazado abierto.
const MAX_PATH: usize = 4096;

#[derive(Clone, Copy)]
struct Graphics {
    ctm: Matrix,
    width: f64,
    cap: u8,
    space: DeviceSpace,
    color: [f32; 3],
    clip: SampleRect,
}

/// Cómo pintar una racha de trazos.
#[derive(Clone)]
pub(super) struct Spec {
    /// De usuario a muestras.
    to_sample: Matrix,
    radius: f64,
    round: bool,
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
    pub(super) layers: Vec<Arc<Layer>>,
}

impl Spec {
    /// Pinta los trazos; `false` si alguno no se sabe dibujar.
    pub(super) fn paint(&self, canvas: &Canvas, segments: &[[f64; 4]]) -> bool {
        let m = self.to_sample;
        let map = |x: f64, y: f64| [m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f];
        for &[x0, y0, x1, y1] in segments {
            let p = map(x0, y0);
            if x0 == x1 && y0 == y1 {
                // Sin largo, solo el extremo redondo pinta (ISO 32000, 8.5.3.2).
                if self.round {
                    disc(canvas, &self.layer, self.clip, p, self.radius);
                }
                continue;
            }
            let q = map(x1, y1);
            if !self.round || (q[0] - p[0]).hypot(q[1] - p[1]) > MAX_LENGTH {
                return false;
            }
            capsule(canvas, &self.layer, self.clip, p, q, self.radius);
        }
        !canvas.failed.load(Ordering::Relaxed)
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
                clip: canvas.bounds(),
            },
            saved: Vec::new(),
            path: Vec::new(),
            path_points: 0,
            clip_pending: false,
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

    /// El encargo para trazar con el estado vigente. `None` si no pinta nada.
    fn spec(&mut self, canvas: &Canvas) -> Result<Spec, Unsupported> {
        let m = self.to_sample();
        let (u, v) = (m.a * m.a + m.b * m.b, m.c * m.c + m.d * m.d);
        // Solo semejanzas: con otra matriz el extremo redondo es una elipse.
        if u.is_nan()
            || u <= 0.0
            || (u - v).abs() > u * 1e-9
            || (m.a * m.c + m.b * m.d).abs() > u * 1e-9
        {
            return Err(Unsupported);
        }
        let radius = self.now.width * 0.5 * u.sqrt();
        // El grosor cero es la línea más fina del aparato, y un disco muy fino
        // puede no tocar ningún centro de muestra: otro dibujo.
        if !(MIN_RADIUS..=MAX_RADIUS).contains(&radius) {
            return Err(Unsupported);
        }
        let color = self.now.color;
        let same = |l: &Arc<Layer>| l.color.map(f32::to_bits) == color.map(f32::to_bits);
        if !self.layers.last().is_some_and(same) {
            if self.layers.len() >= MAX_LAYERS {
                return Err(Unsupported);
            }
            self.layers.push(Arc::new(canvas.layer(color)));
        }
        Ok(Spec {
            to_sample: m,
            radius,
            round: self.now.cap == 1,
            clip: self.now.clip,
            layer: Arc::clone(&self.layers[self.layers.len() - 1]),
        })
    }

    /// Recorre un trozo leído y deja en `jobs` las rachas con su encargo.
    pub(super) fn run(
        &mut self,
        canvas: &Canvas,
        parsed: &Parsed,
        jobs: &mut Vec<(Spec, usize, usize)>,
    ) -> Result<(), Unsupported> {
        for item in &parsed.items {
            match *item {
                Item::Segments(mut start, end) => {
                    // El primero puede cerrar un trazado empezado con otros
                    // operadores.
                    if !self.path.is_empty() {
                        let [x0, y0, x1, y1] = parsed.segments[start];
                        self.op(canvas, Op::Move(x0, y0))?;
                        self.op(canvas, Op::Line(x1, y1))?;
                        self.op(canvas, Op::Stroke)?;
                        start += 1;
                    }
                    if self.clip_pending {
                        return Err(Unsupported);
                    }
                    if start < end {
                        jobs.push((self.spec(canvas)?, start, end));
                    }
                }
                Item::Op(op) => self.op(canvas, op)?,
            }
        }
        Ok(())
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
                // El color inicial es negro: en CMYK, con el negro a uno
                // (ISO 32000, 8.6.4).
                let black = match space {
                    DeviceSpace::Cmyk => [0.0, 0.0, 0.0, 1.0],
                    DeviceSpace::Gray | DeviceSpace::Rgb => [0.0; 4],
                };
                self.now.color = space.to_rgb(&black[..space.components()]);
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
        spec.paint(canvas, &segments)
            .then_some(())
            .ok_or(Unsupported)
    }

    /// Fin del trazado, con el recorte pendiente si lo hay.
    fn end_path(&mut self) -> Result<(), Unsupported> {
        if std::mem::take(&mut self.clip_pending) {
            let rect = self.path_rect().ok_or(Unsupported)?;
            self.now.clip = self.now.clip.intersect(rect);
        }
        self.path.clear();
        self.path_points = 0;
        Ok(())
    }

    /// El trazado, si es un rectángulo recto en la imagen, en muestras.
    fn path_rect(&self) -> Option<SampleRect> {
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
        Some(SampleRect {
            x0: first(a.x.min(b.x)),
            y0: first(a.y.min(b.y)),
            x1: first(a.x.max(b.x)),
            y1: first(a.y.max(b.y)),
        })
    }
}
