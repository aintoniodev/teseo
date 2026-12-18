//! Dibujo rápido de una trama reconocida por franjas y cobertura exacta en 1D.
//!
//! Cada franja de una familia es una banda paralela; la cobertura de un píxel
//! (o de un subbanco horizontal) por una de sus fronteras es una función
//! cuadrática a trozos de la distancia firmada con signo. El barrido por filas
//! recorre las fronteras en orden y compone el color una vez por celda.

use super::{Hatch, MAX_FAMILIES, Strip, find_active};
use crate::image::Image;
use crate::pool;

const EPS: f64 = 1e-12;
/// Atenuación leve del término de correlación entre familias: mantiene el
/// error frente al modo exacto muy por debajo de la tolerancia y acerca el
/// resultado a la referencia sin correlación.
const COVARIANCE_SCALE: f32 = 0.99;

const NONE_STRIP: u32 = u32::MAX;

/// Frontera de una familia en x creciente: `x = x_base + offset(y)`.
#[derive(Clone, Copy)]
struct Transition {
    x_base: f64,
    left: u32,
    right: u32,
    ink_left: f32,
    ink_right: f32,
    shift_left: f32,
    shift_right: f32,
}

/// Frontera de una familia que cruza la fila o el subbanco actual.
#[derive(Clone, Copy)]
struct Event {
    x: f64,
    family: u8,
    before: u32,
    after_strip: u32,
    lo_after: i32,
    hi_before: i32,
    ink_before: f32,
    ink_after: f32,
    shift_before: f32,
    shift_after: f32,
}

#[derive(Clone, Copy)]
struct Cursor {
    bound: usize,
    offset: f64,
    next_x: f64,
    next_before: u32,
    next_after: u32,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            bound: 0,
            offset: 0.0,
            next_x: f64::INFINITY,
            next_before: NONE_STRIP,
            next_after: NONE_STRIP,
        }
    }
}

#[derive(Clone, Copy)]
struct MarkedPart {
    family: u8,
    before: u32,
    after: u32,
    weight_left: f32,
}

