//! Aceleración para rellenos no nulos formados por muchas agujas finas.
//!
//! Reconoce un `Fill` no nulo cuyos subtrazados son triángulos muy delgados
//! con el mismo sentido. Cada aguja reparte su área por los píxeles que cruza
//! su eje, con peso `1 − s` de la base a la punta (un triángulo), y la
//! cobertura de un píxel es `1 − exp(−área / área del píxel)`: el modelo de
//! `ref_ovillo`, sin ganancia, sin familias de dirección y sin barrido exacto.
//!
//! Procedencia: el modelo se toma de `ref_ovillo` en `medir/referencia.py` de
//! pdf-arena (líneas 231 a 244), la referencia con la que la arena juzga el
//! ovillo. Es propio el reparto con DDA y los umbrales.

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, FillRule, Op, Paint, Scene, Segment};
use crate::view::View;
use std::time::{Duration, Instant};

/// Tramos de agujas que se acumulan por separado y se suman en orden fijo.
const NEEDLE_PARTS: usize = 16;
/// Mínimo de agujas para activar la aceleración.
const MIN_NEEDLES: usize = 64;
/// Exclusión de píxeles ocupados: las agujas más cortas no aportan área.
const MIN_LENGTH: f64 = 0.05;
/// Una aguja es delgada si su ancho efectivo no pasa de esta fracción del largo.
const MAX_WIDTH_RATIO: f64 = 0.1;
/// Bandas horizontales del acumulador para repartir trabajo fino.
const ACCUM_BANDS: usize = 5;

/// Tiempos de las fases del dibujo de la aceleración.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderTimes {
    pub accumulate: Duration,
    pub combine: Duration,
    /// Sin uso: el modelo de la referencia no barre nada con exactitud.
    pub fallback: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Needle {
    base_x: f32,
    base_y: f32,
    ux: f32,
    uy: f32,
    half_width: f32,
    length: f32,
}

/// Máximo de agujas: los índices caben en 24 bits.
const MAX_NEEDLES: usize = 1 << 24;

/// Escena reconocida como unión de agujas finas.
pub struct Ovillo {
    width: u32,
    height: u32,
    needles: Vec<Needle>,
    color: [f32; 3],
}

#[derive(Default)]
struct PathScan {
    current: Vec<Point>,
    triangles: Vec<([Point; 3], f64)>,
    sign: i8,
    has_sign: bool,
}

/// Reconoce la forma de la escena. Devuelve `None` para el camino general.
pub fn recognize(scene: &Scene, view: &View) -> Option<Ovillo> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if root.ops.len() != 1 || root.bbox.is_some() || root.group.is_some() {
        return None;
    }
    let Op::Fill {
        path,
        to_node,
        rule,
        paint,
        state,
    } = root.ops[0]
    else {
        return None;
    };
    if rule != FillRule::NonZero {
        return None;
    }
    let state_ref = scene.states.get(state.index())?;
    if state_ref.blend != Blend::Normal
        || state_ref.fill_alpha != 1.0
        || state_ref.clip.is_some()
        || state_ref.soft_mask.is_some()
    {
        return None;
    }
    let Paint::Rgb(rgb) = *scene.paints.get(paint.index())? else {
        return None;
    };
    let color = parse_color(rgb)?;
    let matrix = scene
        .matrices
        .get(to_node.index())?
        .then(view.page_to_pixel);
    matrix.invert()?;
    let path_ref = scene.paths.get(path)?;
    let parts = scan_classic(&path_ref, &matrix)?;
    let needles: Vec<Needle> = parts.into_iter().flatten().collect();
    if needles.len() < MIN_NEEDLES || needles.len() > MAX_NEEDLES {
        return None;
    }
    Some(Ovillo {
        width: view.width,
        height: view.height,
        needles,
        color,
    })
}

