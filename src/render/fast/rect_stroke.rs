//! Trazos de rectángulos alineados con los ejes, repartidos por bandas.
//!
//! Un conjunto de rectángulos disjuntos se puede cubrir rectángulo a
//! rectángulo: el área de cada uno en cada píxel es la del contorno exterior
//! menos la del interior (y la esquina redonda o cortada). El reparto previo
//! deja en cada banda solo los rectángulos que la tocan.

use super::tiny::{bevel_cut_rect, overlap, quarter_disk_rect};
use crate::geom::Matrix;
use crate::scene::{LineJoin, PathRef, Segment, StrokeStyle};

/// Rectángulo en coordenadas de dispositivo, normalizado.
#[derive(Debug, Clone, Copy)]
pub(super) struct RectF {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// Forma de las esquinas exteriores de un trazo cerrado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Corner {
    Miter,
    Round,
    Bevel,
}

/// Trazo de rectángulos ya repartido por bandas.
pub(super) struct RectStroke {
    pub half_width: f64,
    pub corner: Corner,
    /// Solo las bandas no vacías, ordenadas por índice.
    pub bands: Vec<(u32, Vec<RectF>)>,
}

impl RectStroke {
    /// Rectángulos que tocan una banda.
    #[inline]
    pub(super) fn band(&self, band: usize) -> &[RectF] {
        let Ok(index) = self.bands.binary_search_by_key(&(band as u32), |&(b, _)| b) else {
            return &[];
        };
        &self.bands[index].1
    }
}

/// Cobertura de una celda por el anillo de un rectángulo. `rect`, `r` y las
/// coordenadas de `px`/`py` están en las mismas unidades.
#[inline]
pub(super) fn ring_coverage(
    rect: &RectF,
    r: f64,
    corner: Corner,
    px: i32,
    py: i32,
    corner_cut: bool,
) -> f64 {
    let xo = overlap(px, f64::from(rect.x0) - r, f64::from(rect.x1) + r);
    if xo <= 0.0 {
        return 0.0;
    }
    let yo = overlap(py, f64::from(rect.y0) - r, f64::from(rect.y1) + r);
    if yo <= 0.0 {
        return 0.0;
    }
    let mut cov = xo * yo;
    let ix0 = f64::from(rect.x0) + r;
    let ix1 = f64::from(rect.x1) - r;
    let iy0 = f64::from(rect.y0) + r;
    let iy1 = f64::from(rect.y1) - r;
    if ix1 > ix0 && iy1 > iy0 {
        cov -= overlap(px, ix0, ix1) * overlap(py, iy0, iy1);
    }
    if cov <= 0.0 {
        return 0.0;
    }
    if corner_cut && corner != Corner::Miter {
        let px0 = px as f64;
        let py0 = py as f64;
        let px1 = px0 + 1.0;
        let py1 = py0 + 1.0;
        cov -= corner_cut_at(
            corner,
            r,
            f64::from(rect.x0),
            f64::from(rect.y0),
            -1.0,
            -1.0,
            px0,
            px1,
            py0,
            py1,
        );
        cov -= corner_cut_at(
            corner,
            r,
            f64::from(rect.x1),
            f64::from(rect.y0),
            1.0,
            -1.0,
            px0,
            px1,
            py0,
            py1,
        );
        cov -= corner_cut_at(
            corner,
            r,
            f64::from(rect.x0),
            f64::from(rect.y1),
            -1.0,
            1.0,
            px0,
            px1,
            py0,
            py1,
        );
        cov -= corner_cut_at(
            corner,
            r,
            f64::from(rect.x1),
            f64::from(rect.y1),
            1.0,
            1.0,
            px0,
            px1,
            py0,
            py1,
        );
    }
    cov.max(0.0)
}

