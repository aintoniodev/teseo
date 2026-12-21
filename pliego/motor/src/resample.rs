//! Remuestreo de la página original al lienzo de salida: giro, escala y
//! desplazamiento en una sola pasada, con núcleos intercambiables.

use crate::clean::texture;
use crate::js::clamped;
use crate::types::{Img, Rgb};

/// Núcleo de interpolación.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resample {
    /// Bilineal: 2x2 muestras.
    Bilinear,
    /// Mitchell-Netravali (B = C = 1/3): suave, sin rebotes apreciables.
    Mitchell,
    /// Catmull-Rom (B = 0, C = 1/2): interpolante y nítido.
    CatmullRom,
    /// Lanczos de orden 3.
    Lanczos3,
}

impl Resample {
    fn radius(self) -> f64 {
        match self {
            Resample::Bilinear => 1.0,
            Resample::Mitchell | Resample::CatmullRom => 2.0,
            Resample::Lanczos3 => 3.0,
        }
    }

    fn kernel(self, x: f64) -> f64 {
        let x = x.abs();
        match self {
            Resample::Bilinear => (1.0 - x).max(0.0),
            Resample::Mitchell => cubic(x, 1.0 / 3.0, 1.0 / 3.0),
            Resample::CatmullRom => cubic(x, 0.0, 0.5),
            Resample::Lanczos3 => {
                if x < 1e-9 {
                    1.0
                } else if x >= 3.0 {
                    0.0
                } else {
                    let a = std::f64::consts::PI * x;
                    3.0 * a.sin() * (a / 3.0).sin() / (a * a)
                }
            }
        }
    }
}

fn cubic(x: f64, b: f64, c: f64) -> f64 {
    if x < 1.0 {
        ((12.0 - 9.0 * b - 6.0 * c) * x * x * x
            + (-18.0 + 12.0 * b + 6.0 * c) * x * x
            + (6.0 - 2.0 * b))
            / 6.0
    } else if x < 2.0 {
        ((-b - 6.0 * c) * x * x * x
            + (6.0 * b + 30.0 * c) * x * x
            + (-12.0 * b - 48.0 * c) * x
            + (8.0 * b + 24.0 * c))
            / 6.0
    } else {
        0.0
    }
}

/// Fondo para el papel recién expuesto: color liso o grano en un mosaico de
/// 112 x 112, como en el original.
pub struct Backdrop {
    paper: Rgb,
    tile: Option<Vec<u8>>,
}

impl Backdrop {
    pub fn new(paper: Rgb, grain: Option<f64>) -> Backdrop {
        let tile = match grain {
            Some(g) if g > 0.3 => {
                let mut t = vec![0u8; 112 * 112 * 3];
                for i in 0..112 * 112 {
                    let n = texture((i % 112) as i32, (i / 112) as i32, g * 0.52);
                    for c in 0..3 {
                        t[3 * i + c] = clamped(paper[c] + n);
                    }
                }
                Some(t)
            }
            _ => None,
        };
        Backdrop { paper, tile }
    }

    #[inline]
    fn at(&self, x: usize, y: usize) -> [f64; 3] {
        match &self.tile {
            Some(t) => {
                let i = 3 * ((y % 112) * 112 + x % 112);
                [t[i] as f64, t[i + 1] as f64, t[i + 2] as f64]
            }
            None => [
                clamped(self.paper[0]) as f64,
                clamped(self.paper[1]) as f64,
                clamped(self.paper[2]) as f64,
            ],
        }
    }
}

/// Transformación del lienzo: trasladar al centro, escalar y girar.
#[derive(Clone, Copy, Debug)]
pub struct Warp {
    pub width: usize,
    pub height: usize,
    pub dx: f64,
    pub dy: f64,
    pub sx: f64,
    pub sy: f64,
    /// Radianes, positivo en sentido horario.
    pub angle: f64,
}

pub struct Sampler<'a> {
    src: &'a Img,
    warp: Warp,
    kind: Resample,
    backdrop: &'a Backdrop,
    scale_x: f64,
    scale_y: f64,
    cos: f64,
    sin: f64,
    minify: f64,
    /// Desplazamiento entero cuando la transformación es una traslación.
    copy: Option<(i64, i64)>,
}