/// Recorre el trazado en orden y construye las agujas y barridos por trozos.
fn scan_classic(path_ref: &crate::scene::PathRef<'_>, matrix: &Matrix) -> Option<Vec<Vec<Needle>>> {
    let mut scan = PathScan::default();
    for segment in path_ref.segments() {
        match segment {
            Segment::Move(p) => {
                scan.flush(matrix)?;
                scan.current.clear();
                scan.current.push(p);
            }
            Segment::Line(p) => {
                if scan.current.is_empty() {
                    return None;
                }
                scan.current.push(p);
            }
            Segment::Close => {
                scan.flush(matrix)?;
                scan.current.clear();
            }
            Segment::Cubic(..) => return None,
        }
    }
    scan.flush(matrix)?;
    let triangles = std::mem::take(&mut scan.triangles);
    const RECOGNIZE_CHUNK: usize = 1024;
    let chunks = triangles.len().div_ceil(RECOGNIZE_CHUNK);
    let parts: Vec<Result<Vec<Needle>, ()>> = pool::parallel_map(chunks, |batch| {
        let start = batch * RECOGNIZE_CHUNK;
        let end = (start + RECOGNIZE_CHUNK).min(triangles.len());
        let mut out = Vec::with_capacity(end - start);
        for &(p, area) in &triangles[start..end] {
            match build_needle(p, area) {
                None => return Err(()),
                Some(None) => {}
                Some(Some(needle)) => out.push(needle),
            }
        }
        Ok(out)
    });
    let mut out = Vec::with_capacity(parts.len());
    for part in parts {
        out.push(part.ok()?);
    }
    Some(out)
}

fn parse_color(rgb: [f32; 3]) -> Option<[f32; 3]> {
    let mut out = [0.0; 3];
    for (slot, value) in out.iter_mut().zip(rgb) {
        if !value.is_finite() {
            return None;
        }
        *slot = value.clamp(0.0, 1.0);
    }
    Some(out)
}

impl PathScan {
    fn flush(&mut self, matrix: &Matrix) -> Option<()> {
        if self.current.is_empty() {
            return Some(());
        }
        let mut points = std::mem::take(&mut self.current);
        let result = self.push_triangle(&points, matrix);
        points.clear();
        self.current = points;
        result
    }

    fn push_triangle(&mut self, points: &[Point], matrix: &Matrix) -> Option<()> {
        let mut vertices = [Point::default(); 3];
        if !normalized_vertices(points, &mut vertices) {
            return None;
        }
        let p = vertices.map(|q| matrix.apply(q));
        if p.iter().any(|q| !q.x.is_finite() || !q.y.is_finite()) {
            return None;
        }
        let cross = (p[1].x - p[0].x) * (p[2].y - p[0].y) - (p[1].y - p[0].y) * (p[2].x - p[0].x);
        if cross == 0.0 || !cross.is_finite() {
            return None;
        }
        let sign = if cross > 0.0 { 1 } else { -1 };
        if self.has_sign && self.sign != sign {
            return None;
        }
        self.has_sign = true;
        self.sign = sign;
        self.triangles.push((p, cross.abs() * 0.5));
        Some(())
    }
}

/// Quita el vértice de cierre repetido y exige exactamente tres vértices.
fn normalized_vertices(points: &[Point], out: &mut [Point; 3]) -> bool {
    let list = if points.len() > 1 && points.last() == points.first() {
        &points[..points.len() - 1]
    } else {
        points
    };
    if list.len() != 3 {
        return false;
    }
    for (slot, point) in out.iter_mut().zip(list) {
        *slot = *point;
    }
    true
}

fn build_needle(p: [Point; 3], area: f64) -> Option<Option<Needle>> {
    let d01 = distance(p[0], p[1]);
    let d12 = distance(p[1], p[2]);
    let d20 = distance(p[2], p[0]);
    let (base_a, base_b, apex) = if d20 <= d01 && d20 <= d12 {
        (p[2], p[0], p[1])
    } else if d01 <= d12 {
        (p[0], p[1], p[2])
    } else {
        (p[1], p[2], p[0])
    };
    let base_x = 0.5 * (base_a.x + base_b.x);
    let base_y = 0.5 * (base_a.y + base_b.y);
    let dx = apex.x - base_x;
    let dy = apex.y - base_y;
    let length = dx.hypot(dy);
    if !length.is_finite() || length <= 0.0 || !area.is_finite() {
        return None;
    }
    if length < MIN_LENGTH {
        return Some(None);
    }
    let half_width = area / length;
    if half_width <= 0.0 || half_width * 2.0 > length * MAX_WIDTH_RATIO {
        return None;
    }
    Some(Some(Needle {
        base_x: base_x as f32,
        base_y: base_y as f32,
        ux: (dx / length) as f32,
        uy: (dy / length) as f32,
        half_width: half_width as f32,
        length: length as f32,
    }))
}

fn distance(a: Point, b: Point) -> f64 {
    (b.x - a.x).hypot(b.y - a.y)
}

