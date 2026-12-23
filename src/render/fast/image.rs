//! Imágenes RGB: media ponderada por el área cuando el píxel cubre varias
//! muestras, vecino más cercano dentro de una muestra y cobertura en bordes.

use super::band::BandWorker;
use super::draw::{DrawCtx, MaskMul};
use super::image_masked::sample_masked;
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::scene::{Blend, ImageId, StateId};

fn clip_halfplane(
    src: &[Point; 12],
    n: usize,
    dst: &mut [Point; 12],
    axis: u8,
    bound: f64,
    keep_greater: bool,
) -> usize {
    let coord = |p: Point| if axis == 0 { p.x } else { p.y };
    let make = |axis: u8, a: Point, b: Point, bound: f64| {
        if axis == 0 {
            let t = (bound - a.x) / (b.x - a.x);
            Point::new(bound, a.y + (b.y - a.y) * t)
        } else {
            let t = (bound - a.y) / (b.y - a.y);
            Point::new(a.x + (b.x - a.x) * t, bound)
        }
    };
    if n == 0 {
        return 0;
    }
    let mut out_n = 0usize;
    let inside = |p: Point| {
        let c = coord(p);
        if keep_greater { c >= bound } else { c <= bound }
    };
    let mut prev = src[n - 1];
    let mut prev_in = inside(prev);
    for &cur in &src[..n] {
        let cur_in = inside(cur);
        if cur_in != prev_in {
            let p = make(axis, prev, cur, bound);
            if out_n < 12 {
                dst[out_n] = p;
                out_n += 1;
            }
        }
        if cur_in && out_n < 12 {
            dst[out_n] = cur;
            out_n += 1;
        }
        prev = cur;
        prev_in = cur_in;
    }
    out_n
}

/// Área de la huella `poly` dentro del rectángulo `[x0, x1] x [y0, y1]`.
pub(super) fn clipped_area(poly: &[Point], [x0, x1, y0, y1]: [f64; 4]) -> f64 {
    let mut a = [Point::default(); 12];
    let mut b = [Point::default(); 12];
    let mut scratch = [Point::default(); 12];
    for (i, p) in poly.iter().enumerate().take(4) {
        a[i] = *p;
    }
    let n = 4usize;
    let n = clip_halfplane(&a, n, &mut b, 0, x0, true);
    let n = clip_halfplane(&b, n, &mut scratch, 0, x1, false);
    let n = clip_halfplane(&scratch, n, &mut a, 1, y0, true);
    let n = clip_halfplane(&a, n, &mut b, 1, y1, false);
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for i in 0..n {
        let p = b[i];
        let q = b[(i + 1) % n];
        sum += p.x * q.y - q.x * p.y;
    }
    (sum * 0.5).abs()
}

pub(super) struct ImagePixel {
    pub color: [f32; 3],
    pub coverage: f32,
}

/// Huella de un píxel en el cuadrado de la imagen, con `y` hacia abajo.
pub(super) struct Footprint {
    pub poly: [Point; 4],
    pub area: f64,
    /// `[x0, x1, y0, y1]` de la huella.
    pub bounds: [f64; 4],
}