impl<'a> Sampler<'a> {
    pub fn new(src: &'a Img, warp: Warp, kind: Resample, backdrop: &'a Backdrop) -> Sampler<'a> {
        let scale_x = warp.width as f64 / src.w as f64 * warp.sx;
        let scale_y = warp.height as f64 / src.h as f64 * warp.sy;
        let (sin, cos) = warp.angle.sin_cos();
        // Al reducir, el núcleo se ensancha para promediar los píxeles de origen.
        let minify = (1.0 / scale_x.abs().min(scale_y.abs())).clamp(1.0, 16.0);
        let minify = if minify.is_finite() { minify } else { 1.0 };
        // Una traslación entera copia los píxeles: ningún núcleo debe suavizarlos.
        let integer = |v: f64| (v - v.round()).abs() < 1e-9;
        let (ox, oy) = (
            (src.w as f64 - warp.width as f64) / 2.0 - warp.dx,
            (src.h as f64 - warp.height as f64) / 2.0 - warp.dy,
        );
        let copy = (warp.angle == 0.0
            && (scale_x - 1.0).abs() < 1e-12
            && (scale_y - 1.0).abs() < 1e-12
            && integer(ox)
            && integer(oy)
            && ox.abs() < 1e9
            && oy.abs() < 1e9)
            .then(|| (ox.round() as i64, oy.round() as i64));
        Sampler {
            src,
            warp,
            kind,
            backdrop,
            scale_x,
            scale_y,
            cos,
            sin,
            minify,
            copy,
        }
    }

    /// Escribe la fila `y` del lienzo (RGBA).
    pub fn row(&self, y: usize, out: &mut [u8]) {
        let Warp {
            width,
            height,
            dx,
            dy,
            ..
        } = self.warp;
        if let Some((ox, oy)) = self.copy {
            let sy = y as i64 + oy;
            for x in 0..width {
                let sx = x as i64 + ox;
                let i = x * 4;
                if sx >= 0 && sy >= 0 && (sx as usize) < self.src.w && (sy as usize) < self.src.h {
                    let p = (sy as usize * self.src.w + sx as usize) * 4;
                    out[i..i + 3].copy_from_slice(&self.src.data[p..p + 3]);
                    out[i + 3] = 255;
                } else {
                    self.paint(x, y, &mut out[i..i + 4], None);
                }
            }
            return;
        }
        let (sw, sh) = (self.src.w as f64, self.src.h as f64);
        let cy = height as f64 / 2.0 + dy;
        let cx = width as f64 / 2.0 + dx;
        let ydest = y as f64 + 0.5 - cy;
        let m = self.minify;
        let r = self.kind.radius() * m;
        let max_taps = (2.0 * r).ceil() as usize + 2;
        let mut wx = vec![0f64; max_taps];
        let mut wy = vec![0f64; max_taps];
        for x in 0..width {
            let xd = (x as f64 + 0.5 - cx) / self.scale_x;
            let yd = ydest / self.scale_y;
            // Coordenadas continuas del origen (el píxel i cubre [i, i + 1)).
            let u = xd * self.cos + yd * self.sin + sw / 2.0;
            let v = -xd * self.sin + yd * self.cos + sh / 2.0;
            let i = x * 4;
            let cover = edge_cover(u, sw) * edge_cover(v, sh);
            if !cover.is_finite() || cover <= 0.0 {
                self.paint(x, y, &mut out[i..i + 4], None);
                continue;
            }
            let (fx, fy) = (u - 0.5, v - 0.5);
            let (x0, nx) = taps(self.kind, fx, m, r, &mut wx);
            let (y0, ny) = taps(self.kind, fy, m, r, &mut wy);
            let mut acc = [0f64; 3];
            for (ty, &wyv) in wy[..ny].iter().enumerate() {
                let sy = (y0 + ty as i64).clamp(0, self.src.h as i64 - 1) as usize;
                let row = &self.src.data[sy * self.src.w * 4..(sy + 1) * self.src.w * 4];
                let mut line = [0f64; 3];
                for (tx, &wxv) in wx[..nx].iter().enumerate() {
                    let sx = (x0 + tx as i64).clamp(0, self.src.w as i64 - 1) as usize;
                    let p = sx * 4;
                    line[0] += wxv * row[p] as f64;
                    line[1] += wxv * row[p + 1] as f64;
                    line[2] += wxv * row[p + 2] as f64;
                }
                acc[0] += wyv * line[0];
                acc[1] += wyv * line[1];
                acc[2] += wyv * line[2];
            }
            if cover >= 1.0 {
                for c in 0..3 {
                    out[i + c] = clamped(acc[c]);
                }
                out[i + 3] = 255;
            } else {
                self.paint(x, y, &mut out[i..i + 4], Some((acc, cover)));
            }
        }
    }

    fn paint(&self, x: usize, y: usize, px: &mut [u8], image: Option<([f64; 3], f64)>) {
        let bg = self.backdrop.at(x, y);
        for c in 0..3 {
            px[c] = match image {
                Some((acc, cover)) => clamped(bg[c] + cover * (acc[c].clamp(0.0, 255.0) - bg[c])),
                None => bg[c] as u8,
            };
        }
        px[3] = 255;
    }
}

