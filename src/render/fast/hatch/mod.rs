//! Tramas de líneas con guiones mucho más finos que el píxel.
//!
//! Reconoce una `Scene` formada por trazos rectos opacos y paralelos en una,
//! dos o tres familias, con guiones de periodo subpíxel. La imagen se obtiene
//! barriendo las fronteras de las franjas por subfilas y promediando las fases
//! rápidas en el toro. Cuando todas las franjas miden un píxel o más, se dibuja
//! con el modelo de la referencia de la arena: el tono de la franja que
//! contiene el centro de cada píxel (`center`).

mod cache;
mod center;
mod fast;
#[cfg(test)]
mod tests;
mod torus;

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, ClipId, LineCap, Op, Paint, Scene, Segment};
use crate::view::View;
use cache::{ColorCache, DELTA_BINS, NO_STRIP, color_key};
use std::sync::OnceLock;
use torus::{torus_covariation_average, torus_intersection};

const MAX_FAMILIES: usize = 3;
const SUBROWS_CANDIDATES: [usize; 8] = [2, 4, 8, 16, 32, 64, 128, 256];
const SUBROWS_ERROR_TARGET: f64 = 3.2;
const MAX_PERIOD_PX: f64 = 1.0 / 500.0;
const RELATION_LIMIT: f64 = 64.0;
const SPAN_AVERAGE_LIMIT: f64 = 0.05;
const GAP_TOLERANCE: f64 = 0.002;
const ANGLE_TOLERANCE: f64 = 1e-9;
const FREQUENCY_TOLERANCE: f64 = 1e-12;

/// Trama reconocida, lista para dibujar.
pub struct Hatch {
    width: u32,
    height: u32,
    view: View,
    /// Subfilas del camino antiguo. Se eligen al usarlas: elegirlas costaba
    /// casi la mitad del reconocimiento y el camino rápido no las necesita.
    subrows: OnceLock<usize>,
    families: Vec<Family>,
    relation: Option<Relation>,
    fast: bool,
    /// Se dibuja por el centro de cada píxel (`center`).
    center: bool,
}

struct Family {
    normal: Point,
    inv_nx: f64,
    g: Option<Point>,
    strips: Vec<Strip>,
    bounds: Vec<Boundary>,
    fast_ink: Vec<f32>,
    fast_shift: Vec<f32>,
}

struct Strip {
    lo: f64,
    hi: f64,
    start: f64,
    ink: f64,
    color: [f64; 3],
    relation_shift: f64,
    intervals: Option<Vec<(f64, f64)>>,
    /// La línea lleva guiones (`false`: trazo continuo).
    dashed: bool,
}

#[derive(Clone, Copy)]
struct Boundary {
    b: f64,
    strip: u32,
    enter: bool,
}

struct Relation {
    coeff: [i8; 3],
    residual: Point,
}

struct StrokeSettings {
    width: f64,
    dash_phase: f64,
    color: [f64; 3],
    dash: Option<DashSummary>,
    cap: LineCap,
}

struct DashSummary {
    period: f64,
    ink: f64,
    single: bool,
    dashes: usize,
    intervals: Option<Vec<(f64, f64)>>,
}

struct LineInfo {
    dir: Point,
    normal: Point,
    center: f64,
    half: f64,
    g: Option<Point>,
    a_pix: Point,
    phase_cycles: f64,
    ink: f64,
    color: [f64; 3],
    intervals: Option<Vec<(f64, f64)>>,
}

struct RawFamily {
    dir: Point,
    normal: Point,
    g: Option<Point>,
    strips: Vec<Strip>,
    closed: bool,
    /// Sus líneas no comparten la frecuencia de guiones: solo vale el muestreo
    /// por centro (`center`), que usa la proporción de guion de cada línea.
    mixed: bool,
}

#[derive(Clone, Copy, Default)]
struct Cursor {
    inv_nx: f64,
    offset: f64,
    index: isize,
    step: isize,
    active: Option<u32>,
    next_x: f64,
}

/// Reconoce una trama en la escena. Devuelve `None` si alguna condición falla.
/// Reconoce la trama y la dibuja; `None` si la escena no es una trama.
pub fn recognize_and_render(scene: &Scene, view: &View) -> Option<Image> {
    if !only_strokes(scene) {
        return None;
    }
    fast::render_recognizing(view, || recognize(scene, view))
}

/// Indica si la raíz solo traza líneas: lo mínimo para intentar reconocer una
/// trama y arrancar ya los hilos.
fn only_strokes(scene: &Scene) -> bool {
    scene.nodes.get(scene.root.index()).is_some_and(|root| {
        !root.ops.is_empty() && root.ops.iter().all(|op| matches!(op, Op::Stroke { .. }))
    })
}

pub fn recognize(scene: &Scene, view: &View) -> Option<Hatch> {
    recognize_ops(scene, &scene.nodes.get(scene.root.index())?.ops, None, view)
}

/// Como `recognize`, sobre un tramo de las operaciones de la raíz que puede ir
/// bajo el recorte `clip` (que quien llama compone después).
pub(super) fn recognize_ops(
    scene: &Scene,
    ops: &[Op],
    clip: Option<ClipId>,
    view: &View,
) -> Option<Hatch> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if ops.is_empty() || root.bbox.is_some() || root.group.is_some() {
        return None;
    }
    let mut raw: Vec<RawFamily> = Vec::with_capacity(MAX_FAMILIES);
    let mut last: Option<usize> = None;
    for op in ops {
        let line = parse_line(scene, view, op, clip)?;
        add_line(&mut raw, line, &mut last)?;
    }
    let mixed = raw.iter().any(|family| family.mixed);
    let mut families = Vec::with_capacity(raw.len());
    for family in raw {
        families.push(finish_family(family)?);
    }
    let center = center::eligible(&families);
    if mixed && !center {
        return None;
    }
    // Sin frecuencia común no hay relación entre las fases que buscar.
    let relation = if mixed {
        None
    } else {
        detect_relation(&families).ok()?
    };
    if let Some(relation) = &relation {
        apply_relation_shifts(&mut families, &relation.coeff);
    }
    let fast = fast_eligible(&families, relation.as_ref(), view);
    Some(Hatch {
        width: view.width,
        height: view.height,
        view: *view,
        subrows: OnceLock::new(),
        families,
        relation,
        fast,
        center,
    })
}

