//! Tono: perfil de la tinta y retoque final de color y nitidez.

use crate::js::{clamp, clamped, light, round, truthy};
use crate::types::{Bounds, Img, Rgb};

/// Carácter de la tinta frontal, medido sobre el centro de la hoja.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ink {
    pub black: f64,
    pub bleed: f64,
    pub pigment: f64,
}

/// Parámetros del retoque de tono (escala 0 a 100).
#[derive(Clone, Copy, Debug)]
pub struct Tone {
    pub contrast: f64,
    pub deyellow: f64,
    pub sharpen: f64,
    pub show_through: bool,
}

pub fn ink_profile(img: &Img, paper: Rgb, frame: &Bounds) -> Ink {
    let (w, h) = (img.w as f64, img.h as f64);
    let [red, green, blue] = paper;
    let white = light(red, green, blue).max(1.0);
    let mut dark = [0u32; 256];
    let (mut samples, mut ink, mut ghost, mut color) = (0f64, 0f64, 0f64, 0f64);
    let pad_x = (frame.right - frame.left) * 0.16;
    let pad_y = (frame.bottom - frame.top) * 0.2;
    let mut y = ((frame.top + pad_y) * h).ceil();
    while y < (frame.bottom - pad_y) * h {
        let mut x = ((frame.left + pad_x) * w).ceil();
        while x < (frame.right - pad_x) * w {
            let p = (y as i64 * img.w as i64 + x as i64) * 4;
            if p >= 0 && (p as usize) + 2 < img.data.len() {
                let p = p as usize;
                let (r, g, b) = (
                    img.data[p] as f64,
                    img.data[p + 1] as f64,
                    img.data[p + 2] as f64,
                );
                let v = light(r, g, b);
                let rel = v / white;
                if rel < 0.81 {
                    let k = round(v);
                    if (0.0..256.0).contains(&k) {
                        dark[k as usize] += 1;
                    }
                    ink += 1.0;
                }
                let cool = (red - blue) * rel - (r - b);
                if rel > 0.73 && rel < 0.965 && cool > 10.0 && b > blue - 10.0 {
                    ghost += 1.0;
                }
                if (r - g - (red - green) * rel).abs() > 34.0
                    || (g - b - (green - blue) * rel).abs() > 34.0
                {
                    color += 1.0;
                }
                samples += 1.0;
            }
            x += 3.0;
        }
        y += 3.0;
    }
    let mut black = 0usize;
    let mut rank = ink * 0.085;
    while black < 255 {
        rank -= dark[black] as f64;
        if rank > 0.0 {
            black += 1;
        } else {
            break;
        }
    }
    let black = black as f64;
    let pigment = clamp((color / samples - 0.003) / 0.025);
    let bleed = clamp((ghost / samples - 0.004) / 0.021)
        * clamp((red - blue - 10.0) / 16.0)
        * clamp((ink / samples - 0.007) / 0.032)
        * clamp((0.51 - black / white) / 0.22)
        * (1.0 - pigment);
    Ink {
        black: (white * 0.57).min(black),
        bleed,
        pigment,
    }
}

/// Resultado de las tablas por nivel de gris de `finish_scan`, que el original
/// guarda en `Float32Array`.
struct Curves {
    gain: [f32; 256],
    lift: [f32; 256],
    balance: [f32; 256],
}

/// Parámetros resueltos del retoque: se calculan una vez por página.
pub struct Finish {
    pub paper: Rgb,
    white: f64,
    sharpness: f64,
    bleed: f64,
    add: [f64; 3],
    curves: Curves,
    radius: usize,
    pub active: bool,
    ink_present: bool,
}

impl Finish {
    pub fn new(paper: Rgb, ink: Option<&Ink>, options: &Tone, longest: usize) -> Finish {
        let [red, green, blue] = paper;
        let white = light(red, green, blue).max(1.0);
        let strength = clamp(options.contrast / 100.0);
        let sharpness = if ink.is_some() {
            clamp(options.sharpen / 100.0)
        } else {
            0.0
        };
        let bleed = match ink {
            Some(i) if options.show_through => i.bleed,
            _ => 0.0,
        };
        let brightest = red.max(green).max(blue);
        let cast = if ink.is_some() {
            brightest - red.min(green).min(blue)
        } else {
            red.min(green) - blue
        };
        let neutral = clamp(options.deyellow / 100.0) * clamp(cast / 5.0);
        let active = truthy(strength) || truthy(neutral) || truthy(bleed) || truthy(sharpness);
        let floor = ink.map_or(0.0, |i| i.black) * 0.79;
        let mut curves = Curves {
            gain: [0.0; 256],
            lift: [0.0; 256],
            balance: [0.0; 256],
        };
        for v in 0..256usize {
            let vf = v as f64;
            let x = clamp((vf - floor) / (white - floor).max(1.0));
            let s = clamp((x - 0.085) / 0.86);
            let t = s * s * (3.0 - 2.0 * s);
            let target = white * (0.16 * x + 0.84 * t);
            let delta = strength * (target - vf.min(white));
            curves.gain[v] = (1.0 + delta.min(0.0) / vf.max(1.0)) as f32;
            curves.lift[v] = (delta.max(0.0) + strength * t * (255.0 - brightest) * 0.92) as f32;
            let rel = clamp(vf / white);
            curves.balance[v] = (neutral * rel * clamp((rel - 0.07) / 0.38)) as f32;
        }
        let radius = ((longest as f64 / 1550.0).round().max(1.0)) as usize;
        Finish {
            paper,
            white,
            sharpness,
            bleed,
            add: [brightest - red, brightest - green, brightest - blue],
            curves,
            radius,
            active,
            ink_present: ink.is_some(),
        }
    }