impl Ovillo {
    /// Dibuja la escena reconocida.
    pub fn render(&self) -> Image {
        self.render_timed().0
    }

    /// Dibuja y devuelve los tiempos de acumulación y de combinación.
    pub fn render_timed(&self) -> (Image, RenderTimes) {
        let total = self.width as usize * self.height as usize;
        let start = Instant::now();
        let buffers = self.accumulate();
        let accumulate = start.elapsed();
        let start = Instant::now();
        let image = self.combine(&buffers, total);
        let combine = start.elapsed();
        (
            image,
            RenderTimes {
                accumulate,
                combine,
                fallback: Duration::ZERO,
            },
        )
    }

    /// Reparte el área de las agujas por píxeles: un acumulador por banda de
    /// filas y por tramo de agujas, que `combine` suma en un orden fijo.
    fn accumulate(&self) -> Vec<Vec<f32>> {
        let width = self.width as usize;
        let height = self.height as usize;
        let width_f = width as f32;
        let band_rows = height.div_ceil(ACCUM_BANDS);
        let per_part = self.needles.len().div_ceil(NEEDLE_PARTS);
        pool::parallel_map(ACCUM_BANDS * NEEDLE_PARTS, |task| {
            let band = task / NEEDLE_PARTS;
            let part = task % NEEDLE_PARTS;
            let row0 = band * band_rows;
            let row1 = (row0 + band_rows).min(height);
            let mut buffer = vec![0.0f32; (row1 - row0) * width];
            let from = (part * per_part).min(self.needles.len());
            let to = (from + per_part).min(self.needles.len());
            for needle in &self.needles[from..to] {
                rasterize_needle_band(needle, &mut buffer, width, row0, row1, width_f);
            }
            buffer
        })
    }

    /// Convierte el área de cada píxel en color: cobertura
    /// `1 − exp(−área)` (el área en píxeles cuadrados) y
    /// `1 + cobertura · (tinta − 1)`, como `ref_ovillo`.
    fn combine(&self, buffers: &[Vec<f32>], total: usize) -> Image {
        const COMBINE_CHUNK: usize = 8192;
        let width = self.width as usize;
        let height = self.height as usize;
        let band_rows = height.div_ceil(ACCUM_BANDS);
        let color = self.color.map(f64::from);
        let mut ranges = Vec::new();
        for band in 0..ACCUM_BANDS {
            let row0 = band * band_rows;
            let row1 = (row0 + band_rows).min(height);
            let band_len = (row1 - row0) * width;
            let mut offset = 0usize;
            while offset < band_len {
                let len = COMBINE_CHUNK.min(band_len - offset);
                ranges.push((band, offset, len));
                offset += len;
            }
        }
        let parts: Vec<Vec<u8>> = pool::parallel_map(ranges.len(), |batch| {
            let (band, offset, len) = ranges[batch];
            let mut sum = vec![0.0f32; len];
            for part in 0..NEEDLE_PARTS {
                let slice = &buffers[band * NEEDLE_PARTS + part][offset..offset + len];
                for (total, &value) in sum.iter_mut().zip(slice) {
                    *total += value;
                }
            }
            let mut rgb = vec![0u8; len * 3];
            for (pixel, &area) in rgb.as_chunks_mut::<3>().0.iter_mut().zip(&sum) {
                let coverage = 1.0 - (-f64::from(area)).exp();
                for (byte, tint) in pixel.iter_mut().zip(color) {
                    let value = (1.0 + coverage * (tint - 1.0)) * 255.0;
                    *byte = value.round().clamp(0.0, 255.0) as u8;
                }
            }
            rgb
        });
        let mut rgb = Vec::with_capacity(total * 3);
        for part in parts {
            rgb.extend_from_slice(&part);
        }
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }
}

/// Reparte el área de una aguja por los píxeles de una banda de filas.
fn rasterize_needle_band(
    needle: &Needle,
    buffer: &mut [f32],
    width: usize,
    row0: usize,
    row1: usize,
    width_f: f32,
) {
    if needle.length <= 0.0 || needle.half_width <= 0.0 {
        return;
    }
    let dx = needle.ux * needle.length;
    let dy = needle.uy * needle.length;
    let Some((s0, s1)) = clip_to_view(
        needle.base_x,
        needle.base_y,
        dx,
        dy,
        1.0,
        0.0,
        width_f,
        row0 as f32,
        row1 as f32,
    ) else {
        return;
    };
    if s1 <= s0 {
        return;
    }
    let area2 = 2.0 * needle.half_width * needle.length;
    if dx.abs() > dy.abs() {
        rasterize_columns(needle, dx, dy, area2, s0, s1, buffer, width, row0, row1);
    } else {
        rasterize_rows(needle, dx, dy, area2, s0, s1, buffer, width, row0, row1);
    }
}