/// Indica si la trama cumple las condiciones del camino rápido de franjas.
fn fast_eligible(families: &[Family], relation: Option<&Relation>, view: &View) -> bool {
    if families.len() != 3 {
        return false;
    }
    let mut horizontals = 0usize;
    let corners = [
        (0.0, 0.0),
        (f64::from(view.width), 0.0),
        (f64::from(view.width), f64::from(view.height)),
        (0.0, f64::from(view.height)),
    ];
    for family in families {
        let nx = family.normal.x;
        let ny = family.normal.y;
        let horizontal = nx.abs() < 1e-12;
        if horizontal {
            horizontals += 1;
            if horizontals > 1 || ny.abs() < 0.5 {
                return false;
            }
        } else if nx.abs() <= ny.abs() + 1e-9 {
            return false;
        }
        let Some(first_strip) = family.strips.first() else {
            return false;
        };
        let color = first_strip.color;
        let mut min_w = f64::INFINITY;
        let mut max_w = f64::NEG_INFINITY;
        for &(x, y) in &corners {
            let w = nx * x + ny * y;
            min_w = min_w.min(w);
            max_w = max_w.max(w);
        }
        if first_strip.lo > min_w + 1e-9
            || family
                .strips
                .last()
                .is_none_or(|strip| strip.hi < max_w - 1e-9)
        {
            return false;
        }
        for pair in family.strips.windows(2) {
            if (pair[1].lo - pair[0].hi).abs() > 1e-6 {
                return false;
            }
        }
        let mut max_step = 0.0f64;
        for strip in &family.strips {
            if strip.intervals.is_some() {
                return false;
            }
            if strip
                .color
                .iter()
                .zip(color)
                .any(|(a, b)| (*a - b).abs() > 1e-12)
            {
                return false;
            }
            let span = nx.abs() + ny.abs();
            if strip.hi - strip.lo <= span + 1e-9 {
                return false;
            }
        }
        for pair in family.strips.windows(2) {
            max_step = max_step.max((pair[1].ink - pair[0].ink).abs());
        }
        if max_step > 0.12 {
            return false;
        }
    }
    if horizontals != 1 {
        return false;
    }
    if let Some(relation) = relation {
        let rx = relation.residual.x.abs();
        let ry = relation.residual.y.abs();
        if !rx.is_finite() || !ry.is_finite() {
            return false;
        }
        let mut max_span_x = 0.0f64;
        for family in families {
            let nx = family.normal.x;
            if nx.abs() < 1e-12 {
                continue;
            }
            let bounds = &family.bounds;
            let mut spacing = 0.0f64;
            for pair in bounds.windows(2) {
                spacing = spacing.max((pair[1].b - pair[0].b).abs() / nx.abs());
            }
            max_span_x = max_span_x.max(spacing);
        }
        let delta_span = rx * max_span_x + ry;
        if !delta_span.is_finite() || delta_span > 4e-3 {
            return false;
        }
    }
    true
}

impl Hatch {
    /// Dibuja la trama sobre un dibujo ya hecho. La trama es afín en el papel
    /// (cada tira compone `fondo·(1 − tinta) + color·tinta`): se dibuja sobre
    /// blanco, y de nuevo con toda la tinta negra, que deja lo que cada píxel
    /// permite ver del papel.
    pub(super) fn render_over(mut self, under: &Image) -> Image {
        let mut image = self.render();
        for family in &mut self.families {
            for strip in &mut family.strips {
                strip.color = [0.0; 3];
            }
        }
        let clear = self.render();
        let pixels = image.rgb.iter_mut().zip(&clear.rgb).zip(&under.rgb);
        for ((out, &clear), &below) in pixels {
            let own = f32::from(*out) - f32::from(clear);
            let value = own + f32::from(below) * f32::from(clear) / 255.0;
            *out = value.round().clamp(0.0, 255.0) as u8;
        }
        image
    }

    /// Dibuja la trama reconocida sobre la vista guardada.
    pub fn render(&self) -> Image {
        if self.center {
            return fast::render_center(self);
        }
        if self.fast {
            return fast::render_fast(self);
        }
        self.render_legacy()
    }

    fn render_legacy(&self) -> Image {
        let width = self.width as usize;
        let height = self.height as usize;
        if width == 0 || height == 0 {
            return Image {
                width: self.width,
                height: self.height,
                rgb: Vec::new(),
            };
        }
        let output = std::sync::Mutex::new(vec![0u8; width * height * 3]);
        let threads = pool::thread_count();
        let chunk = height.div_ceil(threads.saturating_mul(2).max(1)).max(1);
        pool::parallel_chunks(height, chunk, |_worker, rows| {
            let rows_count = rows.end - rows.start;
            let cache_size = ((rows_count * width) / 3).max(256);
            let mut cache = ColorCache::with_capacity(cache_size);
            let mut sums = vec![0.0f32; width * 3];
            let mut row_bytes = vec![0u8; width * 3];
            for row in rows {
                self.render_row(row as u32, &mut sums, &mut cache);
                finish_row(&sums, &mut row_bytes);
                let start = row * width * 3;
                output.lock().unwrap()[start..start + width * 3].copy_from_slice(&row_bytes);
            }
        });
        Image {
            width: self.width,
            height: self.height,
            rgb: output.into_inner().unwrap(),
        }
    }

    fn subrows(&self) -> usize {
        *self
            .subrows
            .get_or_init(|| choose_subrows(&self.families, self.relation.as_ref(), &self.view))
    }

    fn render_row(&self, row: u32, sums: &mut [f32], cache: &mut ColorCache) {
        sums.fill(0.0);
        let subrows = self.subrows();
        let scale = 255.0 / subrows as f32;
        let height = 1.0 / subrows as f64;
        let y0 = f64::from(row);
        for subrow in 0..subrows {
            let y = y0 + (subrow as f64 + 0.5) * height;
            self.render_subrow(y, scale, sums, cache);
        }
    }

