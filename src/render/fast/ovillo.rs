//! Aceleración para rellenos no nulos formados por muchas agujas finas.
//!
//! Reconoce un `Fill` no nulo cuyos subtrazados son triángulos muy delgados
//! con el mismo sentido. Agrupa las agujas por dirección y reparte cada una
//! por píxeles con un DDA. Donde el modelo de familias puede saturarse
//! (suma de áreas alta), calcula la unión con un barrido horizontal exacto
//! sobre las agujas de ese píxel.
//!
//! Procedencia: el modelo de familias parte de la cobertura de agujas al azar
//! de `ref_ovillo` (`medir/referencia.py` de pdf-arena, `1 − exp(−área)`),
//! que aquí se combina por familias de dirección; el barrido exacto, el DDA y
//! los umbrales son propios.

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::render::fast::layers::Paper;
use crate::scene::{Blend, ClipId, FillRule, Op, Paint, Scene, Segment};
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
/// Profundidad máxima dentro de la mancha saturada que se barre con exactitud.
const FALLBACK_DEPTH: usize = 1;
/// Bandas horizontales del acumulador para repartir trabajo fino.
const ACCUM_BANDS: usize = 5;

/// Tiempos de las fases del dibujo de la aceleración.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderTimes {
    pub accumulate: Duration,
    pub combine: Duration,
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

/// Bits máximos del índice de triángulo en las entradas.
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

type BuiltTriangle = (Needle, ScanTri, ScanTri, u8);

#[derive(Default)]
struct PathScan {
    current: Vec<Point>,
    triangles: Vec<([Point; 3], f64)>,
    sign: i8,
    has_sign: bool,
}

/// Reconoce la forma de la escena. Devuelve `None` para el camino general.
pub fn recognize(scene: &Scene, view: &View) -> Option<Ovillo> {
    recognize_ops(scene, &scene.nodes.get(scene.root.index())?.ops, None, view)
}