    /// El plano de luminancia inmutable que usa la nitidez, o `None` si no
    /// hay nitidez o la imagen es pequeña.
    pub fn luma_plane(&self, img: &Img) -> Option<Vec<u8>> {
        if truthy(self.sharpness) && img.w.max(img.h) > 500 {
            let mut luma = vec![0u8; img.w * img.h];
            for (i, l) in luma.iter_mut().enumerate() {
                *l = round(light(
                    img.data[i * 4] as f64,
                    img.data[i * 4 + 1] as f64,
                    img.data[i * 4 + 2] as f64,
                )) as u8;
            }
            Some(luma)
        } else {
            None
        }
    }

    /// Retoca las filas `y0..y1` de `rows` (que contiene solo esas filas).
    pub fn rows(&self, rows: &mut [u8], y0: usize, w: usize, h: usize, luma: Option<&[u8]>) {
        let [red, green, blue] = self.paper;
        let white = self.white;
        let radius = self.radius;
        let dy = radius * w;
        let _ = self.ink_present;
        let nrows = rows.len() / (w * 4);
        for ly in 0..nrows {
            let y = y0 + ly;
            for x in 0..w {
                let p = y * w + x;
                let i = 4 * (ly * w + x);
                let mut r = rows[i] as f64;
                let mut g = rows[i + 1] as f64;
                let mut b = rows[i + 2] as f64;
                let mut v = match luma {
                    Some(l) => l[p] as usize,
                    None => round(light(r, g, b)) as usize,
                };
                let rel = v as f64 / white;
                let diff = (r - g - (red - green) * rel)
                    .abs()
                    .max((g - b - (green - blue) * rel).abs());
                if truthy(self.bleed) && rel > 0.69 && rel < 1.0 {
                    let cool = (red - blue) * rel - (r - b);
                    let mix = self.bleed
                        * clamp((cool - 4.0) / 10.0)
                        * clamp((b - blue + 16.0) / 11.0)
                        * clamp((rel - 0.69) / 0.12)
                        * clamp((1.0 - rel) * 27.0)
                        * clamp((46.0 - diff) / 16.0);
                    if mix > 0.0 {
                        r += (red - r) * mix;
                        g += (green - g) * mix;
                        b += (blue - b) * mix;
                        v = round(light(r, g, b)) as usize;
                    }
                }
                let v = v.min(255);
                let chroma = clamp((diff - 14.0) / 36.0);
                let gain = self.curves.gain[v] as f64;
                let neutralize = self.curves.balance[v] as f64 * (1.0 - chroma);
                let k = gain + (1.0 - gain) * chroma * 0.74;
                let mut offset = self.curves.lift[v] as f64 * (1.0 - 0.86 * chroma);
                if let Some(l) = luma
                    && rel < 0.985
                    && x >= radius
                    && x + radius < w
                    && y >= radius
                    && y + radius < h
                {
                    let nearby = 2.0
                        * (l[p - radius] as f64
                            + l[p + radius] as f64
                            + l[p - dy] as f64
                            + l[p + dy] as f64)
                        + l[p - dy - radius] as f64
                        + l[p - dy + radius] as f64
                        + l[p + dy - radius] as f64
                        + l[p + dy + radius] as f64;
                    let detail = (12.0 * l[p] as f64 - nearby) / 16.0;
                    let edge = clamp((detail.abs() - 3.5) / 9.0) * clamp((1.0 - rel) * 6.0);
                    offset += detail.clamp(-52.0, 27.0)
                        * edge
                        * self.sharpness
                        * 1.42
                        * (1.0 - 0.7 * chroma);
                }
                rows[i] = clamped((r + neutralize * self.add[0]) * k + offset);
                rows[i + 1] = clamped((g + neutralize * self.add[1]) * k + offset);
                rows[i + 2] = clamped((b + neutralize * self.add[2]) * k + offset);
            }
        }
    }
}

/// Retoque completo sobre una imagen entera, sin paralelismo.
pub fn finish_scan(img: &mut Img, paper: Rgb, ink: Option<&Ink>, options: &Tone) {
    let finish = Finish::new(paper, ink, options, img.w.max(img.h));
    if !finish.active {
        return;
    }
    let luma = finish.luma_plane(img);
    let (w, h) = (img.w, img.h);
    finish.rows(&mut img.data, 0, w, h, luma.as_deref());
}
