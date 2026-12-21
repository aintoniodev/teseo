//! Proyección de una hoja fotografiada a un rectángulo.

use crate::clean::texture;
use crate::js::clamped;
use crate::types::{Bounds, Corners, Img, Rgb};

/// Tamaño, escala y desplazamiento del resultado y giro adicional.
#[derive(Clone, Copy, Debug)]
pub struct Geometry {
    pub width: usize,
    pub height: usize,
    pub sx: f64,
    pub sy: f64,
    pub dx: f64,
    pub dy: f64,
    pub angle: f64,
}

/// Fragmento de la página original (para renderizar por trozos).
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub x: f64,
    pub y: f64,
    pub page_width: f64,
    pub page_height: f64,
}

/// Lo que la proyección necesita del análisis.
#[derive(Clone, Copy)]
pub struct Scene<'a> {
    pub bounds: &'a Bounds,
    pub angle_deg: f64,
    pub corners: &'a Corners,
    pub paper: Rgb,
    pub grain: Option<f64>,
    pub capture: bool,
}

#[derive(Clone, Copy)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
    p: f64,
    q: f64,
}

/// Matriz de la proyección del rectángulo unidad al cuadrilátero medido. Los
/// cuatro puntos de origen ya incluyen el giro inverso de la página.
fn transform(corners: &Corners, w: f64, h: f64, angle: f64) -> Matrix {
    let (sin, cos) = angle.sin_cos();
    let m: Vec<(f64, f64)> = corners
        .iter()
        .map(|c| {
            let u = (c.x - 0.5) * w;
            let v = (c.y - 0.5) * h;
            (
                u * cos + v * sin + (w - 1.0) / 2.0,
                v * cos - u * sin + (h - 1.0) / 2.0,
            )
        })
        .collect();
    let ((ax, ay), (bx, by), (cx, cy), (dx, dy)) = (m[0], m[1], m[2], m[3]);
    let (ex, ey) = (bx - cx, by - cy);
    let (fx, fy) = (dx - cx, dy - cy);
    let gx = ax - bx + cx - dx;
    let gy = ay - by + cy - dy;
    let det = ex * fy - fx * ey;
    let p = (gx * fy - fx * gy) / det;
    let q = (ex * gy - gx * ey) / det;
    Matrix {
        a: (1.0 + p) * bx - ax,
        b: (1.0 + q) * dx - ax,
        c: ax,
        d: (1.0 + p) * by - ay,
        e: (1.0 + q) * dy - ay,
        f: ay,
        p,
        q,
    }
}

pub struct Projector<'a> {
    source: &'a Img,
    scene: Scene<'a>,
    geometry: Geometry,
    matrix: Matrix,
    du: f64,
    dv: f64,
    sin: f64,
    cos: f64,
    first: f64,
    top: f64,
    step_u: f64,
    step_v: f64,
    step_x: f64,
    step_y: f64,
    step_s: f64,
}

impl<'a> Projector<'a> {
    pub fn new(
        source: &'a Img,
        scene: Scene<'a>,
        geometry: Geometry,
        region: Option<Region>,
    ) -> Projector<'a> {
        let (w, h) = (source.w as f64, source.h as f64);
        let Geometry {
            width,
            height,
            dx,
            dy,
            sx,
            sy,
            angle,
        } = geometry;
        let (width_f, height_f) = (width as f64, height as f64);
        let measured = scene.angle_deg * (std::f64::consts::PI / 180.0);
        let mut matrix = transform(
            scene.corners,
            region.map_or(w, |r| r.page_width),
            region.map_or(h, |r| r.page_height),
            measured,
        );
        if let Some(r) = region {
            matrix.a -= r.x * matrix.p;
            matrix.b -= r.x * matrix.q;
            matrix.c -= r.x;
            matrix.d -= r.y * matrix.p;
            matrix.e -= r.y * matrix.q;
            matrix.f -= r.y;
        }
        let b = scene.bounds;
        let du = 1.0 / ((b.right - b.left) * sx * width_f);
        let dv = 1.0 / ((b.bottom - b.top) * sy * height_f);
        let (sin, cos) = (angle - measured).sin_cos();
        let first = 0.5 - dx - width_f / 2.0;
        let top = 0.5 - dy - height_f / 2.0;
        let step_u = du * cos;
        let step_v = -dv * sin;
        Projector {
            source,
            scene,
            geometry,
            matrix,
            du,
            dv,
            sin,
            cos,
            first,
            top,
            step_u,
            step_v,
            step_x: matrix.a * step_u + matrix.b * step_v,
            step_y: matrix.d * step_u + matrix.e * step_v,
            step_s: matrix.p * step_u + matrix.q * step_v,
        }
    }

    /// Escribe la fila `y` del resultado (RGBA, `width * 4` bytes).
    pub fn row(&self, y: usize, out: &mut [u8]) {
        let Geometry {
            width,
            height,
            sx,
            sy,
            ..
        } = self.geometry;
        let (width_f, height_f) = (width as f64, height as f64);
        let m = &self.matrix;
        let b = self.scene.bounds;
        let (w, h) = (self.source.w, self.source.h);
        let data = &self.source.data;
        let stride = w * 4;
        let yf = y as f64;
        let u0 = (self.first * self.cos + (self.top + yf) * self.sin
            - (b.left - 0.5) * sx * width_f)
            * self.du;
        let v0 =
            ((self.top + yf) * self.cos - self.first * self.sin - (b.top - 0.5) * sy * height_f)
                * self.dv;
        let mut rx = m.a * u0 + m.b * v0 + m.c;
        let mut ry = m.d * u0 + m.e * v0 + m.f;
        let mut s = 1.0 + m.p * u0 + m.q * v0;
        for x in 0..width {
            let col = rx / s;
            let line = ry / s;
            let i = x * 4;
            let xf = x as f64;
            let outside = self.scene.capture
                && ((u0 + xf * self.step_u - 0.5).abs() > 0.4975
                    || (v0 + xf * self.step_v - 0.5).abs() > 0.4975);
            if outside || col < 0.0 || col >= w as f64 - 1.0 || line < 0.0 || line >= h as f64 - 1.0
            {
                let noise = self
                    .scene
                    .grain
                    .map_or(0.0, |g| texture(x as i32, y as i32, g * 0.52));
                for k in 0..3 {
                    out[i + k] = clamped(self.scene.paper[k] + noise);
                }
            } else {
                let ix = col as usize;
                let iy = line as usize;
                let u = col - ix as f64;
                let t = line - iy as f64;
                let pos = stride * iy + 4 * ix;
                for k in 0..3 {
                    let j = pos + k;
                    let (d00, d10) = (data[j] as f64, data[j + 4] as f64);
                    let (d01, d11) = (data[j + stride] as f64, data[j + stride + 4] as f64);
                    let a = d00 + u * (d10 - d00);
                    let bb = d01 + u * (d11 - d01);
                    out[i + k] = clamped(a + t * (bb - a));
                }
            }
            out[i + 3] = 255;
            rx += self.step_x;
            ry += self.step_y;
            s += self.step_s;
        }
    }
}

/// Proyección completa, sin paralelismo.
pub fn project(source: &Img, scene: Scene<'_>, geometry: Geometry, region: Option<Region>) -> Img {
    let projector = Projector::new(source, scene, geometry, region);
    let mut out = Img::new(geometry.width, geometry.height);
    let stride = geometry.width * 4;
    for (y, row) in out.data.chunks_exact_mut(stride.max(4)).enumerate() {
        projector.row(y, row);
    }
    out
}