/// Recorte de esquina dentro de un píxel, en coordenadas hacia fuera del
/// vértice `(cx, cy)` con signos `sx`, `sy`.
#[allow(clippy::too_many_arguments)]
#[inline]
fn corner_cut_at(
    corner: Corner,
    r: f64,
    cx: f64,
    cy: f64,
    sx: f64,
    sy: f64,
    px0: f64,
    px1: f64,
    py0: f64,
    py1: f64,
) -> f64 {
    let (u0, u1) = if sx > 0.0 {
        (px0 - cx, px1 - cx)
    } else {
        (cx - px1, cx - px0)
    };
    let (v0, v1) = if sy > 0.0 {
        (py0 - cy, py1 - cy)
    } else {
        (cy - py1, cy - py0)
    };
    if u1 <= 0.0 || u0 >= r || v1 <= 0.0 || v0 >= r {
        return 0.0;
    }
    match corner {
        Corner::Miter => 0.0,
        Corner::Round => {
            let su = (u1.min(r) - u0.max(0.0)).max(0.0);
            let sv = (v1.min(r) - v0.max(0.0)).max(0.0);
            let square = su * sv;
            if square <= 0.0 {
                return 0.0;
            }
            let disk = quarter_disk_rect(r, u0, u1, v0, v1);
            (square - disk).max(0.0)
        }
        Corner::Bevel => bevel_cut_rect(r, u0, u1, v0, v1),
    }
}

/// Forma de esquina que brota del estilo para un giro recto.
pub(super) fn corner_for(style: &StrokeStyle) -> Corner {
    match style.join {
        LineJoin::Round => Corner::Round,
        LineJoin::Bevel => Corner::Bevel,
        LineJoin::Miter => {
            let ratio = 1.0f64 / 0.5f64.sqrt();
            if ratio <= style.miter_limit {
                Corner::Miter
            } else {
                Corner::Bevel
            }
        }
    }
}

/// Comprueba si el trazado es una rejilla de rectángulos cerrados disjuntos
/// y, si lo es, devuelve sus rectángulos en dispositivo por banda.
///
/// `half_width` engorda la caja vertical de cada rectángulo para que cada
/// banda reciba los que la tocan; `view_width` y `view_height` recortan lo
/// que cae fuera de la imagen.
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_grid(
    path: PathRef<'_>,
    m: &Matrix,
    half_width: f64,
    band_count: usize,
    band_height: usize,
    view_width: u32,
    view_height: u32,
) -> Option<Vec<(u32, Vec<RectF>)>> {
    let mut bands: Vec<Vec<RectF>> = (0..band_count).map(|_| Vec::new()).collect();
    let mut parser = GridParser::new(m);
    let mut count = 0usize;
    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                if let Some(rect) = parser.finish_subpath()? {
                    push_rect(
                        &mut bands,
                        rect,
                        half_width,
                        band_height,
                        view_width,
                        view_height,
                    );
                    count += 1;
                }
                parser.begin(p);
            }
            Segment::Line(p) => parser.line(p)?,
            Segment::Close => parser.close()?,
            Segment::Cubic(..) => return None,
        }
    }
    if let Some(rect) = parser.finish_subpath()? {
        push_rect(
            &mut bands,
            rect,
            half_width,
            band_height,
            view_width,
            view_height,
        );
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let mut compact: Vec<(u32, Vec<RectF>)> = Vec::new();
    for (index, band) in bands.into_iter().enumerate() {
        if band.is_empty() {
            continue;
        }
        let mut band = band;
        if band.capacity() > band.len() + 16 {
            band.shrink_to_fit();
        }
        compact.push((index as u32, band));
    }
    Some(compact)
}

struct GridParser {
    a: f64,
    d: f64,
    e: f64,
    f: f64,
    active: bool,
    closed: bool,
    n: usize,
    vertices: [crate::geom::Point; 5],
    first: bool,
    row_y0: f32,
    row_y1: f32,
    last_x0: f32,
    last_x1: f32,
    row_dir: i8,
    prev_y0: f32,
    prev_y1: f32,
    rows_dir: i8,
}

impl GridParser {
    fn new(m: &Matrix) -> Self {
        let zero = crate::geom::Point::new(0.0, 0.0);
        Self {
            a: m.a,
            d: m.d,
            e: m.e,
            f: m.f,
            active: false,
            closed: false,
            n: 0,
            vertices: [zero; 5],
            first: true,
            row_y0: 0.0,
            row_y1: 0.0,
            last_x0: 0.0,
            last_x1: 0.0,
            row_dir: 0,
            prev_y0: 0.0,
            prev_y1: 0.0,
            rows_dir: 0,
        }
    }

    #[inline]
    fn begin(&mut self, p: crate::geom::Point) {
        self.active = true;
        self.closed = false;
        self.n = 1;
        self.vertices[0] = p;
    }

    #[inline]
    fn line(&mut self, p: crate::geom::Point) -> Option<()> {
        if !self.active || self.closed {
            return None;
        }
        let last = self.vertices[self.n - 1];
        if last.x == p.x && last.y == p.y {
            return Some(());
        }
        if self.n >= 4 {
            return None;
        }
        self.vertices[self.n] = p;
        self.n += 1;
        Some(())
    }

