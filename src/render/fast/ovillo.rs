//! Aceleración para rellenos no nulos formados por muchas agujas finas.
//!
//! Reconoce un `Fill` no nulo cuyos subtrazados son triángulos muy delgados
//! con el mismo sentido. Agrupa las agujas por dirección y reparte cada una
//! por píxeles con un DDA. Donde el modelo de familias puede saturarse
//! (suma de áreas alta), calcula la unión con un barrido horizontal exacto
//! sobre las agujas de ese píxel.

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, FillRule, Op, Paint, Scene, Segment};
use crate::view::View;
use std::time::{Duration, Instant};

/// Número de familias de dirección.
const DIRECTION_BINS: usize = 16;
/// Mínimo de agujas para activar la aceleración.
const MIN_NEEDLES: usize = 64;
/// Exclusión de píxeles ocupados: las agujas más cortas no aportan área.
const MIN_LENGTH: f64 = 0.05;
/// Una aguja es delgada si su ancho efectivo no pasa de esta fracción del largo.
const MAX_WIDTH_RATIO: f64 = 0.1;
/// Tope de la cobertura de una familia antes de combinarla.
const FAMILY_CAP: f64 = 0.999_999;
/// Por encima de esta suma de áreas el modelo de familias se sustituye por el
/// barrido exacto: las agujas casi paralelas pueden solaparse dentro de una
/// familia y la suma de áreas deja de ser una cota razonable.
const FALLBACK_SUM: f32 = 1.5;
/// Umbral menor para haces muy concentrados en una sola familia.
const FALLBACK_PACKED_SUM: f32 = 0.8;
/// Fracción mínima de la suma en la familia dominante para el umbral menor.
const FALLBACK_PACKED_DOMINANCE: f32 = 0.70;
/// Subfilas del barrido exacto de un píxel.
const SCAN_SUBROWS: usize = 2;
/// Intervalos horizontales de la rejilla rápida por subfila.
const SCAN_BINS: usize = 4096;
/// Palabras de la rejilla.
const SCAN_WORDS: usize = SCAN_BINS / 64;
/// Inversa de las divisiones de la rejilla.
const SCAN_INV_BINS: f64 = 1.0 / SCAN_BINS as f64;
/// Profundidad máxima dentro de la mancha saturada que se barre con exactitud.
const FALLBACK_DEPTH: usize = 2;
/// Filas por banda del barrido exacto; acota la memoria de las listas.
const FALLBACK_BAND_ROWS: usize = 500;
/// Tareas por banda para repartir las agujas.
const BAND_TASKS: usize = 32;

/// Tiempos de las fases del dibujo de la aceleración.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderTimes {
    pub accumulate: Duration,
    pub combine: Duration,
    pub fallback: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Needle {
    base_x: f64,
    base_y: f64,
    apex_x: f64,
    apex_y: f64,
    half_width: f64,
    length: f64,
}

/// Bits bajos de la entrada: índice de triángulo; los altos: proporción
/// aproximada de desplazamiento horizontal (0..255).
const ENTRY_TRI_BITS: u32 = 24;
const ENTRY_TRI_MASK: u32 = (1 << ENTRY_TRI_BITS) - 1;

/// Escena reconocida como unión de agujas finas.
pub struct Ovillo {
    width: u32,
    height: u32,
    needles: Vec<Needle>,
    scan_x: Vec<ScanTri>,
    scan_y: Vec<ScanTri>,
    bins: Vec<Vec<u32>>,
    color: [f32; 3],
}

type BuiltTriangle = (Needle, ScanTri, ScanTri);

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
    let mut scan = PathScan::default();
    for segment in path_ref.segments() {
        match segment {
            Segment::Move(p) => {
                scan.flush(&matrix)?;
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
                scan.flush(&matrix)?;
                scan.current.clear();
            }
            Segment::Cubic(..) => return None,
        }
    }
    scan.flush(&matrix)?;
    let triangles = std::mem::take(&mut scan.triangles);
    const RECOGNIZE_CHUNK: usize = 512;
    let chunks = triangles.len().div_ceil(RECOGNIZE_CHUNK);
    let parts: Vec<Result<Vec<BuiltTriangle>, ()>> = pool::parallel_map(chunks, |batch| {
        let start = batch * RECOGNIZE_CHUNK;
        let end = (start + RECOGNIZE_CHUNK).min(triangles.len());
        let mut out = Vec::with_capacity(end - start);
        for &(p, area) in &triangles[start..end] {
            match build_needle(p, area) {
                None => return Err(()),
                Some(None) => {}
                Some(Some(needle)) => {
                    let swapped = p.map(|q| Point::new(q.y, q.x));
                    out.push((needle, ScanTri::new(p), ScanTri::new(swapped)));
                }
            }
        }
        Ok(out)
    });
    drop(triangles);
    let mut needles = Vec::new();
    let mut scan_x = Vec::new();
    let mut scan_y = Vec::new();
    for part in parts {
        let Ok(part) = part else {
            return None;
        };
        for (needle, sx, sy) in part {
            needles.push(needle);
            scan_x.push(sx);
            scan_y.push(sy);
        }
    }
    if needles.len() < MIN_NEEDLES || needles.len() > ENTRY_TRI_MASK as usize {
        return None;
    }
    let mut bins: Vec<Vec<u32>> = vec![Vec::new(); DIRECTION_BINS];
    for (index, needle) in needles.iter().enumerate() {
        let bin = needle_bin(needle);
        bins[bin].push(index as u32);
    }
    Some(Ovillo {
        width: view.width,
        height: view.height,
        needles,
        scan_x,
        scan_y,
        bins,
        color,
    })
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

