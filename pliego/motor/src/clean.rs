//! Limpieza: sombras, lomo, márgenes sucios y grano del papel.

use crate::alignment::Analysis;
use crate::js::{clamp, clamped, light};
use crate::paper::{FOLD_WIDTH, interpolate_fold, paper_row};
use crate::projection::{Geometry, Region};
use crate::types::Img;

fn smooth(x: f64) -> f64 {
    let t = clamp(x);
    t * t * (3.0 - 2.0 * t)
}

/// Grano monocromo determinista para el papel recién expuesto. Su amplitud se
/// mide en las zonas en blanco de la página y es cero en papel liso.
pub fn texture(x: i32, y: i32, grain: f64) -> f64 {
    let mut n =
        x.wrapping_add(317).wrapping_mul(0x71a17b) ^ y.wrapping_add(173).wrapping_mul(0x4f35b1d);
    n = (n ^ ((n as u32) >> 16) as i32).wrapping_mul(0x45d9f3b);
    ((((n & 255) + (((n as u32) >> 8) & 255) as i32 - 255) as f64) / 128.0) * grain
}

/// Limpieza de una página fotografiada ya proyectada: el campo de papel se
/// midió sobre la hoja plana ajustada a la proporción original.
pub fn clean_photo_params(geometry: &Geometry) -> Region {
    let (width, height) = (geometry.width as f64, geometry.height as f64);
    Region {
        x: (width * (geometry.sx - 1.0)) / 2.0,
        y: (height * (geometry.sy - 1.0)) / 2.0,
        page_width: width * geometry.sx,
        page_height: height * geometry.sy,
    }
}

/// Parámetros resueltos de `clean_scan`: se calculan una vez por página y
/// permiten limpiar las filas por separado.
pub struct Cleaner<'a> {
    analysis: &'a Analysis,
    width: usize,
    page_w: f64,
    page_h: f64,
    x0: f64,
    y0: f64,
    strength: f64,
    safe: [f64; 4],
    grain: f64,
    slope: f64,
    cos: f64,
    white: f64,
}