    #[inline]
    fn close(&mut self) -> Option<()> {
        if !self.active || self.closed {
            return None;
        }
        if self.n == 4 {
            let first = self.vertices[0];
            let last = self.vertices[3];
            // Un cuarto lado explícito hasta el punto inicial sobra.
            if last.x == first.x && last.y == first.y {
                self.n = 3;
            }
        }
        self.closed = true;
        Some(())
    }

    /// Cierra el subtrazado actual y lo valida como rectángulo de la rejilla.
    #[inline]
    fn finish_subpath(&mut self) -> Option<Option<RectF>> {
        if !self.active {
            return Some(None);
        }
        if !self.closed || self.n != 4 {
            return None;
        }
        let p0 = self.vertices[0];
        let p1 = self.vertices[1];
        let p2 = self.vertices[2];
        let p3 = self.vertices[3];
        if (p0.x != p1.x && p0.y != p1.y)
            || (p1.x != p2.x && p1.y != p2.y)
            || (p2.x != p3.x && p2.y != p3.y)
            || (p3.x != p0.x && p3.y != p0.y)
        {
            return None;
        }
        // p0 y p2 son esquinas opuestas; p1 y p3 las otras dos.
        if p0.x == p2.x || p0.y == p2.y {
            return None;
        }
        if !((p1.x == p0.x && p1.y == p2.y) || (p1.x == p2.x && p1.y == p0.y)) {
            return None;
        }
        if !p0.x.is_finite() || !p0.y.is_finite() || !p2.x.is_finite() || !p2.y.is_finite() {
            return None;
        }
        let min_x = p0.x.min(p2.x);
        let max_x = p0.x.max(p2.x);
        let min_y = p0.y.min(p2.y);
        let max_y = p0.y.max(p2.y);
        let (xa, xb) = if self.a >= 0.0 {
            (self.a * min_x + self.e, self.a * max_x + self.e)
        } else {
            (self.a * max_x + self.e, self.a * min_x + self.e)
        };
        let (ya, yb) = if self.d >= 0.0 {
            (self.d * min_y + self.f, self.d * max_y + self.f)
        } else {
            (self.d * max_y + self.f, self.d * min_y + self.f)
        };
        if !(xa.is_finite()
            && xb.is_finite()
            && ya.is_finite()
            && yb.is_finite()
            && xa < xb
            && ya < yb)
        {
            return None;
        }
        let rect = RectF {
            x0: xa as f32,
            y0: ya as f32,
            x1: xb as f32,
            y1: yb as f32,
        };
        if !self.check_grid(rect) {
            return None;
        }
        self.active = false;
        self.closed = false;
        self.n = 0;
        Some(Some(rect))
    }

