//! Lienzo RGBA en `f32` con alfa premultiplicado para el camino rápido.
//!
//! Cada capa guarda su rectángulo visible en píxeles de la imagen. El color se
//! mezcla con la fórmula de ISO 32000 11.3.5 y el alfa agregado de los grupos
//! no aislados se lleva aparte en `own_alpha`.

use super::flatten::Region;
use crate::render::blend::blend;
use crate::scene::Blend;

/// Intersección de dos regiones de píxeles.
#[inline]
pub(super) fn intersect(a: Region, b: Region) -> Region {
    Region {
        x0: a.x0.max(b.x0),
        y0: a.y0.max(b.y0),
        x1: a.x1.min(b.x1),
        y1: a.y1.min(b.y1),
    }
}

/// Caja de píxeles que toca un rectángulo en coordenadas de dispositivo.
pub(super) fn pixel_box(rect: crate::geom::Rect, width: u32, height: u32) -> Region {
    let w = width as f64;
    let h = height as f64;
    if !rect.x0().is_finite()
        || !rect.y0().is_finite()
        || !rect.x1().is_finite()
        || !rect.y1().is_finite()
    {
        return Region {
            x0: 0,
            y0: 0,
            x1: width as i32,
            y1: height as i32,
        };
    }
    let x0 = rect.x0().floor().clamp(0.0, w) as i32;
    let y0 = rect.y0().floor().clamp(0.0, h) as i32;
    let x1 = rect.x1().ceil().clamp(0.0, w) as i32;
    let y1 = rect.y1().ceil().clamp(0.0, h) as i32;
    Region { x0, y0, x1, y1 }
}

/// Capa de píxeles premultiplicados.
#[derive(Default)]
pub(super) struct Layer {
    pub rect: Region,
    pub rgba: Vec<f32>,
    pub own_alpha: Vec<f32>,
    pub track_own: bool,
}