    fn render_subrow(&self, y: f64, scale: f32, sums: &mut [f32], cache: &mut ColorCache) {
        let count = self.families.len().min(MAX_FAMILIES);
        let mut cursors = [Cursor::default(); MAX_FAMILIES];
        for family in 0..count {
            cursors[family] = init_cursor(&self.families[family], y);
        }
        let width = self.width as f64;
        let mut x = 0.0f64;
        loop {
            let mut best: Option<usize> = None;
            let mut next = width;
            for (family, cursor) in cursors.iter().enumerate().take(count) {
                let candidate = cursor.next_x;
                if candidate < next {
                    next = candidate;
                    best = Some(family);
                }
            }
            let Some(family) = best else {
                if x < width {
                    let active = active_of(&cursors);
                    self.add_span(x, width, active, y, scale, sums, cache);
                }
                break;
            };
            if next > x {
                let active = active_of(&cursors);
                self.add_span(x, next, active, y, scale, sums, cache);
                x = next;
            }
            advance_cursor(&mut cursors[family], &self.families[family]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn add_span(
        &self,
        x0: f64,
        x1: f64,
        active: [Option<u32>; MAX_FAMILIES],
        y: f64,
        scale: f32,
        sums: &mut [f32],
        cache: &mut ColorCache,
    ) {
        let color = self.span_color(x0, x1, active, y, cache);
        let width = self.width as usize;
        let first = (x0.max(0.0).floor() as usize).min(width);
        if first >= width {
            return;
        }
        let last = ((x1.ceil() as usize).saturating_sub(1)).min(width - 1);
        if first > last {
            return;
        }
        let chunks = sums.as_chunks_mut::<3>().0;
        if first == last {
            let weight = ((x1 - x0) as f32) * scale;
            add_color(&mut chunks[first], weight, color);
            return;
        }
        let first_weight = (((first + 1) as f64 - x0) as f32) * scale;
        add_color(&mut chunks[first], first_weight, color);
        for slot in &mut chunks[first + 1..last] {
            add_color(slot, scale, color);
        }
        let last_weight = ((x1 - last as f64) as f32) * scale;
        add_color(&mut chunks[last], last_weight, color);
    }

    #[inline]
    fn span_color(
        &self,
        x0: f64,
        x1: f64,
        active: [Option<u32>; MAX_FAMILIES],
        y: f64,
        cache: &mut ColorCache,
    ) -> [f32; 3] {
        if let (Some(relation), Some(i0), Some(i1), Some(i2)) =
            (&self.relation, active[0], active[1], active[2])
        {
            let s0 = &self.families[0].strips[i0 as usize];
            let s1 = &self.families[1].strips[i1 as usize];
            let s2 = &self.families[2].strips[i2 as usize];
            let rx = relation.residual.x;
            let ry = relation.residual.y;
            let span = rx * (x1 - x0);
            if span.abs() <= SPAN_AVERAGE_LIMIT {
                let xm = 0.5 * (x0 + x1);
                let raw = rx * xm + ry * y;
                let delta = raw - raw.floor();
                let bin = ((delta * DELTA_BINS as f64) as usize).min(DELTA_BINS - 1) as u16;
                let key = color_key(i0, i1, i2, bin);
                if let Some(color) = cache.get(key) {
                    return color;
                }
                let center = (f64::from(bin) + 0.5) / DELTA_BINS as f64;
                let color = relation_color_coeff(s0, s1, s2, &relation.coeff, center);
                let value = [color[0] as f32, color[1] as f32, color[2] as f32];
                cache.insert(key, value);
                return value;
            }
            let strips = [s0, s1, s2];
            let at_start = rx * x0 + ry * y;
            let mean = covariance_average_coeff(s0, s1, s2, &relation.coeff, at_start, span);
            let color = relation_color_from_covariation(&strips, mean);
            return [color[0] as f32, color[1] as f32, color[2] as f32];
        }
        let key = color_key(
            active[0].unwrap_or(NO_STRIP),
            active[1].unwrap_or(NO_STRIP),
            active[2].unwrap_or(NO_STRIP),
            0,
        );
        if let Some(color) = cache.get(key) {
            return color;
        }
        let color = self.constant_color(active);
        let value = [color[0] as f32, color[1] as f32, color[2] as f32];
        cache.insert(key, value);
        value
    }

    fn constant_color(&self, active: [Option<u32>; MAX_FAMILIES]) -> [f64; 3] {
        let mut color = [1.0, 1.0, 1.0];
        for family in 0..self.families.len().min(MAX_FAMILIES) {
            let Some(index) = active[family] else {
                continue;
            };
            let strip = &self.families[family].strips[index as usize];
            let rest = 1.0 - strip.ink;
            for channel in 0..3 {
                color[channel] = color[channel] * rest + strip.color[channel] * strip.ink;
            }
        }
        color
    }
}

#[inline(always)]
fn add_color(slot: &mut [f32; 3], weight: f32, color: [f32; 3]) {
    slot[0] += weight * color[0];
    slot[1] += weight * color[1];
    slot[2] += weight * color[2];
}

fn inks(strips: &[&Strip; 3]) -> [f64; 3] {
    [strips[0].ink, strips[1].ink, strips[2].ink]
}

#[inline]
fn strip_piece(strip: &Strip, index: usize) -> (f64, f64) {
    match &strip.intervals {
        Some(intervals) => intervals[index],
        None => (strip.start, strip.ink),
    }
}

#[inline]
fn strip_piece_count(strip: &Strip) -> usize {
    match &strip.intervals {
        Some(intervals) => intervals.len(),
        None => 1,
    }
}

#[inline]
fn piece_shift(coeff: i8, start: f64, length: f64) -> f64 {
    if coeff < 0 { start + length } else { -start }
}

#[inline]
fn relation_torus(s0: &Strip, s1: &Strip, s2: &Strip, coeff: &[i8; 3], delta_pos: f64) -> f64 {
    let n0 = strip_piece_count(s0);
    let n1 = strip_piece_count(s1);
    let n2 = strip_piece_count(s2);
    let mut total = 0.0;
    for a in 0..n0 {
        let (start0, len0) = strip_piece(s0, a);
        let shift0 = piece_shift(coeff[0], start0, len0);
        for b in 0..n1 {
            let (start1, len1) = strip_piece(s1, b);
            let shift1 = piece_shift(coeff[1], start1, len1);
            for c in 0..n2 {
                let (start2, len2) = strip_piece(s2, c);
                let shift2 = piece_shift(coeff[2], start2, len2);
                total += torus_intersection(len0, len1, len2, delta_pos + shift0 + shift1 + shift2);
            }
        }
    }
    total
}

fn covariance_average_coeff(
    s0: &Strip,
    s1: &Strip,
    s2: &Strip,
    coeff: &[i8; 3],
    delta_start: f64,
    span: f64,
) -> f64 {
    let n0 = strip_piece_count(s0);
    let n1 = strip_piece_count(s1);
    let n2 = strip_piece_count(s2);
    let mut total = 0.0;
    for a in 0..n0 {
        let (start0, len0) = strip_piece(s0, a);
        let shift0 = piece_shift(coeff[0], start0, len0);
        for b in 0..n1 {
            let (start1, len1) = strip_piece(s1, b);
            let shift1 = piece_shift(coeff[1], start1, len1);
            for c in 0..n2 {
                let (start2, len2) = strip_piece(s2, c);
                let shift2 = piece_shift(coeff[2], start2, len2);
                total += torus_covariation_average(
                    len0,
                    len1,
                    len2,
                    delta_start + shift0 + shift1 + shift2,
                    span,
                );
            }
        }
    }
    total
}

#[inline]
fn relation_color_coeff(
    s0: &Strip,
    s1: &Strip,
    s2: &Strip,
    coeff: &[i8; 3],
    delta_pos: f64,
) -> [f64; 3] {
    let p0 = s0.ink;
    let p1 = s1.ink;
    let p2 = s2.ink;
    let d = relation_torus(s0, s1, s2, coeff, delta_pos) - p0 * p1 * p2;
    let c0 = s0.color;
    let c1 = s1.color;
    let c2 = s2.color;
    let mut out = [0.0; 3];
    for channel in 0..3 {
        let base = c2[channel] * p2
            + c1[channel] * p1 * (1.0 - p2)
            + c0[channel] * p0 * (1.0 - p1) * (1.0 - p2)
            + (1.0 - p0) * (1.0 - p1) * (1.0 - p2);
        out[channel] = base + d * (c0[channel] - 1.0);
    }
    out
}

fn relation_color_from_covariation(strips: &[&Strip; 3], d: f64) -> [f64; 3] {
    let [p0, p1, p2] = inks(strips);
    let c0 = strips[0].color;
    let c1 = strips[1].color;
    let c2 = strips[2].color;
    let mut out = [0.0; 3];
    for channel in 0..3 {
        let base = c2[channel] * p2
            + c1[channel] * p1 * (1.0 - p2)
            + c0[channel] * p0 * (1.0 - p1) * (1.0 - p2)
            + (1.0 - p0) * (1.0 - p1) * (1.0 - p2);
        out[channel] = base + d * (c0[channel] - 1.0);
    }
    out
}

fn finish_row(sums: &[f32], out: &mut [u8]) {
    for (&sum, byte) in sums.iter().zip(out.iter_mut()) {
        let value = (f64::from(sum)).round();
        *byte = if value <= 0.0 {
            0
        } else if value >= 255.0 {
            255
        } else {
            value as u8
        };
    }
}

fn active_of(cursors: &[Cursor; MAX_FAMILIES]) -> [Option<u32>; MAX_FAMILIES] {
    [cursors[0].active, cursors[1].active, cursors[2].active]
}

fn find_active(strips: &[Strip], b: f64) -> Option<u32> {
    let index = strips.partition_point(|strip| strip.lo <= b);
    if index > 0 && b < strips[index - 1].hi {
        Some((index - 1) as u32)
    } else {
        None
    }
}

#[inline]
fn cursor_next_x(cursor: &Cursor, bounds: &[Boundary]) -> f64 {
    if cursor.step == 0 || cursor.index < 0 || cursor.index as usize >= bounds.len() {
        return f64::INFINITY;
    }
    let b = bounds[cursor.index as usize].b;
    let x = b * cursor.inv_nx + cursor.offset;
    if x.is_finite() {
        x.max(0.0)
    } else {
        f64::INFINITY
    }
}

#[inline]
fn init_cursor(family: &Family, y: f64) -> Cursor {
    let nx = family.normal.x;
    let ny = family.normal.y;
    let b0 = ny * y;
    let probe = b0 + nx * 1e-12 * (1.0 + b0.abs());
    let active = find_active(&family.strips, probe);
    let (index, step) = if nx > 0.0 {
        (
            family.bounds.partition_point(|bound| bound.b <= b0) as isize,
            1isize,
        )
    } else if nx < 0.0 {
        (
            family.bounds.partition_point(|bound| bound.b < b0) as isize - 1,
            -1isize,
        )
    } else {
        (0, 0)
    };
    let inv_nx = family.inv_nx;
    let mut cursor = Cursor {
        inv_nx,
        offset: -b0 * inv_nx,
        index,
        step,
        active,
        next_x: f64::INFINITY,
    };
    cursor.next_x = cursor_next_x(&cursor, &family.bounds);
    cursor
}

#[inline]
fn advance_cursor(cursor: &mut Cursor, family: &Family) {
    if cursor.step == 0 {
        cursor.next_x = f64::INFINITY;
        return;
    }
    let bound = family.bounds[cursor.index as usize];
    let enter = bound.enter == (cursor.step > 0);
    cursor.active = if enter { Some(bound.strip) } else { None };
    cursor.index += cursor.step;
    cursor.next_x = cursor_next_x(cursor, &family.bounds);
}

fn apply_relation_shifts(families: &mut [Family], coeff: &[i8; 3]) {
    for family in 0..MAX_FAMILIES {
        for strip in &mut families[family].strips {
            strip.relation_shift = if coeff[family] < 0 {
                strip.ink + strip.start
            } else {
                -strip.start
            };
        }
        families[family].fast_shift = families[family]
            .strips
            .iter()
            .map(|strip| strip.relation_shift as f32)
            .collect();
    }
}

fn choose_subrows(families: &[Family], relation: Option<&Relation>, view: &View) -> usize {
    let mut jumps = [0.0f64; MAX_FAMILIES];
    for (family, jump) in jumps
        .iter_mut()
        .enumerate()
        .take(families.len().min(MAX_FAMILIES))
    {
        *jump = estimate_jump(families, relation, view, family) * 1.3;
    }
    for &subrows in &SUBROWS_CANDIDATES {
        let mut error = 0.0;
        for family in 0..families.len().min(MAX_FAMILIES) {
            let normal = families[family].normal;
            let n = subrows as f64;
            let step = 0.5 / n;
            let slope = if normal.x.abs() < 1e-12 {
                f64::INFINITY
            } else {
                (normal.y / normal.x).abs()
            };
            let factor = if slope.is_infinite() {
                step
            } else {
                (slope / (4.0 * n * n)).min(step)
            };
            error += jumps[family] * factor;
        }
        if error * 255.0 <= SUBROWS_ERROR_TARGET {
            return subrows;
        }
    }
    *SUBROWS_CANDIDATES.last().unwrap()
}

fn representative_strip(family: &Family) -> Option<u32> {
    let mut best = 0usize;
    for (index, strip) in family.strips.iter().enumerate() {
        if strip.ink < family.strips[best].ink {
            best = index;
        }
    }
    if family.strips.is_empty() {
        None
    } else {
        Some(best as u32)
    }
}

fn has_gap_in_view(family: &Family, view: &View) -> bool {
    let normal = family.normal;
    let corners = [
        Point::new(0.0, 0.0),
        Point::new(f64::from(view.width), 0.0),
        Point::new(f64::from(view.width), f64::from(view.height)),
        Point::new(0.0, f64::from(view.height)),
    ];
    let mut min_n = f64::INFINITY;
    let mut max_n = f64::NEG_INFINITY;
    for corner in corners {
        let value = normal.x * corner.x + normal.y * corner.y;
        min_n = min_n.min(value);
        max_n = max_n.max(value);
    }
    let mut covered = min_n;
    for strip in &family.strips {
        if strip.hi < min_n || strip.lo > max_n {
            continue;
        }
        if strip.lo > covered + 1e-7 {
            return true;
        }
        covered = covered.max(strip.hi);
        if covered >= max_n {
            return false;
        }
    }
    covered < max_n - 1e-7
}

fn delta_samples(relation: Option<&Relation>, view: &View) -> Vec<f64> {
    let Some(relation) = relation else {
        return vec![0.0];
    };
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for (x, y) in [
        (0.0, 0.0),
        (f64::from(view.width), 0.0),
        (f64::from(view.width), f64::from(view.height)),
        (0.0, f64::from(view.height)),
    ] {
        let value = relation.residual.x * x + relation.residual.y * y;
        min = min.min(value);
        max = max.max(value);
    }
    let span = max - min;
    if span >= 1.0 {
        return (0..8).map(|index| index as f64 / 8.0).collect();
    }
    let count = if span < 1e-9 {
        1
    } else if span < 0.05 {
        3
    } else {
        5
    };
    let mut samples = Vec::with_capacity(count);
    for index in 0..count {
        let t = if count == 1 {
            0.0
        } else {
            index as f64 / (count - 1) as f64
        };
        samples.push((min + span * t).rem_euclid(1.0));
    }
    samples
}

fn eval_active(
    families: &[Family],
    relation: Option<&Relation>,
    active: [Option<u32>; MAX_FAMILIES],
    delta: f64,
) -> [f64; 3] {
    if relation.is_some()
        && families.len() == MAX_FAMILIES
        && let (Some(i0), Some(i1), Some(i2)) = (active[0], active[1], active[2])
    {
        let relation = relation.expect("relación comprobada");
        let s0 = &families[0].strips[i0 as usize];
        let s1 = &families[1].strips[i1 as usize];
        let s2 = &families[2].strips[i2 as usize];
        return relation_color_coeff(s0, s1, s2, &relation.coeff, delta);
    }
    let mut color = [1.0, 1.0, 1.0];
    for family in 0..families.len().min(MAX_FAMILIES) {
        let Some(index) = active[family] else {
            continue;
        };
        let strip = &families[family].strips[index as usize];
        let rest = 1.0 - strip.ink;
        for channel in 0..3 {
            color[channel] = color[channel] * rest + strip.color[channel] * strip.ink;
        }
    }
    color
}

fn estimate_jump(
    families: &[Family],
    relation: Option<&Relation>,
    view: &View,
    target: usize,
) -> f64 {
    let strips = &families[target].strips;
    if strips.is_empty() {
        return 0.0;
    }
    let mut base = [None; MAX_FAMILIES];
    for family in 0..families.len().min(MAX_FAMILIES) {
        if family != target {
            base[family] = representative_strip(&families[family]);
        }
    }
    let samples = delta_samples(relation, view);
    let mut jump = 0.0f64;
    let mut check = |first: Option<u32>, second: Option<u32>| {
        if first == second {
            return;
        }
        let mut a = base;
        let mut b = base;
        a[target] = first;
        b[target] = second;
        for &delta in &samples {
            let ca = eval_active(families, relation, a, delta);
            let cb = eval_active(families, relation, b, delta);
            for channel in 0..3 {
                jump = jump.max((ca[channel] - cb[channel]).abs());
            }
        }
    };
    for index in 1..strips.len() {
        check(Some((index - 1) as u32), Some(index as u32));
    }
    if has_gap_in_view(&families[target], view) {
        for index in 0..strips.len() {
            check(Some(index as u32), None);
        }
    }
    jump
}

fn line_endpoints(scene: &Scene, path: crate::scene::PathId) -> Option<(Point, Point)> {
    let path_ref = scene.paths.get(path)?;
    let mut segments = path_ref.segments();
    let Segment::Move(a) = segments.next()? else {
        return None;
    };
    let Segment::Line(b) = segments.next()? else {
        return None;
    };
    if segments.next().is_some() || !finite_point(a) || !finite_point(b) {
        return None;
    }
    Some((a, b))
}

fn stroke_settings(
    scene: &Scene,
    view: &View,
    style: crate::scene::StrokeId,
    paint: crate::scene::PaintId,
    state: crate::scene::StateId,
    allowed: Option<ClipId>,
) -> Option<StrokeSettings> {
    let style_ref = scene.strokes.get(style.index())?;
    if !style_ref.width.is_finite() || style_ref.width <= 0.0 {
        return None;
    }
    let state_ref = scene.states.get(state.index())?;
    if state_ref.blend != Blend::Normal
        || state_ref.stroke_alpha != 1.0
        || state_ref.soft_mask.is_some()
        || !clip_chain_covers(scene, state_ref.clip.filter(|&c| Some(c) != allowed), view)
    {
        return None;
    }
    let color = parse_color(scene, paint)?;
    let dash = reduce_dash(&style_ref.dash, style_ref.dash_phase)?;
    Some(StrokeSettings {
        width: style_ref.width,
        dash_phase: style_ref.dash_phase,
        color,
        dash,
        cap: style_ref.cap,
    })
}

fn parse_line(scene: &Scene, view: &View, op: &Op, clip: Option<ClipId>) -> Option<LineInfo> {
    let Op::Stroke {
        path,
        to_node,
        style,
        paint,
        state,
    } = *op
    else {
        return None;
    };
    let (a, b) = line_endpoints(scene, path)?;
    let settings = stroke_settings(scene, view, style, paint, state, clip)?;
    let width = settings.width;
    let dash_phase = settings.dash_phase;
    let color = settings.color;
    let dash = settings.dash;
    let cap = settings.cap;
    let matrix = scene
        .matrices
        .get(to_node.index())?
        .then(view.page_to_pixel);
    let inverse = matrix.invert()?;
    let delta_obj = Point::new(b.x - a.x, b.y - a.y);
    let length_obj = delta_obj.x.hypot(delta_obj.y);
    if !length_obj.is_finite() || length_obj <= 0.0 {
        return None;
    }
    let dir_obj = Point::new(delta_obj.x / length_obj, delta_obj.y / length_obj);
    let a_pix = matrix.apply(a);
    let b_pix = matrix.apply(b);
    if !finite_point(a_pix)
        || !finite_point(b_pix)
        || !segment_covers_view(view, &inverse, a, dir_obj, length_obj)
    {
        return None;
    }
    let normal_obj = Point::new(-dir_obj.y, dir_obj.x);
    let q = transpose_mul(&inverse, normal_obj);
    let q_len = q.x.hypot(q.y);
    if !q_len.is_finite() || q_len <= 0.0 {
        return None;
    }
    let half = (width * 0.5) / q_len;
    if !half.is_finite() || half < 0.0 {
        return None;
    }
    let pixel_vector = matrix.apply_vector(dir_obj);
    let dir = canonical_direction(normalize(pixel_vector)?);
    let normal = Point::new(-dir.y, dir.x);
    let center = normal.x * a_pix.x + normal.y * a_pix.y;
    let (g, phase_cycles, ink, intervals) = match dash {
        None => (None, 0.0, 1.0, None),
        Some(summary) => {
            let period = summary.period;
            let period_px = period * (distance(a_pix, b_pix) / length_obj);
            if !period_px.is_finite() || period_px <= 0.0 || period_px >= MAX_PERIOD_PX {
                return None;
            }
            let mut ink = summary.ink;
            if cap != LineCap::Butt {
                let width_px = 2.0 * half;
                let extra = match cap {
                    LineCap::Square => summary.dashes as f64 * width_px / period_px,
                    LineCap::Round => {
                        summary.dashes as f64 * std::f64::consts::FRAC_PI_4 * width_px / period_px
                    }
                    LineCap::Butt => 0.0,
                };
                ink = (ink + extra).min(1.0);
            }
            let raw = transpose_mul(&inverse, dir_obj);
            let g = Point::new(raw.x / period, raw.y / period);
            if !finite_point(g) {
                return None;
            }
            if summary.single {
                (Some(g), dash_phase / period, ink, None)
            } else {
                (Some(g), dash_phase / period, ink, summary.intervals)
            }
        }
    };
    Some(LineInfo {
        dir,
        normal,
        center,
        half,
        g,
        a_pix,
        phase_cycles,
        ink,
        color,
        intervals,
    })
}

fn family_index(
    families: &mut Vec<RawFamily>,
    dir: Point,
    normal: Point,
    last: &mut Option<usize>,
) -> Option<usize> {
    let mut found = None;
    for (index, family) in families.iter().enumerate() {
        let cross = family.dir.x * dir.y - family.dir.y * dir.x;
        if cross.abs() <= ANGLE_TOLERANCE {
            found = Some(index);
            break;
        }
    }
    let index = match found {
        Some(index) => {
            if families[index].closed {
                return None;
            }
            index
        }
        None => {
            if families.len() >= MAX_FAMILIES {
                return None;
            }
            families.push(RawFamily {
                dir,
                normal,
                g: None,
                strips: Vec::new(),
                closed: false,
                mixed: false,
            });
            families.len() - 1
        }
    };
    if *last != Some(index)
        && let Some(previous) = *last
    {
        families[previous].closed = true;
    }
    *last = Some(index);
    Some(index)
}

type StripIntervals = Option<Vec<(f64, f64)>>;

fn strip_start(family: &mut RawFamily, line: &LineInfo) -> Option<(f64, StripIntervals)> {
    let Some(original) = line.g else {
        return Some((0.0, None));
    };
    let canonical = match family.g {
        None => {
            family.g = Some(original);
            original
        }
        Some(existing) => {
            let dot = original.x * existing.x + original.y * existing.y;
            let signed = if dot >= 0.0 {
                original
            } else {
                Point::new(-original.x, -original.y)
            };
            let diff = Point::new(signed.x - existing.x, signed.y - existing.y);
            family.mixed |=
                diff.x.hypot(diff.y) > FREQUENCY_TOLERANCE * existing.x.hypot(existing.y);
            existing
        }
    };
    let c0 = line.phase_cycles - (line.a_pix.x * original.x + line.a_pix.y * original.y);
    let sign = if original.x * canonical.x + original.y * canonical.y >= 0.0 {
        1.0
    } else {
        -1.0
    };
    if let Some(pattern) = &line.intervals {
        let mut intervals = Vec::with_capacity(pattern.len());
        for &(offset, length) in pattern {
            let start = if sign > 0.0 {
                (-c0 + offset).rem_euclid(1.0)
            } else {
                (c0 - offset - length).rem_euclid(1.0)
            };
            intervals.push((start, length));
        }
        return Some((intervals[0].0, Some(intervals)));
    }
    let start = if sign > 0.0 {
        (-c0).rem_euclid(1.0)
    } else {
        (c0 - line.ink).rem_euclid(1.0)
    };
    Some((start, None))
}

fn add_line(families: &mut Vec<RawFamily>, line: LineInfo, last: &mut Option<usize>) -> Option<()> {
    let index = family_index(families, line.dir, line.normal, last)?;
    let family = &mut families[index];
    let (start, intervals) = strip_start(family, &line)?;
    // Con frecuencias distintas solo sirve el muestreo por centro, que no
    // admite franjas de menos de un píxel: se sabe aquí, sin leer el resto.
    if family.mixed && 2.0 * line.half < center::MIN_STRIP_WIDTH - GAP_TOLERANCE {
        return None;
    }
    family.strips.push(Strip {
        lo: line.center - line.half,
        hi: line.center + line.half,
        start,
        ink: line.ink,
        color: line.color,
        relation_shift: 0.0,
        intervals,
        dashed: line.g.is_some(),
    });
    Some(())
}

fn finish_family(raw: RawFamily) -> Option<Family> {
    let mut strips = raw.strips;
    strips.sort_by(|a, b| a.lo.total_cmp(&b.lo));
    for index in 1..strips.len() {
        let previous_hi = strips[index - 1].hi;
        let current_lo = strips[index].lo;
        let overlap = previous_hi - current_lo;
        if overlap > GAP_TOLERANCE {
            return None;
        }
        if overlap >= -GAP_TOLERANCE {
            let middle = 0.5 * (previous_hi + current_lo);
            strips[index - 1].hi = middle;
            strips[index].lo = middle;
        }
    }
    if strips.len() > u32::MAX as usize / 2 {
        return None;
    }
    let mut bounds = Vec::with_capacity(strips.len() * 2);
    for (index, strip) in strips.iter().enumerate() {
        bounds.push(Boundary {
            b: strip.lo,
            strip: index as u32,
            enter: true,
        });
        bounds.push(Boundary {
            b: strip.hi,
            strip: index as u32,
            enter: false,
        });
    }
    let nx = raw.normal.x;
    let inv_nx = if nx != 0.0 { 1.0 / nx } else { 0.0 };
    let fast_ink = strips.iter().map(|strip| strip.ink as f32).collect();
    let fast_shift = strips
        .iter()
        .map(|strip| strip.relation_shift as f32)
        .collect();
    Some(Family {
        normal: raw.normal,
        inv_nx,
        g: raw.g,
        strips,
        bounds,
        fast_ink,
        fast_shift,
    })
}

fn detect_relation(families: &[Family]) -> Result<Option<Relation>, ()> {
    for first in 0..families.len() {
        for second in first + 1..families.len() {
            let (Some(f), Some(s)) = (families[first].g, families[second].g) else {
                continue;
            };
            for a in -3..=3 {
                for b in -3..=3 {
                    if a == 0 && b == 0 {
                        continue;
                    }
                    let r = Point::new(
                        f64::from(a) * f.x + f64::from(b) * s.x,
                        f64::from(a) * f.y + f64::from(b) * s.y,
                    );
                    if r.x.hypot(r.y) < RELATION_LIMIT {
                        return Err(());
                    }
                }
            }
        }
    }
    if families.len() != MAX_FAMILIES {
        return Ok(None);
    }
    let (Some(g0), Some(g1), Some(g2)) = (families[0].g, families[1].g, families[2].g) else {
        return Ok(None);
    };
    let mut found: Option<[i8; 3]> = None;
    for a in -3..=3 {
        for b in -3..=3 {
            for c in -3..=3 {
                if a == 0 && b == 0 && c == 0 {
                    continue;
                }
                if gcd3(a, b, c) != 1 {
                    continue;
                }
                let first = if a != 0 {
                    a
                } else if b != 0 {
                    b
                } else {
                    c
                };
                if first < 0 {
                    continue;
                }
                let r = Point::new(
                    f64::from(a) * g0.x + f64::from(b) * g1.x + f64::from(c) * g2.x,
                    f64::from(a) * g0.y + f64::from(b) * g1.y + f64::from(c) * g2.y,
                );
                if r.x.hypot(r.y) >= RELATION_LIMIT {
                    continue;
                }
                if found.is_some() {
                    return Err(());
                }
                found = Some([a as i8, b as i8, c as i8]);
            }
        }
    }
    let Some(coeff) = found else {
        return Ok(None);
    };
    if coeff.iter().any(|value| value.abs() != 1) {
        return Err(());
    }
    let residual = Point::new(
        f64::from(coeff[0]) * g0.x + f64::from(coeff[1]) * g1.x + f64::from(coeff[2]) * g2.x,
        f64::from(coeff[0]) * g0.y + f64::from(coeff[1]) * g1.y + f64::from(coeff[2]) * g2.y,
    );
    Ok(Some(Relation { coeff, residual }))
}

fn gcd3(a: i32, b: i32, c: i32) -> i32 {
    fn gcd(mut x: i32, mut y: i32) -> i32 {
        x = x.abs();
        y = y.abs();
        while y != 0 {
            let rest = x % y;
            x = y;
            y = rest;
        }
        x
    }
    gcd(gcd(a, b), c)
}

fn parse_color(scene: &Scene, paint: crate::scene::PaintId) -> Option<[f64; 3]> {
    let Paint::Rgb(rgb) = *scene.paints.get(paint.index())? else {
        return None;
    };
    let mut color = [0.0; 3];
    for channel in 0..3 {
        let value = f64::from(rgb[channel]);
        if !value.is_finite() {
            return None;
        }
        color[channel] = value.clamp(0.0, 1.0);
    }
    Some(color)
}

fn reduce_dash(raw: &[f64], phase: f64) -> Option<Option<DashSummary>> {
    if raw.is_empty() {
        return Some(None);
    }
    if raw.iter().any(|&value| value < 0.0 || !value.is_finite())
        || raw.iter().all(|&value| value == 0.0)
        || !phase.is_finite()
    {
        return None;
    }
    let count = raw.len();
    let length = if count.is_multiple_of(2) {
        count
    } else {
        count * 2
    };
    let value_at = |index: usize| raw[index % count];
    let mut period_length = length;
    for divisor in 1..=length {
        if length % divisor != 0 {
            continue;
        }
        if divisor != 1 && !divisor.is_multiple_of(2) {
            continue;
        }
        if (divisor..length).all(|index| value_at(index) == value_at(index % divisor)) {
            period_length = divisor;
            break;
        }
    }
    match period_length {
        1 => {
            if raw[0] <= 0.0 {
                return None;
            }
            Some(Some(DashSummary {
                period: 2.0 * raw[0],
                ink: 0.5,
                single: true,
                dashes: 1,
                intervals: None,
            }))
        }
        2 => {
            let on = raw[0];
            let off = raw[1];
            if on <= 0.0 || off <= 0.0 {
                return None;
            }
            let period = on + off;
            if !period.is_finite() {
                return None;
            }
            Some(Some(DashSummary {
                period,
                ink: on / period,
                single: true,
                dashes: 1,
                intervals: None,
            }))
        }
        _ => {
            if !period_length.is_multiple_of(2) {
                return None;
            }
            let mut period = 0.0f64;
            let mut on_total = 0.0f64;
            for index in 0..period_length {
                let value = value_at(index);
                if value <= 0.0 {
                    return None;
                }
                period += value;
                if index.is_multiple_of(2) {
                    on_total += value;
                }
            }
            if !period.is_finite() {
                return None;
            }
            let mut intervals = Vec::with_capacity(period_length / 2);
            let mut cursor = 0.0f64;
            for index in (0..period_length).step_by(2) {
                let on = value_at(index);
                let off = value_at(index + 1);
                intervals.push((cursor / period, on / period));
                cursor += on + off;
            }
            Some(Some(DashSummary {
                period,
                ink: on_total / period,
                single: false,
                dashes: period_length / 2,
                intervals: Some(intervals),
            }))
        }
    }
}

fn segment_covers_view(
    view: &View,
    inverse: &Matrix,
    a_obj: Point,
    dir_obj: Point,
    length_obj: f64,
) -> bool {
    let corners = [
        Point::new(0.0, 0.0),
        Point::new(f64::from(view.width), 0.0),
        Point::new(f64::from(view.width), f64::from(view.height)),
        Point::new(0.0, f64::from(view.height)),
    ];
    let mut min_u = f64::INFINITY;
    let mut max_u = f64::NEG_INFINITY;
    for corner in corners {
        let object = inverse.apply(corner);
        let u = (object.x - a_obj.x) * dir_obj.x + (object.y - a_obj.y) * dir_obj.y;
        min_u = min_u.min(u);
        max_u = max_u.max(u);
    }
    min_u.is_finite() && max_u.is_finite() && min_u > 0.0 && max_u < length_obj
}

pub(super) fn clip_chain_covers(scene: &Scene, clip: Option<ClipId>, view: &View) -> bool {
    let mut current = clip;
    let mut steps = scene.clips.len() + 1;
    while let Some(id) = current {
        if steps == 0 {
            return false;
        }
        steps -= 1;
        let Some(item) = scene.clips.get(id.index()) else {
            return false;
        };
        let Some(rect) = rectangle_bounds(scene, item.path) else {
            return false;
        };
        let Some(inverse) = item.to_node.then(view.page_to_pixel).invert() else {
            return false;
        };
        for (x, y) in [
            (0.0, 0.0),
            (f64::from(view.width), 0.0),
            (f64::from(view.width), f64::from(view.height)),
            (0.0, f64::from(view.height)),
        ] {
            let point = inverse.apply(Point::new(x, y));
            if !inside_rect(point.x, point.y, rect) {
                return false;
            }
        }
        current = item.parent;
    }
    true
}

fn rectangle_bounds(scene: &Scene, path: crate::scene::PathId) -> Option<[f64; 4]> {
    let data = scene.paths.get(path)?;
    let mut segments = data.segments();
    let Segment::Move(p0) = segments.next()? else {
        return None;
    };
    let mut points = [p0; 4];
    for slot in points.iter_mut().skip(1) {
        let Segment::Line(point) = segments.next()? else {
            return None;
        };
        *slot = point;
    }
    match segments.next() {
        Some(Segment::Close) => {}
        Some(_) => return None,
        None => {}
    }
    if segments.next().is_some() || !points.iter().all(|&p| finite_point(p)) {
        return None;
    }
    let min_x = points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let max_x = points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let min_y = points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
    let max_y = points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
    if !(max_x > min_x && max_y > min_y) {
        return None;
    }
    let scale = 1.0 + max_x.abs().max(max_y.abs());
    let eps = 1e-9 * scale;
    let mut matched = [false; 4];
    for point in points {
        let x_ok = (point.x - min_x).abs() <= eps || (point.x - max_x).abs() <= eps;
        let y_ok = (point.y - min_y).abs() <= eps || (point.y - max_y).abs() <= eps;
        if !x_ok || !y_ok {
            return None;
        }
        let x_bit = usize::from((point.x - min_x).abs() > eps);
        let y_bit = usize::from((point.y - min_y).abs() > eps);
        let corner = x_bit * 2 + y_bit;
        if matched[corner] {
            return None;
        }
        matched[corner] = true;
    }
    Some([min_x, min_y, max_x, max_y])
}

fn inside_rect(x: f64, y: f64, rect: [f64; 4]) -> bool {
    let eps = 1e-9 * (1.0 + rect[0].abs().max(rect[2].abs()));
    x >= rect[0] - eps && x <= rect[2] + eps && y >= rect[1] - eps && y <= rect[3] + eps
}

fn transpose_mul(matrix: &Matrix, vector: Point) -> Point {
    Point::new(
        matrix.a * vector.x + matrix.b * vector.y,
        matrix.c * vector.x + matrix.d * vector.y,
    )
}

fn normalize(vector: Point) -> Option<Point> {
    let len = vector.x.hypot(vector.y);
    if !len.is_finite() || len <= 0.0 {
        return None;
    }
    Some(Point::new(vector.x / len, vector.y / len))
}

fn canonical_direction(direction: Point) -> Point {
    if direction.y < 0.0 || (direction.y == 0.0 && direction.x < 0.0) {
        Point::new(-direction.x, -direction.y)
    } else {
        direction
    }
}

fn finite_point(point: Point) -> bool {
    point.x.is_finite() && point.y.is_finite()
}

fn distance(a: Point, b: Point) -> f64 {
    (b.x - a.x).hypot(b.y - a.y)
}