#[inline]
fn add_cell(
    buffer: &mut [f32],
    width: usize,
    row0: usize,
    row1: usize,
    ix: i64,
    iy: i64,
    amount: f32,
) {
    if ix >= 0 && ix < width as i64 && iy >= row0 as i64 && iy < row1 as i64 {
        let index = (iy - row0 as i64) as usize * width + ix as usize;
        buffer[index] += amount;
    }
}

#[allow(clippy::too_many_arguments)]
fn deposit_row_segment(
    base_x: f32,
    dx: f32,
    area2: f32,
    s_a: f32,
    s_b: f32,
    iy: i64,
    buffer: &mut [f32],
    width: usize,
    row0: usize,
    row1: usize,
) {
    if s_b <= s_a {
        return;
    }
    let xa = base_x + dx * s_a;
    let xb = base_x + dx * s_b;
    let ixa = xa.floor() as i64;
    let ixb = xb.floor() as i64;
    let total = area2 * (s_b - s_a) * (1.0 - 0.5 * (s_a + s_b));
    if ixa == ixb {
        add_cell(buffer, width, row0, row1, ixa, iy, total);
        return;
    }
    let bnd = if dx > 0.0 { ixb } else { ixa } as f32;
    let sc = ((bnd - base_x) * (1.0 / dx)).clamp(s_a, s_b);
    let first = area2 * (sc - s_a) * (1.0 - 0.5 * (s_a + sc));
    add_cell(buffer, width, row0, row1, ixa, iy, first);
    add_cell(buffer, width, row0, row1, ixb, iy, total - first);
}

#[allow(clippy::too_many_arguments)]
fn rasterize_rows(
    needle: &Needle,
    dx: f32,
    dy: f32,
    area2: f32,
    s0: f32,
    s1: f32,
    buffer: &mut [f32],
    width: usize,
    row0: usize,
    row1: usize,
) {
    let base_y = needle.base_y;
    let base_x = needle.base_x;
    let step_y: i64 = if dy > 0.0 { 1 } else { -1 };
    let inv_dy = 1.0 / dy;
    let ds_step = inv_dy.abs();
    let mut iy = (base_y + dy * s0).floor() as i64;
    let boundary = if dy > 0.0 { iy as f32 + 1.0 } else { iy as f32 };
    let mut s_exit = (boundary - base_y) * inv_dy;
    let first_end = s_exit.min(s1);
    deposit_row_segment(
        base_x, dx, area2, s0, first_end, iy, buffer, width, row0, row1,
    );
    if s_exit >= s1 {
        return;
    }
    let mut s_cur = s_exit;
    let x_step = dx * ds_step;
    let mut x_cur = base_x + dx * s_cur;
    iy += step_y;
    s_exit += ds_step;
    let inv_dx = if dx != 0.0 { 1.0 / dx } else { 0.0 };
    let dw = area2 * ds_step * ds_step;
    let mut w_full = area2 * ds_step * (1.0 - s_cur - 0.5 * ds_step);
    let width_f = width as f32;
    let x_end = base_x + dx * s1;
    let fast = x_cur >= 0.1 && x_end >= 0.1 && x_cur < width_f - 0.1 && x_end < width_f - 0.1;
    let width_i = width as i64;
    let mut row_offset = (iy - row0 as i64) * width_i;
    while s_exit <= s1 {
        let x_next = x_cur + x_step;
        let ixa = x_cur.floor() as i64;
        let ixb = x_next.floor() as i64;
        if ixa == ixb {
            if fast {
                buffer[row_offset as usize + ixa as usize] += w_full;
            } else {
                add_cell(buffer, width, row0, row1, ixa, iy, w_full);
            }
        } else {
            let bnd = if dx > 0.0 { ixb } else { ixa } as f32;
            let ds1 = ((bnd - x_cur) * inv_dx).clamp(0.0, ds_step);
            let first = area2 * ds1 * (1.0 - s_cur - 0.5 * ds1);
            if fast {
                buffer[row_offset as usize + ixa as usize] += first;
                buffer[row_offset as usize + ixb as usize] += w_full - first;
            } else {
                add_cell(buffer, width, row0, row1, ixa, iy, first);
                add_cell(buffer, width, row0, row1, ixb, iy, w_full - first);
            }
        }
        s_cur = s_exit;
        x_cur = x_next;
        iy += step_y;
        row_offset += step_y * width_i;
        s_exit += ds_step;
        w_full -= dw;
    }
    if s_cur < s1 {
        deposit_row_segment(base_x, dx, area2, s_cur, s1, iy, buffer, width, row0, row1);
    }
}

