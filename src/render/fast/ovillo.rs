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
const SCAN_SUBROWS: usize = 8;
/// Resolución del barrido horizontal, en divisiones del píxel.
const SCAN_SCALE: f64 = 65_535.0;
/// Cubetas de las pasadas del ordenamiento radix de extremos.
const RADIX_BUCKETS: usize = 512;
const RADIX_MASK: u32 = 511;
/// Píxeles por tarea del barrido exacto.
const FALLBACK_CHUNK: usize = 256;

/// Tiempos de las fases del dibujo de la aceleración.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderTimes {
    pub accumulate: Duration,
    pub combine: Duration,
    pub fallback: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Needle {
    points: [Point; 3],
    base_x: f64,
    base_y: f64,
    apex_x: f64,
    apex_y: f64,
    half_width: f64,
    length: f64,
}

/// Escena reconocida como unión de agujas finas.
pub struct Ovillo {
    width: u32,
    height: u32,
    needles: Vec<Needle>,
    bins: Vec<Vec<u32>>,
    color: [f32; 3],
}

#[derive(Default)]
struct PathScan {
    current: Vec<Point>,
    needles: Vec<Needle>,
    sign: i8,
    has_sign: bool,
}

#[derive(Clone, Copy)]
struct Entry {
    triangle: u32,
    next: u32,
}