/// `None` si el píxel no toca la imagen.
pub(super) fn footprint(inv: &Matrix, col: i32, row_abs: i32) -> Option<Footprint> {
    let mut poly = [Point::default(); 4];
    let corners = [
        (col as f64, row_abs as f64),
        ((col + 1) as f64, row_abs as f64),
        ((col + 1) as f64, (row_abs + 1) as f64),
        (col as f64, (row_abs + 1) as f64),
    ];
    for (i, &(x, y)) in corners.iter().enumerate() {
        let p = inv.apply(Point::new(x, y));
        poly[i] = Point::new(p.x, 1.0 - p.y);
    }
    let area = (inv.a * inv.d - inv.b * inv.c).abs();
    if !area.is_finite() || area <= 0.0 {
        return None;
    }
    let mut min_u = f64::INFINITY;
    let mut max_u = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in poly {
        min_u = min_u.min(p.x);
        max_u = max_u.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    if max_u <= 0.0 || min_u >= 1.0 || max_y <= 0.0 || min_y >= 1.0 {
        return None;
    }
    Some(Footprint {
        poly,
        area,
        bounds: [min_u, max_u, min_y, max_y],
    })
}

/// Primera y última de `count` celdas que toca el intervalo `[low, high]`.
pub(super) fn cells(low: f64, high: f64, count: usize) -> (usize, usize) {
    let last = (count - 1) as f64;
    let at = |v: f64| (v * count as f64).floor().clamp(0.0, last) as usize;
    (at(low), at(high))
}

/// La huella de un píxel y las celdas de la imagen que toca.
struct Covered {
    poly: [Point; 4],
    bounds: [f64; 4],
    /// `[c0, c1, r0, r1]`, ambos extremos dentro.
    cells: [usize; 4],
    size: (usize, usize),
}

impl Covered {
    /// El área cubierta y el color sumado por áreas.
    fn sum(&self, bytes: &[u8], straight: bool) -> (f64, [f64; 3]) {
        let (width, height) = self.size;
        let [c0, c1, r0, r1] = self.cells;
        let [min_u, max_u, min_y, max_y] = self.bounds;
        let overlap =
            |low: f64, high: f64, from: f64, to: f64| (to.min(high) - from.max(low)).max(0.0);
        let mut total = 0.0f64;
        let mut sums = [0.0f64; 3];
        for r in r0..=r1 {
            for c in c0..=c1 {
                let cell = [
                    c as f64 / width as f64,
                    (c + 1) as f64 / width as f64,
                    r as f64 / height as f64,
                    (r + 1) as f64 / height as f64,
                ];
                let area = if straight {
                    let [x0, x1, y0, y1] = cell;
                    overlap(min_u, max_u, x0, x1) * overlap(min_y, max_y, y0, y1)
                } else {
                    clipped_area(&self.poly, cell)
                };
                if area <= 0.0 {
                    continue;
                }
                total += area;
                let off = (r * width + c) * 3;
                if off + 2 < bytes.len() {
                    sums[0] += f64::from(bytes[off]) * area;
                    sums[1] += f64::from(bytes[off + 1]) * area;
                    sums[2] += f64::from(bytes[off + 2]) * area;
                }
            }
        }
        (total, sums)
    }
}

/// Muestrea un píxel en coordenadas absolutas de dispositivo.
pub(super) fn sample_pixel(
    inv: &Matrix,
    bytes: &[u8],
    width: usize,
    height: usize,
    col: i32,
    row_abs: i32,
) -> Option<ImagePixel> {
    let Footprint {
        poly,
        area: pixel_area,
        bounds: [min_u, max_u, min_y, max_y],
    } = footprint(inv, col, row_abs)?;
    let (c0, c1) = cells(min_u, max_u, width);
    let (r0, r1) = cells(min_y, max_y, height);
    let count = ((c1 - c0 + 1) as u128).saturating_mul((r1 - r0 + 1) as u128);
    if count > 4096 {
        return sample_pixel_supersampled(inv, bytes, width, height, col, row_abs);
    }
    let footprint = Covered {
        poly,
        bounds: [min_u, max_u, min_y, max_y],
        cells: [c0, c1, r0, r1],
        size: (width, height),
    };
    // Con la imagen derecha la huella es un rectángulo y basta multiplicar.
    // Redondea distinto que el recorte, así que en un borde o en un empate al
    // medio se recorta: los bytes no cambian.
    let straight = inv.b == 0.0 && inv.c == 0.0;
    let (mut total, mut sums) = footprint.sum(bytes, straight);
    let tie = |sum: f64| (sum / total - (sum / total).floor() - 0.5).abs() < 1e-6;
    if straight && (total < pixel_area * (1.0 - 1e-6) || sums.into_iter().any(tie)) {
        (total, sums) = footprint.sum(bytes, false);
    }
    if total <= 0.0 {
        return None;
    }
    let color = [
        (sums[0] / total / 255.0) as f32,
        (sums[1] / total / 255.0) as f32,
        (sums[2] / total / 255.0) as f32,
    ];
    let coverage = (total / pixel_area).clamp(0.0, 1.0) as f32;
    Some(ImagePixel { color, coverage })
}

fn sample_pixel_supersampled(
    inv: &Matrix,
    bytes: &[u8],
    width: usize,
    height: usize,
    col: i32,
    row_abs: i32,
) -> Option<ImagePixel> {
    let mut sums = [0.0f64; 3];
    let mut count = 0u32;
    for sy in 0..4 {
        for sx in 0..4 {
            let x = col as f64 + (sx as f64 + 0.5) / 4.0;
            let y = row_abs as f64 + (sy as f64 + 0.5) / 4.0;
            let p = inv.apply(Point::new(x, y));
            let u = p.x;
            let v = p.y;
            if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                continue;
            }
            let c = ((u * width as f64).floor() as usize).min(width - 1);
            let r = (((1.0 - v) * height as f64).floor() as usize).min(height - 1);
            let off = (r * width + c) * 3;
            if off + 2 >= bytes.len() {
                continue;
            }
            sums[0] += f64::from(bytes[off]);
            sums[1] += f64::from(bytes[off + 1]);
            sums[2] += f64::from(bytes[off + 2]);
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    let inv_count = 1.0 / f64::from(count);
    Some(ImagePixel {
        color: [
            (sums[0] * inv_count / 255.0) as f32,
            (sums[1] * inv_count / 255.0) as f32,
            (sums[2] * inv_count / 255.0) as f32,
        ],
        coverage: count as f32 / 16.0,
    })
}

impl BandWorker<'_> {
    pub(super) fn draw_image(
        &mut self,
        image_id: ImageId,
        to_node: crate::scene::MatrixId,
        state_id: StateId,
        dctx: &DrawCtx<'_>,
    ) -> Result<(), Error> {
        let scene = self.scene;
        let state = scene
            .states
            .get(state_id.index())
            .ok_or_else(|| Error::Invalid("estado inexistente".into()))?;
        if dctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        let to_mat = scene.matrices[to_node.index()];
        if to_mat.invert().is_none() {
            return Ok(());
        }
        let clip = self.clip_mask_for(dctx.clips)?;
        if clip.is_empty() {
            return Ok(());
        }
        if state.fill_alpha <= 0.0 {
            return Ok(());
        }
        let Some(image) = scene.images.get(image_id.index()) else {
            return Err(Error::Invalid("imagen inexistente".into()));
        };
        if image.width == 0 || image.height == 0 {
            return Ok(());
        }
        let op_to_device = to_mat.then(dctx.node_to_device);
        let Some(inv) = op_to_device.invert() else {
            return Ok(());
        };
        let (bytes, own) = image.decoded()?;
        let width = image.width as usize;
        let height = image.height as usize;
        let Some(region) = self.visible_region(dctx, &clip) else {
            return Ok(());
        };
        let mask = match self.compute_mask_mul(state, dctx, region)? {
            MaskMul::None => None,
            MaskMul::Zero => return Ok(()),
            MaskMul::Values(v) => Some(v),
        };
        let band_top = self.band_top;
        let full_width = self.width;
        let mut layer = self.st.stack.pop().expect("capa");
        for row_abs in region.y0..region.y1 {
            for col in region.x0..region.x1 {
                let sample = match own {
                    None => sample_pixel(&inv, bytes, width, height, col, row_abs),
                    Some(a) => sample_masked(&inv, bytes, (width, height), a, col, row_abs),
                };
                let Some(sample) = sample else {
                    continue;
                };
                let clip_a = clip.alpha_at(col, row_abs, band_top, full_width);
                if clip_a <= 0.0 {
                    continue;
                }
                let mask_a = mask.as_ref().map_or(1.0, |m| m.at(col, row_abs));
                let alpha = sample.coverage * state.fill_alpha * clip_a * mask_a;
                if alpha > 0.0 {
                    layer.composite(col, row_abs, sample.color, alpha, state.blend);
                }
            }
        }
        self.st.stack.push(layer);
        Ok(())
    }
}