    #[inline]
    fn check_grid(&mut self, rect: RectF) -> bool {
        if self.first {
            self.first = false;
            self.row_y0 = rect.y0;
            self.row_y1 = rect.y1;
            self.prev_y0 = rect.y0;
            self.prev_y1 = rect.y1;
            self.last_x0 = rect.x0;
            self.last_x1 = rect.x1;
            return true;
        }
        if rect.y0 == self.row_y0 && rect.y1 == self.row_y1 {
            let direction = if rect.x0 > self.last_x1 {
                1i8
            } else if rect.x1 < self.last_x0 {
                -1i8
            } else {
                return false;
            };
            if self.row_dir != 0 && self.row_dir != direction {
                return false;
            }
            self.row_dir = direction;
            self.last_x0 = rect.x0;
            self.last_x1 = rect.x1;
            true
        } else {
            let direction = if rect.y0 > self.prev_y1 {
                1i8
            } else if rect.y1 < self.prev_y0 {
                -1i8
            } else {
                return false;
            };
            if self.rows_dir != 0 && self.rows_dir != direction {
                return false;
            }
            self.rows_dir = direction;
            self.row_y0 = rect.y0;
            self.row_y1 = rect.y1;
            self.prev_y0 = rect.y0;
            self.prev_y1 = rect.y1;
            self.row_dir = 0;
            self.last_x0 = rect.x0;
            self.last_x1 = rect.x1;
            true
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_rect(
    bands: &mut [Vec<RectF>],
    rect: RectF,
    half_width: f64,
    band_height: usize,
    view_width: u32,
    view_height: u32,
) {
    let r = half_width;
    if f64::from(rect.y1) + r <= 0.0
        || f64::from(rect.y0) - r >= view_height as f64
        || f64::from(rect.x1) + r <= 0.0
        || f64::from(rect.x0) - r >= view_width as f64
    {
        return;
    }
    let py0 = (f64::from(rect.y0) - r).floor().max(0.0) as usize;
    let py1_f = (f64::from(rect.y1) + r).ceil() - 1.0;
    if py1_f < 0.0 {
        return;
    }
    let py1 = (py1_f as usize).min(view_height as usize - 1);
    if py0 > py1 {
        return;
    }
    let b0 = py0 / band_height;
    let b1 = (py1 / band_height).min(bands.len() - 1);
    for band in &mut bands[b0..=b1] {
        band.push(rect);
    }
}

/// Cobertura de los cuatro subpíxeles (2×2) de un píxel, sin recortes de
/// esquina. Devuelve fracciones de cada subpíxel en orden arriba-izquierda,
/// arriba-derecha, abajo-izquierda y abajo-derecha.
#[inline]
pub(super) fn ring_subcov(rect: &RectF, r: f64, px: i32, py: i32) -> [f32; 4] {
    let x = px as f64;
    let y = py as f64;
    let xo0 = overlap_range(x, x + 0.5, f64::from(rect.x0) - r, f64::from(rect.x1) + r);
    let xo1 = overlap_range(
        x + 0.5,
        x + 1.0,
        f64::from(rect.x0) - r,
        f64::from(rect.x1) + r,
    );
    let yo0 = overlap_range(y, y + 0.5, f64::from(rect.y0) - r, f64::from(rect.y1) + r);
    let yo1 = overlap_range(
        y + 0.5,
        y + 1.0,
        f64::from(rect.y0) - r,
        f64::from(rect.y1) + r,
    );
    let ix0 = f64::from(rect.x0) + r;
    let ix1 = f64::from(rect.x1) - r;
    let iy0 = f64::from(rect.y0) + r;
    let iy1 = f64::from(rect.y1) - r;
    let xi0 = overlap_range(x, x + 0.5, ix0, ix1);
    let xi1 = overlap_range(x + 0.5, x + 1.0, ix0, ix1);
    let yi0 = overlap_range(y, y + 0.5, iy0, iy1);
    let yi1 = overlap_range(y + 0.5, y + 1.0, iy0, iy1);
    [
        ((xo0 * yo0 - xi0 * yi0) * 4.0).max(0.0) as f32,
        ((xo1 * yo0 - xi1 * yi0) * 4.0).max(0.0) as f32,
        ((xo0 * yo1 - xi0 * yi1) * 4.0).max(0.0) as f32,
        ((xo1 * yo1 - xi1 * yi1) * 4.0).max(0.0) as f32,
    ]
}

/// Cobertura de los dieciséis subpíxeles (4×4) de un píxel, sin recortes de
/// esquina. Devuelve fracciones de cada subpíxel en orden de filas.
#[inline]
pub(super) fn ring_subcov16(rect: &RectF, r: f64, px: i32, py: i32) -> [f32; 16] {
    let x = px as f64;
    let y = py as f64;
    let step = 0.25;
    let mut outer_x = [0.0; 4];
    let mut inner_x = [0.0; 4];
    let mut outer_y = [0.0; 4];
    let mut inner_y = [0.0; 4];
    for i in 0..4 {
        let a = x + i as f64 * step;
        let b = a + step;
        outer_x[i] = overlap_range(a, b, f64::from(rect.x0) - r, f64::from(rect.x1) + r);
        inner_x[i] = overlap_range(a, b, f64::from(rect.x0) + r, f64::from(rect.x1) - r);
        let c = y + i as f64 * step;
        let d = c + step;
        outer_y[i] = overlap_range(c, d, f64::from(rect.y0) - r, f64::from(rect.y1) + r);
        inner_y[i] = overlap_range(c, d, f64::from(rect.y0) + r, f64::from(rect.y1) - r);
    }
    let mut out = [0.0f32; 16];
    for iy in 0..4 {
        for ix in 0..4 {
            let value = (outer_x[ix] * outer_y[iy] - inner_x[ix] * inner_y[iy]) * 16.0;
            out[iy * 4 + ix] = value.max(0.0) as f32;
        }
    }
    out
}

#[inline]
fn overlap_range(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    let lo = a0.max(b0);
    let hi = a1.min(b1);
    if hi > lo { hi - lo } else { 0.0 }
}