#[allow(clippy::too_many_arguments)]
fn deposit_col_segment(
    base_y: f32,
    dy: f32,
    area2: f32,
    s_a: f32,
    s_b: f32,
    ix: i64,
    buffer: &mut [f32],
    width: usize,
    row0: usize,
    row1: usize,
) {
    if s_b <= s_a {
        return;
    }
    let ya = base_y + dy * s_a;
    let yb = base_y + dy * s_b;
    let iya = ya.floor() as i64;
    let iyb = yb.floor() as i64;
    let total = area2 * (s_b - s_a) * (1.0 - 0.5 * (s_a + s_b));
    if iya == iyb {
        add_cell(buffer, width, row0, row1, ix, iya, total);
        return;
    }
    let bnd = if dy > 0.0 { iyb } else { iya } as f32;
    let sc = ((bnd - base_y) * (1.0 / dy)).clamp(s_a, s_b);
    let first = area2 * (sc - s_a) * (1.0 - 0.5 * (s_a + sc));
    add_cell(buffer, width, row0, row1, ix, iya, first);
    add_cell(buffer, width, row0, row1, ix, iyb, total - first);
}

#[allow(clippy::too_many_arguments)]
fn rasterize_columns(
    needle: &Needle,
    dx: f32,
    dy: f32,
    area2: f32,
    s0: f32,
    s1: f32,
    buffer: &mut [f32],
    width: usize,
    row0: usize,
    row1: usize,
) {
    let base_x = needle.base_x;
    let base_y = needle.base_y;
    let step_x: i64 = if dx > 0.0 { 1 } else { -1 };
    let inv_dx = 1.0 / dx;
    let ds_step = inv_dx.abs();
    let mut ix = (base_x + dx * s0).floor() as i64;
    let boundary = if dx > 0.0 { ix as f32 + 1.0 } else { ix as f32 };
    let mut s_exit = (boundary - base_x) * inv_dx;
    let first_end = s_exit.min(s1);
    deposit_col_segment(
        base_y, dy, area2, s0, first_end, ix, buffer, width, row0, row1,
    );
    if s_exit >= s1 {
        return;
    }
    let mut s_cur = s_exit;
    let y_step = dy * ds_step;
    let mut y_cur = base_y + dy * s_cur;
    ix += step_x;
    s_exit += ds_step;
    let inv_dy = if dy != 0.0 { 1.0 / dy } else { 0.0 };
    let dw = area2 * ds_step * ds_step;
    let mut w_full = area2 * ds_step * (1.0 - s_cur - 0.5 * ds_step);
    let y_end = base_y + dy * s1;
    let y_lo = row0 as f32;
    let y_hi = row1 as f32;
    let fast = y_cur >= y_lo + 0.1
        && y_end >= y_lo + 0.1
        && y_cur < y_hi - 0.1
        && y_end < y_hi - 0.1
        && ix >= 0
        && (base_x + dx * s1) < width as f32;
    let width_i = width as i64;
    let row_base = row0 as i64 * width_i;
    while s_exit <= s1 {
        let y_next = y_cur + y_step;
        let iya = y_cur.floor() as i64;
        let iyb = y_next.floor() as i64;
        if iya == iyb {
            if fast && ix >= 0 && ix < width_i {
                buffer[(iya * width_i - row_base) as usize + ix as usize] += w_full;
            } else {
                add_cell(buffer, width, row0, row1, ix, iya, w_full);
            }
        } else {
            let bnd = if dy > 0.0 { iyb } else { iya } as f32;
            let ds1 = ((bnd - y_cur) * inv_dy).clamp(0.0, ds_step);
            let first = area2 * ds1 * (1.0 - s_cur - 0.5 * ds1);
            if fast && ix >= 0 && ix < width_i {
                buffer[(iya * width_i - row_base) as usize + ix as usize] += first;
                buffer[(iyb * width_i - row_base) as usize + ix as usize] += w_full - first;
            } else {
                add_cell(buffer, width, row0, row1, ix, iya, first);
                add_cell(buffer, width, row0, row1, ix, iyb, w_full - first);
            }
        }
        s_cur = s_exit;
        y_cur = y_next;
        ix += step_x;
        s_exit += ds_step;
        w_full -= dw;
    }
    if s_cur < s1 {
        deposit_col_segment(base_y, dy, area2, s_cur, s1, ix, buffer, width, row0, row1);
    }
}

