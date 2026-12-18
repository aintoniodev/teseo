//! Dibujo rápido de una trama reconocida: coberturas por fila y corrección
//! de fases de Fourier.
//!
//! Por cada fila y banda horizontal se calcula el área de tinta de cada
//! familia inclinada en cada píxel y su coeficiente armónico (magnitud y fase).
//! La composición recorre la fila sin ramas, con el color base multilineal y
//! el primer armónico de la covariación del toro, que reproduce la mezcla de
//! estados en las fronteras al ser multilineal en cada familia.

#[path = "fast_fallback.rs"]
mod fallback;

use super::{Hatch, MAX_FAMILIES, Relation};
use crate::image::Image;
use crate::pool;

const EPS: f64 = 1e-12;
/// Atenuación leve del término de correlación entre familias.
const COVARIANCE_SCALE: f32 = 0.99;
const NONE_STRIP: u32 = u32::MAX;

/// Frontera de una familia en x creciente: `x = x_base + offset(y)`.
#[derive(Clone, Copy)]
struct Transition {
    x_base: f64,
    ink_left: f32,
    ink_right: f32,
    w_left: [f32; 2],
    w_right: [f32; 2],
}

#[derive(Clone, Copy)]
struct FamilyGeometry {
    nx: f64,
    ny: f64,
    offset_slope: f64,
    u: f64,
}

#[derive(Clone, Copy)]
struct Band {
    y_mid: f64,
    h: f64,
    horizontal: Option<u32>,
}

struct FastData {
    width: usize,
    transitions: Vec<Vec<Transition>>,
    geometry: [FamilyGeometry; MAX_FAMILIES],
    horizontal: usize,
    slanted: [usize; 2],
    colors: [[f32; 3]; MAX_FAMILIES],
    residual_y: f32,
    has_relation: bool,
    fast_ink: Vec<Vec<f32>>,
    harmonic: Vec<Vec<[f32; 2]>>,
    strips: Vec<Vec<StripBounds>>,
    phase_cos: Vec<f32>,
    phase_sin: Vec<f32>,
}

#[derive(Clone, Copy)]
struct StripBounds {
    lo: f64,
    hi: f64,
}

struct Worker {
    p_a: Vec<f32>,
    p_b: Vec<f32>,
    wa_r: Vec<f32>,
    wa_i: Vec<f32>,
    wb_r: Vec<f32>,
    wb_i: Vec<f32>,
    row_r: Vec<f32>,
    row_g: Vec<f32>,
    row_b: Vec<f32>,
}

/// Dibuja la trama por el camino rápido de coberturas.
pub(super) fn render_fast(hatch: &Hatch) -> Image {
    if !phases_synchronized(hatch) {
        return fallback::render_fast(hatch);
    }
    render_fast_with(hatch, None)
}

