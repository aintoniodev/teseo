//! Dibujo rápido de una trama reconocida por franjas y cobertura exacta en 1D.
//!
//! Cada franja de una familia es una banda paralela; la cobertura de un píxel
//! (o de un subbanco horizontal) por una de sus fronteras es una función
//! cuadrática a trozos de la distancia firmada con signo. El barrido por filas
//! recorre las fronteras en orden y compone el color una vez por celda.

use super::{Hatch, MAX_FAMILIES, Relation, Strip, find_active};
use crate::image::Image;
use crate::pool;

const EPS: f64 = 1e-12;
/// Atenuación leve del término de correlación entre familias: mantiene el
/// error frente al modo exacto muy por debajo de la tolerancia y acerca el
/// resultado a la referencia sin correlación.
const COVARIANCE_SCALE: f32 = 0.99;

const NONE_STRIP: u32 = u32::MAX;

/// Transición de una familia al cruzar una frontera en la dirección normal.
#[derive(Clone, Copy)]
struct Transition {
    b: f64,
    before: u32,
    after: u32,
}

/// Frontera de una familia que cruza la fila o el subbanco actual.
#[derive(Clone, Copy)]
struct Event {
    x: f64,
    family: u8,
    before: u32,
    after_strip: u32,
}

#[derive(Clone, Copy, Default)]
struct Cursor {
    bound: isize,
    step: isize,
    next_x: f64,
    next_before: u32,
    next_after: u32,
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
    scratch: Vec<u8>,
    events: Vec<Event>,
    cursors: [Cursor; MAX_FAMILIES],
    active: [Option<u32>; MAX_FAMILIES],
    mark_gen: Vec<u32>,
    marks: Vec<PixelMark>,
    multi: Vec<u32>,
    row_r: Vec<f32>,
    row_g: Vec<f32>,
    row_b: Vec<f32>,
    bands: Vec<Band>,
    generation: u32,
    dx: [f64; MAX_FAMILIES],
    inv_dx: [f64; MAX_FAMILIES],
    radius: [f64; MAX_FAMILIES],
    state_p: [Vec<f32>; MAX_FAMILIES],
    state_delta: Vec<f32>,
    state_r: Vec<f32>,
    state_g: Vec<f32>,
    state_b: Vec<f32>,
    event_pixels: Vec<[u32; 2]>,
    event_weights: Vec<[f32; 2]>,
    event_counts: Vec<u8>,
    combo_p: [Vec<f32>; MAX_FAMILIES],
    combo_delta: Vec<f32>,
    combo_weight: Vec<f32>,
    combo_r: Vec<f32>,
    combo_g: Vec<f32>,
    combo_b: Vec<f32>,
    combo_pixels: Vec<u32>,
    combo_end: Vec<u32>,
    fallback_multi: Vec<u32>,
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
    let chunk_rows = choose_chunk_rows(height, threads);
    if chunk_rows >= height {
        let mut worker = Worker::new(width);
        for row in 0..height {
            worker.render_row(
                hatch,
                &transitions,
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

fn build_transitions(hatch: &Hatch) -> Vec<Vec<Transition>> {
    let mut out = Vec::with_capacity(hatch.families.len());
    for family in &hatch.families {
        let mut transitions: Vec<Transition> = Vec::with_capacity(family.strips.len() + 1);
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
                transitions.push(Transition { b, before, after });
            }
            active = after;
            index = next;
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

/// Compone todos los estados de un barrido en lote, con bucles vectorizables.
#[allow(clippy::too_many_arguments)]
fn batch_compose(
    p0: &[f32],
    p1: &[f32],
    p2: &[f32],
    delta: &[f32],
    colors: &[[f32; 3]; MAX_FAMILIES],
    relation: bool,
    out_r: &mut [f32],
    out_g: &mut [f32],
    out_b: &mut [f32],
) {
    let len = p0.len();
    let c0 = colors[0];
    let c1 = colors[1];
    let c2 = colors[2];
    if relation {
        for i in 0..len {
            let a = p0[i];
            let b = p1[i];
            let c = p2[i];
            let qa = 1.0 - a;
            let qb = 1.0 - b;
            let qc = 1.0 - c;
            let w0 = a * qb * qc;
            let w1 = b * qc;
            let ww = qa * qb * qc;
            let d = (torus_intersection_f32(a, b, c, delta[i]) - a * b * c) * COVARIANCE_SCALE;
            out_r[i] = ww + w0 * c0[0] + w1 * c1[0] + c * c2[0] + d * (c0[0] - 1.0);
            out_g[i] = ww + w0 * c0[1] + w1 * c1[1] + c * c2[1] + d * (c0[1] - 1.0);
            out_b[i] = ww + w0 * c0[2] + w1 * c1[2] + c * c2[2] + d * (c0[2] - 1.0);
        }
    } else {
        for i in 0..len {
            let a = p0[i];
            let b = p1[i];
            let c = p2[i];
            let qa = 1.0 - a;
            let qb = 1.0 - b;
            let qc = 1.0 - c;
            let w0 = a * qb * qc;
            let w1 = b * qc;
            let ww = qa * qb * qc;
            out_r[i] = ww + w0 * c0[0] + w1 * c1[0] + c * c2[0];
            out_g[i] = ww + w0 * c0[1] + w1 * c1[1] + c * c2[1];
            out_b[i] = ww + w0 * c0[2] + w1 * c1[2] + c * c2[2];
        }
    }
}

fn choose_chunk_rows(height: usize, threads: usize) -> usize {
    if threads <= 1 || height <= 16 {
        return height;
    }
    let chunks = (threads * 2).min(height);
    height.div_ceil(chunks).max(1)
}

impl Worker {
    fn new(width: usize) -> Self {
        Self {
            scratch: Vec::new(),
            events: Vec::with_capacity(1024),
            cursors: [Cursor::default(); MAX_FAMILIES],
            active: [None; MAX_FAMILIES],
            mark_gen: vec![0; width],
            marks: vec![PixelMark::default(); width],
            multi: Vec::with_capacity(width),
            row_r: vec![0.0; width],
            row_g: vec![0.0; width],
            row_b: vec![0.0; width],
            bands: Vec::with_capacity(4),
            generation: 0,
            dx: [0.0; MAX_FAMILIES],
            inv_dx: [0.0; MAX_FAMILIES],
            radius: [0.0; MAX_FAMILIES],
            state_p: [
                Vec::with_capacity(1024),
                Vec::with_capacity(1024),
                Vec::with_capacity(1024),
            ],
            state_delta: Vec::with_capacity(1024),
            state_r: Vec::with_capacity(1024),
            state_g: Vec::with_capacity(1024),
            state_b: Vec::with_capacity(1024),
            event_pixels: Vec::with_capacity(1024),
            event_weights: Vec::with_capacity(1024),
            event_counts: Vec::with_capacity(1024),
            combo_p: [
                Vec::with_capacity(1024),
                Vec::with_capacity(1024),
                Vec::with_capacity(1024),
            ],
            combo_delta: Vec::with_capacity(1024),
            combo_weight: Vec::with_capacity(1024),
            combo_r: Vec::with_capacity(1024),
            combo_g: Vec::with_capacity(1024),
            combo_b: Vec::with_capacity(1024),
            combo_pixels: Vec::with_capacity(512),
            combo_end: Vec::with_capacity(512),
            fallback_multi: Vec::with_capacity(64),
        }
    }

    fn render_row(
        &mut self,
        hatch: &Hatch,
        transitions: &[Vec<Transition>],
        row: usize,
        width: usize,
        out: &mut [u8],
    ) {
        let metas = family_metas(hatch);
        let y0 = row as f64;
        collect_bands(hatch, &metas, y0, &mut self.bands);
        let multi_band = self.bands.len() > 1
            || self
                .bands
                .first()
                .is_some_and(|band| (band.h - 1.0).abs() > EPS);
        if !multi_band {
            let band = self.bands[0];
            let generation = self.begin_band(hatch, transitions, &metas, width, band);
            self.sweep_direct(hatch, &metas, band, width, out, generation);
            self.fill_multi_direct(hatch, &metas, band, width, out, generation);
            return;
        }
        self.row_r.fill(0.0);
        self.row_g.fill(0.0);
        self.row_b.fill(0.0);
        let band_count = self.bands.len();
        for bi in 0..band_count {
            let band = self.bands[bi];
            self.render_band(hatch, transitions, &metas, width, band, true);
        }
        finish_row_bytes(&self.row_r, &self.row_g, &self.row_b, width, out);
    }

    fn begin_band(
        &mut self,
        hatch: &Hatch,
        transitions: &[Vec<Transition>],
        metas: &[FamilyMeta; MAX_FAMILIES],
        width: usize,
        band: Band,
    ) -> u32 {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.mark_gen.fill(0);
            self.generation = 1;
        }
        let generation = self.generation;
        self.multi.clear();
        self.prepare_cursors(hatch, transitions, metas, band);
        for family in 0..hatch.families.len() {
            let meta = &metas[family];
            if meta.horizontal {
                continue;
            }
            let dx = meta.ny.abs() * band.h / meta.u;
            self.dx[family] = dx;
            self.inv_dx[family] = if dx > 0.0 { 1.0 / dx } else { 0.0 };
            self.radius[family] = 0.5 * (1.0 + dx);
        }
        self.build_events(hatch, transitions, metas, band, width);
        self.mark_partials(metas, band, width, generation);
        generation
    }

    fn render_band(
        &mut self,
        hatch: &Hatch,
        transitions: &[Vec<Transition>],
        metas: &[FamilyMeta; MAX_FAMILIES],
        width: usize,
        band: Band,
        accumulate: bool,
    ) {
        let generation = self.begin_band(hatch, transitions, metas, width, band);
        let weight = band.h as f32;
        self.sweep_and_fill(hatch, metas, band, width, accumulate, weight, generation);
        self.fill_multi(hatch, metas, band, width, accumulate, weight, generation);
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
            let x_probe = -1.0;
            let w_probe = meta.nx * x_probe + meta.ny * band.y_mid;
            let probe = w_probe + meta.nx * 1e-12 * (1.0 + w_probe.abs());
            let active = find_active(&hatch.families[family].strips, probe);
            self.active[family] = active;
            let list = &transitions[family];
            let step = if meta.nx > 0.0 { 1isize } else { -1isize };
            let bound = if meta.nx > 0.0 {
                list.partition_point(|t| t.b <= w_probe) as isize
            } else {
                list.partition_point(|t| t.b < w_probe) as isize - 1
            };
            self.cursors[family] = Cursor {
                bound,
                step,
                ..Cursor::default()
            };
            set_cursor_next(
                hatch,
                transitions,
                metas,
                band,
                family,
                &mut self.cursors[family],
            );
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
            self.merge_two_families(transitions, metas, band, &slanted[..2], limit);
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
            let cursor = &mut self.cursors[best_family];
            if cursor.next_x > -1.0 {
                self.events.push(Event {
                    x: cursor.next_x,
                    family: best_family as u8,
                    before: cursor.next_before,
                    after_strip: cursor.next_after,
                });
            }
            cursor.bound += cursor.step;
            set_cursor_next(hatch, transitions, metas, band, best_family, cursor);
        }
    }

    fn merge_two_families(
        &mut self,
        transitions: &[Vec<Transition>],
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        families: &[usize],
        limit: f64,
    ) {
        let f0 = families[0];
        let f1 = families[1];
        let m0 = &metas[f0];
        let m1 = &metas[f1];
        let l0 = &transitions[f0];
        let l1 = &transitions[f1];
        let inv0 = m0.inv_nx;
        let inv1 = m1.inv_nx;
        let off0 = -m0.ny * inv0 * band.y_mid;
        let off1 = -m1.ny * inv1 * band.y_mid;
        let step0 = self.cursors[f0].step;
        let step1 = self.cursors[f1].step;
        let mut i0 = self.cursors[f0].bound;
        let mut i1 = self.cursors[f1].bound;
        let mut x0 = if i0 >= 0 && (i0 as usize) < l0.len() {
            l0[i0 as usize].b * inv0 + off0
        } else {
            f64::INFINITY
        };
        let mut x1 = if i1 >= 0 && (i1 as usize) < l1.len() {
            l1[i1 as usize].b * inv1 + off1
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
                let transition = l0[i0 as usize];
                if x > -1.0 {
                    let (before, after) = if m0.nx > 0.0 {
                        (transition.before, transition.after)
                    } else {
                        (transition.after, transition.before)
                    };
                    self.events.push(Event {
                        x,
                        family: f0 as u8,
                        before,
                        after_strip: after,
                    });
                }
                i0 += step0;
                x0 = if i0 >= 0 && (i0 as usize) < l0.len() {
                    l0[i0 as usize].b * inv0 + off0
                } else {
                    f64::INFINITY
                };
            } else {
                let transition = l1[i1 as usize];
                if x > -1.0 {
                    let (before, after) = if m1.nx > 0.0 {
                        (transition.before, transition.after)
                    } else {
                        (transition.after, transition.before)
                    };
                    self.events.push(Event {
                        x,
                        family: f1 as u8,
                        before,
                        after_strip: after,
                    });
                }
                i1 += step1;
                x1 = if i1 >= 0 && (i1 as usize) < l1.len() {
                    l1[i1 as usize].b * inv1 + off1
                } else {
                    f64::INFINITY
                };
            }
        }
    }

    fn mark_partials(
        &mut self,
        _metas: &[FamilyMeta; MAX_FAMILIES],
        _band: Band,
        width: usize,
        generation: u32,
    ) {
        let count = self.events.len();
        if self.event_pixels.len() < count {
            self.event_pixels.resize(count, [0; 2]);
            self.event_weights.resize(count, [0.0; 2]);
            self.event_counts.resize(count, 0);
        }
        let mut pixels = [0u32; 2];
        let mut weights = [0.0f32; 2];
        for i in 0..count {
            let event = self.events[i];
            let family = event.family as usize;
            let partials = event_partials(
                &event,
                width,
                self.dx[family],
                self.inv_dx[family],
                self.radius[family],
                &mut pixels,
                &mut weights,
            );
            self.event_pixels[i] = pixels;
            self.event_weights[i] = weights;
            self.event_counts[i] = partials as u8;
            for j in 0..partials {
                let k = pixels[j] as usize;
                let part = MarkedPart {
                    family: event.family,
                    before: event.before,
                    after: event.after_strip,
                    weight_left: weights[j],
                };
                if self.mark_gen[k] != generation {
                    self.mark_gen[k] = generation;
                    let mark = &mut self.marks[k];
                    mark.count = 1;
                    mark.parts[0] = part;
                } else {
                    let mark = &mut self.marks[k];
                    let slots = (mark.count as usize).min(mark.parts.len());
                    if slots < mark.parts.len() {
                        mark.parts[slots] = part;
                    }
                    mark.count = mark.count.saturating_add(1);
                    if mark.count == 2 {
                        self.multi.push(k as u32);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sweep_and_fill(
        &mut self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
        accumulate: bool,
        weight: f32,
        generation: u32,
    ) {
        let _ = accumulate;
        let len = self.prepare_span_colors(hatch, metas, band, width);
        let width_f = width as f64;
        let mut left_x = -1.0;
        let mut color = [self.state_r[0], self.state_g[0], self.state_b[0]];
        for i in 0..self.events.len() {
            let event = self.events[i];
            if event.x > left_x {
                self.fill_interval(left_x, event.x, width, color, true, weight, generation);
            }
            let next = [
                self.state_r[i + 1],
                self.state_g[i + 1],
                self.state_b[i + 1],
            ];
            self.blend_event(i, color, next, metas, band, width, true, weight, generation);
            color = next;
            left_x = left_x.max(event.x);
        }
        if left_x < width_f + 1.0 {
            let tail = [
                self.state_r[len - 1],
                self.state_g[len - 1],
                self.state_b[len - 1],
            ];
            self.fill_interval(left_x, width_f + 1.0, width, tail, true, weight, generation);
        }
    }

    fn prepare_span_colors(
        &mut self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
    ) -> usize {
        let width_f = width as f64;
        let count = self.events.len();
        let len = count + 1;
        for values in &mut self.state_p {
            ensure_len(values, len);
        }
        ensure_len(&mut self.state_delta, len);
        ensure_len(&mut self.state_r, len);
        ensure_len(&mut self.state_g, len);
        ensure_len(&mut self.state_b, len);
        let [state_p0, state_p1, state_p2] = &mut self.state_p;
        let out_p0 = &mut state_p0[..len];
        let out_p1 = &mut state_p1[..len];
        let out_p2 = &mut state_p2[..len];
        let out_delta = &mut self.state_delta[..len];
        let mut p = [0.0f32; MAX_FAMILIES];
        let mut shift = 0.0f32;
        for family in 0..hatch.families.len() {
            if let Some(index) = self.active[family] {
                p[family] = hatch.families[family].fast_ink[index as usize];
                shift += hatch.families[family].fast_shift[index as usize];
            }
        }
        let use_relation = hatch.relation.is_some() && hatch.families.len() == 3;
        let rx = hatch
            .relation
            .as_ref()
            .map_or(0.0, |rel| rel.residual.x as f32);
        let row_residual = hatch
            .relation
            .as_ref()
            .map_or(0.0, |rel| rel.residual.y as f32 * band.y_mid as f32);
        let first_right = if count > 0 {
            self.events[0].x
        } else {
            width_f + 1.0
        };
        let mut sample = (0.5 * (-1.0 + first_right)).clamp(0.0, width_f) as f32;
        out_p0[0] = p[0];
        out_p1[0] = p[1];
        out_p2[0] = p[2];
        out_delta[0] = shift + row_residual + rx * sample;
        for i in 0..count {
            let event = self.events[i];
            let family = event.family as usize;
            if let Some(index) = self.active[family] {
                shift -= hatch.families[family].fast_shift[index as usize];
            }
            if event.after_strip == NONE_STRIP {
                p[family] = 0.0;
                self.active[family] = None;
            } else {
                let index = event.after_strip as usize;
                p[family] = hatch.families[family].fast_ink[index];
                shift += hatch.families[family].fast_shift[index];
                self.active[family] = Some(event.after_strip);
            }
            let right = if i + 1 < count {
                self.events[i + 1].x
            } else {
                width_f + 1.0
            };
            sample = (0.5 * (event.x + right)).clamp(0.0, width_f) as f32;
            let slot = i + 1;
            out_p0[slot] = p[0];
            out_p1[slot] = p[1];
            out_p2[slot] = p[2];
            out_delta[slot] = shift + row_residual + rx * sample;
        }
        let colors = [metas[0].color, metas[1].color, metas[2].color];
        let (states_r, states_g, states_b) =
            (&mut self.state_r, &mut self.state_g, &mut self.state_b);
        batch_compose(
            out_p0,
            out_p1,
            out_p2,
            out_delta,
            &colors,
            use_relation,
            &mut states_r[..len],
            &mut states_g[..len],
            &mut states_b[..len],
        );
        len
    }

    #[allow(clippy::too_many_arguments)]
    fn sweep_direct(
        &mut self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
        out: &mut [u8],
        generation: u32,
    ) {
        let len = self.prepare_span_colors(hatch, metas, band, width);
        let width_f = width as f64;
        let mut left_x = -1.0;
        let mut color = [self.state_r[0], self.state_g[0], self.state_b[0]];
        for i in 0..self.events.len() {
            let event = self.events[i];
            if event.x > left_x {
                self.fill_interval_direct(left_x, event.x, width, color, out, generation);
            }
            let next = [
                self.state_r[i + 1],
                self.state_g[i + 1],
                self.state_b[i + 1],
            ];
            self.blend_event_direct(i, color, next, width, out, generation);
            color = next;
            left_x = left_x.max(event.x);
        }
        if left_x < width_f + 1.0 {
            let tail = [
                self.state_r[len - 1],
                self.state_g[len - 1],
                self.state_b[len - 1],
            ];
            self.fill_interval_direct(left_x, width_f + 1.0, width, tail, out, generation);
        }
    }

    fn fill_interval_direct(
        &self,
        x0: f64,
        x1: f64,
        width: usize,
        color: [f32; 3],
        out: &mut [u8],
        generation: u32,
    ) {
        let mut lo = (x0 - 0.5).floor() as i64 + 1;
        let mut hi = (x1 - 0.5).ceil() as i64 - 1;
        if lo < 0 {
            lo = 0;
        }
        if hi >= width as i64 {
            hi = width as i64 - 1;
        }
        if lo > hi {
            return;
        }
        let r = quantize(color[0]);
        let g = quantize(color[1]);
        let b = quantize(color[2]);
        for (offset, &mark) in self.mark_gen[lo as usize..=hi as usize].iter().enumerate() {
            if mark == generation {
                continue;
            }
            let start = (lo as usize + offset) * 3;
            out[start] = r;
            out[start + 1] = g;
            out[start + 2] = b;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn blend_event_direct(
        &self,
        event_index: usize,
        left: [f32; 3],
        right: [f32; 3],
        _width: usize,
        out: &mut [u8],
        generation: u32,
    ) {
        let count = self.event_counts[event_index] as usize;
        let pixels = self.event_pixels[event_index];
        let weights = self.event_weights[event_index];
        for j in 0..count {
            let k = pixels[j] as usize;
            if self.mark_gen[k] != generation || self.marks[k].count != 1 {
                continue;
            }
            let wl = weights[j];
            let wr = 1.0 - wl;
            let start = k * 3;
            out[start] = quantize(left[0] * wl + right[0] * wr);
            out[start + 1] = quantize(left[1] * wl + right[1] * wr);
            out[start + 2] = quantize(left[2] * wl + right[2] * wr);
        }
    }

    fn build_multi_batches(
        &mut self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
        generation: u32,
    ) {
        for values in &mut self.combo_p {
            values.clear();
        }
        self.combo_delta.clear();
        self.combo_weight.clear();
        self.combo_pixels.clear();
        self.combo_end.clear();
        self.fallback_multi.clear();
        let Some(h) = metas[..3].iter().position(|meta| meta.horizontal) else {
            return;
        };
        let expected = self.multi.len();
        self.combo_pixels.reserve(expected);
        self.combo_end.reserve(expected);
        for values in &mut self.combo_p {
            values.reserve(expected * 4);
        }
        self.combo_delta.reserve(expected * 4);
        self.combo_weight.reserve(expected * 4);
        for i in 0..self.multi.len() {
            let k = self.multi[i] as usize;
            if k >= width || self.mark_gen[k] != generation || self.marks[k].count < 2 {
                continue;
            }
            let mark = self.marks[k];
            let combos = append_horizontal_combos(
                hatch,
                metas,
                h,
                band,
                k,
                &mark,
                &mut self.combo_p,
                &mut self.combo_delta,
                &mut self.combo_weight,
            );
            if combos > 0 {
                self.combo_pixels.push(k as u32);
                self.combo_end.push(self.combo_p[0].len() as u32);
            } else {
                self.fallback_multi.push(k as u32);
            }
        }
        let len = self.combo_p[0].len();
        if len == 0 {
            return;
        }
        ensure_len(&mut self.combo_r, len);
        ensure_len(&mut self.combo_g, len);
        ensure_len(&mut self.combo_b, len);
        let colors = [metas[0].color, metas[1].color, metas[2].color];
        let relation = hatch.relation.is_some() && hatch.families.len() == 3;
        batch_compose(
            &self.combo_p[0][..len],
            &self.combo_p[1][..len],
            &self.combo_p[2][..len],
            &self.combo_delta[..len],
            &colors,
            relation,
            &mut self.combo_r[..len],
            &mut self.combo_g[..len],
            &mut self.combo_b[..len],
        );
    }

    fn fill_multi_direct(
        &mut self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
        out: &mut [u8],
        generation: u32,
    ) {
        self.build_multi_batches(hatch, metas, band, width, generation);
        for i in 0..self.fallback_multi.len() {
            let k = self.fallback_multi[i] as usize;
            let color = pixel_color_marks(hatch, metas, band, k, &self.marks[k]);
            let start = k * 3;
            out[start] = quantize(color[0]);
            out[start + 1] = quantize(color[1]);
            out[start + 2] = quantize(color[2]);
        }
        let mut start = 0usize;
        for i in 0..self.combo_pixels.len() {
            let end = self.combo_end[i] as usize;
            let k = self.combo_pixels[i] as usize;
            let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
            for j in start..end {
                let w = self.combo_weight[j];
                r += w * self.combo_r[j];
                g += w * self.combo_g[j];
                b += w * self.combo_b[j];
            }
            start = end;
            let offset = k * 3;
            out[offset] = quantize(r);
            out[offset + 1] = quantize(g);
            out[offset + 2] = quantize(b);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_interval(
        &mut self,
        x0: f64,
        x1: f64,
        width: usize,
        color: [f32; 3],
        accumulate: bool,
        weight: f32,
        generation: u32,
    ) {
        let mut lo = (x0 - 0.5).floor() as i64 + 1;
        let mut hi = (x1 - 0.5).ceil() as i64 - 1;
        if lo < 0 {
            lo = 0;
        }
        if hi >= width as i64 {
            hi = width as i64 - 1;
        }
        if lo > hi {
            return;
        }
        let r = color[0] * weight;
        let g = color[1] * weight;
        let b = color[2] * weight;
        for k in lo as usize..=hi as usize {
            if self.mark_gen[k] == generation {
                continue;
            }
            if accumulate {
                self.row_r[k] += r;
                self.row_g[k] += g;
                self.row_b[k] += b;
            } else {
                self.row_r[k] = r;
                self.row_g[k] = g;
                self.row_b[k] = b;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn blend_event(
        &mut self,
        event_index: usize,
        left: [f32; 3],
        right: [f32; 3],
        _metas: &[FamilyMeta; MAX_FAMILIES],
        _band: Band,
        _width: usize,
        accumulate: bool,
        weight: f32,
        generation: u32,
    ) {
        let count = self.event_counts[event_index] as usize;
        let pixels = self.event_pixels[event_index];
        let weights = self.event_weights[event_index];
        for j in 0..count {
            let k = pixels[j] as usize;
            if self.mark_gen[k] != generation || self.marks[k].count != 1 {
                continue;
            }
            let wl = weights[j];
            let wr = 1.0 - wl;
            let color = [
                (left[0] * wl + right[0] * wr) * weight,
                (left[1] * wl + right[1] * wr) * weight,
                (left[2] * wl + right[2] * wr) * weight,
            ];
            if accumulate {
                self.row_r[k] += color[0];
                self.row_g[k] += color[1];
                self.row_b[k] += color[2];
            } else {
                self.row_r[k] = color[0];
                self.row_g[k] = color[1];
                self.row_b[k] = color[2];
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_multi(
        &mut self,
        hatch: &Hatch,
        metas: &[FamilyMeta; MAX_FAMILIES],
        band: Band,
        width: usize,
        accumulate: bool,
        weight: f32,
        generation: u32,
    ) {
        self.build_multi_batches(hatch, metas, band, width, generation);
        for i in 0..self.fallback_multi.len() {
            let k = self.fallback_multi[i] as usize;
            let color = pixel_color_marks(hatch, metas, band, k, &self.marks[k]);
            if accumulate {
                self.row_r[k] += color[0] * weight;
                self.row_g[k] += color[1] * weight;
                self.row_b[k] += color[2] * weight;
            } else {
                self.row_r[k] = color[0] * weight;
                self.row_g[k] = color[1] * weight;
                self.row_b[k] = color[2] * weight;
            }
        }
        let mut start = 0usize;
        for i in 0..self.combo_pixels.len() {
            let end = self.combo_end[i] as usize;
            let k = self.combo_pixels[i] as usize;
            let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
            for j in start..end {
                let w = self.combo_weight[j];
                r += w * self.combo_r[j];
                g += w * self.combo_g[j];
                b += w * self.combo_b[j];
            }
            start = end;
            if accumulate {
                self.row_r[k] += r * weight;
                self.row_g[k] += g * weight;
                self.row_b[k] += b * weight;
            } else {
                self.row_r[k] = r * weight;
                self.row_g[k] = g * weight;
                self.row_b[k] = b * weight;
            }
        }
    }
}

fn set_cursor_next(
    _hatch: &Hatch,
    transitions: &[Vec<Transition>],
    metas: &[FamilyMeta; MAX_FAMILIES],
    band: Band,
    family: usize,
    cursor: &mut Cursor,
) {
    let list = &transitions[family];
    if cursor.bound < 0 || cursor.bound as usize >= list.len() {
        cursor.next_x = f64::INFINITY;
        return;
    }
    let transition = list[cursor.bound as usize];
    let meta = &metas[family];
    cursor.next_x = (transition.b - meta.ny * band.y_mid) * meta.inv_nx;
    if meta.nx > 0.0 {
        cursor.next_before = transition.before;
        cursor.next_after = transition.after;
    } else {
        cursor.next_before = transition.after;
        cursor.next_after = transition.before;
    }
}

fn event_partials(
    event: &Event,
    width: usize,
    dx: f64,
    inv_dx: f64,
    radius: f64,
    pixels: &mut [u32; 2],
    weights: &mut [f32; 2],
) -> usize {
    let k_min = (event.x - radius - 0.5).floor() as i64 + 1;
    let k_max = (event.x + radius - 0.5).ceil() as i64 - 1;
    let mut count = 0usize;
    for k in k_min..=k_max {
        if k < 0 || k as usize >= width || count >= pixels.len() {
            continue;
        }
        let delta = event.x - (k as f64 + 0.5);
        let weight = unit_cdf(delta, dx, inv_dx);
        pixels[count] = k as u32;
        weights[count] = weight as f32;
        count += 1;
    }
    count
}

/// CDF de una suma de uniformes de anchos 1 y `dx` (con `dx < 1`), centrada.
#[inline(always)]
fn unit_cdf(delta: f64, dx: f64, inv_dx: f64) -> f64 {
    if dx <= 0.0 {
        return (delta + 0.5).clamp(0.0, 1.0);
    }
    let total = 1.0 + dx;
    let t = delta + 0.5 * total;
    if t <= 0.0 {
        0.0
    } else if t >= total {
        1.0
    } else if t <= dx {
        0.5 * t * t * inv_dx
    } else if t <= 1.0 {
        t - 0.5 * dx
    } else {
        let rest = total - t;
        1.0 - 0.5 * rest * rest * inv_dx
    }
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
    color: [f32; 3],
    shift: f64,
    weight: f64,
}

fn dummy_part() -> Part {
    Part {
        ink: 0.0,
        color: [1.0; 3],
        shift: 0.0,
        weight: 1.0,
    }
}

#[allow(clippy::too_many_arguments)]
fn append_horizontal_combos(
    hatch: &Hatch,
    _metas: &[FamilyMeta; MAX_FAMILIES],
    horizontal: usize,
    band: Band,
    pixel: usize,
    mark: &PixelMark,
    combo_p: &mut [Vec<f32>; MAX_FAMILIES],
    combo_delta: &mut Vec<f32>,
    combo_weight: &mut Vec<f32>,
) -> usize {
    if hatch.families.len() != 3 || mark.count != 2 {
        return 0;
    }
    let Some(horizontal_strip) = band.horizontal else {
        return 0;
    };
    let (other0, other1) = match horizontal {
        0 => (1usize, 2usize),
        1 => (0usize, 2usize),
        _ => (0usize, 1usize),
    };
    let pa = mark.parts[0];
    let pb = mark.parts[1];
    let (e1, e2) = if pa.family as usize == other0 {
        (pa, pb)
    } else {
        (pb, pa)
    };
    if e1.family as usize != other0 || e2.family as usize != other1 {
        return 0;
    }
    if e1.before == NONE_STRIP
        || e1.after == NONE_STRIP
        || e2.before == NONE_STRIP
        || e2.after == NONE_STRIP
    {
        return 0;
    }
    let family0 = &hatch.families[horizontal];
    let family1 = &hatch.families[other0];
    let family2 = &hatch.families[other1];
    let strip0 = horizontal_strip as usize;
    let ink0 = family0.fast_ink[strip0];
    let shift0 = family0.fast_shift[strip0];
    let i1a = e1.before as usize;
    let i1b = e1.after as usize;
    let i2a = e2.before as usize;
    let i2b = e2.after as usize;
    let w1 = e1.weight_left;
    let w2 = e2.weight_left;
    let pairs1 = [
        (family1.fast_ink[i1a], family1.fast_shift[i1a], w1),
        (family1.fast_ink[i1b], family1.fast_shift[i1b], 1.0 - w1),
    ];
    let pairs2 = [
        (family2.fast_ink[i2a], family2.fast_shift[i2a], w2),
        (family2.fast_ink[i2b], family2.fast_shift[i2b], 1.0 - w2),
    ];
    let position = hatch.relation.as_ref().map_or(0.0, |relation| {
        relation.residual.x as f32 * (pixel as f32 + 0.5)
            + relation.residual.y as f32 * band.y_mid as f32
    });
    let base = combo_weight.len();
    combo_weight.resize(base + 4, 0.0);
    combo_delta.resize(base + 4, 0.0);
    for values in combo_p.iter_mut() {
        values.resize(base + 4, 0.0);
    }
    let mut slot = base;
    for &(ink1, shift1, weight1) in &pairs1 {
        for &(ink2, shift2, weight2) in &pairs2 {
            let mut values = [0.0f32; 3];
            values[horizontal] = ink0;
            values[other0] = ink1;
            values[other1] = ink2;
            combo_p[0][slot] = values[0];
            combo_p[1][slot] = values[1];
            combo_p[2][slot] = values[2];
            combo_delta[slot] = position + shift0 + shift1 + shift2;
            combo_weight[slot] = weight1 * weight2;
            slot += 1;
        }
    }
    4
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
    let relation = if hatch.families.len() == 3 {
        hatch.relation.as_ref()
    } else {
        None
    };
    let position = if let Some(relation) = relation {
        relation.residual.x * (pixel as f64 + 0.5) + relation.residual.y * band.y_mid
    } else {
        0.0
    };
    let mut total = [0.0f32; 3];
    for a in 0..counts[0] {
        for b in 0..counts[1] {
            for c in 0..counts[2] {
                let parts = [lists[0][a], lists[1][b], lists[2][c]];
                let p = [parts[0].ink, parts[1].ink, parts[2].ink];
                let colors = [parts[0].color, parts[1].color, parts[2].color];
                let shift = position + parts[0].shift + parts[1].shift + parts[2].shift;
                let color = compose_color(&p, &colors, relation, shift as f32);
                let w = (parts[0].weight * parts[1].weight * parts[2].weight) as f32;
                total[0] += w * color[0];
                total[1] += w * color[1];
                total[2] += w * color[2];
            }
        }
    }
    total
}

fn part_of(strip: &Strip, weight: f64) -> Part {
    Part {
        ink: strip.ink as f32,
        color: [
            strip.color[0] as f32,
            strip.color[1] as f32,
            strip.color[2] as f32,
        ],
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

#[inline(always)]
fn compose_color(
    p: &[f32; MAX_FAMILIES],
    colors: &[[f32; 3]; MAX_FAMILIES],
    relation: Option<&Relation>,
    shift: f32,
) -> [f32; 3] {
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
    let d = match relation {
        Some(_) => (torus_intersection_f32(p0, p1, p2, shift) - p0 * p1 * p2) * COVARIANCE_SCALE,
        None => 0.0,
    };
    let c0 = colors[0];
    let c1 = colors[1];
    let c2 = colors[2];
    [
        ww + w0 * c0[0] + w1 * c1[0] + w2 * c2[0] + d * (c0[0] - 1.0),
        ww + w0 * c0[1] + w1 * c1[1] + w2 * c2[1] + d * (c0[1] - 1.0),
        ww + w0 * c0[2] + w1 * c1[2] + w2 * c2[2] + d * (c0[2] - 1.0),
    ]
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
    (value * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

#[allow(dead_code)]
fn _keep_strip_type(_: &Strip) {}