impl<'a> Cleaner<'a> {
    /// `None` si el análisis no tiene papel que limpiar.
    pub fn new(
        analysis: &'a Analysis,
        img_w: usize,
        img_h: usize,
        region: Option<Region>,
        strength: f64,
    ) -> Option<Cleaner<'a>> {
        let stock = analysis.stock.as_ref()?;
        let frame = &stock.frame;
        let rim = stock.rim.as_ref();
        let radians = f64::from(analysis.angle) * std::f64::consts::PI / 180.0;
        Some(Cleaner {
            analysis,
            width: img_w,
            page_w: region.map_or(img_w as f64, |r| r.page_width),
            page_h: region.map_or(img_h as f64, |r| r.page_height),
            x0: region.map_or(0.0, |r| r.x),
            y0: region.map_or(0.0, |r| r.y),
            strength,
            safe: [
                frame.left.max(rim.map_or(0.0, |r| r.left)),
                frame.right.min(rim.map_or(1.0, |r| r.right)),
                frame.top.max(rim.map_or(0.0, |r| r.top)),
                frame.bottom.min(rim.map_or(1.0, |r| r.bottom)),
            ],
            grain: stock.grain * 0.52,
            slope: radians.sin(),
            cos: radians.cos(),
            white: light(stock.color[0], stock.color[1], stock.color[2]),
        })
    }

    /// Búfer de trabajo de una fila.
    pub fn buffer(&self) -> Vec<f32> {
        vec![0.0; 3 * self.width]
    }

    /// Limpia la fila `y` (índice dentro de la imagen), cuyos bytes son `data`.
    pub fn row(&self, y: usize, data: &mut [u8], row: &mut [f32]) {
        let analysis = self.analysis;
        let Some(stock) = analysis.stock.as_ref() else {
            return;
        };
        let (w, h) = (self.page_w, self.page_h);
        let (x0, y0) = (self.x0, self.y0);
        let frame = &stock.frame;
        let [safe_left, safe_right, safe_top, safe_bottom] = self.safe;
        let [red, green, blue] = stock.color;
        let (left, right) = analysis.print.map_or((0.0, 1.0), |p| (p.left, p.right));
        let (top, bottom) = analysis.print.map_or((0.0, 1.0), |p| (p.top, p.bottom));
        let framed = frame.top > 0.0 || frame.bottom < 1.0 || frame.left > 0.0 || frame.right < 1.0;
        let capture = analysis.capture.is_some();
        let strength = self.strength;
        let (cos, slope, white) = (self.cos, self.slope, self.white);
        let width = self.width;
        let fy = (y as f64 + y0 + 0.5) / h;
        let rotated_left = 0.5 - 0.5 * cos - (((fy - 0.5) * h) / w) * slope;
        if fy >= frame.top && fy <= frame.bottom {
            paper_row(&stock.field, fy, row, x0, w);
        }
        let vertical = (fy - safe_top).min(safe_bottom - fy);
        let clear_top = 0.031f64.min(top - frame.top - 0.012);
        let clear_bottom = 0.025f64.min(frame.bottom - bottom - 0.012);
        let off_page = smooth((clear_top - fy + frame.top) / 0.012)
            .max(smooth((clear_bottom - frame.bottom + fy) / 0.012));
        for x in 0..width {
            let fx = (x as f64 + x0 + 0.5) / w;
            let p = x * 4;
            let edge = (fx - safe_left).min(safe_right - fx);
            let distance = edge.min(vertical);
            let noise = if distance < 0.07
                || (stock.folds[0].is_some() && fx < FOLD_WIDTH)
                || (stock.folds[1].is_some() && fx > 1.0 - FOLD_WIDTH)
            {
                texture(
                    (x as f64 + x0) as i64 as i32,
                    (y as f64 + y0) as i64 as i32,
                    self.grain,
                )
            } else {
                0.0
            };
            let (r, g, b) = (data[p] as f64, data[p + 1] as f64, data[p + 2] as f64);
            if distance < 0.0 || off_page >= 1.0 {
                data[p] = clamped(r + strength * (red + noise - r));
                data[p + 1] = clamped(g + strength * (green + noise - g));
                data[p + 2] = clamped(b + strength * (blue + noise - b));
                continue;
            }
            let i = x * 3;
            let (lr, lg, lb) = (row[i] as f64, row[i + 1] as f64, row[i + 2] as f64);
            let v = light(r, g, b);
            let local = light(lr, lg, lb);
            let rel = v / local.max(1.0);
            let saturation = (r - g - rel * (lr - lg))
                .abs()
                .max((g - b - rel * (lg - lb)).abs());
            let paper_like = clamp((52.0 - saturation) / 37.0) * clamp((rel - 0.48) / 0.4);
            let outside = (left - fx).max(fx - right);
            let margin_distance = match (capture, analysis.bbox.as_ref()) {
                (true, Some(bx)) => distance
                    .min(fx - bx.left)
                    .min(bx.right - fx)
                    .min(fy - bx.top)
                    .min(bx.bottom - fy),
                _ => distance,
            };
            let feather = 1.0 - smooth(margin_distance / if framed { 0.064 } else { 0.053 });
            let margin = if outside > 0.011 && edge < 0.095 {
                smooth((outside - 0.011) / 0.03) * (1.0 - smooth((edge - 0.047) / 0.048))
            } else {
                0.0
            };
            let mut blank = off_page.max(feather * paper_like).max(margin * paper_like);
            if framed {
                blank = blank
                    .max(margin)
                    .max(feather * smooth((outside - 0.003) / 0.009));
            }
            let adjust = (if framed || capture {
                0.88 + 0.12 * feather
            } else {
                0.72 + 0.28 * feather
            }) * paper_like;
            let mut rr = r + (red - lr) * adjust;
            let mut gg = g + (green - lg) * adjust;
            let mut bb = b + (blue - lb) * adjust;
            let side = if fx < 0.5 { 0 } else { 1 };
            let d = fx.min(1.0 - fx);
            if let Some(fold) = stock.folds[side].as_deref()
                && d < FOLD_WIDTH
            {
                let bg = interpolate_fold(fold, d, fy);
                let shade = clamp((white - bg - 1.0) / (white * 0.18));
                let weight = smooth((FOLD_WIDTH - d) / 0.07) * shade;
                let normalized = clamp(v / (bg - (17f64).min(bg * 0.22) * shade).max(1.0));
                let value = 1.0 - (1.0 - normalized) * smooth((bg - 26.0) / 21.0);
                let pigment =
                    smooth((saturation - 48.0) / 46.0) * smooth((bg / white - 0.52) / 0.31);
                let mix = weight * (1.0 - pigment);
                rr += (red * value - rr) * mix;
                gg += (green * value - gg) * mix;
                bb += (blue * value - bb) * mix;
                let aligned = rotated_left + fx * cos;
                let clear = match analysis.bbox.as_ref() {
                    Some(bx) => (bx.left - aligned).max(aligned - bx.right),
                    None => outside,
                };
                let buffer = if analysis.ruled { 0.028 } else { 0.013 };
                let beyond = smooth((clear - buffer) / 0.012);
                let in_shadow = 1.0 - smooth((d - 0.11) / 0.095);
                let fading = clamp((normalized - 0.52) / 0.28) * (1.0 - pigment);
                blank = blank
                    .max(in_shadow * beyond)
                    .max(smooth((30.0 - bg) / 14.0))
                    .max(in_shadow * fading * clamp((white - bg + 4.0) / 20.0));
                if weight > 0.9 && normalized > 0.54 {
                    blank = blank.max(smooth((normalized - 0.54) / 0.32) * (1.0 - pigment));
                }
                if bg < white * 0.5 && normalized > 0.52 {
                    blank = blank.max(smooth((normalized - 0.52) / 0.33));
                }
            }
            data[p] = clamped(r + strength * (rr - r + (red + noise - rr) * blank));
            data[p + 1] = clamped(g + strength * (gg - g + (green + noise - gg) * blank));
            data[p + 2] = clamped(b + strength * (bb - b + (blue + noise - bb) * blank));
        }
    }
}

/// Limpieza completa de una imagen, sin paralelismo.
pub fn clean_scan(img: &mut Img, analysis: &Analysis, region: Option<Region>, strength: f64) {
    let Some(cleaner) = Cleaner::new(analysis, img.w, img.h, region, strength) else {
        return;
    };
    let mut row = cleaner.buffer();
    let stride = img.w * 4;
    for (y, data) in img.data.chunks_exact_mut(stride).enumerate() {
        cleaner.row(y, data, &mut row);
    }
}