struct BinLists {
    heads: Vec<u32>,
    entries: Vec<Entry>,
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
    if scan.needles.len() < MIN_NEEDLES {
        return None;
    }
    let mut bins: Vec<Vec<u32>> = vec![Vec::new(); DIRECTION_BINS];
    for (index, needle) in scan.needles.iter().enumerate() {
        let bin = needle_bin(needle);
        bins[bin].push(index as u32);
    }
    Some(Ovillo {
        width: view.width,
        height: view.height,
        needles: scan.needles,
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
        let points = std::mem::take(&mut self.current);
        self.push_triangle(&points, matrix)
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
        let needle = build_needle(p, cross.abs() * 0.5)?;
        if let Some(needle) = needle {
            self.needles.push(needle);
        }
        Some(())
    }
}

/// Quita el vértice de cierre repetido y exige exactamente tres vértices.
fn normalized_vertices(points: &[Point], out: &mut [Point; 3]) -> bool {
    let mut list: Vec<Point> = points.to_vec();
    if list.len() > 1 && list.last() == list.first() {
        list.pop();
    }
    if list.len() != 3 {
        return false;
    }
    for (slot, point) in out.iter_mut().zip(&list) {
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
        points: p,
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
        let width = self.width as usize;
        let height = self.height as usize;
        let mut rgb = vec![0u8; total * 3];
        let color = self.color.map(f64::from);
        let mut pixel_of = Vec::new();
        for row in 0..height {
            for col in 0..width {
                let index = row * width + col;
                let mut clear = 1.0f64;
                let mut sum = 0.0f32;
                let mut top = 0.0f32;
                for buffer in buffers {
                    let value = buffer[index];
                    sum += value;
                    if value > top {
                        top = value;
                    }
                    if value > 0.0 {
                        clear *= 1.0 - f64::from(value.min(FAMILY_CAP as f32));
                    }
                }
                let coverage = (1.0 - clear).clamp(0.0, 1.0);
                let base = index * 3;
                for channel in 0..3 {
                    let value = (1.0 - coverage + coverage * color[channel]) * 255.0;
                    rgb[base + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
                if sum > FALLBACK_SUM
                    || (sum > FALLBACK_PACKED_SUM && top > FALLBACK_PACKED_DOMINANCE * sum)
                {
                    pixel_of.push(index as u32);
                }
            }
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

    fn fallback(&self, image: &mut Image, pixel_of: &[u32]) {
        if pixel_of.is_empty() {
            return;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let total = width * height;
        let mut slot_of = vec![u32::MAX; total];
        for (slot, &pixel) in pixel_of.iter().enumerate() {
            slot_of[pixel as usize] = slot as u32;
        }
        let need = pixel_of.len();
        let width_f = width as f64;
        let height_f = height as f64;
        let needles = &self.needles;
        let lists: Vec<BinLists> = pool::parallel_map(DIRECTION_BINS, |bin| {
            let mut heads = vec![u32::MAX; need];
            let mut entries: Vec<Entry> = Vec::new();
            for &index in &self.bins[bin] {
                let needle = &needles[index as usize];
                walk_needle(needle, width, height, width_f, height_f, |pixel| {
                    let slot = slot_of[pixel];
                    if slot != u32::MAX {
                        entries.push(Entry {
                            triangle: index,
                            next: heads[slot as usize],
                        });
                        heads[slot as usize] = (entries.len() - 1) as u32;
                    }
                });
            }
            BinLists { heads, entries }
        });
        let chunk = FALLBACK_CHUNK;
        let chunks = need.div_ceil(chunk);
        let coverage_chunks: Vec<Vec<f32>> = pool::parallel_map(chunks, |batch| {
            let start = batch * chunk;
            let end = (start + chunk).min(need);
            let mut workspace = ScanWorkspace::default();
            (start..end)
                .map(|slot| {
                    let pixel = pixel_of[slot] as usize;
                    let col = (pixel % width) as f64;
                    let row = (pixel / width) as f64;
                    workspace.scan_slot(&self.needles, &lists, slot, col, row) as f32
                })
                .collect()
        });
        let color = self.color.map(f64::from);
        for (chunk_index, chunk) in coverage_chunks.iter().enumerate() {
            for (offset, &coverage) in chunk.iter().enumerate() {
                let slot = chunk_index * FALLBACK_CHUNK + offset;
                let pixel = pixel_of[slot] as usize;
                let coverage = f64::from(coverage.clamp(0.0, 1.0));
                let base = pixel * 3;
                for channel in 0..3 {
                    let value = (1.0 - coverage + coverage * color[channel]) * 255.0;
                    image.rgb[base + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

fn triangle_axis(needle: &Needle) -> (f64, f64, f64, f64) {
    let dx = needle.apex_x - needle.base_x;
    let dy = needle.apex_y - needle.base_y;
    (dx / needle.length, dy / needle.length, dx, dy)
}

/// Recorre las celdas que cruza el eje de una aguja y llama a `visit` en cada
/// píxel válido.
#[allow(clippy::too_many_arguments)]
fn walk_needle(
    needle: &Needle,
    width: usize,
    height: usize,
    width_f: f64,
    height_f: f64,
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
        -margin,
        height_f + margin,
    ) else {
        return;
    };
    let mut walk = DdaWalk::new(needle, ux, uy, t0);
    while walk.t < t1 {
        if walk.ix >= 0 && walk.ix < width as i64 && walk.iy >= 0 && walk.iy < height as i64 {
            visit(walk.iy as usize * width + walk.ix as usize);
        }
        if !walk.advance(t1) {
            break;
        }
    }
}

struct DdaWalk {
    t: f64,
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
            t: t0,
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

    /// Avanza a la siguiente celda. Devuelve `false` si ya no queda recorrido.
    fn advance(&mut self, t1: f64) -> bool {
        let next = self.max_x.min(self.max_y).min(t1);
        if next >= t1 {
            return false;
        }
        if self.max_x < self.max_y {
            self.t = self.max_x;
            self.max_x += self.delta_x;
            self.ix += self.step_x;
        } else {
            self.t = self.max_y;
            self.max_y += self.delta_y;
            self.iy += self.step_y;
        }
        true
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
    while walk.t < t1 {
        let next = walk.max_x.min(walk.max_y).min(t1);
        let ds = next - walk.t;
        if walk.ix >= 0 && walk.ix < width as i64 && walk.iy >= 0 && walk.iy < height as i64 {
            let mid = 0.5 * (walk.t + next);
            let width_here = (2.0 * half_width - base_step * mid).max(0.0);
            buffer[walk.iy as usize * width + walk.ix as usize] += (width_here * ds) as f32;
        }
        if !walk.advance(t1) {
            break;
        }
    }
}

#[derive(Clone, Copy)]
struct PackedTriangle {
    v0: Point,
    v1: Point,
    v2: Point,
    m02: f64,
    m01: f64,
    m12: f64,
}

impl PackedTriangle {
    fn new(p: [Point; 3]) -> Self {
        let mut v = p;
        if v[0].y > v[1].y {
            v.swap(0, 1);
        }
        if v[1].y > v[2].y {
            v.swap(1, 2);
        }
        if v[0].y > v[1].y {
            v.swap(0, 1);
        }
        let slope = |a: Point, b: Point| {
            let dy = b.y - a.y;
            if dy.abs() < 1e-18 {
                0.0
            } else {
                (b.x - a.x) / dy
            }
        };
        Self {
            v0: v[0],
            v1: v[1],
            v2: v[2],
            m02: slope(v[0], v[2]),
            m01: slope(v[0], v[1]),
            m12: slope(v[1], v[2]),
        }
    }

    #[inline]
    fn span(&self, y: f64) -> Option<(f64, f64)> {
        if y < self.v0.y || y > self.v2.y {
            return None;
        }
        let x02 = self.v0.x + (y - self.v0.y) * self.m02;
        let other = if y < self.v1.y || self.v1.y == self.v2.y {
            self.v0.x + (y - self.v0.y) * self.m01
        } else {
            self.v1.x + (y - self.v1.y) * self.m12
        };
        Some((x02.min(other), x02.max(other)))
    }
}

/// Estado reutilizable del barrido de píxeles.
#[derive(Default)]
struct ScanWorkspace {
    triangles: Vec<u32>,
    packed: Vec<PackedTriangle>,
    events: Vec<u32>,
    scratch: Vec<u32>,
}

impl ScanWorkspace {
    fn scan_slot(
        &mut self,
        needles: &[Needle],
        lists: &[BinLists],
        slot: usize,
        px: f64,
        py: f64,
    ) -> f64 {
        self.triangles.clear();
        for bin in lists {
            let mut cursor = bin.heads[slot];
            while cursor != u32::MAX {
                let entry = bin.entries[cursor as usize];
                self.triangles.push(entry.triangle);
                cursor = entry.next;
            }
        }
        if self.triangles.is_empty() {
            return 0.0;
        }
        let mut horizontal = 0.0f64;
        let mut vertical = 0.0f64;
        for &triangle in &self.triangles {
            let needle = &needles[triangle as usize];
            horizontal += (needle.apex_x - needle.base_x).abs();
            vertical += (needle.apex_y - needle.base_y).abs();
        }
        let swap = horizontal > vertical;
        self.packed.clear();
        for &triangle in &self.triangles {
            let p = &needles[triangle as usize].points;
            let mut q = [
                Point::new(p[0].x - px, p[0].y - py),
                Point::new(p[1].x - px, p[1].y - py),
                Point::new(p[2].x - px, p[2].y - py),
            ];
            if swap {
                for point in &mut q {
                    std::mem::swap(&mut point.x, &mut point.y);
                }
            }
            self.packed.push(PackedTriangle::new(q));
        }
        scan_packed(&self.packed, &mut self.events, &mut self.scratch)
    }
}

/// Área de la unión de triángulos dentro de un píxel, integrando por
/// subfilas horizontales. Solo se usa en los píxeles donde el modelo de
/// familias se satura.
fn scan_packed(packed: &[PackedTriangle], events: &mut Vec<u32>, scratch: &mut Vec<u32>) -> f64 {
    let mut acc = 0.0f64;
    for sub in 0..SCAN_SUBROWS {
        let y = (sub as f64 + 0.5) / SCAN_SUBROWS as f64;
        events.clear();
        for triangle in packed {
            let Some((x0, x1)) = triangle.span(y) else {
                continue;
            };
            let lo = x0.max(0.0);
            let hi = x1.min(1.0);
            if hi > lo {
                let qlo = ((lo * SCAN_SCALE + 0.5) as u32).min(SCAN_SCALE as u32);
                let qhi = ((hi * SCAN_SCALE + 0.5) as u32).min(SCAN_SCALE as u32);
                events.push(qlo << 1);
                events.push((qhi << 1) | 1);
            }
        }
        radix_sort_keys(events, scratch);
        acc += union_length(events);
    }
    acc / SCAN_SUBROWS as f64
}

/// Ordena claves de 17 bits con dos pasadas de cubetas estables.
fn radix_sort_keys(keys: &mut [u32], scratch: &mut Vec<u32>) {
    if keys.len() < 2 {
        return;
    }
    let mut counts = [0u32; RADIX_BUCKETS];
    for &key in keys.iter() {
        counts[(key & RADIX_MASK) as usize] += 1;
    }
    let mut sum = 0u32;
    for slot in counts.iter_mut() {
        let count = *slot;
        *slot = sum;
        sum += count;
    }
    scratch.clear();
    scratch.resize(keys.len(), 0);
    for &key in keys.iter() {
        let bucket = (key & RADIX_MASK) as usize;
        scratch[counts[bucket] as usize] = key;
        counts[bucket] += 1;
    }
    counts.fill(0);
    for &key in scratch.iter() {
        counts[(key >> 8) as usize & RADIX_MASK as usize] += 1;
    }
    let mut sum = 0u32;
    for slot in counts.iter_mut() {
        let count = *slot;
        *slot = sum;
        sum += count;
    }
    for &key in scratch.iter() {
        let bucket = (key >> 8) as usize & RADIX_MASK as usize;
        keys[counts[bucket] as usize] = key;
        counts[bucket] += 1;
    }
}

/// Longitud de la unión de intervalos a partir de extremos codificados.
fn union_length(events: &[u32]) -> f64 {
    if events.is_empty() {
        return 0.0;
    }
    let mut depth = 0i32;
    let mut start = 0.0f64;
    let mut len = 0.0f64;
    for &key in events {
        let x = f64::from(key >> 1) / SCAN_SCALE;
        if key & 1 == 0 {
            if depth == 0 {
                start = x;
            }
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                len += x - start;
            }
        }
    }
    len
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
    fn union_length_counts_overlapping_intervals_once() {
        let scale = SCAN_SCALE as u32;
        let key = |v: f64, end: bool| {
            let q = ((v * SCAN_SCALE) as u32).min(scale);
            (q << 1) | u32::from(end)
        };
        let mut events = vec![
            key(0.1, false),
            key(0.4, true),
            key(0.2, false),
            key(0.3, true),
            key(0.7, false),
            key(0.9, true),
        ];
        let mut scratch = Vec::new();
        radix_sort_keys(&mut events, &mut scratch);
        let length = union_length(&events);
        assert!((length - 0.5).abs() < 1e-3, "{length}");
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