/// Comprueba que todas las franjas de cada familia comparten la fase de su
/// guion (con la tolerancia de redondeo a `f32` del reconocimiento).
pub(super) fn phases_synchronized(hatch: &Hatch) -> bool {
    for family in &hatch.families {
        let Some(first) = family.strips.first() else {
            continue;
        };
        let reference = first.start;
        for strip in &family.strips[1..] {
            let mut delta = (strip.start - reference).rem_euclid(1.0);
            if delta > 0.5 {
                delta -= 1.0;
            }
            if delta.abs() > 1e-4 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
pub(super) fn render_fast_single(hatch: &Hatch) -> Image {
    if !phases_synchronized(hatch) {
        return fallback::render_fast_single(hatch);
    }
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
    let data = build_fast_data(hatch);
    let mut rgb = vec![0u8; width * height * 3];
    let threads = force_threads.unwrap_or_else(pool::thread_count);
    if threads <= 1 || height <= 8 {
        let mut worker = Worker::new(width);
        for row in 0..height {
            worker.render_row(&data, row, &mut rgb[row * width * 3..(row + 1) * width * 3]);
        }
        return Image {
            width: hatch.width,
            height: hatch.height,
            rgb,
        };
    }
    let rows_per = height.div_ceil(threads).max(1);
    let row_bytes = width * 3;
    std::thread::scope(|scope| {
        for (chunk_index, chunk) in rgb.chunks_mut(rows_per * row_bytes).enumerate() {
            let start_row = chunk_index * rows_per;
            let rows = chunk.len() / row_bytes;
            let data = &data;
            scope.spawn(move || {
                let mut worker = Worker::new(width);
                for row in 0..rows {
                    let slice = &mut chunk[row * row_bytes..(row + 1) * row_bytes];
                    worker.render_row(data, start_row + row, slice);
                }
            });
        }
    });
    Image {
        width: hatch.width,
        height: hatch.height,
        rgb,
    }
}

fn build_fast_data(hatch: &Hatch) -> FastData {
    let has_relation = hatch.relation.is_some();
    let mut transitions = Vec::with_capacity(hatch.families.len());
    let mut geometry = [FamilyGeometry {
        nx: 0.0,
        ny: 0.0,
        offset_slope: 0.0,
        u: 1.0,
    }; MAX_FAMILIES];
    let mut colors = [[1.0f32; 3]; MAX_FAMILIES];
    let mut fast_ink = Vec::with_capacity(hatch.families.len());
    let mut harmonic = Vec::with_capacity(hatch.families.len());
    let mut strips = Vec::with_capacity(hatch.families.len());
    let mut horizontal = 0usize;
    let mut horizontal_found = false;
    for (index, family) in hatch.families.iter().enumerate() {
        let nx = family.normal.x;
        let ny = family.normal.y;
        let is_horizontal = nx.abs() < 1e-12;
        if is_horizontal && !horizontal_found {
            horizontal = index;
            horizontal_found = true;
        }
        geometry[index] = FamilyGeometry {
            nx,
            ny,
            offset_slope: -ny * family.inv_nx,
            u: nx.abs().max(1e-30),
        };
        let strip = &family.strips[0];
        colors[index] = [
            strip.color[0] as f32,
            strip.color[1] as f32,
            strip.color[2] as f32,
        ];
        fast_ink.push(family.fast_ink.clone());
        let mut by_strip = Vec::with_capacity(family.strips.len() + 1);
        let pi = std::f64::consts::PI;
        for strip in &family.strips {
            let p = strip.ink;
            let phase = strip.relation_shift;
            let amplitude = (pi * p).sin() / pi;
            let angle = 2.0 * pi * phase - pi * p;
            by_strip.push([
                (amplitude * angle.cos()) as f32,
                (amplitude * angle.sin()) as f32,
            ]);
        }
        by_strip.push([0.0, 0.0]);
        harmonic.push(by_strip);
        strips.push(
            family
                .strips
                .iter()
                .map(|strip| StripBounds {
                    lo: strip.lo,
                    hi: strip.hi,
                })
                .collect(),
        );
    }
    for (index, family) in hatch.families.iter().enumerate() {
        transitions.push(build_transitions(family, &harmonic[index]));
    }
    let slanted = if horizontal == 0 {
        [1, 2]
    } else if horizontal == 1 {
        [0, 2]
    } else {
        [0, 1]
    };
    let (residual_x, residual_y) = hatch
        .relation
        .as_ref()
        .map_or((0.0, 0.0), |relation: &Relation| {
            (relation.residual.x as f32, relation.residual.y as f32)
        });
    let width = hatch.width as usize;
    let mut phase_cos = vec![1.0f32; width];
    let mut phase_sin = vec![0.0f32; width];
    if has_relation {
        for x in 0..width {
            let theta = 2.0 * std::f64::consts::PI * f64::from(residual_x) * (x as f64 + 0.5);
            phase_cos[x] = theta.cos() as f32;
            phase_sin[x] = theta.sin() as f32;
        }
    }
    FastData {
        width,
        transitions,
        geometry,
        horizontal,
        slanted,
        colors,
        residual_y,
        has_relation,
        fast_ink,
        harmonic,
        strips,
        phase_cos,
        phase_sin,
    }
}

fn build_transitions(family: &super::Family, harmonic: &[[f32; 2]]) -> Vec<Transition> {
    let nx = family.normal.x;
    let inv_nx = family.inv_nx;
    if nx.abs() < 1e-12 {
        return Vec::new();
    }
    let mut transitions: Vec<Transition> = Vec::with_capacity(family.bounds.len() / 2 + 1);
    let bounds = &family.bounds;
    let mut active = NONE_STRIP;
    let mut index = 0usize;
    let last = harmonic.len() - 1;
    let harmonic_at = |strip: u32| harmonic[(strip as usize).min(last)];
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
            transitions.push(Transition {
                x_base: b * inv_nx,
                ink_left: strip_ink(family, left),
                ink_right: strip_ink(family, right),
                w_left: harmonic_at(left),
                w_right: harmonic_at(right),
            });
        }
        active = after;
        index = next;
    }
    if nx < 0.0 {
        transitions.reverse();
    }
    transitions
}

#[inline]
fn strip_ink(family: &super::Family, strip: u32) -> f32 {
    if strip == NONE_STRIP {
        0.0
    } else {
        family.fast_ink[strip as usize]
    }
}

impl Worker {
    fn new(width: usize) -> Self {
        Self {
            p_a: vec![0.0; width],
            p_b: vec![0.0; width],
            wa_r: vec![0.0; width],
            wa_i: vec![0.0; width],
            wb_r: vec![0.0; width],
            wb_i: vec![0.0; width],
            row_r: vec![0.0; width],
            row_g: vec![0.0; width],
            row_b: vec![0.0; width],
        }
    }

    fn render_row(&mut self, data: &FastData, row: usize, out: &mut [u8]) {
        let width = data.width;
        let y0 = row as f64;
        let mut bands = [Band {
            y_mid: y0 + 0.5,
            h: 1.0,
            horizontal: None,
        }; 4];
        let band_count = collect_bands(data, y0, &mut bands);
        let direct = band_count == 1 && (bands[0].h - 1.0).abs() <= EPS;
        let full_band = Band {
            y_mid: row as f64 + 0.5,
            h: 1.0,
            horizontal: None,
        };
        self.fill_band(data, full_band);
        if direct {
            let band = bands[0];
            if data.has_relation {
                compose_row::<true>(data, band, self, out);
            } else {
                compose_row::<false>(data, band, self, out);
            }
            return;
        }
        self.row_r.fill(0.0);
        self.row_g.fill(0.0);
        self.row_b.fill(0.0);
        for band in &bands[..band_count] {
            self.accumulate_band(data, *band);
        }
        finish_row_bytes(&self.row_r, &self.row_g, &self.row_b, width, out);
    }

    fn fill_band(&mut self, data: &FastData, band: Band) {
        let width = data.width;
        let relation = data.has_relation;
        let first = data.slanted[0];
        let second = data.slanted[1];
        let (pl, pr) = (&mut self.p_a[..width], &mut self.p_b[..width]);
        let (al, ai, bl, bi) = (
            &mut self.wa_r[..width],
            &mut self.wa_i[..width],
            &mut self.wb_r[..width],
            &mut self.wb_i[..width],
        );
        if relation {
            fill_family::<true>(data, first, band, pl, al, ai);
            fill_family::<true>(data, second, band, pr, bl, bi);
        } else {
            fill_family::<false>(data, first, band, pl, al, ai);
            fill_family::<false>(data, second, band, pr, bl, bi);
        }
    }

    fn accumulate_band(&mut self, data: &FastData, band: Band) {
        let weight = band.h as f32;
        if data.has_relation {
            accumulate_row::<true>(data, band, self, weight);
        } else {
            accumulate_row::<false>(data, band, self, weight);
        }
    }
}

fn collect_bands(data: &FastData, y0: f64, bands: &mut [Band]) -> usize {
    let horizontal = data.horizontal;
    let family_ny = data.geometry[horizontal].ny;
    let strips = &data.strips[horizontal];
    if strips.is_empty() {
        bands[0] = Band {
            y_mid: y0 + 0.5,
            h: 1.0,
            horizontal: None,
        };
        return 1;
    }
    let mut w_lo = family_ny * y0;
    let mut w_hi = family_ny * (y0 + 1.0);
    if w_lo > w_hi {
        std::mem::swap(&mut w_lo, &mut w_hi);
    }
    let mut cuts = [y0, y0 + 1.0, y0 + 1.0, y0 + 1.0, y0 + 1.0, y0 + 1.0];
    let mut cut_count = 2usize;
    let start = strips.partition_point(|strip| strip.lo <= w_lo);
    let mut index = start.saturating_sub(1);
    while index < strips.len() && strips[index].lo < w_hi && cut_count + 2 <= cuts.len() {
        let strip = &strips[index];
        for b in [strip.lo, strip.hi] {
            let y = b / family_ny;
            if y > y0 + 1e-12 && y < y0 + 1.0 - 1e-12 && cut_count < cuts.len() {
                cuts[cut_count] = y;
                cut_count += 1;
            }
        }
        index += 1;
    }
    cuts[..cut_count].sort_by(|a, b| a.total_cmp(b));
    let mut count = 0usize;
    for pair in cuts[..cut_count].windows(2) {
        let a = pair[0];
        let b = pair[1];
        if b - a <= 1e-12 {
            continue;
        }
        let y_mid = 0.5 * (a + b);
        let strip = find_active_strip(strips, family_ny * y_mid);
        bands[count] = Band {
            y_mid,
            h: b - a,
            horizontal: strip,
        };
        count += 1;
    }
    count.max(1)
}

fn find_active_strip(strips: &[StripBounds], b: f64) -> Option<u32> {
    let index = strips.partition_point(|strip| strip.lo <= b);
    if index > 0 && b < strips[index - 1].hi {
        Some((index - 1) as u32)
    } else {
        None
    }
}

fn fill_family<const REL: bool>(
    data: &FastData,
    family: usize,
    band: Band,
    p: &mut [f32],
    wr: &mut [f32],
    wi: &mut [f32],
) {
    let width = data.width;
    let width_i = width as i64;
    let geometry = data.geometry[family];
    let y_mid = band.y_mid;
    let offset = geometry.offset_slope * y_mid;
    let strips = &data.strips[family];
    let w_probe = -geometry.nx + geometry.ny * y_mid;
    let probe = w_probe + geometry.nx * 1e-12 * (1.0 + w_probe.abs());
    let initial = find_active_strip(strips, probe);
    let table = &data.harmonic[family];
    let last = table.len() - 1;
    let mut current_ink = initial.map_or(0.0, |index| data.fast_ink[family][index as usize]);
    let mut current_w = if REL {
        initial.map_or([0.0, 0.0], |index| table[(index as usize).min(last)])
    } else {
        [0.0, 0.0]
    };
    let dx = geometry.ny.abs() * band.h / geometry.u;
    let inv_dx = if dx > 0.0 { 1.0 / dx } else { 0.0 };
    let radius = 0.5 * (1.0 + dx);
    let total = 1.0 + dx;
    let transitions = &data.transitions[family];
    let start = transitions.partition_point(|transition| transition.x_base + offset <= -1.0);
    let mut pos = 0usize;
    for transition in &transitions[start..] {
        let x = transition.x_base + offset;
        if pos >= width {
            break;
        }
        let idx = (x - 0.5).floor() as i64;
        let frac = x - (idx as f64 + 0.5);
        let (raw_lo, raw_hi) = if frac >= radius {
            (idx + 1, idx + 1)
        } else if frac <= 1.0 - radius {
            (idx, idx)
        } else {
            (idx, idx + 1)
        };
        if raw_hi < 0 {
            current_ink = transition.ink_right;
            if REL {
                current_w = transition.w_right;
            }
            continue;
        }
        if raw_lo > width_i - 1 {
            break;
        }
        let lo_c = raw_lo.max(0) as usize;
        let hi_c = raw_hi.min(width_i - 1) as usize;
        if pos < lo_c {
            if REL {
                let w0 = current_w[0];
                let w1 = current_w[1];
                for (((value, w_r), w_i), _) in p[pos..lo_c]
                    .iter_mut()
                    .zip(wr[pos..lo_c].iter_mut())
                    .zip(wi[pos..lo_c].iter_mut())
                    .zip(0..)
                {
                    *value = current_ink;
                    *w_r = w0;
                    *w_i = w1;
                }
            } else {
                for value in &mut p[pos..lo_c] {
                    *value = current_ink;
                }
            }
        }
        if raw_lo == raw_hi {
            let delta = if raw_lo == idx { frac } else { frac - 1.0 };
            let weight = unit_cdf(delta, dx, inv_dx);
            let wl = weight as f32;
            let right = 1.0 - wl;
            let left_ink = transition.ink_left;
            let right_ink = transition.ink_right;
            p[lo_c] = wl * left_ink + right * right_ink;
            if REL {
                wr[lo_c] = transition.w_left[0] * wl + transition.w_right[0] * right;
                wi[lo_c] = transition.w_left[1] * wl + transition.w_right[1] * right;
            }
        } else {
            let t_low = frac + 0.5 * total - 1.0;
            let rest = dx - t_low;
            let w0 = (1.0 - 0.5 * rest * rest * inv_dx) as f32;
            let w1 = (0.5 * t_low * t_low * inv_dx) as f32;
            let left_ink = transition.ink_left;
            let right_ink = transition.ink_right;
            if raw_lo >= 0 {
                let index = raw_lo as usize;
                p[index] = w0 * left_ink + (1.0 - w0) * right_ink;
                if REL {
                    wr[index] = transition.w_left[0] * w0 + transition.w_right[0] * (1.0 - w0);
                    wi[index] = transition.w_left[1] * w0 + transition.w_right[1] * (1.0 - w0);
                }
            }
            if raw_hi < width_i {
                let index = raw_hi as usize;
                p[index] = w1 * left_ink + (1.0 - w1) * right_ink;
                if REL {
                    wr[index] = transition.w_left[0] * w1 + transition.w_right[0] * (1.0 - w1);
                    wi[index] = transition.w_left[1] * w1 + transition.w_right[1] * (1.0 - w1);
                }
            }
        }
        pos = hi_c + 1;
        current_ink = transition.ink_right;
        if REL {
            current_w = transition.w_right;
        }
    }
    if pos < width {
        for value in &mut p[pos..width] {
            *value = current_ink;
        }
        if REL {
            for value in &mut wr[pos..width] {
                *value = current_w[0];
            }
            for value in &mut wi[pos..width] {
                *value = current_w[1];
            }
        }
    }
}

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

struct RowConstants {
    horizontal_ink: f32,
    horizontal_w: [f32; 2],
}

fn row_constants(data: &FastData, band: Band) -> RowConstants {
    let horizontal = data.horizontal;
    let strip = band.horizontal;
    let horizontal_ink = strip.map_or(0.0, |index| data.fast_ink[horizontal][index as usize]);
    let raw = strip.map_or([0.0, 0.0], |index| {
        data.harmonic[horizontal][index as usize]
    });
    let theta = 2.0 * std::f64::consts::PI * f64::from(data.residual_y) * band.y_mid;
    let (sin_y, cos_y) = (theta.sin() as f32, theta.cos() as f32);
    let horizontal_w = [
        raw[0] * cos_y - raw[1] * sin_y,
        raw[0] * sin_y + raw[1] * cos_y,
    ];
    RowConstants {
        horizontal_ink,
        horizontal_w,
    }
}

#[inline(always)]
fn compose_pixel<const H: usize, const REL: bool>(
    data: &FastData,
    constants: &RowConstants,
    a: f32,
    b: f32,
    wa: [f32; 2],
    wb: [f32; 2],
    phase: [f32; 2],
) -> [f32; 3] {
    let horizontal_ink = constants.horizontal_ink;
    let horizontal_w = constants.horizontal_w;
    let (p0, p1, p2) = if H == 0 {
        (horizontal_ink, a, b)
    } else if H == 1 {
        (a, horizontal_ink, b)
    } else {
        (a, b, horizontal_ink)
    };
    let colors = data.colors;
    let c0 = colors[0];
    let c1 = colors[1];
    let c2 = colors[2];
    let mut r;
    let mut g;
    let mut bl;
    if H == 0 {
        let q0 = 1.0 - p0;
        let base0 = q0 + p0 * c0[0];
        let base1 = q0 + p0 * c0[1];
        let base2 = q0 + p0 * c0[2];
        let q2 = 1.0 - p2;
        let t0 = base0 + p1 * (c1[0] - base0);
        let t1 = base1 + p1 * (c1[1] - base1);
        let t2 = base2 + p1 * (c1[2] - base2);
        r = q2 * t0 + p2 * c2[0];
        g = q2 * t1 + p2 * c2[1];
        bl = q2 * t2 + p2 * c2[2];
    } else {
        let q0 = 1.0 - p0;
        let q1 = 1.0 - p1;
        let q2 = 1.0 - p2;
        let ww = q0 * q1 * q2;
        let w0 = p0 * q1 * q2;
        let w1 = p1 * q2;
        r = ww + w0 * c0[0] + w1 * c1[0] + p2 * c2[0];
        g = ww + w0 * c0[1] + w1 * c1[1] + p2 * c2[1];
        bl = ww + w0 * c0[2] + w1 * c1[2] + p2 * c2[2];
    }
    if REL {
        let ar = wa[0] * wb[0] - wa[1] * wb[1];
        let ai = wa[0] * wb[1] + wa[1] * wb[0];
        let qr = ar * horizontal_w[0] - ai * horizontal_w[1];
        let qi = ar * horizontal_w[1] + ai * horizontal_w[0];
        let corr = 2.0 * (qr * phase[0] - qi * phase[1]);
        let e0 = COVARIANCE_SCALE * (c0[0] - 1.0);
        let e1 = COVARIANCE_SCALE * (c0[1] - 1.0);
        let e2 = COVARIANCE_SCALE * (c0[2] - 1.0);
        r += corr * e0;
        g += corr * e1;
        bl += corr * e2;
    }
    [r, g, bl]
}

fn compose_row<const REL: bool>(data: &FastData, band: Band, worker: &Worker, out: &mut [u8]) {
    let constants = row_constants(data, band);
    let width = data.width;
    let pixels = out.as_chunks_mut::<3>().0;
    let phase_cos = &data.phase_cos;
    let phase_sin = &data.phase_sin;
    macro_rules! run {
        ($h:literal) => {
            for x in 0..width {
                let mut wa = [0.0f32; 2];
                let mut wb = [0.0f32; 2];
                let mut phase = [1.0f32, 0.0f32];
                if REL {
                    wa = [worker.wa_r[x], worker.wa_i[x]];
                    wb = [worker.wb_r[x], worker.wb_i[x]];
                    phase = [phase_cos[x], phase_sin[x]];
                }
                let color = compose_pixel::<$h, REL>(
                    data,
                    &constants,
                    worker.p_a[x],
                    worker.p_b[x],
                    wa,
                    wb,
                    phase,
                );
                pixels[x] = [quantize(color[0]), quantize(color[1]), quantize(color[2])];
            }
        };
    }
    match data.horizontal {
        0 => run!(0),
        1 => run!(1),
        _ => run!(2),
    }
}

fn accumulate_row<const REL: bool>(data: &FastData, band: Band, worker: &mut Worker, weight: f32) {
    let constants = row_constants(data, band);
    let width = data.width;
    let phase_cos = &data.phase_cos;
    let phase_sin = &data.phase_sin;
    macro_rules! run {
        ($h:literal) => {
            for x in 0..width {
                let mut wa = [0.0f32; 2];
                let mut wb = [0.0f32; 2];
                let mut phase = [1.0f32, 0.0f32];
                if REL {
                    wa = [worker.wa_r[x], worker.wa_i[x]];
                    wb = [worker.wb_r[x], worker.wb_i[x]];
                    phase = [phase_cos[x], phase_sin[x]];
                }
                let color = compose_pixel::<$h, REL>(
                    data,
                    &constants,
                    worker.p_a[x],
                    worker.p_b[x],
                    wa,
                    wb,
                    phase,
                );
                worker.row_r[x] += color[0] * weight;
                worker.row_g[x] += color[1] * weight;
                worker.row_b[x] += color[2] * weight;
            }
        };
    }
    match data.horizontal {
        0 => run!(0),
        1 => run!(1),
        _ => run!(2),
    }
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