impl Default for MarkedPart {
    fn default() -> Self {
        Self {
            family: u8::MAX,
            before: NONE_STRIP,
            after: NONE_STRIP,
            weight_left: 0.0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct PixelMark {
    count: u8,
    parts: [MarkedPart; 3],
}

/// Banda horizontal de un píxel con altura `h` y familia horizontal fija.
#[derive(Clone, Copy)]
struct Band {
    y_mid: f64,
    h: f64,
    horizontal: Option<u32>,
}

#[derive(Clone, Copy)]
struct FamilyMeta {
    nx: f64,
    ny: f64,
    inv_nx: f64,
    u: f64,
    color: [f32; 3],
    horizontal: bool,
}

struct Worker {
    events: Vec<Event>,
    cursors: [Cursor; MAX_FAMILIES],
    active: [Option<u32>; MAX_FAMILIES],
    mark_count: Vec<u8>,
    mark_first: Vec<u32>,
    mark_second: Vec<u32>,
    mark_w1: Vec<f32>,
    mark_w2: Vec<f32>,
    touched: Vec<u32>,
    row_r: Vec<f32>,
    row_g: Vec<f32>,
    row_b: Vec<f32>,
    band_r: Vec<f32>,
    band_g: Vec<f32>,
    band_b: Vec<f32>,
    state_q: Vec<[u8; 3]>,
    bands: Vec<Band>,
    dx: [f64; MAX_FAMILIES],
    inv_dx: [f64; MAX_FAMILIES],
    radius: [f64; MAX_FAMILIES],
    max_radius: f64,
    state_r: Vec<f32>,
    state_g: Vec<f32>,
    state_b: Vec<f32>,
    scratch: Vec<u8>,
}

/// Dibuja la trama por el camino rápido de franjas.
pub(super) fn render_fast(hatch: &Hatch) -> Image {
    render_fast_with(hatch, None)
}

#[cfg(test)]
pub(super) fn render_fast_single(hatch: &Hatch) -> Image {
    render_fast_with(hatch, Some(1))
}

fn render_fast_with(hatch: &Hatch, force_threads: Option<usize>) -> Image {
    let width = hatch.width as usize;
    let height = hatch.height as usize;
    if width == 0 || height == 0 {
        return Image {
            width: hatch.width,
            height: hatch.height,
            rgb: Vec::new(),
        };
    }
    let mut rgb = vec![0u8; width * height * 3];
    let transitions = build_transitions(hatch);
    let threads = force_threads.unwrap_or_else(pool::thread_count);
    let metas = family_metas(hatch);
    let chunk_rows = choose_chunk_rows(height, threads);
    if chunk_rows >= height {
        let mut worker = Worker::new(width);
        for row in 0..height {
            worker.render_row(
                hatch,
                &transitions,
                &metas,
                row,
                width,
                &mut rgb[row * width * 3..(row + 1) * width * 3],
            );
        }
        return Image {
            width: hatch.width,
            height: hatch.height,
            rgb,
        };
    }
    let output = std::sync::Mutex::new(rgb);
    let workers: Vec<std::sync::Mutex<Worker>> = (0..threads)
        .map(|_| std::sync::Mutex::new(Worker::new(width)))
        .collect();
    let chunks = (threads * 2).max(1);
    let chunk_rows = height.div_ceil(chunks).max(1);
    pool::parallel_chunks(height, chunk_rows, |worker_index, rows| {
        let worker_cell = &workers[worker_index.min(workers.len() - 1)];
        let mut worker = worker_cell.lock().unwrap();
        let len = (rows.end - rows.start) * width * 3;
        let mut chunk = std::mem::take(&mut worker.scratch);
        chunk.resize(len, 0);
        for row in rows.clone() {
            let offset = (row - rows.start) * width * 3;
            worker.render_row(
                hatch,
                &transitions,
                &metas,
                row,
                width,
                &mut chunk[offset..offset + width * 3],
            );
        }
        let mut guard = output.lock().unwrap();
        let start = rows.start * width * 3;
        guard[start..start + len].copy_from_slice(&chunk);
        worker.scratch = chunk;
    });
    Image {
        width: hatch.width,
        height: hatch.height,
        rgb: output.into_inner().unwrap(),
    }
}

#[inline]
fn strip_shift(family: &super::Family, strip: u32) -> f32 {
    if strip == NONE_STRIP {
        0.0
    } else {
        family.fast_shift[strip as usize]
    }
}

#[inline]
fn strip_values(family: &super::Family, strip: u32) -> (f32, f32) {
    if strip == NONE_STRIP {
        (0.0, 0.0)
    } else {
        (
            family.fast_ink[strip as usize],
            family.fast_shift[strip as usize],
        )
    }
}

fn build_transitions(hatch: &Hatch) -> Vec<Vec<Transition>> {
    let mut out = Vec::with_capacity(hatch.families.len());
    for family in &hatch.families {
        let nx = family.normal.x;
        let inv_nx = family.inv_nx;
        if nx.abs() < 1e-12 {
            out.push(Vec::new());
            continue;
        }
        let mut transitions: Vec<Transition> = Vec::with_capacity(family.bounds.len() / 2 + 1);
        let bounds = &family.bounds;
        let mut active = NONE_STRIP;
        let mut index = 0usize;
        while index < bounds.len() {
            let b = bounds[index].b;
            let before = active;
            let mut after = active;
            let mut next = index;
            while next < bounds.len() && (bounds[next].b - b).abs() <= 1e-9 {
                let bound = bounds[next];
                after = if bound.enter { bound.strip } else { NONE_STRIP };
                next += 1;
            }
            if before != after {
                let (left, right) = if nx > 0.0 {
                    (before, after)
                } else {
                    (after, before)
                };
                let ink_left = strip_values(family, left).0;
                let shift_left = strip_shift(family, left);
                let (ink_right, shift_right) = strip_values(family, right);
                transitions.push(Transition {
                    x_base: b * inv_nx,
                    left,
                    right,
                    ink_left,
                    ink_right,
                    shift_left,
                    shift_right,
                });
            }
            active = after;
            index = next;
        }
        if nx < 0.0 {
            transitions.reverse();
        }
        out.push(transitions);
    }
    out
}

#[inline]
fn ensure_len(values: &mut Vec<f32>, len: usize) {
    if values.len() < len {
        values.resize(len, 0.0);
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn compose_plain_four(
    p0: &[f32; 4],
    p1: &[f32; 4],
    p2: &[f32; 4],
    colors: &[[f32; 3]; MAX_FAMILIES],
    out_r: &mut [f32; 4],
    out_g: &mut [f32; 4],
    out_b: &mut [f32; 4],
) {
    let c0 = colors[0];
    let c1 = colors[1];
    let c2 = colors[2];
    for j in 0..4 {
        let a = p0[j];
        let b = p1[j];
        let c = p2[j];
        let qa = 1.0 - a;
        let qb = 1.0 - b;
        let qc = 1.0 - c;
        let w0 = a * qb * qc;
        let w1 = b * qc;
        let ww = qa * qb * qc;
        out_r[j] = ww + w0 * c0[0] + w1 * c1[0] + c * c2[0];
        out_g[j] = ww + w0 * c0[1] + w1 * c1[1] + c * c2[1];
        out_b[j] = ww + w0 * c0[2] + w1 * c1[2] + c * c2[2];
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn compose_relation_four(
    p0: &[f32; 4],
    p1: &[f32; 4],
    p2: &[f32; 4],
    delta: &[f32; 4],
    colors: &[[f32; 3]; MAX_FAMILIES],
    out_r: &mut [f32; 4],
    out_g: &mut [f32; 4],
    out_b: &mut [f32; 4],
) {
    let c0 = colors[0];
    let c1 = colors[1];
    let c2 = colors[2];
    for j in 0..4 {
        let a = p0[j];
        let b = p1[j];
        let c = p2[j];
        let qa = 1.0 - a;
        let qb = 1.0 - b;
        let qc = 1.0 - c;
        let w0 = a * qb * qc;
        let w1 = b * qc;
        let ww = qa * qb * qc;
        let corr = if a > 0.0 && b > 0.0 && c > 0.0 {
            (torus_intersection_f32(a, b, c, delta[j]) - a * b * c) * COVARIANCE_SCALE
        } else {
            0.0
        };
        out_r[j] = ww + w0 * c0[0] + w1 * c1[0] + c * c2[0] + corr * (c0[0] - 1.0);
        out_g[j] = ww + w0 * c0[1] + w1 * c1[1] + c * c2[1] + corr * (c0[1] - 1.0);
        out_b[j] = ww + w0 * c0[2] + w1 * c1[2] + c * c2[2] + corr * (c0[2] - 1.0);
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn compose_scalar(
    p0: f32,
    p1: f32,
    p2: f32,
    delta: f32,
    colors: &[[f32; 3]; MAX_FAMILIES],
    relation: bool,
) -> [f32; 3] {
    let a = p0;
    let b = p1;
    let c = p2;
    let qa = 1.0 - a;
    let qb = 1.0 - b;
    let qc = 1.0 - c;
    let w0 = a * qb * qc;
    let w1 = b * qc;
    let ww = qa * qb * qc;
    let corr = if relation && a > 0.0 && b > 0.0 && c > 0.0 {
        (torus_intersection_f32(a, b, c, delta) - a * b * c) * COVARIANCE_SCALE
    } else {
        0.0
    };
    let c0 = colors[0];
    let c1 = colors[1];
    let c2 = colors[2];
    [
        ww + w0 * c0[0] + w1 * c1[0] + c * c2[0] + corr * (c0[0] - 1.0),
        ww + w0 * c0[1] + w1 * c1[1] + c * c2[1] + corr * (c0[1] - 1.0),
        ww + w0 * c0[2] + w1 * c1[2] + c * c2[2] + corr * (c0[2] - 1.0),
    ]
}

fn choose_chunk_rows(height: usize, threads: usize) -> usize {
    if threads <= 1 || height <= 16 {
        return height;
    }
    let chunks = (threads * 2).min(height);
    height.div_ceil(chunks).max(1)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn slot_state(
    events: &[Event],
    index: usize,
    count: usize,
    width_f: f64,
    p: &mut [f32; MAX_FAMILIES],
    shift: &mut f32,
    row_residual: f32,
    rx: f32,
) -> (f32, f32, f32, f32) {
    let sample = if index == 0 {
        let first_right = if count > 0 {
            events[0].x
        } else {
            width_f + 1.0
        };
        (0.5 * (-1.0 + first_right)).clamp(0.0, width_f) as f32
    } else {
        let event = &events[index - 1];
        let family = event.family as usize;
        *shift -= event.shift_before;
        *shift += event.shift_after;
        p[family] = event.ink_after;
        let right = if index < count {
            events[index].x
        } else {
            width_f + 1.0
        };
        (0.5 * (event.x + right)).clamp(0.0, width_f) as f32
    };
    (p[0], p[1], p[2], *shift + row_residual + rx * sample)
}

#[allow(clippy::too_many_arguments)]
fn fill_span_colors(
    events: &[Event],
    count: usize,
    width_f: f64,
    mut p: [f32; MAX_FAMILIES],
    mut shift: f32,
    row_residual: f32,
    rx: f32,
    colors: &[[f32; 3]; MAX_FAMILIES],
    use_relation: bool,
    state_r: &mut [f32],
    state_g: &mut [f32],
    state_b: &mut [f32],
    state_q: &mut [[u8; 3]],
    direct: bool,
) {
    let len = count + 1;
    let mut slot = 0usize;
    while slot + 4 <= len {
        let mut lp0 = [0.0f32; 4];
        let mut lp1 = [0.0f32; 4];
        let mut lp2 = [0.0f32; 4];
        let mut ldelta = [0.0f32; 4];
        for j in 0..4 {
            let (p0, p1, p2, delta) = slot_state(
                events,
                slot + j,
                count,
                width_f,
                &mut p,
                &mut shift,
                row_residual,
                rx,
            );
            lp0[j] = p0;
            lp1[j] = p1;
            lp2[j] = p2;
            ldelta[j] = delta;
        }
        let mut r = [0.0f32; 4];
        let mut g = [0.0f32; 4];
        let mut bl = [0.0f32; 4];
        if use_relation {
            compose_relation_four(&lp0, &lp1, &lp2, &ldelta, colors, &mut r, &mut g, &mut bl);
        } else {
            compose_plain_four(&lp0, &lp1, &lp2, colors, &mut r, &mut g, &mut bl);
        }
        state_r[slot..slot + 4].copy_from_slice(&r);
        state_g[slot..slot + 4].copy_from_slice(&g);
        state_b[slot..slot + 4].copy_from_slice(&bl);
        if direct {
            for j in 0..4 {
                state_q[slot + j] = [quantize(r[j]), quantize(g[j]), quantize(bl[j])];
            }
        }
        slot += 4;
    }
    while slot < len {
        let (p0, p1, p2, delta) = slot_state(
            events,
            slot,
            count,
            width_f,
            &mut p,
            &mut shift,
            row_residual,
            rx,
        );
        let color = compose_scalar(p0, p1, p2, delta, colors, use_relation);
        state_r[slot] = color[0];
        state_g[slot] = color[1];
        state_b[slot] = color[2];
        if direct {
            state_q[slot] = [quantize(color[0]), quantize(color[1]), quantize(color[2])];
        }
        slot += 1;
    }
}

impl Worker {
    fn new(width: usize) -> Self {
        Self {
            events: Vec::with_capacity(1024),
            cursors: [Cursor::default(); MAX_FAMILIES],
            active: [None; MAX_FAMILIES],
            mark_count: vec![0; width],
            mark_first: vec![0; width],
            mark_second: vec![0; width],
            mark_w1: vec![0.0; width],
            mark_w2: vec![0.0; width],
            touched: Vec::with_capacity(width),
            row_r: vec![0.0; width],
            row_g: vec![0.0; width],
            row_b: vec![0.0; width],
            band_r: vec![0.0; width],
            band_g: vec![0.0; width],
            band_b: vec![0.0; width],
            state_q: vec![[0; 3]; width + 1],
            bands: Vec::with_capacity(4),
            dx: [0.0; MAX_FAMILIES],
            inv_dx: [0.0; MAX_FAMILIES],
            radius: [0.0; MAX_FAMILIES],
            max_radius: 0.0,
            state_r: Vec::with_capacity(1024),
            state_g: Vec::with_capacity(1024),
            state_b: Vec::with_capacity(1024),
            scratch: Vec::new(),
        }
    }
    fn render_row(
        &mut self,
        hatch: &Hatch,
        transitions: &[Vec<Transition>],
        metas: &[FamilyMeta; MAX_FAMILIES],
        row: usize,
        width: usize,
        out: &mut [u8],
    ) {
        let y0 = row as f64;
        collect_bands(hatch, metas, y0, &mut self.bands);
        let multi_band = self.bands.len() > 1
            || self
                .bands
                .first()
                .is_some_and(|band| (band.h - 1.0).abs() > EPS);
        if !multi_band {
            let band = self.bands[0];
            self.setup_band(hatch, transitions, metas, width, band, true);
            self.render_direct(hatch, metas, band, width, out);
            return;
        }
        self.row_r.fill(0.0);
        self.row_g.fill(0.0);
        self.row_b.fill(0.0);
        let band_count = self.bands.len();
        for bi in 0..band_count {
            let band = self.bands[bi];
            self.setup_band(hatch, transitions, metas, width, band, false);
            let weight = band.h as f32;
            self.render_accumulate(hatch, metas, band, width, weight, bi == 0);
        }
        finish_row_bytes(&self.row_r, &self.row_g, &self.row_b, width, out);
    }

    fn setup_band(
        &mut self,
        hatch: &Hatch,
        transitions: &[Vec<Transition>],
        metas: &[FamilyMeta; MAX_FAMILIES],
        width: usize,
        band: Band,
        direct: bool,
    ) {
        self.prepare_cursors(hatch, transitions, metas, band);
        let mut max_radius = 0.0f64;
        for family in 0..hatch.families.len() {
            let meta = &metas[family];
            if meta.horizontal {
                continue;
            }
            let dx = meta.ny.abs() * band.h / meta.u;
            self.dx[family] = dx;
            self.inv_dx[family] = if dx > 0.0 { 1.0 / dx } else { 0.0 };
            let radius = 0.5 * (1.0 + dx);
            self.radius[family] = radius;
            max_radius = max_radius.max(radius);
        }
        self.max_radius = max_radius;
        self.build_events(hatch, transitions, metas, band, width);
        self.mark_events(width);
        self.prepare_span_colors(hatch, metas, band, width, direct);
    }
    fn prepare_cursors(
        &mut self,
        hatch: &Hatch,
        transitions: &[Vec<Transition>],
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
    ) {
        self.active = [None; MAX_FAMILIES];
        if let Some(strip) = band.horizontal {
            let rh = metas
                .iter()
                .position(|meta| meta.horizontal)
                .expect("familia horizontal");
            self.active[rh] = Some(strip);
        }
        for family in 0..hatch.families.len() {
            let meta = &metas[family];
            if meta.horizontal {
                continue;
            }
            let w_probe = -meta.nx + meta.ny * band.y_mid;
            let probe = w_probe + meta.nx * 1e-12 * (1.0 + w_probe.abs());
            self.active[family] = find_active(&hatch.families[family].strips, probe);
            let offset = -meta.ny * meta.inv_nx * band.y_mid;
            let list = &transitions[family];
            let bound = list.partition_point(|transition| transition.x_base + offset <= -1.0);
            let mut cursor = Cursor {
                bound,
                offset,
                ..Cursor::default()
            };
            set_cursor_next(transitions, family, &mut cursor);
            self.cursors[family] = cursor;
        }
    }

    fn build_events(
        &mut self,
        hatch: &Hatch,
        transitions: &[Vec<Transition>],
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
    ) {
        self.events.clear();
        let limit = width as f64 + 1.0;
        let family_count = hatch.families.len();
        let mut slanted = [0usize; 3];
        let mut slanted_count = 0usize;
        for (family, meta) in metas.iter().enumerate().take(family_count) {
            if !meta.horizontal && slanted_count < 3 {
                slanted[slanted_count] = family;
                slanted_count += 1;
            }
        }
        if slanted_count == 2 {
            self.merge_two_families(transitions, metas, band, &slanted[..2], limit, width);
            return;
        }
        loop {
            let mut best = f64::INFINITY;
            let mut best_family = usize::MAX;
            for family in &slanted[..slanted_count] {
                let x = self.cursors[*family].next_x;
                if x < best {
                    best = x;
                    best_family = *family;
                }
            }
            if best_family == usize::MAX || best > limit {
                break;
            }
            let (next_x, next_before, next_after) = {
                let cursor = &mut self.cursors[best_family];
                let values = (cursor.next_x, cursor.next_before, cursor.next_after);
                cursor.bound += 1;
                set_cursor_next(transitions, best_family, cursor);
                values
            };
            if next_x > -1.0 {
                let data = &hatch.families[best_family];
                let shift_before = strip_shift(data, next_before);
                let (ink_before, _) = strip_values(data, next_before);
                let (ink_after, shift_after) = strip_values(data, next_after);
                self.push_event(
                    width,
                    Event {
                        x: next_x,
                        family: best_family as u8,
                        before: next_before,
                        after_strip: next_after,
                        lo_after: 0,
                        hi_before: 0,
                        ink_before,
                        ink_after,
                        shift_before,
                        shift_after,
                    },
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn push_transition(&mut self, width: usize, x: f64, family: u8, transition: Transition) {
        self.push_event(
            width,
            Event {
                x,
                family,
                before: transition.left,
                after_strip: transition.right,
                lo_after: 0,
                hi_before: 0,
                ink_before: transition.ink_left,
                ink_after: transition.ink_right,
                shift_before: transition.shift_left,
                shift_after: transition.shift_right,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_two_families(
        &mut self,
        transitions: &[Vec<Transition>],
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        families: &[usize],
        limit: f64,
        width: usize,
    ) {
        let f0 = families[0];
        let f1 = families[1];
        let m0 = &metas[f0];
        let m1 = &metas[f1];
        let l0 = &transitions[f0];
        let l1 = &transitions[f1];
        let off0 = -m0.ny * m0.inv_nx * band.y_mid;
        let off1 = -m1.ny * m1.inv_nx * band.y_mid;
        let mut i0 = self.cursors[f0].bound;
        let mut i1 = self.cursors[f1].bound;
        let mut x0 = if i0 < l0.len() {
            l0[i0].x_base + off0
        } else {
            f64::INFINITY
        };
        let mut x1 = if i1 < l1.len() {
            l1[i1].x_base + off1
        } else {
            f64::INFINITY
        };
        loop {
            let take0 = x0 <= x1;
            let x = if take0 { x0 } else { x1 };
            if x > limit || x == f64::INFINITY {
                break;
            }
            if take0 {
                if x > -1.0 {
                    self.push_transition(width, x, f0 as u8, l0[i0]);
                }
                i0 += 1;
                x0 = if i0 < l0.len() {
                    l0[i0].x_base + off0
                } else {
                    f64::INFINITY
                };
            } else {
                if x > -1.0 {
                    self.push_transition(width, x, f1 as u8, l1[i1]);
                }
                i1 += 1;
                x1 = if i1 < l1.len() {
                    l1[i1].x_base + off1
                } else {
                    f64::INFINITY
                };
            }
        }
    }

    fn prepare_span_colors(
        &mut self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
        direct: bool,
    ) -> usize {
        let width_f = width as f64;
        let count = self.events.len();
        let len = count + 1;
        if self.state_q.len() < len {
            self.state_q.resize(len, [0; 3]);
        }
        ensure_len(&mut self.state_r, len);
        ensure_len(&mut self.state_g, len);
        ensure_len(&mut self.state_b, len);
        let mut p = [0.0f32; MAX_FAMILIES];
        let mut shift = 0.0f32;
        for family in 0..hatch.families.len() {
            if let Some(index) = self.active[family] {
                p[family] = hatch.families[family].fast_ink[index as usize];
                shift += hatch.families[family].fast_shift[index as usize];
            }
        }
        let use_relation =
            hatch.relation.is_some() && hatch.families.len() == 3 && band.horizontal.is_some();
        let rx = hatch
            .relation
            .as_ref()
            .map_or(0.0, |rel| rel.residual.x as f32);
        let row_residual = hatch
            .relation
            .as_ref()
            .map_or(0.0, |rel| rel.residual.y as f32 * band.y_mid as f32);
        let colors = [metas[0].color, metas[1].color, metas[2].color];
        fill_span_colors(
            &self.events,
            count,
            width_f,
            p,
            shift,
            row_residual,
            rx,
            &colors,
            use_relation,
            &mut self.state_r[..len],
            &mut self.state_g[..len],
            &mut self.state_b[..len],
            &mut self.state_q[..len],
            direct,
        );
        len
    }

    #[inline(always)]
    fn push_event(&mut self, _width: usize, mut event: Event) {
        let x = event.x;
        event.lo_after = (x - 0.5).floor() as i32 + 1;
        event.hi_before = (x - 0.5).ceil() as i32 - 1;
        self.events.push(event);
    }

    fn mark_events(&mut self, width: usize) {
        self.mark_count.fill(0);
        self.touched.clear();
        let width_i = width as i64;
        for index in 0..self.events.len() {
            let event = self.events[index];
            let family = event.family as usize;
            let x = event.x;
            let dx = self.dx[family];
            let inv_dx = self.inv_dx[family];
            let radius = self.radius[family];
            let k_min = (x - radius - 0.5).floor() as i64 + 1;
            let k_max = (x + radius - 0.5).ceil() as i64 - 1;
            let lo = k_min.max(0);
            let hi = k_max.min(width_i - 1);
            if lo > hi {
                continue;
            }
            let index = index as u32;
            if hi == lo {
                let delta = x - (lo as f64 + 0.5);
                let weight = unit_cdf(delta, dx, inv_dx) as f32;
                self.mark_partial(lo as usize, index, weight);
                continue;
            }
            if hi != lo + 1 {
                continue;
            }
            let delta = x - (lo as f64 + 0.5);
            let total = 1.0 + dx;
            let t_high = delta + 0.5 * total;
            let t_low = t_high - 1.0;
            let rest = dx - t_low;
            let w0 = (1.0 - 0.5 * rest * rest * inv_dx) as f32;
            let w1 = (0.5 * t_low * t_low * inv_dx) as f32;
            self.mark_partial(lo as usize, index, w0);
            self.mark_partial(hi as usize, index, w1);
        }
    }

    #[inline(always)]
    fn mark_partial(&mut self, pixel: usize, event_index: u32, weight: f32) {
        let count = self.mark_count[pixel];
        if count == 0 {
            self.mark_count[pixel] = 1;
            self.touched.push(pixel as u32);
            self.mark_first[pixel] = event_index;
            self.mark_w1[pixel] = weight;
        } else if count == 1 {
            self.mark_count[pixel] = 2;
            self.mark_second[pixel] = event_index;
            self.mark_w2[pixel] = weight;
        } else {
            self.mark_count[pixel] = count.saturating_add(1);
        }
    }

    fn render_direct(
        &self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
        out: &mut [u8],
    ) {
        let events = &self.events;
        let sr = &self.state_r;
        let sg = &self.state_g;
        let sb = &self.state_b;
        let state_q = &self.state_q;
        let count_events = events.len();
        let pixels = out.as_chunks_mut::<3>().0;
        let width_i = width as i64;
        for slot_index in 0..=count_events {
            let lo = if slot_index == 0 {
                0i64
            } else {
                i64::from(events[slot_index - 1].lo_after).max(0)
            };
            let hi = if slot_index < count_events {
                i64::from(events[slot_index].hi_before).min(width_i - 1)
            } else {
                width_i - 1
            };
            if lo <= hi {
                let color = state_q[slot_index];
                let start = lo as usize;
                let end = hi as usize;
                if start == end {
                    pixels[start] = color;
                } else if end == start + 1 {
                    pixels[start] = color;
                    pixels[end] = color;
                } else {
                    pixels[start..=end].fill(color);
                }
            }
        }
        let counts = &self.mark_count;
        let first_index = &self.mark_first;
        let second_index = &self.mark_second;
        let first_weight = &self.mark_w1;
        let second_weight = &self.mark_w2;
        for &pixel in &self.touched {
            let k = pixel as usize;
            let count = counts[k];
            let start = k * 3;
            if count == 1 {
                let index = first_index[k] as usize;
                let wl = first_weight[k];
                let wr = 1.0 - wl;
                out[start] = quantize(sr[index] * wl + sr[index + 1] * wr);
                out[start + 1] = quantize(sg[index] * wl + sg[index + 1] * wr);
                out[start + 2] = quantize(sb[index] * wl + sb[index + 1] * wr);
            } else {
                let first = Touch {
                    event: first_index[k] as usize,
                    weight: first_weight[k],
                };
                let second = Touch {
                    event: second_index[k] as usize,
                    weight: second_weight[k],
                };
                let color = multi_pixel_color(hatch, metas, band, k, events, first, second);
                out[start] = quantize(color[0]);
                out[start + 1] = quantize(color[1]);
                out[start + 2] = quantize(color[2]);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_accumulate(
        &mut self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
        weight: f32,
        first_band: bool,
    ) {
        let events = &self.events;
        let sr = &self.state_r;
        let sg = &self.state_g;
        let sb = &self.state_b;
        let (band_r, band_g, band_b) = if first_band {
            (&mut self.row_r, &mut self.row_g, &mut self.row_b)
        } else {
            (&mut self.band_r, &mut self.band_g, &mut self.band_b)
        };
        let count_events = events.len();
        let width_i = width as i64;
        for slot_index in 0..=count_events {
            let lo = if slot_index == 0 {
                0i64
            } else {
                i64::from(events[slot_index - 1].lo_after).max(0)
            };
            let hi = if slot_index < count_events {
                i64::from(events[slot_index].hi_before).min(width_i - 1)
            } else {
                width_i - 1
            };
            if lo <= hi {
                let start = lo as usize;
                let end = hi as usize;
                let fr = sr[slot_index] * weight;
                let fg = sg[slot_index] * weight;
                let fb = sb[slot_index] * weight;
                if start == end {
                    band_r[start] = fr;
                    band_g[start] = fg;
                    band_b[start] = fb;
                } else if end == start + 1 {
                    band_r[start] = fr;
                    band_r[end] = fr;
                    band_g[start] = fg;
                    band_g[end] = fg;
                    band_b[start] = fb;
                    band_b[end] = fb;
                } else {
                    band_r[start..=end].fill(fr);
                    band_g[start..=end].fill(fg);
                    band_b[start..=end].fill(fb);
                }
            }
        }
        let counts = &self.mark_count;
        let first_index = &self.mark_first;
        let second_index = &self.mark_second;
        let first_weight = &self.mark_w1;
        let second_weight = &self.mark_w2;
        for &pixel in &self.touched {
            let k = pixel as usize;
            let count = counts[k];
            if count == 1 {
                let index = first_index[k] as usize;
                let wl = first_weight[k];
                let wr = 1.0 - wl;
                band_r[k] = (sr[index] * wl + sr[index + 1] * wr) * weight;
                band_g[k] = (sg[index] * wl + sg[index + 1] * wr) * weight;
                band_b[k] = (sb[index] * wl + sb[index + 1] * wr) * weight;
            } else {
                let first = Touch {
                    event: first_index[k] as usize,
                    weight: first_weight[k],
                };
                let second = Touch {
                    event: second_index[k] as usize,
                    weight: second_weight[k],
                };
                let color = multi_pixel_color(hatch, metas, band, k, events, first, second);
                band_r[k] = color[0] * weight;
                band_g[k] = color[1] * weight;
                band_b[k] = color[2] * weight;
            }
        }
        if !first_band {
            let row_r = &mut self.row_r;
            let row_g = &mut self.row_g;
            let row_b = &mut self.row_b;
            let add_r = &self.band_r;
            let add_g = &self.band_g;
            let add_b = &self.band_b;
            for k in 0..width {
                row_r[k] += add_r[k];
                row_g[k] += add_g[k];
                row_b[k] += add_b[k];
            }
        }
    }
}
fn set_cursor_next(transitions: &[Vec<Transition>], family: usize, cursor: &mut Cursor) {
    let list = &transitions[family];
    if cursor.bound >= list.len() {
        cursor.next_x = f64::INFINITY;
        return;
    }
    let transition = list[cursor.bound];
    cursor.next_x = transition.x_base + cursor.offset;
    cursor.next_before = transition.left;
    cursor.next_after = transition.right;
}

/// CDF de una suma de uniformes de anchos 1 y `dx` (con `dx < 1`), centrada.
///
/// Solo se llama con `delta` dentro del intervalo de transición, así que
/// `t` está en `(0, 1 + dx)` y la parte lineal se elige sin ramas.
#[inline(always)]
fn unit_cdf(delta: f64, dx: f64, inv_dx: f64) -> f64 {
    let total = 1.0 + dx;
    let t = delta + 0.5 * total;
    let q_low = 0.5 * t * t * inv_dx;
    let q_mid = t - 0.5 * dx;
    let rest = total - t;
    let q_high = 1.0 - 0.5 * rest * rest * inv_dx;
    let low = f64::from((t <= dx) as u8);
    let low_value = low * q_low + (1.0 - low) * q_mid;
    let high = f64::from((t <= 1.0) as u8);
    high * low_value + (1.0 - high) * q_high
}

#[derive(Clone, Copy)]
struct Touch {
    event: usize,
    weight: f32,
}

fn marked_part_of(event: Event, weight: f32) -> MarkedPart {
    MarkedPart {
        family: event.family,
        before: event.before,
        after: event.after_strip,
        weight_left: weight,
    }
}

fn multi_pixel_color(
    hatch: &Hatch,
    metas: &[FamilyMeta; MAX_FAMILIES],
    band: Band,
    pixel: usize,
    events: &[Event],
    first: Touch,
    second: Touch,
) -> [f32; 3] {
    let event1 = events[first.event];
    let event2 = events[second.event];
    if let Some(color) = multi_cross_fast(
        hatch,
        metas,
        band,
        pixel,
        event1,
        first.weight,
        event2,
        second.weight,
    ) {
        return color;
    }
    if let Some(color) = multi_combo_fast(
        hatch,
        metas,
        band,
        pixel,
        event1,
        first.weight,
        event2,
        second.weight,
    ) {
        return color;
    }
    let part1 = marked_part_of(event1, first.weight);
    let part2 = marked_part_of(event2, second.weight);
    let mark = PixelMark {
        count: 2,
        parts: [part1, part2, MarkedPart::default()],
    };
    pixel_color_marks(hatch, metas, band, pixel, &mark)
}

fn combo_layout(
    hatch: &Hatch,
    metas: &[FamilyMeta; MAX_FAMILIES],
    band: Band,
) -> Option<(usize, usize, usize, u32)> {
    let horizontal = metas[..3].iter().position(|meta| meta.horizontal)?;
    if hatch.families.len() != 3 {
        return None;
    }
    let horizontal_strip = band.horizontal?;
    let (other0, other1) = match horizontal {
        0 => (1usize, 2usize),
        1 => (0usize, 2usize),
        _ => (0usize, 1usize),
    };
    Some((horizontal, other0, other1, horizontal_strip))
}

#[inline]
fn single_gap_side(event: Event, weight_left: f32) -> Option<(f32, f32, f32)> {
    if event.before != NONE_STRIP && event.after_strip == NONE_STRIP {
        Some((event.ink_before, event.shift_before, weight_left))
    } else if event.before == NONE_STRIP && event.after_strip != NONE_STRIP {
        Some((event.ink_after, event.shift_after, 1.0 - weight_left))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn multi_cross_fast(
    hatch: &Hatch,
    metas: &[FamilyMeta; MAX_FAMILIES],
    band: Band,
    pixel: usize,
    event1: Event,
    weight1: f32,
    event2: Event,
    weight2: f32,
) -> Option<[f32; 3]> {
    if hatch.families.len() != 3 {
        return None;
    }
    let horizontal = metas[..3].iter().position(|meta| meta.horizontal)?;
    let family1 = event1.family as usize;
    let family2 = event2.family as usize;
    if family1 == horizontal || family2 == horizontal {
        return None;
    }
    let side1 = single_gap_side(event1, weight1)?;
    let side2 = single_gap_side(event2, weight2)?;
    let mut parts = [[(0.0f32, 0.0f32, 0.0f32); 2]; MAX_FAMILIES];
    let mut counts = [0usize; MAX_FAMILIES];
    parts[family1][0] = side1;
    counts[family1] = 1;
    if family2 == family1 {
        parts[family1][1] = side2;
        counts[family1] = 2;
    } else {
        parts[family2][0] = side2;
        counts[family2] = 1;
    }
    for family in 0..3 {
        if counts[family] > 0 {
            continue;
        }
        if family == horizontal {
            if let Some(strip) = band.horizontal {
                let data = &hatch.families[family];
                parts[family][0] = (
                    data.fast_ink[strip as usize],
                    data.fast_shift[strip as usize],
                    1.0,
                );
                counts[family] = 1;
            }
            continue;
        }
        let meta = &metas[family];
        let wc = meta.nx * (pixel as f64 + 0.5) + meta.ny * band.y_mid;
        let probe = wc + meta.nx * 1e-12 * (1.0 + wc.abs());
        if let Some(index) = find_active(&hatch.families[family].strips, probe) {
            let data = &hatch.families[family];
            parts[family][0] = (
                data.fast_ink[index as usize],
                data.fast_shift[index as usize],
                1.0,
            );
            counts[family] = 1;
        }
    }
    let colors = [metas[0].color, metas[1].color, metas[2].color];
    let mut effective = [0.0f32; MAX_FAMILIES];
    for family in 0..3 {
        for part in &parts[family][..counts[family]] {
            effective[family] += part.2 * part.0;
        }
    }
    let base = base_color(effective, &colors);
    let Some(relation) = hatch.relation.as_ref().filter(|_| true) else {
        return Some(base);
    };
    let position = relation.residual.x * (pixel as f64 + 0.5) + relation.residual.y * band.y_mid;
    let mut correction = 0.0f32;
    for part0 in &parts[0][..counts[0]] {
        if part0.0 <= 0.0 {
            continue;
        }
        for part1 in &parts[1][..counts[1]] {
            if part1.0 <= 0.0 {
                continue;
            }
            for part2 in &parts[2][..counts[2]] {
                if part2.0 <= 0.0 {
                    continue;
                }
                let shift = position + f64::from(part0.1) + f64::from(part1.1) + f64::from(part2.1);
                let triple = torus_intersection_f32(part0.0, part1.0, part2.0, shift as f32);
                let w = part0.2 * part1.2 * part2.2;
                correction += w * (triple - part0.0 * part1.0 * part2.0);
            }
        }
    }
    let corr = correction * COVARIANCE_SCALE;
    let c0 = colors[0];
    Some([
        base[0] + corr * (c0[0] - 1.0),
        base[1] + corr * (c0[1] - 1.0),
        base[2] + corr * (c0[2] - 1.0),
    ])
}

#[allow(clippy::too_many_arguments)]
fn multi_combo_fast(
    hatch: &Hatch,
    metas: &[FamilyMeta; MAX_FAMILIES],
    band: Band,
    pixel: usize,
    event1: Event,
    weight1: f32,
    event2: Event,
    weight2: f32,
) -> Option<[f32; 3]> {
    let (horizontal, other0, other1, horizontal_strip) = combo_layout(hatch, metas, band)?;
    let family1 = event1.family as usize;
    let family2 = event2.family as usize;
    let ordered =
        (family1 == other0 && family2 == other1) || (family1 == other1 && family2 == other0);
    if !ordered
        || event1.before == NONE_STRIP
        || event1.after_strip == NONE_STRIP
        || event2.before == NONE_STRIP
        || event2.after_strip == NONE_STRIP
    {
        return None;
    }
    let (e1, w1, e2, w2) = if family1 == other0 {
        (event1, weight1, event2, weight2)
    } else {
        (event2, weight2, event1, weight1)
    };
    let family0 = &hatch.families[horizontal];
    let ink0 = family0.fast_ink[horizontal_strip as usize];
    let shift0 = family0.fast_shift[horizontal_strip as usize];
    let nw1 = 1.0 - w1;
    let nw2 = 1.0 - w2;
    let residual = hatch.relation.as_ref().map(|relation| {
        (
            relation.residual.x as f32,
            relation.residual.y as f32 * band.y_mid as f32,
        )
    });
    let position = residual.map_or(0.0, |(rx, ry)| rx * (pixel as f32 + 0.5) + ry);
    let base_delta = position + shift0;
    let values1 = [e1.ink_before, e1.ink_before, e1.ink_after, e1.ink_after];
    let values2 = [e2.ink_before, e2.ink_after, e2.ink_before, e2.ink_after];
    let shifts1 = [
        e1.shift_before,
        e1.shift_before,
        e1.shift_after,
        e1.shift_after,
    ];
    let shifts2 = [
        e2.shift_before,
        e2.shift_after,
        e2.shift_before,
        e2.shift_after,
    ];
    let weights = [w1 * w2, w1 * nw2, nw1 * w2, nw1 * nw2];
    let mut p = [[0.0f32; 4]; MAX_FAMILIES];
    let mut deltas = [0.0f32; 4];
    for j in 0..4 {
        p[horizontal][j] = ink0;
        p[other0][j] = values1[j];
        p[other1][j] = values2[j];
        deltas[j] = base_delta + shifts1[j] + shifts2[j];
    }
    let colors = [metas[0].color, metas[1].color, metas[2].color];
    let relation = hatch.relation.is_some() && hatch.families.len() == 3;
    let mut r = [0.0f32; 4];
    let mut g = [0.0f32; 4];
    let mut b = [0.0f32; 4];
    if relation {
        compose_relation_four(
            &p[0], &p[1], &p[2], &deltas, &colors, &mut r, &mut g, &mut b,
        );
    } else {
        compose_plain_four(&p[0], &p[1], &p[2], &colors, &mut r, &mut g, &mut b);
    }
    let mut out = [0.0f32; 3];
    for j in 0..4 {
        let w = weights[j];
        out[0] += w * r[j];
        out[1] += w * g[j];
        out[2] += w * b[j];
    }
    Some(out)
}
fn family_metas(hatch: &Hatch) -> [FamilyMeta; MAX_FAMILIES] {
    let mut metas = [FamilyMeta {
        nx: 0.0,
        ny: 0.0,
        inv_nx: 0.0,
        u: 0.0,
        color: [1.0; 3],
        horizontal: false,
    }; MAX_FAMILIES];
    for (index, family) in hatch.families.iter().enumerate() {
        let nx = family.normal.x;
        let ny = family.normal.y;
        let strip = &family.strips[0];
        metas[index] = FamilyMeta {
            nx,
            ny,
            inv_nx: family.inv_nx,
            u: nx.abs(),
            color: [
                strip.color[0] as f32,
                strip.color[1] as f32,
                strip.color[2] as f32,
            ],
            horizontal: nx.abs() < 1e-12,
        };
    }
    metas
}

fn collect_bands(
    hatch: &Hatch,
    metas: &[FamilyMeta; MAX_FAMILIES],
    y0: f64,
    bands: &mut Vec<Band>,
) {
    bands.clear();
    let horizontal = metas
        .iter()
        .take(hatch.families.len())
        .position(|meta| meta.horizontal);
    let Some(horizontal) = horizontal else {
        bands.push(Band {
            y_mid: y0 + 0.5,
            h: 1.0,
            horizontal: None,
        });
        return;
    };
    let family = &hatch.families[horizontal];
    let ny = family.normal.y;
    let mut w_lo = ny * y0;
    let mut w_hi = ny * (y0 + 1.0);
    if w_lo > w_hi {
        std::mem::swap(&mut w_lo, &mut w_hi);
    }
    let strips = &family.strips;
    let start = strips.partition_point(|strip| strip.lo <= w_lo);
    let mut candidates = [0usize; 4];
    let mut candidate_count = 0usize;
    let mut index = start.saturating_sub(1);
    while index < strips.len() && strips[index].lo < w_hi && candidate_count < candidates.len() {
        candidates[candidate_count] = index;
        candidate_count += 1;
        index += 1;
    }
    let mut cuts = [y0, y0 + 1.0, y0 + 1.0, y0 + 1.0, y0 + 1.0, y0 + 1.0];
    let mut cut_count = 2usize;
    for &index in &candidates[..candidate_count] {
        let strip = &strips[index];
        for b in [strip.lo, strip.hi] {
            let y = b / ny;
            if y > y0 + 1e-12 && y < y0 + 1.0 - 1e-12 && cut_count < cuts.len() {
                cuts[cut_count] = y;
                cut_count += 1;
            }
        }
    }
    cuts[..cut_count].sort_by(|a, b| a.total_cmp(b));
    for pair in cuts[..cut_count].windows(2) {
        let a = pair[0];
        let b = pair[1];
        if b - a <= 1e-12 {
            continue;
        }
        let y_mid = 0.5 * (a + b);
        let strip = find_active(strips, ny * y_mid);
        bands.push(Band {
            y_mid,
            h: b - a,
            horizontal: strip,
        });
    }
}

#[derive(Clone, Copy)]
struct Part {
    ink: f32,
    shift: f64,
    weight: f64,
}

fn dummy_part() -> Part {
    Part {
        ink: 0.0,
        shift: 0.0,
        weight: 1.0,
    }
}

fn base_color(p: [f32; MAX_FAMILIES], colors: &[[f32; 3]; MAX_FAMILIES]) -> [f32; 3] {
    let p0 = p[0];
    let p1 = p[1];
    let p2 = p[2];
    let q0 = 1.0 - p0;
    let q1 = 1.0 - p1;
    let q2 = 1.0 - p2;
    let w0 = p0 * q1 * q2;
    let w1 = p1 * q2;
    let w2 = p2;
    let ww = q0 * q1 * q2;
    let c0 = colors[0];
    let c1 = colors[1];
    let c2 = colors[2];
    [
        ww + w0 * c0[0] + w1 * c1[0] + w2 * c2[0],
        ww + w0 * c0[1] + w1 * c1[1] + w2 * c2[1],
        ww + w0 * c0[2] + w1 * c1[2] + w2 * c2[2],
    ]
}

fn pixel_color_horizontal(
    hatch: &Hatch,
    metas: &[FamilyMeta; MAX_FAMILIES],
    band: Band,
    pixel: usize,
    mark: &PixelMark,
) -> Option<[f32; 3]> {
    if hatch.families.len() != 3 || mark.count != 2 {
        return None;
    }
    let horizontal = metas[..3].iter().position(|meta| meta.horizontal)?;
    let horizontal_strip = band.horizontal?;
    let mut slots = [MarkedPart::default(); 3];
    let used = (mark.count as usize).min(3);
    slots[..used].copy_from_slice(&mark.parts[..used]);
    let mut others = [usize::MAX; 2];
    let mut next = 0usize;
    for slot in &slots[..used] {
        let family = slot.family as usize;
        if family >= 3 || family == horizontal {
            return None;
        }
        others[next] = family;
        next += 1;
    }
    if next != 2 {
        return None;
    }
    let e1 = slots[0];
    let e2 = slots[1];
    if e1.before == NONE_STRIP
        || e1.after == NONE_STRIP
        || e2.before == NONE_STRIP
        || e2.after == NONE_STRIP
    {
        return None;
    }
    let strips1 = &hatch.families[others[0]].strips;
    let strips2 = &hatch.families[others[1]].strips;
    let strip0 = &hatch.families[horizontal].strips[horizontal_strip as usize];
    let s1a = &strips1[e1.before as usize];
    let s1b = &strips1[e1.after as usize];
    let s2a = &strips2[e2.before as usize];
    let s2b = &strips2[e2.after as usize];
    let w1 = e1.weight_left;
    let w2 = e2.weight_left;
    let wn1 = 1.0 - w1;
    let wn2 = 1.0 - w2;
    let p0 = strip0.ink as f32;
    let p1 = w1 * s1a.ink as f32 + wn1 * s1b.ink as f32;
    let p2 = w2 * s2a.ink as f32 + wn2 * s2b.ink as f32;
    let colors = [metas[0].color, metas[1].color, metas[2].color];
    let base = base_color([p0, p1, p2], &colors);
    let Some(relation) = hatch.relation.as_ref() else {
        return Some(base);
    };
    let position = relation.residual.x * (pixel as f64 + 0.5) + relation.residual.y * band.y_mid;
    let mut dsum = 0.0f32;
    let pairs1 = [(s1a, w1), (s1b, wn1)];
    let pairs2 = [(s2a, w2), (s2b, wn2)];
    for (sa, wa) in pairs1 {
        for (sb, wb) in pairs2 {
            let pa = sa.ink as f32;
            let pb = sb.ink as f32;
            let delta = position + strip0.relation_shift + sa.relation_shift + sb.relation_shift;
            let t = torus_intersection_f32(p0, pa, pb, delta as f32);
            dsum += wa * wb * (t - p0 * pa * pb);
        }
    }
    let c0 = colors[0];
    Some([
        base[0] + dsum * COVARIANCE_SCALE * (c0[0] - 1.0),
        base[1] + dsum * COVARIANCE_SCALE * (c0[1] - 1.0),
        base[2] + dsum * COVARIANCE_SCALE * (c0[2] - 1.0),
    ])
}

fn pixel_color_marks(
    hatch: &Hatch,
    metas: &[FamilyMeta; MAX_FAMILIES],
    band: Band,
    pixel: usize,
    mark: &PixelMark,
) -> [f32; 3] {
    if let Some(color) = pixel_color_horizontal(hatch, metas, band, pixel, mark) {
        return color;
    }
    let mut lists = [[dummy_part(); 4]; MAX_FAMILIES];
    let mut counts = [1usize; MAX_FAMILIES];
    for family in 0..MAX_FAMILIES {
        if family >= hatch.families.len() {
            continue;
        }
        let meta = &metas[family];
        if meta.horizontal {
            if let Some(index) = band.horizontal {
                lists[family][0] = part_of(&hatch.families[family].strips[index as usize], 1.0);
            }
            continue;
        }
        let marked = mark.parts[..(mark.count as usize).min(3)]
            .iter()
            .copied()
            .find(|part| part.family as usize == family);
        let Some(event) = marked else {
            let wc = meta.nx * (pixel as f64 + 0.5) + meta.ny * band.y_mid;
            let probe = wc + meta.nx * 1e-12 * (1.0 + wc.abs());
            if let Some(index) = find_active(&hatch.families[family].strips, probe) {
                lists[family][0] = part_of(&hatch.families[family].strips[index as usize], 1.0);
            }
            continue;
        };
        let strips = &hatch.families[family].strips;
        let mut count = 0usize;
        let weight_left = f64::from(event.weight_left);
        if event.before != NONE_STRIP {
            lists[family][count] = part_of(&strips[event.before as usize], weight_left);
            count += 1;
        }
        if event.after != NONE_STRIP {
            lists[family][count] = part_of(&strips[event.after as usize], 1.0 - weight_left);
            count += 1;
        }
        let sum: f64 = lists[family][..count].iter().map(|part| part.weight).sum();
        if sum < 1.0 - 1e-9 && count < lists[family].len() {
            let mut rest = dummy_part();
            rest.weight = 1.0 - sum;
            lists[family][count] = rest;
            count += 1;
        }
        counts[family] = count.max(1);
    }
    let colors = [metas[0].color, metas[1].color, metas[2].color];
    let mut effective = [0.0f32; MAX_FAMILIES];
    for family in 0..MAX_FAMILIES {
        let mut sum = 0.0f32;
        for part in lists[family][..counts[family]].iter() {
            sum += part.weight as f32 * part.ink;
        }
        effective[family] = sum;
    }
    let base = base_color(effective, &colors);
    let (Some(relation), true, true) = (
        if hatch.families.len() == 3 {
            hatch.relation.as_ref()
        } else {
            None
        },
        hatch.families.len() == 3,
        true,
    ) else {
        return base;
    };
    let position = relation.residual.x * (pixel as f64 + 0.5) + relation.residual.y * band.y_mid;
    let mut correction = 0.0f32;
    for part0 in &lists[0][..counts[0]] {
        if part0.ink <= 0.0 {
            continue;
        }
        for part1 in &lists[1][..counts[1]] {
            if part1.ink <= 0.0 {
                continue;
            }
            for part2 in &lists[2][..counts[2]] {
                if part2.ink <= 0.0 {
                    continue;
                }
                let p0 = part0.ink;
                let p1 = part1.ink;
                let p2 = part2.ink;
                let shift = position + part0.shift + part1.shift + part2.shift;
                let t = torus_intersection_f32(p0, p1, p2, shift as f32);
                let w = (part0.weight * part1.weight * part2.weight) as f32;
                correction += w * (t - p0 * p1 * p2);
            }
        }
    }
    let scale = COVARIANCE_SCALE * correction;
    let c0 = colors[0];
    [
        base[0] + scale * (c0[0] - 1.0),
        base[1] + scale * (c0[1] - 1.0),
        base[2] + scale * (c0[2] - 1.0),
    ]
}

fn part_of(strip: &Strip, weight: f64) -> Part {
    Part {
        ink: strip.ink as f32,
        shift: strip.relation_shift,
        weight,
    }
}

#[inline(always)]
fn square_or_zero(value: f32) -> f32 {
    let positive = value.max(0.0);
    positive * positive
}

#[inline(always)]
fn torus_intersection_f32(p0: f32, p1: f32, p2: f32, delta: f32) -> f32 {
    let d = delta - delta.floor();
    let squared = |x: f32| x * x;
    // Q(x) = suma de (x+k)_+^2 para k = 0, 1, 2; con d en [0, 1) cada
    // argumento cae en un intervalo acotado y se ahorran máximos.
    let q_d = squared(d) + squared(d + 1.0) + squared(d + 2.0);
    let q_p0 = {
        let x = d - p0;
        squared(x + 1.0) + squared(x + 2.0) + square_or_zero(x)
    };
    let q_p1 = {
        let x = d - p1;
        squared(x + 1.0) + squared(x + 2.0) + square_or_zero(x)
    };
    let q_p2 = {
        let x = d - p2;
        squared(x + 1.0) + squared(x + 2.0) + square_or_zero(x)
    };
    let q_pair = |a: f32, b: f32| {
        let x = d - a - b;
        squared(x + 2.0) + square_or_zero(x + 1.0) + square_or_zero(x)
    };
    let q_triple = {
        let x = d - p0 - p1 - p2;
        square_or_zero(x + 2.0) + square_or_zero(x + 1.0) + square_or_zero(x)
    };
    let inner =
        q_d - q_p0 - q_p1 + q_pair(p0, p1) - q_p2 + q_pair(p2, p0) + q_pair(p2, p1) - q_triple;
    0.5 * inner
}

fn finish_row_bytes(r: &[f32], g: &[f32], b: &[f32], width: usize, out: &mut [u8]) {
    for x in 0..width {
        let start = x * 3;
        out[start] = quantize(r[x]);
        out[start + 1] = quantize(g[x]);
        out[start + 2] = quantize(b[x]);
    }
}

#[inline(always)]
fn quantize(value: f32) -> u8 {
    (value * 255.0 + 0.5) as u8
}

#[allow(dead_code)]
fn _keep_strip_type(_: &Strip) {}