/// Cobertura del borde de la imagen: rampa de un píxel centrada en el borde.
#[inline]
fn edge_cover(u: f64, size: f64) -> f64 {
    ((u + 0.5).clamp(0.0, 1.0)) * ((size - u + 0.5).clamp(0.0, 1.0))
}

/// Pesos normalizados de las muestras alrededor de `f`. Devuelve el primer
/// índice y el número de muestras.
fn taps(kind: Resample, f: f64, m: f64, r: f64, w: &mut [f64]) -> (i64, usize) {
    let first = (f - r).floor() as i64 + 1;
    let last = (f + r).floor() as i64;
    let n = ((last - first + 1).max(1) as usize).min(w.len());
    let mut sum = 0.0;
    for (k, slot) in w[..n].iter_mut().enumerate() {
        let wv = kind.kernel(((first + k as i64) as f64 - f) / m);
        *slot = wv;
        sum += wv;
    }
    if sum.abs() > 1e-12 {
        for slot in &mut w[..n] {
            *slot /= sum;
        }
    } else {
        w[0] = 1.0;
        return (f.round() as i64, 1);
    }
    (first, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: usize, h: usize) -> Img {
        let mut img = Img::new(w, h);
        for (i, px) in img.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = ((i % w) * 5 + (i / w) * 3) as u8;
            px.copy_from_slice(&[v, v / 2, 255 - v, 255]);
        }
        img
    }

    fn render(img: &Img, warp: Warp, kind: Resample) -> Vec<u8> {
        let backdrop = Backdrop::new([240.0, 235.0, 220.0], None);
        let sampler = Sampler::new(img, warp, kind, &backdrop);
        let mut out = vec![0u8; warp.width * warp.height * 4];
        for (y, row) in out.chunks_exact_mut(warp.width * 4).enumerate() {
            sampler.row(y, row);
        }
        out
    }

    #[test]
    fn la_identidad_copia_los_pixeles_con_cualquier_nucleo() {
        let img = gradient(40, 30);
        for kind in [
            Resample::Bilinear,
            Resample::Mitchell,
            Resample::CatmullRom,
            Resample::Lanczos3,
        ] {
            let warp = Warp {
                width: 40,
                height: 30,
                dx: 0.0,
                dy: 0.0,
                sx: 1.0,
                sy: 1.0,
                angle: 0.0,
            };
            assert_eq!(render(&img, warp, kind), img.data, "{kind:?}");
        }
    }

    #[test]
    fn un_color_liso_sigue_liso_al_girar() {
        let mut img = Img::new(50, 50);
        img.data
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|p| p.copy_from_slice(&[90, 120, 150, 255]));
        for kind in [
            Resample::Bilinear,
            Resample::Mitchell,
            Resample::CatmullRom,
            Resample::Lanczos3,
        ] {
            let warp = Warp {
                width: 50,
                height: 50,
                dx: 0.0,
                dy: 0.0,
                sx: 0.8,
                sy: 0.8,
                angle: 0.3,
            };
            let out = render(&img, warp, kind);
            // El centro conserva el color; el borde se mezcla con el fondo.
            let c = (25 * 50 + 25) * 4;
            assert_eq!(&out[c..c + 3], &[90, 120, 150], "{kind:?}");
            assert_eq!(&out[0..3], &[240, 235, 220], "{kind:?}");
        }
    }

    #[test]
    fn los_pesos_de_cada_nucleo_suman_uno() {
        for kind in [
            Resample::Bilinear,
            Resample::Mitchell,
            Resample::CatmullRom,
            Resample::Lanczos3,
        ] {
            for step in 0..10 {
                let f = 7.0 + step as f64 / 10.0;
                let mut w = [0.0; 64];
                let (_, n) = taps(kind, f, 1.0, kind.radius(), &mut w);
                let sum: f64 = w[..n].iter().sum();
                assert!((sum - 1.0).abs() < 1e-12, "{kind:?}: {sum}");
            }
        }
    }
}