/// Como `recognize`, sobre un tramo de las operaciones de la raíz que puede ir
/// bajo el recorte `clip` (que quien llama compone después).
pub(super) fn recognize_ops(
    scene: &Scene,
    ops: &[Op],
    clip: Option<ClipId>,
    view: &View,
) -> Option<Ovillo> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if ops.len() != 1 || root.bbox.is_some() || root.group.is_some() {
        return None;
    }
    let Op::Fill {
        path,
        to_node,
        rule,
        paint,
        state,
    } = ops[0]
    else {
        return None;
    };
    if rule != FillRule::NonZero {
        return None;
    }
    let state_ref = scene.states.get(state.index())?;
    if state_ref.blend != Blend::Normal
        || state_ref.fill_alpha != 1.0
        || state_ref.clip != clip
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
    let total_needles: usize = parts.iter().map(Vec::len).sum();
    let mut needles = Vec::with_capacity(total_needles);
    let mut scan_x = Vec::with_capacity(total_needles);
    let mut scan_y = Vec::with_capacity(total_needles);
    let mut bins: Vec<Vec<u32>> = vec![Vec::new(); DIRECTION_BINS];
    for part in parts {
        for (needle, sx, sy, bin) in part {
            bins[bin as usize].push(needles.len() as u32);
            needles.push(needle);
            scan_x.push(sx);
            scan_y.push(sy);
        }
    }
    if needles.len() < MIN_NEEDLES || needles.len() > ENTRY_TRI_MASK as usize {
        return None;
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

/// Recorre el trazado en orden y construye las agujas y barridos por trozos.
fn scan_classic(
    path_ref: &crate::scene::PathRef<'_>,
    matrix: &Matrix,
) -> Option<Vec<Vec<BuiltTriangle>>> {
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
    let parts: Vec<Result<Vec<BuiltTriangle>, ()>> = pool::parallel_map(chunks, |batch| {
        let start = batch * RECOGNIZE_CHUNK;
        let end = (start + RECOGNIZE_CHUNK).min(triangles.len());
        let mut out = Vec::with_capacity(end - start);
        for &(p, area) in &triangles[start..end] {
            match build_needle(p, area) {
                None => return Err(()),
                Some(None) => {}
                Some(Some(needle)) => {
                    let bin = needle_bin(&needle) as u8;
                    let swapped = p.map(|q| Point::new(q.y, q.x));
                    out.push((needle, ScanTri::new(p), ScanTri::new(swapped), bin));
                }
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

/// Familias de dirección más horizontales que verticales.
fn is_horizontal_bin(bin: usize) -> bool {
    matches!(bin, 0 | 1 | 6 | 7 | 8 | 9 | 14 | 15)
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
    let dx = f64::from(needle.ux);
    let dy = f64::from(needle.uy);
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

/// Imagen, píxeles dudosos y marcas de intercambio de `combine`.
type Combined = (Image, Vec<u32>, Vec<u8>);

impl Ovillo {
    /// Dibuja la escena reconocida.
    pub fn render(&self) -> Image {
        self.render_timed().0
    }

    /// Dibuja y devuelve los tiempos de acumulación, combinación y barrido
    /// exacto de los píxeles saturados.
    pub fn render_timed(&self) -> (Image, RenderTimes) {
        self.render_over_timed(Paper::WHITE)
    }

    /// Dibuja sobre el papel dado.
    pub(super) fn render_over(&self, paper: Paper<'_>) -> Image {
        self.render_over_timed(paper).0
    }

    fn render_over_timed(&self, paper: Paper<'_>) -> (Image, RenderTimes) {
        let width = self.width as usize;
        let height = self.height as usize;
        let total = width * height;
        let start = Instant::now();
        let buffers = self.accumulate(total);
        let accumulate = start.elapsed();
        let start = Instant::now();
        let (mut image, flagged, swap_flags) = self.combine(&buffers, total, paper);
        let combine = start.elapsed();
        drop(buffers);
        let start = Instant::now();
        self.fallback(&mut image, &flagged, &swap_flags, paper);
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

    fn accumulate(&self, _total: usize) -> Vec<Vec<f32>> {
        let width = self.width as usize;
        let height = self.height as usize;
        let width_f = width as f32;
        let band_rows = height.div_ceil(ACCUM_BANDS);
        let needles = &self.needles;
        pool::parallel_map(ACCUM_BANDS * DIRECTION_BINS, |task| {
            let band = task / DIRECTION_BINS;
            let bin = task % DIRECTION_BINS;
            let row0 = band * band_rows;
            let row1 = (row0 + band_rows).min(height);
            let mut buffer = vec![0.0f32; (row1 - row0) * width];
            for &index in &self.bins[bin] {
                rasterize_needle_band(
                    &needles[index as usize],
                    &mut buffer,
                    width,
                    row0,
                    row1,
                    width_f,
                );
            }
            buffer
        })
    }

    fn combine(&self, buffers: &[Vec<f32>], total: usize, paper: Paper<'_>) -> Combined {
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
                ranges.push((band, offset, len, row0 * width + offset));
                offset += len;
            }
        }
        let parts: Vec<(Vec<u8>, Vec<u32>, Vec<u8>)> = pool::parallel_map(ranges.len(), |batch| {
            let (band, offset, len, start) = ranges[batch];
            let mut sum = vec![0.0f32; len];
            let mut top = vec![0.0f32; len];
            let mut clear = vec![1.0f64; len];
            let mut horizontal = vec![0.0f32; len];
            for bin in 0..DIRECTION_BINS {
                let buffer = &buffers[band * DIRECTION_BINS + bin];
                let slice = &buffer[offset..offset + len];
                let sign = if is_horizontal_bin(bin) {
                    1.0f32
                } else {
                    -1.0f32
                };
                for offset in 0..len {
                    let value = slice[offset];
                    sum[offset] += value;
                    horizontal[offset] += sign * value;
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
            let mut swaps = vec![0u8; len];
            for offset in 0..len {
                let coverage = (1.0 - clear[offset]).clamp(0.0, 1.0);
                let base = offset * 3;
                let under = paper.pixel(start + offset);
                for channel in 0..3 {
                    let value =
                        (under[channel] * (1.0 - coverage) + coverage * color[channel]) * 255.0;
                    rgb[base + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
                swaps[offset] = u8::from(horizontal[offset] > 0.0);
                if sum[offset] > FALLBACK_SUM
                    || (sum[offset] > FALLBACK_PACKED_SUM
                        && top[offset] > FALLBACK_PACKED_DOMINANCE * sum[offset])
                {
                    flagged.push((start + offset) as u32);
                }
            }
            (rgb, flagged, swaps)
        });
        let mut rgb = Vec::with_capacity(total * 3);
        let mut pixel_of = Vec::new();
        let mut swap_flags = Vec::with_capacity(total);
        for (part, mut flagged, mut swaps) in parts {
            rgb.extend_from_slice(&part);
            pixel_of.append(&mut flagged);
            swap_flags.append(&mut swaps);
        }
        (
            Image {
                width: self.width,
                height: self.height,
                rgb,
            },
            pixel_of,
            swap_flags,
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

    fn fallback(&self, image: &mut Image, flagged: &[u32], swap_flags: &[u8], paper: Paper<'_>) {
        if flagged.is_empty() {
            return;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let total = width * height;
        let selected = self.boundary_pixels(flagged, total);
        let need = selected.len();
        if need == 0 {
            return;
        }
        let mut slot_of = vec![u32::MAX; total];
        for (slot, &pixel) in selected.iter().enumerate() {
            slot_of[pixel as usize] = slot as u32;
        }
        let mut slot_swap = vec![0u8; need];
        for (slot, &pixel) in selected.iter().enumerate() {
            slot_swap[slot] = swap_flags[pixel as usize];
        }
        const BAND_ROWS: usize = 500;
        const MAX_SLOTS: usize = 1 << 16;
        let width_f = width as f32;
        let mut coverage = vec![0.0f32; need];
        let mut band_start = 0usize;
        while band_start < need {
            let row0 = selected[band_start] as usize / width;
            let row_end = (row0 + BAND_ROWS).min(height);
            let mut band_end = band_start;
            while band_end < need
                && band_end - band_start < MAX_SLOTS
                && (selected[band_end] as usize / width) < row_end
            {
                band_end += 1;
            }
            let band = self.scan_band(
                &selected[band_start..band_end],
                band_start,
                &slot_of,
                &slot_swap,
                row0,
                row_end,
                width,
                width_f,
            );
            coverage[band_start..band_end].copy_from_slice(&band);
            band_start = band_end;
        }
        let color = self.color.map(f64::from);
        for (slot, &pixel) in selected.iter().enumerate() {
            let coverage = f64::from(coverage[slot].clamp(0.0, 1.0));
            let pixel = pixel as usize;
            let base = pixel * 3;
            let under = paper.pixel(pixel);
            for channel in 0..3 {
                let value = (under[channel] * (1.0 - coverage) + coverage * color[channel]) * 255.0;
                image.rgb[base + channel] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_band(
        &self,
        pixels: &[u32],
        slot0: usize,
        slot_of: &[u32],
        slot_swap: &[u8],
        row0: usize,
        row_end: usize,
        width: usize,
        width_f: f32,
    ) -> Vec<f32> {
        let need = pixels.len();
        let needles = &self.needles;
        let needle_count = needles.len();
        const BLOCK: usize = 8;
        let block_cols = width.div_ceil(BLOCK);
        let block_rows = (row_end - row0).div_ceil(BLOCK);
        let mut occupied = vec![0u64; block_cols * block_rows];
        for &pixel in pixels {
            let pixel = pixel as usize;
            let col = pixel % width;
            let row = pixel / width - row0;
            let block_col = col / BLOCK;
            let block_row = row / BLOCK;
            let bit = (row - block_row * BLOCK) * BLOCK + (col - block_col * BLOCK);
            occupied[block_row * block_cols + block_col] |= 1u64 << bit;
        }
        let tasks = 40usize.max(needle_count.div_ceil(65536));
        let parts: Vec<BandPart> = pool::parallel_map(tasks, |task| {
            collect_band_part(
                needles, width, width_f, row0, row_end, BLOCK, block_cols, block_rows, &occupied,
                slot_of, slot0, need, task, tasks,
            )
        });
        const SLOT_CHUNK: usize = 128;
        let chunks = need.div_ceil(SLOT_CHUNK);
        let chunks_out: Vec<Vec<f32>> = pool::parallel_map(chunks, |batch| {
            let start = batch * SLOT_CHUNK;
            let end = (start + SLOT_CHUNK).min(need);
            let mut workspace = ScanWorkspace::default();
            let mut out = Vec::with_capacity(end - start);
            for (offset, &pixel) in pixels[start..end].iter().enumerate() {
                let slot = start + offset;
                let pixel = pixel as usize;
                let col = (pixel % width) as f32;
                let row = (pixel / width) as f32;
                let swap = slot_swap[slot0 + slot] != 0;
                out.push(workspace.scan_parts(
                    &self.scan_x,
                    &self.scan_y,
                    &parts,
                    slot,
                    swap,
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
    entries: Vec<u32>,
}

#[allow(clippy::too_many_arguments)]
fn collect_band_part(
    needles: &[Needle],
    width: usize,
    width_f: f32,
    row0: usize,
    row_end: usize,
    block: usize,
    block_cols: usize,
    block_rows: usize,
    occupied: &[u64],
    slot_of: &[u32],
    slot0: usize,
    need: usize,
    task: usize,
    tasks: usize,
) -> BandPart {
    const CHUNK: usize = 256;
    let mut pairs: Vec<u32> = Vec::new();
    let mut offset = 0usize;
    let chunk_count = needles.len().div_ceil(CHUNK);
    let mut chunk = task;
    while chunk < chunk_count {
        let start = chunk * CHUNK;
        let end = (start + CHUNK).min(needles.len());
        for needle in &needles[start..end] {
            walk_needle_band(
                needle,
                width,
                width_f,
                row0,
                row_end,
                block,
                occupied,
                block_cols,
                block_rows,
                |pixel| {
                    let slot = slot_of[pixel];
                    if slot == u32::MAX {
                        return;
                    }
                    let local = slot as usize - slot0;
                    if local < need {
                        pairs.push(((local as u32) << 16) | offset as u32);
                    }
                },
            );
            offset += 1;
        }
        chunk += tasks;
    }
    let mut starts = vec![0u32; need + 1];
    for &pair in &pairs {
        starts[(pair >> 16) as usize + 1] += 1;
    }
    for slot in 1..=need {
        starts[slot] += starts[slot - 1];
    }
    let pair_count = pairs.len();
    let mut cursor = starts.clone();
    let mut entries = vec![0u32; pair_count];
    for pair in pairs {
        let local = (pair >> 16) as usize;
        let pos = &mut cursor[local];
        let off = (pair & 0xffff) as usize;
        let round = off / CHUNK;
        let within = off - round * CHUNK;
        entries[*pos as usize] = ((task + round * tasks) * CHUNK + within) as u32;
        *pos += 1;
    }
    BandPart { starts, entries }
}

/// Recorre las celdas del eje de una aguja dentro de una banda de filas,
/// saltando bloques sin ningún píxel seleccionado.
#[allow(clippy::too_many_arguments)]
fn walk_needle_band(
    needle: &Needle,
    width: usize,
    width_f: f32,
    row0: usize,
    row1: usize,
    block: usize,
    occupied: &[u64],
    block_cols: usize,
    block_rows: usize,
    mut visit: impl FnMut(usize),
) {
    if needle.length <= 0.0 || needle.half_width <= 0.0 {
        return;
    }
    let ux = needle.ux;
    let uy = needle.uy;
    let margin = 2.0 + needle.half_width;
    let Some((t0, t1)) = clip_to_view(
        needle.base_x,
        needle.base_y,
        ux,
        uy,
        needle.length,
        -margin,
        width_f + margin,
        row0 as f32,
        row1 as f32,
    ) else {
        return;
    };
    let step_x: i64 = if ux > 0.0 {
        1
    } else if ux < 0.0 {
        -1
    } else {
        0
    };
    let step_y: i64 = if uy > 0.0 {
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
    let block_f = block as f32;
    let row0_f = row0 as f32;
    let mut t = t0;
    let x = needle.base_x + ux * t0;
    let y = needle.base_y + uy * t0;
    let mut bx = (x / block_f).floor() as i64;
    let mut by = ((y - row0_f) / block_f).floor() as i64;
    let mut max_bx = if step_x > 0 {
        t0 + ((bx + 1) as f32 * block_f - x) * inv_x
    } else if step_x < 0 {
        t0 + (bx as f32 * block_f - x) * inv_x
    } else {
        f32::INFINITY
    };
    let mut max_by = if step_y > 0 {
        t0 + (row0_f + (by + 1) as f32 * block_f - y) * inv_y
    } else if step_y < 0 {
        t0 + (row0_f + by as f32 * block_f - y) * inv_y
    } else {
        f32::INFINITY
    };
    let block_dx = block_f * delta_px;
    let block_dy = block_f * delta_py;
    let width_i = width as i64;
    let row0_i = row0 as i64;
    let row1_i = row1 as i64;
    let mut last_cell = -1i64;
    while t < t1 {
        let next = max_bx.min(max_by).min(t1);
        let mut block_mask = 0u64;
        let mut full = false;
        if bx >= 0 && bx < block_cols as i64 && by >= 0 && by < block_rows as i64 {
            block_mask = occupied[by as usize * block_cols + bx as usize];
            full = (bx + 1) * block as i64 <= width_i && row0_i + (by + 1) * block as i64 <= row1_i;
        }
        if block_mask != 0 {
            let xs = needle.base_x + ux * t;
            let ys = needle.base_y + uy * t;
            let mut ix = xs.floor() as i64;
            let mut iy = ys.floor() as i64;
            let mut max_x = if step_x > 0 {
                t + ((ix + 1) as f32 - xs) * inv_x
            } else if step_x < 0 {
                t + (ix as f32 - xs) * inv_x
            } else {
                f32::INFINITY
            };
            let mut max_y = if step_y > 0 {
                t + ((iy + 1) as f32 - ys) * inv_y
            } else if step_y < 0 {
                t + (iy as f32 - ys) * inv_y
            } else {
                f32::INFINITY
            };
            let mut cur = t;
            while cur < next {
                if full || (ix >= 0 && ix < width_i && iy >= row0_i && iy < row1_i) {
                    let bit = (((iy - row0_i) & 7) << 3 | (ix & 7)) as u32;
                    if block_mask >> bit & 1 != 0 {
                        let pixel = iy * width_i + ix;
                        if pixel != last_cell {
                            last_cell = pixel;
                            visit(pixel as usize);
                        }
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

/// Subfilas del barrido exacto de un píxel.
const SCAN_SUBROWS: usize = 2;
/// Intervalos por píxel en la rejilla del barrido.
const SCAN_BINS: usize = 2048;
/// Palabras de la rejilla por subfila.
const SCAN_WORDS: usize = SCAN_BINS / 64;
/// Inversa de la escala de la rejilla.
const SCAN_SCALE: f32 = SCAN_BINS as f32;
const SCAN_INV: f64 = 1.0 / (SCAN_BINS * SCAN_SUBROWS) as f64;

/// Estado reutilizable del barrido de píxeles.
struct ScanWorkspace {
    bits: [[u64; SCAN_WORDS]; SCAN_SUBROWS],
}

impl Default for ScanWorkspace {
    fn default() -> Self {
        Self {
            bits: [[0u64; SCAN_WORDS]; SCAN_SUBROWS],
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
        swap: bool,
        px: f32,
        py: f32,
    ) -> f64 {
        let (tris, origin_x, origin_y) = if swap {
            (scan_y, py, px)
        } else {
            (scan_x, px, py)
        };
        self.bits = [[0u64; SCAN_WORDS]; SCAN_SUBROWS];
        let y0 = origin_y + 0.25;
        let y1 = origin_y + 0.75;
        for part in parts {
            let lo = part.starts[slot] as usize;
            let hi = part.starts[slot + 1] as usize;
            for &entry in &part.entries[lo..hi] {
                let tri = &tris[entry as usize];
                let v0y = tri.v0y;
                let v1y = tri.v1y;
                let v2y = tri.v2y;
                if y1 < v0y || y0 > v2y {
                    continue;
                }
                if y0 >= v0y && y0 <= v2y {
                    let x02 = y0 * tri.m02 + tri.b02;
                    let other = if tri.v1y == v2y || y0 < v1y {
                        y0 * tri.m01 + tri.b01
                    } else {
                        y0 * tri.m12 + tri.b12
                    };
                    let (x0, x1) = if x02 <= other {
                        (x02, other)
                    } else {
                        (other, x02)
                    };
                    set_span(
                        &mut self.bits[0],
                        (x0 - origin_x) * SCAN_SCALE,
                        (x1 - origin_x) * SCAN_SCALE,
                    );
                }
                if y1 >= v0y && y1 <= v2y {
                    let x02 = y1 * tri.m02 + tri.b02;
                    let other = if tri.v1y == v2y || y1 < v1y {
                        y1 * tri.m01 + tri.b01
                    } else {
                        y1 * tri.m12 + tri.b12
                    };
                    let (x0, x1) = if x02 <= other {
                        (x02, other)
                    } else {
                        (other, x02)
                    };
                    set_span(
                        &mut self.bits[1],
                        (x0 - origin_x) * SCAN_SCALE,
                        (x1 - origin_x) * SCAN_SCALE,
                    );
                }
            }
        }
        let covered: u32 = self
            .bits
            .iter()
            .flatten()
            .map(|word| word.count_ones())
            .sum();
        f64::from(covered) * SCAN_INV
    }
}

/// Marca los bits del intervalo `[a, b)` recortado a `[0, SCAN_BINS]`.
#[inline]
fn set_span(bits: &mut [u64; SCAN_WORDS], a: f32, b: f32) {
    let lo = a.max(0.0).min(SCAN_BINS as f32);
    let hi = b.max(0.0).min(SCAN_BINS as f32);
    if hi <= lo {
        return;
    }
    let start = lo.round() as usize;
    let end = hi.round() as usize;
    if end <= start {
        return;
    }
    set_bits_range(bits, start, end);
}

#[inline]
fn set_bits_range(bits: &mut [u64; SCAN_WORDS], start: usize, end: usize) {
    let w0 = start >> 6;
    let w1 = (end - 1) >> 6;
    let left = !0u64 << (start & 63);
    let right = !0u64 >> (63 - ((end - 1) & 63));
    if w0 == w1 {
        bits[w0] |= left & right;
        return;
    }
    bits[w0] |= left;
    for word in &mut bits[w0 + 1..w1] {
        *word = !0u64;
    }
    bits[w1] |= right;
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

    #[test]
    fn coverage_of_unions_overlapping_spans() {
        let mut bits = [[0u64; SCAN_WORDS]; SCAN_SUBROWS];
        for (lo, hi) in [(0.1, 0.4), (0.2, 0.3), (0.7, 0.9), (0.95, 0.99)] {
            let a = lo as f32 * SCAN_SCALE;
            let b = hi as f32 * SCAN_SCALE;
            for row in &mut bits {
                set_span(row, a, b);
            }
        }
        let covered: u32 = bits.iter().flatten().map(|w| w.count_ones()).sum();
        let coverage = f64::from(covered) * SCAN_INV;
        assert!((coverage - 0.54).abs() < 1e-3, "{coverage}");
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