impl Layer {
    pub fn width(&self) -> i32 {
        (self.rect.x1 - self.rect.x0).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.rect.y1 - self.rect.y0).max(0)
    }

    pub fn pixels(&self) -> usize {
        (self.width() as usize) * (self.height() as usize)
    }

    /// Capa aislada transparente sobre `rect`.
    pub fn init_isolated(&mut self, rect: Region) {
        self.rect = rect;
        let n = self.pixels();
        self.rgba.clear();
        self.rgba.resize(n * 4, 0.0);
        self.own_alpha.clear();
        self.track_own = false;
    }

    /// Capa opaca inicializada con una imagen RGB de partida.
    pub fn init_background(&mut self, rect: Region, background: &[u8], image_width: usize) {
        self.rect = rect;
        let w = (rect.x1 - rect.x0).max(0) as usize;
        let h = (rect.y1 - rect.y0).max(0) as usize;
        let n = w * h;
        self.rgba.clear();
        self.rgba.resize(n * 4, 0.0);
        self.own_alpha.clear();
        self.track_own = false;
        for row in 0..h {
            let abs_y = (rect.y0 as usize) + row;
            for col in 0..w {
                let abs_x = (rect.x0 as usize) + col;
                let src = (abs_y * image_width + abs_x) * 3;
                let dst = (row * w + col) * 4;
                if src + 2 < background.len() {
                    self.rgba[dst] = f32::from(background[src]) / 255.0;
                    self.rgba[dst + 1] = f32::from(background[src + 1]) / 255.0;
                    self.rgba[dst + 2] = f32::from(background[src + 2]) / 255.0;
                } else {
                    self.rgba[dst] = 1.0;
                    self.rgba[dst + 1] = 1.0;
                    self.rgba[dst + 2] = 1.0;
                }
                self.rgba[dst + 3] = 1.0;
            }
        }
    }

    /// Capa no aislada que empieza con el fondo de `parent` en `rect`.
    ///
    /// `rect` debe estar contenido en `parent.rect`.
    pub fn init_non_isolated(&mut self, rect: Region, parent: &Layer) {
        self.rect = rect;
        let w = (rect.x1 - rect.x0).max(0) as usize;
        let h = (rect.y1 - rect.y0).max(0) as usize;
        let n = w * h;
        self.rgba.clear();
        self.rgba.resize(n * 4, 0.0);
        if w > 0 && h > 0 {
            let pw = parent.width() as usize;
            for y in 0..h {
                let abs_y = rect.y0 + y as i32;
                let src = ((abs_y - parent.rect.y0) as usize * pw
                    + (rect.x0 - parent.rect.x0) as usize)
                    * 4;
                let dst = y * w * 4;
                self.rgba[dst..dst + w * 4].copy_from_slice(&parent.rgba[src..src + w * 4]);
            }
        }
        self.own_alpha.clear();
        self.own_alpha.resize(n, 0.0);
        self.track_own = true;
    }

    #[inline]
    pub fn index_of(&self, x: i32, y: i32) -> usize {
        let w = self.width();
        ((y - self.rect.y0) as usize) * (w as usize) + ((x - self.rect.x0) as usize)
    }

    #[inline]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.rect.x0 && x < self.rect.x1 && y >= self.rect.y0 && y < self.rect.y1
    }

    /// Mezcla `color` (sin premultiplicar) con alfa `alpha` en el píxel.
    #[inline]
    pub fn composite(&mut self, x: i32, y: i32, color: [f32; 3], alpha: f32, mode: Blend) {
        if !self.contains(x, y) {
            return;
        }
        let idx = self.index_of(x, y);
        self.composite_index(idx, color, alpha, mode);
    }

    /// Mezcla en el píxel de índice local `idx`.
    #[inline]
    pub fn composite_index(&mut self, idx: usize, color: [f32; 3], alpha: f32, mode: Blend) {
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let cs = [
            color[0].clamp(0.0, 1.0),
            color[1].clamp(0.0, 1.0),
            color[2].clamp(0.0, 1.0),
        ];
        let base = idx * 4;
        let ab = self.rgba[base + 3];
        let ar = ab + a - ab * a;
        if ar <= 0.0 {
            self.rgba[base] = 0.0;
            self.rgba[base + 1] = 0.0;
            self.rgba[base + 2] = 0.0;
            self.rgba[base + 3] = 0.0;
            return;
        }
        if mode == Blend::Normal {
            let inv = 1.0 - a;
            let r = self.rgba[base] * inv + a * cs[0];
            let g = self.rgba[base + 1] * inv + a * cs[1];
            let b = self.rgba[base + 2] * inv + a * cs[2];
            self.rgba[base] = r.clamp(0.0, ar);
            self.rgba[base + 1] = g.clamp(0.0, ar);
            self.rgba[base + 2] = b.clamp(0.0, ar);
        } else {
            let cb = if ab > 0.0 {
                [
                    self.rgba[base] / ab,
                    self.rgba[base + 1] / ab,
                    self.rgba[base + 2] / ab,
                ]
            } else {
                [0.0; 3]
            };
            let bl = blend(mode, cb, cs);
            let inv = 1.0 - a;
            for ch in 0..3 {
                let value = inv * self.rgba[base + ch] + a * (1.0 - ab) * cs[ch] + a * ab * bl[ch];
                self.rgba[base + ch] = value.clamp(0.0, ar);
            }
        }
        self.rgba[base + 3] = ar.clamp(0.0, 1.0);
        if self.track_own {
            let old = self.own_alpha[idx];
            self.own_alpha[idx] = old + a - old * a;
        }
    }
}

/// Compone la capa raíz sobre blanco y devuelve los bytes RGB de la banda.
pub(super) fn band_to_rgb(
    layer: &Layer,
    band_top: i32,
    width: usize,
    band_h: usize,
    out: &mut Vec<u8>,
) {
    out.clear();
    out.reserve(width * band_h * 3);
    let lw = layer.width() as usize;
    for row in 0..band_h {
        let abs_y = band_top + row as i32;
        let base_row = ((abs_y - layer.rect.y0) as usize * lw) + ((0 - layer.rect.x0) as usize);
        for col in 0..width {
            let idx = base_row + col;
            let base = idx * 4;
            let a = layer.rgba[base + 3].clamp(0.0, 1.0);
            let white = 1.0 - a;
            for ch in 0..3 {
                let value = (layer.rgba[base + ch] + white).clamp(0.0, 1.0);
                out.push((value * 255.0).round() as u8);
            }
        }
    }
}