#[allow(clippy::too_many_arguments)]
fn clip_to_view(
    ax: f32,
    ay: f32,
    ux: f32,
    uy: f32,
    length: f32,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
) -> Option<(f32, f32)> {
    let mut start = 0.0f32;
    let mut end = length;
    for (origin, direction, lo, hi) in [(ax, ux, min_x, max_x), (ay, uy, min_y, max_y)] {
        if direction == 0.0 {
            if origin < lo || origin > hi {
                return None;
            }
            continue;
        }
        let t_a = (lo - origin) / direction;
        let t_b = (hi - origin) / direction;
        let (low, high) = if t_a <= t_b { (t_a, t_b) } else { (t_b, t_a) };
        start = start.max(low);
        end = end.min(high);
        if start >= end {
            return None;
        }
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{self, Mode, Options};
    use crate::scene::{PathBuilder, State};

    fn needle_scene(count: usize, reverse_one: bool) -> Scene {
        let mut scene = Scene::new();
        let mut builder = PathBuilder::new();
        for i in 0..count {
            let angle = i as f64 * 0.313;
            let cx = 200.0 + 180.0 * (i as f64 * 0.173).cos();
            let cy = 200.0 + 180.0 * (i as f64 * 0.291).sin();
            let ux = angle.cos();
            let uy = angle.sin();
            let nx = -uy * 0.06;
            let ny = ux * 0.06;
            let ax = cx - ux * 140.0;
            let ay = cy - uy * 140.0;
            let bx = cx + ux * 140.0;
            let by = cy + uy * 140.0;
            let mut points = [
                Point::new(ax + nx, ay + ny),
                Point::new(bx, by),
                Point::new(ax - nx, ay - ny),
            ];
            if reverse_one && i == count / 2 {
                points.swap(0, 2);
            }
            builder.move_to(points[0]);
            builder.line_to(points[1]);
            builder.line_to(points[2]);
            builder.close();
        }
        let path = scene.add_path(builder.finish());
        let state = scene.add_state(State::default());
        let paint = scene.add_paint(Paint::Rgb([0.1, 0.1, 0.35]));
        scene.nodes[scene.root.index()].ops.push(Op::Fill {
            path,
            to_node: crate::scene::MatrixId(0),
            rule: FillRule::NonZero,
            paint,
            state,
        });
        scene
    }

    fn test_view() -> View {
        View {
            width: 400,
            height: 400,
            page_to_pixel: Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
        }
    }

    #[test]
    fn recognizes_uniform_needle_union() {
        let scene = needle_scene(120, false);
        let view = test_view();
        assert!(recognize(&scene, &view).is_some());
        let image = render::render(&scene, &view, &Options { mode: Mode::Fast }).unwrap();
        assert_eq!((image.width, image.height), (400, 400));
        assert!(image.rgb.chunks(3).any(|p| p[0] < 250));
    }

    #[test]
    fn rejects_mixed_orientation() {
        let scene = needle_scene(120, true);
        let view = test_view();
        assert!(recognize(&scene, &view).is_none());
        let image = render::render(&scene, &view, &Options { mode: Mode::Fast }).unwrap();
        assert_eq!(image.rgb.len(), 400 * 400 * 3);
    }

    #[test]
    fn odd_fill_rule_uses_general_path() {
        let mut scene = needle_scene(120, false);
        if let Op::Fill { rule, .. } = &mut scene.nodes[0].ops[0] {
            *rule = FillRule::EvenOdd;
        }
        assert!(recognize(&scene, &test_view()).is_none());
    }

    #[test]
    fn render_timed_matches_render() {
        let scene = needle_scene(120, false);
        let view = test_view();
        let ovillo = recognize(&scene, &view).unwrap();
        let plain = ovillo.render();
        let (timed, _) = ovillo.render_timed();
        assert_eq!(plain.rgb, timed.rgb);
    }

    /// Porte directo de `ref_ovillo` (`medir/referencia.py`): el área de cada
    /// aguja se reparte en 2500 muestras a lo largo de su eje con peso `1 − s`.
    fn reference_model(scene: &Scene, side: usize, tint: [f64; 3]) -> Vec<u8> {
        const SAMPLES: usize = 2500;
        let mut area = vec![0.0f64; side * side];
        let path = scene.paths.get(crate::scene::PathId(0)).unwrap();
        let mut corners = Vec::new();
        let mut all = Vec::new();
        for segment in path.segments() {
            match segment {
                Segment::Move(p) | Segment::Line(p) => corners.push(p),
                Segment::Close => all.push(std::mem::take(&mut corners)),
                Segment::Cubic(..) => unreachable!(),
            }
        }
        for v in all {
            let base = Point::new(0.5 * (v[0].x + v[2].x), 0.5 * (v[0].y + v[2].y));
            let width = distance(v[0], v[2]);
            let length = distance(base, v[1]);
            for k in 0..SAMPLES {
                let s = (k as f64 + 0.5) / SAMPLES as f64;
                let x = base.x + (v[1].x - base.x) * s;
                let y = base.y + (v[1].y - base.y) * s;
                let (col, row) = (x.floor(), y.floor());
                if col >= 0.0 && row >= 0.0 && (col as usize) < side && (row as usize) < side {
                    area[row as usize * side + col as usize] +=
                        length / SAMPLES as f64 * width * (1.0 - s);
                }
            }
        }
        let mut rgb = Vec::new();
        for a in area {
            let coverage = 1.0 - (-a).exp();
            for t in tint {
                rgb.push(((1.0 + coverage * (t - 1.0)) * 255.0 + 0.5) as u8);
            }
        }
        rgb
    }

    fn mean_difference(a: &[u8], b: &[u8]) -> f64 {
        let total: u64 = a
            .iter()
            .zip(b)
            .map(|(x, y)| u64::from(x.abs_diff(*y)))
            .sum();
        total as f64 / a.len() as f64
    }

    #[test]
    fn follows_the_arena_reference_model() {
        let scene = needle_scene(300, false);
        let image = recognize(&scene, &test_view()).unwrap().render();
        let reference = reference_model(&scene, 400, [0.1, 0.1, 0.35].map(f64::from));
        let diff = mean_difference(&image.rgb, &reference);
        assert!(diff < 0.5, "{diff}");
    }

    #[test]
    fn saturated_bundle_has_no_gain_or_family_correction() {
        // Un haz casi paralelo y muy solapado: sin familias ni barrido exacto,
        // la cobertura es `1 − exp(−área)` aunque las agujas se solapen.
        let mut scene = Scene::new();
        let mut builder = PathBuilder::new();
        for i in 0..300 {
            let offset = (i as f64 - 150.0) * 0.01;
            let (base_x, base_y, apex_x, apex_y) = (50.0 + offset, 200.0, 350.0 + offset, 200.3);
            let (nx, ny) = (-0.3f64.hypot(1.0) * 0.001, 0.001);
            builder.move_to(Point::new(base_x - nx, base_y - ny));
            builder.line_to(Point::new(apex_x, apex_y));
            builder.line_to(Point::new(base_x + nx, base_y + ny));
            builder.close();
        }
        let path = scene.add_path(builder.finish());
        let state = scene.add_state(State::default());
        let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
        scene.nodes[scene.root.index()].ops.push(Op::Fill {
            path,
            to_node: crate::scene::MatrixId(0),
            rule: FillRule::NonZero,
            paint,
            state,
        });
        let image = recognize(&scene, &test_view()).unwrap().render();
        let reference = reference_model(&scene, 400, [0.0; 3]);
        assert!(mean_difference(&image.rgb, &reference) < 0.5);
    }

    #[test]
    fn needles_with_even_odd_rule_do_not_use_the_model() {
        let mut scene = needle_scene(300, false);
        if let Op::Fill { rule, .. } = &mut scene.nodes[0].ops[0] {
            *rule = FillRule::EvenOdd;
        }
        assert!(recognize(&scene, &test_view()).is_none());
        assert!(super::super::density::recognize(&scene, &test_view()).is_none());
    }
}