fn needle_bin(needle: &Needle) -> usize {
    let dx = needle.apex_x - needle.base_x;
    let dy = needle.apex_y - needle.base_y;
    let angle = dy.atan2(dx).rem_euclid(std::f64::consts::TAU);
    let mut bin = (angle / std::f64::consts::TAU * DIRECTION_BINS as f64).floor() as usize;
    if bin >= DIRECTION_BINS {
        bin = DIRECTION_BINS - 1;
    }
    bin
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
        base_x,
        base_y,
        apex_x: apex.x,
        apex_y: apex.y,
        half_width,
        length,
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

    /// Dibuja y devuelve los tiempos de acumulación, combinación y barrido
    /// exacto de los píxeles saturados.
    pub fn render_timed(&self) -> (Image, RenderTimes) {
        let width = self.width as usize;
        let height = self.height as usize;
        let total = width * height;
        let start = Instant::now();
        let buffers = self.accumulate(total);
        let accumulate = start.elapsed();
        let start = Instant::now();
        let (mut image, flagged) = self.combine(&buffers, total);
        let combine = start.elapsed();
        drop(buffers);
        let start = Instant::now();
        self.fallback(&mut image, &flagged);
        let fallback = start.elapsed();
        (
            image,
            RenderTimes {
                accumulate,
                combine,
                fallback,
            },
        )
    }

    fn accumulate(&self, total: usize) -> Vec<Vec<f32>> {
        let width = self.width as usize;
        let height = self.height as usize;
        let width_f = width as f64;
        let height_f = height as f64;
        let needles = &self.needles;
        pool::parallel_map(DIRECTION_BINS, |bin| {
            let mut buffer = vec![0.0f32; total];
            for &index in &self.bins[bin] {
                rasterize_needle(
                    &needles[index as usize],
                    &mut buffer,
                    width,
                    height,
                    width_f,
                    height_f,
                );
            }
            buffer
        })
    }

    fn combine(&self, buffers: &[Vec<f32>], total: usize) -> (Image, Vec<u32>) {
        const COMBINE_CHUNK: usize = 8192;
        let color = self.color.map(f64::from);
        let chunks = total.div_ceil(COMBINE_CHUNK);
        let parts: Vec<(Vec<u8>, Vec<u32>)> = pool::parallel_map(chunks, |batch| {
            let start = batch * COMBINE_CHUNK;
            let end = (start + COMBINE_CHUNK).min(total);
            let len = end - start;
            let mut sum = vec![0.0f32; len];
            let mut top = vec![0.0f32; len];
            let mut clear = vec![1.0f64; len];
            for buffer in buffers {
                let slice = &buffer[start..end];
                for offset in 0..len {
                    let value = slice[offset];
                    sum[offset] += value;
                    if value > top[offset] {
                        top[offset] = value;
                    }
                    if value > 0.0 {
                        clear[offset] *= 1.0 - f64::from(value.min(FAMILY_CAP as f32));
                    }
                }
            }
            let mut rgb = vec![0u8; len * 3];
            let mut flagged = Vec::new();
            for offset in 0..len {
                let coverage = (1.0 - clear[offset]).clamp(0.0, 1.0);
                let base = offset * 3;
                for channel in 0..3 {
                    let value = (1.0 - coverage + coverage * color[channel]) * 255.0;
                    rgb[base + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
                if sum[offset] > FALLBACK_SUM
                    || (sum[offset] > FALLBACK_PACKED_SUM
                        && top[offset] > FALLBACK_PACKED_DOMINANCE * sum[offset])
                {
                    flagged.push((start + offset) as u32);
                }
            }
            (rgb, flagged)
        });
        let mut rgb = Vec::with_capacity(total * 3);
        let mut pixel_of = Vec::new();
        for (part, mut flagged) in parts {
            rgb.extend_from_slice(&part);
            pixel_of.append(&mut flagged);
        }
        (
            Image {
                width: self.width,
                height: self.height,
                rgb,
            },
            pixel_of,
        )
    }

    /// Conserva solo los píxeles saturados a menos de `FALLBACK_DEPTH` pasos
    /// del borde de la mancha. El interior denso lo cierra el modelo de familias.
    fn boundary_pixels(&self, pixel_of: &[u32], total: usize) -> Vec<u32> {
        let width = self.width as usize;
        let height = self.height as usize;
        let mut inside = vec![false; total];
        for &pixel in pixel_of {
            inside[pixel as usize] = true;
        }
        let ring = |col: usize, row: usize, radius: usize| -> bool {
            for dy in -(radius as isize)..=radius as isize {
                for dx in -(radius as isize)..=radius as isize {
                    if dx.abs().max(dy.abs()) != radius as isize {
                        continue;
                    }
                    let c = col as isize + dx;
                    let r = row as isize + dy;
                    if c < 0
                        || r < 0
                        || c >= width as isize
                        || r >= height as isize
                        || !inside[r as usize * width + c as usize]
                    {
                        return true;
                    }
                }
            }
            false
        };
        let limit = FALLBACK_DEPTH;
        let mut kept = Vec::with_capacity(pixel_of.len() / 2);
        for &pixel in pixel_of {
            let col = (pixel as usize) % width;
            let row = (pixel as usize) / width;
            let mut depth = limit + 1;
            for radius in 1..=limit {
                if ring(col, row, radius) {
                    depth = radius;
                    break;
                }
            }
            if depth <= limit {
                kept.push(pixel);
            }
        }
        kept
    }

    fn fallback(&self, image: &mut Image, flagged: &[u32]) {
        if flagged.is_empty() {
            return;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let total = width * height;
        let selected = self.boundary_pixels(flagged, total);
        let pixel_of = selected.as_slice();
        let need = pixel_of.len();
        let mut slot_of = vec![u16::MAX; total];
        let mut selected_bits = vec![0u64; total.div_ceil(64)];
        for (slot, &pixel) in pixel_of.iter().enumerate() {
            let pixel = pixel as usize;
            slot_of[pixel] = slot as u16;
            selected_bits[pixel >> 6] |= 1u64 << (pixel & 63);
        }
        let mut coverage = vec![0.0f32; need];
        let mut start_slot = 0usize;
        while start_slot < need {
            let row0 = pixel_of[start_slot] as usize / width;
            let row_end = (row0 + FALLBACK_BAND_ROWS).min(height);
            let mut end_slot = start_slot + 1;
            while end_slot < need && (pixel_of[end_slot] as usize / width) < row_end {
                end_slot += 1;
            }
            let band = self.scan_band(
                pixel_of,
                start_slot..end_slot,
                &slot_of,
                &selected_bits,
                row0,
                row_end,
                width,
            );
            coverage[start_slot..end_slot].copy_from_slice(&band);
            start_slot = end_slot;
        }
        let color = self.color.map(f64::from);
        for (slot, &pixel) in pixel_of.iter().enumerate() {
            let pixel = pixel as usize;
            let coverage = f64::from(coverage[slot].clamp(0.0, 1.0));
            let base = pixel * 3;
            for channel in 0..3 {
                let value = (1.0 - coverage + coverage * color[channel]) * 255.0;
                image.rgb[base + channel] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_band(
        &self,
        pixel_of: &[u32],
        slots: std::ops::Range<usize>,
        slot_of: &[u16],
        selected_bits: &[u64],
        row0: usize,
        row_end: usize,
        width: usize,
    ) -> Vec<f32> {
        let s0 = slots.start;
        let need = slots.end - slots.start;
        let width_f = width as f64;
        let needles = &self.needles;
        let needle_count = needles.len();
        const BLOCK: usize = 8;
        let block_cols = width.div_ceil(BLOCK);
        let block_rows = (row_end - row0).div_ceil(BLOCK);
        let mut occupied = vec![false; block_cols * block_rows];
        for &pixel in &pixel_of[slots.clone()] {
            let pixel = pixel as usize;
            let col = pixel % width;
            let row = pixel / width - row0;
            occupied[(row / BLOCK) * block_cols + col / BLOCK] = true;
        }
        let parts: Vec<BandPart> = pool::parallel_map(BAND_TASKS, |task| {
            let start = needle_count * task / BAND_TASKS;
            let end = needle_count * (task + 1) / BAND_TASKS;
            let mut pairs: Vec<u64> =
                Vec::with_capacity((end - start) * (row_end - row0) / 12 + 16);
            for (offset, needle) in needles[start..end].iter().enumerate() {
                let index = (start + offset) as u32;
                let ndx = (needle.apex_x - needle.base_x).abs();
                let ndy = (needle.apex_y - needle.base_y).abs();
                let ratio = if ndx + ndy > 0.0 {
                    (ndx / (ndx + ndy) * 255.0 + 0.5) as u32
                } else {
                    0
                };
                let packed = index | (ratio << ENTRY_TRI_BITS);
                walk_needle_band(
                    needle,
                    width,
                    width_f,
                    row0,
                    row_end,
                    BLOCK,
                    &occupied,
                    block_cols,
                    block_rows,
                    |pixel| {
                        if selected_bits[pixel >> 6] >> (pixel & 63) & 1 == 0 {
                            return;
                        }
                        let slot = slot_of[pixel];
                        if slot != u16::MAX {
                            let local = slot as usize - s0;
                            if local < need {
                                pairs.push(((local as u64) << 32) | u64::from(packed));
                            }
                        }
                    },
                );
            }
            let mut starts = vec![0u32; need + 1];
            for &pair in &pairs {
                starts[(pair >> 32) as usize + 1] += 1;
            }
            for slot in 1..=need {
                starts[slot] += starts[slot - 1];
            }
            let mut cursor = starts.clone();
            let mut entries = vec![0u32; pairs.len()];
            let mut sums = vec![0u32; need];
            for pair in pairs {
                let local = (pair >> 32) as usize;
                let packed = pair as u32;
                let pos = &mut cursor[local];
                entries[*pos as usize] = packed;
                *pos += 1;
                sums[local] += packed >> ENTRY_TRI_BITS;
            }
            BandPart {
                starts,
                sums,
                entries,
            }
        });
        let mut ratio_sums = vec![0u32; need];
        for part in &parts {
            for slot in 0..need {
                ratio_sums[slot] += part.sums[slot];
            }
        }
        const SLOT_CHUNK: usize = 256;
        let chunks = need.div_ceil(SLOT_CHUNK);
        let chunks_out: Vec<Vec<f32>> = pool::parallel_map(chunks, |batch| {
            let start = batch * SLOT_CHUNK;
            let end = (start + SLOT_CHUNK).min(need);
            let mut workspace = ScanWorkspace::default();
            let mut out = Vec::with_capacity(end - start);
            for slot in start..end {
                let pixel = pixel_of[slots.start + slot] as usize;
                let col = (pixel % width) as f64;
                let row = (pixel / width) as f64;
                out.push(workspace.scan_parts(
                    &self.scan_x,
                    &self.scan_y,
                    &parts,
                    slot,
                    ratio_sums[slot],
                    col,
                    row,
                ) as f32);
            }
            out
        });
        let mut out = Vec::with_capacity(need);
        for chunk in chunks_out {
            out.extend_from_slice(&chunk);
        }
        out
    }
}

struct BandPart {
    starts: Vec<u32>,
    sums: Vec<u32>,
    entries: Vec<u32>,
}

fn triangle_axis(needle: &Needle) -> (f64, f64, f64, f64) {
    let dx = needle.apex_x - needle.base_x;
    let dy = needle.apex_y - needle.base_y;
    (dx / needle.length, dy / needle.length, dx, dy)
}

/// Recorre las celdas del eje de una aguja dentro de una banda de filas,
/// saltando bloques sin ningún píxel seleccionado.
#[allow(clippy::too_many_arguments)]
fn walk_needle_band(
    needle: &Needle,
    width: usize,
    width_f: f64,
    row0: usize,
    row1: usize,
    block: usize,
    occupied: &[bool],
    block_cols: usize,
    block_rows: usize,
    mut visit: impl FnMut(usize),
) {
    if needle.length <= 0.0 || needle.half_width <= 0.0 {
        return;
    }
    let (ux, uy, _, _) = triangle_axis(needle);
    let margin = 2.0 + needle.half_width;
    let Some((t0, t1)) = clip_to_view(
        needle.base_x,
        needle.base_y,
        ux,
        uy,
        needle.length,
        -margin,
        width_f + margin,
        row0 as f64,
        row1 as f64,
    ) else {
        return;
    };
    let step_x = if ux > 0.0 {
        1
    } else if ux < 0.0 {
        -1
    } else {
        0
    };
    let step_y = if uy > 0.0 {
        1
    } else if uy < 0.0 {
        -1
    } else {
        0
    };
    let inv_x = if step_x != 0 { 1.0 / ux } else { 0.0 };
    let inv_y = if step_y != 0 { 1.0 / uy } else { 0.0 };
    let delta_px = inv_x.abs();
    let delta_py = inv_y.abs();
    let block_f = block as f64;
    let row0_f = row0 as f64;
    let mut t = t0;
    let x = needle.base_x + ux * t0;
    let y = needle.base_y + uy * t0;
    let mut bx = (x / block_f).floor() as i64;
    let mut by = ((y - row0_f) / block_f).floor() as i64;
    let mut max_bx = if step_x > 0 {
        t0 + ((bx + 1) as f64 * block_f - x) * inv_x
    } else if step_x < 0 {
        t0 + (bx as f64 * block_f - x) * inv_x
    } else {
        f64::INFINITY
    };
    let mut max_by = if step_y > 0 {
        t0 + (row0_f + (by + 1) as f64 * block_f - y) * inv_y
    } else if step_y < 0 {
        t0 + (row0_f + by as f64 * block_f - y) * inv_y
    } else {
        f64::INFINITY
    };
    let block_dx = block_f * delta_px;
    let block_dy = block_f * delta_py;
    let width_i = width as i64;
    let row0_i = row0 as i64;
    let row1_i = row1 as i64;
    let mut last_cell = -1i64;
    while t < t1 {
        let next = max_bx.min(max_by).min(t1);
        if bx >= 0
            && bx < block_cols as i64
            && by >= 0
            && by < block_rows as i64
            && occupied[by as usize * block_cols + bx as usize]
        {
            let xs = needle.base_x + ux * t;
            let ys = needle.base_y + uy * t;
            let mut ix = xs.floor() as i64;
            let mut iy = ys.floor() as i64;
            let mut max_x = if step_x > 0 {
                t + ((ix + 1) as f64 - xs) * inv_x
            } else if step_x < 0 {
                t + (ix as f64 - xs) * inv_x
            } else {
                f64::INFINITY
            };
            let mut max_y = if step_y > 0 {
                t + ((iy + 1) as f64 - ys) * inv_y
            } else if step_y < 0 {
                t + (iy as f64 - ys) * inv_y
            } else {
                f64::INFINITY
            };
            let mut cur = t;
            while cur < next {
                if ix >= 0 && ix < width_i && iy >= row0_i && iy < row1_i {
                    let pixel = iy * width_i + ix;
                    if pixel != last_cell {
                        last_cell = pixel;
                        visit(pixel as usize);
                    }
                }
                if max_x < max_y {
                    cur = max_x;
                    if cur >= next {
                        break;
                    }
                    max_x += delta_px;
                    ix += step_x;
                } else {
                    cur = max_y;
                    if cur >= next {
                        break;
                    }
                    max_y += delta_py;
                    iy += step_y;
                }
            }
        }
        if next >= t1 {
            break;
        }
        t = next;
        if max_bx < max_by {
            max_bx += block_dx;
            bx += step_x;
        } else {
            max_by += block_dy;
            by += step_y;
        }
    }
}

struct DdaWalk {
    ix: i64,
    iy: i64,
    step_x: i64,
    step_y: i64,
    max_x: f64,
    max_y: f64,
    delta_x: f64,
    delta_y: f64,
}

impl DdaWalk {
    fn new(needle: &Needle, ux: f64, uy: f64, t0: f64) -> Self {
        let x = needle.base_x + ux * t0;
        let y = needle.base_y + uy * t0;
        let ix = x.floor() as i64;
        let iy = y.floor() as i64;
        let step_x = if ux > 0.0 {
            1
        } else if ux < 0.0 {
            -1
        } else {
            0
        };
        let step_y = if uy > 0.0 {
            1
        } else if uy < 0.0 {
            -1
        } else {
            0
        };
        let delta_x = if step_x != 0 {
            (1.0 / ux).abs()
        } else {
            f64::INFINITY
        };
        let delta_y = if step_y != 0 {
            (1.0 / uy).abs()
        } else {
            f64::INFINITY
        };
        let max_x = if step_x > 0 {
            (ix as f64 + 1.0 - x) / ux + t0
        } else if step_x < 0 {
            (ix as f64 - x) / ux + t0
        } else {
            f64::INFINITY
        };
        let max_y = if step_y > 0 {
            (iy as f64 + 1.0 - y) / uy + t0
        } else if step_y < 0 {
            (iy as f64 - y) / uy + t0
        } else {
            f64::INFINITY
        };
        Self {
            ix,
            iy,
            step_x,
            step_y,
            max_x,
            max_y,
            delta_x,
            delta_y,
        }
    }
}

/// Reparte el área de una aguja por los píxeles que cruza su eje.
fn rasterize_needle(
    needle: &Needle,
    buffer: &mut [f32],
    width: usize,
    height: usize,
    width_f: f64,
    height_f: f64,
) {
    if needle.length <= 0.0 || needle.half_width <= 0.0 {
        return;
    }
    let (ux, uy, _, _) = triangle_axis(needle);
    let margin = 2.0 + needle.half_width;
    let Some((t0, t1)) = clip_to_view(
        needle.base_x,
        needle.base_y,
        ux,
        uy,
        needle.length,
        -margin,
        width_f + margin,
        -margin,
        height_f + margin,
    ) else {
        return;
    };
    let mut walk = DdaWalk::new(needle, ux, uy, t0);
    let half_width = needle.half_width;
    let base_step = 2.0 * half_width / needle.length;
    let width_limit = 2.0 * half_width;
    let wmax = width as i64;
    let hmax = height as i64;
    let mut t = t0;
    loop {
        let next = walk.max_x.min(walk.max_y).min(t1);
        let ds = next - t;
        let ix = walk.ix;
        let iy = walk.iy;
        if ix >= 0 && ix < wmax && iy >= 0 && iy < hmax {
            let width_here = (width_limit - base_step * 0.5 * (t + next)).max(0.0);
            buffer[iy as usize * width + ix as usize] += (width_here * ds) as f32;
        }
        if next >= t1 {
            break;
        }
        t = next;
        if walk.max_x < walk.max_y {
            walk.max_x += walk.delta_x;
            walk.ix += walk.step_x;
        } else {
            walk.max_y += walk.delta_y;
            walk.iy += walk.step_y;
        }
    }
}

/// Triángulo empaquetado con la pendiente de cada lado respecto a `y`.
/// Ocupa una sola línea de caché: seis `f64` y tres cotas `f32`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ScanTri {
    m02: f32,
    b02: f32,
    m01: f32,
    b01: f32,
    m12: f32,
    b12: f32,
    v0y: f32,
    v1y: f32,
    v2y: f32,
}

impl ScanTri {
    fn new(mut v: [Point; 3]) -> Self {
        if v[0].y > v[1].y {
            v.swap(0, 1);
        }
        if v[1].y > v[2].y {
            v.swap(1, 2);
        }
        if v[0].y > v[1].y {
            v.swap(0, 1);
        }
        let line = |a: Point, b: Point| {
            let dy = b.y - a.y;
            if dy.abs() < 1e-18 {
                (0.0, a.x)
            } else {
                let m = (b.x - a.x) / dy;
                (m, a.x - a.y * m)
            }
        };
        let (m02, b02) = line(v[0], v[2]);
        let (m01, b01) = line(v[0], v[1]);
        let (m12, b12) = line(v[1], v[2]);
        Self {
            m02: m02 as f32,
            b02: b02 as f32,
            m01: m01 as f32,
            b01: b01 as f32,
            m12: m12 as f32,
            b12: b12 as f32,
            v0y: v[0].y as f32,
            v1y: v[1].y as f32,
            v2y: v[2].y as f32,
        }
    }
}

/// Estado reutilizable del barrido de píxeles.
struct ScanWorkspace {
    spans: [Vec<(f64, f64)>; SCAN_SUBROWS],
    full: Vec<u64>,
    stamps: Vec<u32>,
    generation: u32,
    min_start: Vec<f64>,
    max_end: Vec<f64>,
    heads: Vec<u32>,
    middles: Vec<(f64, f64, u32)>,
    touched: Vec<u32>,
    segments: Vec<(f64, f64)>,
}

impl Default for ScanWorkspace {
    fn default() -> Self {
        Self {
            spans: [Vec::new(), Vec::new()],
            full: vec![0u64; SCAN_WORDS * SCAN_SUBROWS],
            stamps: vec![0u32; SCAN_BINS],
            generation: 1,
            min_start: vec![1.0; SCAN_BINS],
            max_end: vec![0.0; SCAN_BINS],
            heads: vec![u32::MAX; SCAN_BINS],
            middles: Vec::new(),
            touched: Vec::new(),
            segments: Vec::new(),
        }
    }
}

impl ScanWorkspace {
    #[allow(clippy::too_many_arguments)]
    fn scan_parts(
        &mut self,
        scan_x: &[ScanTri],
        scan_y: &[ScanTri],
        parts: &[BandPart],
        slot: usize,
        ratio_sum: u32,
        px: f64,
        py: f64,
    ) -> f64 {
        let mut count = 0usize;
        for part in parts {
            count += (part.starts[slot + 1] - part.starts[slot]) as usize;
        }
        if count == 0 {
            return 0.0;
        }
        let swap = ratio_sum > count as u32 * 128;
        let (tris, origin_x, origin_y) = if swap {
            (scan_y, py, px)
        } else {
            (scan_x, px, py)
        };
        self.full.fill(0);
        let mut spans0 = std::mem::take(&mut self.spans[0]);
        let mut spans1 = std::mem::take(&mut self.spans[1]);
        spans0.clear();
        spans1.clear();
        let y0 = origin_y as f32 + 0.25;
        let y1 = origin_y as f32 + 0.75;
        let origin_x = origin_x as f32;
        for part in parts {
            let (full0, full1) = self.full.split_at_mut(SCAN_WORDS);
            let lo = part.starts[slot] as usize;
            let hi = part.starts[slot + 1] as usize;
            for &packed in &part.entries[lo..hi] {
                let tri = &tris[(packed & ENTRY_TRI_MASK) as usize];
                let v0y = tri.v0y;
                let v1y = tri.v1y;
                let v2y = tri.v2y;
                let low_edge = tri.v1y == tri.v2y || y0 < v1y;
                if y0 >= v0y && y0 <= v2y {
                    let x02 = y0 * tri.m02 + tri.b02;
                    let other = if low_edge {
                        y0 * tri.m01 + tri.b01
                    } else {
                        y0 * tri.m12 + tri.b12
                    };
                    let (x0, x1) = if x02 <= other {
                        (x02, other)
                    } else {
                        (other, x02)
                    };
                    push_span(&mut spans0, &mut *full0, x0 - origin_x, x1 - origin_x);
                }
                if y1 >= v0y && y1 <= v2y {
                    let x02 = y1 * tri.m02 + tri.b02;
                    let other = if tri.v1y == tri.v2y || y1 < v1y {
                        y1 * tri.m01 + tri.b01
                    } else {
                        y1 * tri.m12 + tri.b12
                    };
                    let (x0, x1) = if x02 <= other {
                        (x02, other)
                    } else {
                        (other, x02)
                    };
                    push_span(&mut spans1, &mut *full1, x0 - origin_x, x1 - origin_x);
                }
            }
        }
        let cov0 = self.finish_coverage(0, &spans0);
        let cov1 = self.finish_coverage(1, &spans1);
        self.spans[0] = spans0;
        self.spans[1] = spans1;
        (cov0 + cov1) * 0.5
    }

    fn finish_coverage(&mut self, sub: usize, spans: &[(f64, f64)]) -> f64 {
        let base = sub * SCAN_WORDS;
        self.next_generation();
        self.touched.clear();
        self.middles.clear();
        for &(a, b) in spans.iter() {
            let ba = (a.floor() as usize).min(SCAN_BINS - 1);
            let bb = (b.floor() as usize).min(SCAN_BINS - 1);
            if ba == bb {
                if self.full[base + (ba >> 6)] >> (ba & 63) & 1 != 0 {
                    continue;
                }
                let fa = a - ba as f64;
                let fb = b - ba as f64;
                if fb > fa {
                    self.touch(ba);
                    let next = self.heads[ba];
                    let index = self.middles.len() as u32;
                    self.middles.push((fa, fb, next));
                    self.heads[ba] = index;
                }
                continue;
            }
            let fa = a - ba as f64;
            if fa > 0.0 && self.full[base + (ba >> 6)] >> (ba & 63) & 1 == 0 {
                self.touch(ba);
                if fa < self.min_start[ba] {
                    self.min_start[ba] = fa;
                }
            }
            let fb = b - bb as f64;
            if fb > 0.0 && self.full[base + (bb >> 6)] >> (bb & 63) & 1 == 0 {
                self.touch(bb);
                if fb > self.max_end[bb] {
                    self.max_end[bb] = fb;
                }
            }
        }
        let covered: u32 = self.full[base..base + SCAN_WORDS]
            .iter()
            .map(|word| word.count_ones())
            .sum();
        let mut extra = 0.0f64;
        for index in 0..self.touched.len() {
            let bin = self.touched[index] as usize;
            if self.full[base + (bin >> 6)] >> (bin & 63) & 1 != 0 {
                continue;
            }
            let head = self.heads[bin];
            if head == u32::MAX {
                let min_start = self.min_start[bin];
                let max_end = self.max_end[bin];
                extra += if max_end >= min_start {
                    1.0
                } else {
                    max_end + (1.0 - min_start)
                };
            } else {
                extra += self.partial_length(bin);
            }
        }
        (f64::from(covered) + extra) * SCAN_INV_BINS
    }

    fn next_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamps.fill(0);
            self.generation = 1;
        }
    }

    #[inline]
    fn touch(&mut self, bin: usize) {
        if self.stamps[bin] != self.generation {
            self.stamps[bin] = self.generation;
            self.min_start[bin] = 1.0;
            self.max_end[bin] = 0.0;
            self.heads[bin] = u32::MAX;
            self.touched.push(bin as u32);
        }
    }

    fn partial_length(&mut self, bin: usize) -> f64 {
        let min_start = self.min_start[bin];
        let max_end = self.max_end[bin];
        let head = self.heads[bin];
        if head == u32::MAX {
            return if max_end >= min_start {
                1.0
            } else {
                max_end + (1.0 - min_start)
            };
        }
        self.segments.clear();
        if max_end > 0.0 {
            self.segments.push((0.0, max_end));
        }
        if min_start < 1.0 {
            self.segments.push((min_start, 1.0));
        }
        let mut cursor = head;
        while cursor != u32::MAX {
            let (x0, x1, next) = self.middles[cursor as usize];
            self.segments.push((x0, x1));
            cursor = next;
        }
        for i in 1..self.segments.len() {
            let item = self.segments[i];
            let mut j = i;
            while j > 0 && self.segments[j - 1].0 > item.0 {
                self.segments[j] = self.segments[j - 1];
                j -= 1;
            }
            self.segments[j] = item;
        }
        let mut len = 0.0f64;
        let mut cur_start = -1.0f64;
        let mut cur_end = -1.0f64;
        let mut first = true;
        for &(x0, x1) in self.segments.iter() {
            if first {
                cur_start = x0;
                cur_end = x1;
                first = false;
            } else if x0 > cur_end {
                len += cur_end - cur_start;
                cur_start = x0;
                cur_end = x1;
            } else if x1 > cur_end {
                cur_end = x1;
            }
        }
        if !first {
            len += cur_end - cur_start;
        }
        len
    }
}

#[inline]
fn push_span(spans: &mut Vec<(f64, f64)>, full: &mut [u64], x0: f32, x1: f32) {
    let lo = x0.max(0.0);
    let hi = x1.min(1.0);
    if hi <= lo {
        return;
    }
    let a = f64::from(lo) * SCAN_BINS as f64;
    let b = f64::from(hi) * SCAN_BINS as f64;
    spans.push((a, b));
    let i0 = a.ceil() as usize;
    let i1 = (b.floor() as usize).min(SCAN_BINS);
    if i1 > i0 {
        set_full_range(full, i0, i1);
    }
}

#[inline]
fn set_full_range(full: &mut [u64], start: usize, end: usize) {
    let w0 = start >> 6;
    let w1 = (end - 1) >> 6;
    let left = !0u64 << (start & 63);
    let right = !0u64 >> (63 - ((end - 1) & 63));
    if w0 == w1 {
        full[w0] |= left & right;
        return;
    }
    full[w0] |= left;
    for word in &mut full[w0 + 1..w1] {
        *word = !0u64;
    }
    full[w1] |= right;
}

#[allow(clippy::too_many_arguments)]
fn clip_to_view(
    ax: f64,
    ay: f64,
    ux: f64,
    uy: f64,
    length: f64,
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
) -> Option<(f64, f64)> {
    let mut start = 0.0f64;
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

    #[test]
    fn coverage_of_unions_overlapping_spans() {
        let mut workspace = ScanWorkspace::default();
        let intervals = [(0.1, 0.4), (0.2, 0.3), (0.7, 0.9), (0.95, 0.99)];
        workspace.full.fill(0);
        let mut spans = Vec::new();
        for &(lo, hi) in &intervals {
            let a = lo * SCAN_BINS as f64;
            let b = hi * SCAN_BINS as f64;
            spans.push((a, b));
            let i0 = a.ceil() as usize;
            let i1 = (b.floor() as usize).min(SCAN_BINS);
            if i1 > i0 {
                set_full_range(&mut workspace.full, i0, i1);
            }
        }
        let coverage = workspace.finish_coverage(0, &spans);
        assert!((coverage - 0.54).abs() < 1e-6, "{coverage}");
    }

    #[test]
    fn near_parallel_bundle_is_measured_by_fallback() {
        // Muchas agujas casi paralelas solapadas en una estera estrecha: la
        // suma de áreas supera 1 y el modelo de familias se satura.
        let mut scene = Scene::new();
        let mut builder = PathBuilder::new();
        for i in 0..300 {
            let offset = (i as f64 - 150.0) * 0.01;
            let base_x = 50.0 + offset;
            let base_y = 200.0;
            let apex_x = 350.0 + offset;
            let apex_y = 200.3;
            let nx = -0.3f64.hypot(1.0) * 0.001;
            let ny = 0.001;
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
        let view = test_view();
        let ovillo = recognize(&scene, &view).unwrap();
        let image = ovillo.render();
        let center = &image.rgb[(200 * 400 + 200) * 3..(200 * 400 + 200) * 3 + 3];
        // La estera ocupa una franja estrecha: no puede pintar de negro todo
        // el píxel como haría la suma de áreas saturada.
        assert!(center[0] > 50, "{center:?}");
    }
}
