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
    /// `x_base` de las fronteras de cada familia, contiguas para situarlas por
    /// columnas.
    transition_x: Vec<Vec<f64>>,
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
    placed: Placements,
}

/// Fronteras visibles de una fila ya situadas, por columnas.
#[derive(Default)]
struct Placements {
    idx: Vec<i32>,
    w0: Vec<f32>,
    w1: Vec<f32>,
    /// Píxeles que avanza `pos`, 1 o 2, más `RIGHT_ONLY` si la frontera solo
    /// toca el píxel siguiente.
    step: Vec<u8>,
}

const RIGHT_ONLY: u8 = 4;

/// Filas de cada franja del reparto entre hilos.
const DYNAMIC_BAND_ROWS: usize = 8;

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
    // Franjas pequeñas repartidas a demanda: los núcleos de eficiencia van
    // más despacio y con un reparto fijo el último en acabar marcaba el tiempo.
    let row_bytes = width * 3;
    let band_rows = DYNAMIC_BAND_ROWS.min(height.div_ceil(threads)).max(1);
    let bands = std::sync::Mutex::new(rgb.chunks_mut(band_rows * row_bytes).enumerate());
    let work = || {
        let mut worker = Worker::new(width);
        loop {
            let next = bands.lock().unwrap().next();
            let Some((band_index, chunk)) = next else {
                break;
            };
            let start_row = band_index * band_rows;
            for (row, slice) in chunk.chunks_exact_mut(row_bytes).enumerate() {
                worker.render_row(&data, start_row + row, slice);
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads.min(height.div_ceil(band_rows)) {
            scope.spawn(work);
        }
        work();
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
    let transition_x = transitions
        .iter()
        .map(|family: &Vec<Transition>| family.iter().map(|transition| transition.x_base).collect())
        .collect();
    FastData {
        width,
        transitions,
        transition_x,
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
        let padded = MARGIN + width + TAIL;
        Self {
            p_a: vec![0.0; padded],
            p_b: vec![0.0; padded],
            wa_r: vec![0.0; padded],
            wa_i: vec![0.0; padded],
            wb_r: vec![0.0; padded],
            wb_i: vec![0.0; padded],
            row_r: vec![0.0; width],
            row_g: vec![0.0; width],
            row_b: vec![0.0; width],
            placed: Placements::default(),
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
        let [first, second] = data.slanted;
        let placed = &mut self.placed;
        let mut row_a = FamilyRow {
            p: &mut self.p_a,
            wr: &mut self.wa_r,
            wi: &mut self.wa_i,
        };
        let mut row_b = FamilyRow {
            p: &mut self.p_b,
            wr: &mut self.wb_r,
            wi: &mut self.wb_i,
        };
        if data.has_relation {
            fill_family::<true>(data, first, band, &mut row_a, placed);
            fill_family::<true>(data, second, band, &mut row_b, placed);
        } else {
            fill_family::<false>(data, first, band, &mut row_a, placed);
            fill_family::<false>(data, second, band, &mut row_b, placed);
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

/// Píxeles de margen a la izquierda de las filas de una familia: una frontera
/// visible puede caer hasta dos píxeles antes del primero.
const MARGIN: usize = 2;
/// Píxeles de relleno a la derecha: el relleno por bloques y la frontera
/// posterior al último píxel escriben ahí sin comprobar límites.
const TAIL: usize = FILL_BLOCK + 4;
/// Valores escritos de una vez al rellenar entre fronteras.
const FILL_BLOCK: usize = 8;

/// Coberturas de una familia en la fila; `row` empieza `MARGIN` píxeles antes
/// del primero.
///
/// Cada frontera toca uno o dos píxeles. Primero se sitúan todas, sin ramas,
/// porque la posición de la frontera dentro del píxel es imprevisible; luego
/// se escriben siempre dos píxeles y el relleno va por bloques fijos. El
/// resultado es el mismo que escribir solo los píxeles de cada caso: lo que
/// se escribe de más queda a la derecha de `pos` y una frontera o un relleno
/// posterior lo sobrescribe.
fn fill_family<const REL: bool>(
    data: &FastData,
    family: usize,
    band: Band,
    row: &mut FamilyRow<'_>,
    placed: &mut Placements,
) {
    let width = data.width as i64;
    let geometry = data.geometry[family];
    let y_mid = band.y_mid;
    let offset = geometry.offset_slope * y_mid;
    let strips = &data.strips[family];
    let w_probe = -geometry.nx + geometry.ny * y_mid;
    let probe = w_probe + geometry.nx * 1e-12 * (1.0 + w_probe.abs());
    let initial = find_active_strip(strips, probe);
    let table = &data.harmonic[family];
    let last = table.len() - 1;
    let mut ink = initial.map_or(0.0, |index| data.fast_ink[family][index as usize]);
    let mut w = if REL {
        initial.map_or([0.0, 0.0], |index| table[(index as usize).min(last)])
    } else {
        [0.0, 0.0]
    };
    let edge = EdgeShape::new(geometry.ny.abs() * band.h / geometry.u);
    let transitions = &data.transitions[family];
    let start = transitions.partition_point(|transition| transition.x_base + offset <= -1.0);
    let limit = data.width as f64 + 2.0;
    let stop = start
        + transitions[start..].partition_point(|transition| transition.x_base + offset < limit);
    let visible = &transitions[start..stop];
    edge.place_all(&data.transition_x[family][start..stop], offset, placed);
    // Índices desplazados `MARGIN`: el píxel `x` está en `x + MARGIN`.
    let mut pos = 0usize;
    for (k, transition) in visible.iter().enumerate() {
        let idx = i64::from(placed.idx[k]);
        if idx > width {
            break;
        }
        let at = (idx + MARGIN as i64) as usize;
        row.fill_blocks::<REL>(pos, at, ink, w);
        let filled = pos <= at;
        let step = placed.step[k];
        let edge = PlacedEdge {
            right_only: step & RIGHT_ONLY != 0,
            w0: placed.w0[k],
            w1: placed.w1[k],
        };
        row.write_edge::<REL>(at, &edge, filled, transition, ink, w);
        pos = at + usize::from(step & 3);
        ink = transition.ink_right;
        if REL {
            w = transition.w_right;
        }
    }
    let end = data.width + MARGIN;
    if pos < end {
        row.fill::<REL>(pos..end, ink, w);
    }
}

/// Forma de la huella de un píxel sobre una frontera inclinada: un trapecio
/// de base `1 + dx`.
#[derive(Clone, Copy)]
struct EdgeShape {
    dx: f64,
    inv_dx: f64,
    radius: f64,
    total: f64,
}

/// Dónde cae una frontera: pesos del lado izquierdo en el píxel `idx` y en el
/// siguiente, y cuántos píxeles avanza `pos`.
#[derive(Clone, Copy)]
struct PlacedEdge {
    /// La frontera solo toca `idx + 1`: `idx` queda con el valor vigente si el
    /// relleno lo cubrió, o con el que ya tenía.
    right_only: bool,
    w0: f32,
    w1: f32,
}

impl EdgeShape {
    fn new(dx: f64) -> Self {
        Self {
            dx,
            inv_dx: if dx > 0.0 { 1.0 / dx } else { 0.0 },
            radius: 0.5 * (1.0 + dx),
            total: 1.0 + dx,
        }
    }

    /// Sitúa las fronteras `xs + offset`, sin ramas y en columnas: así el
    /// relleno de la familia cuesta una cuarta parte menos que decidiendo
    /// caso por caso.
    fn place_all(&self, xs: &[f64], offset: f64, out: &mut Placements) {
        let count = xs.len();
        out.idx.resize(count, 0);
        out.w0.resize(count, 0.0);
        out.w1.resize(count, 0.0);
        out.step.resize(count, 0);
        let (idx, w0, w1, step) = (
            &mut out.idx[..count],
            &mut out.w0[..count],
            &mut out.w1[..count],
            &mut out.step[..count],
        );
        for k in 0..count {
            let x = xs[k] + offset;
            let floor = (x - 0.5).floor();
            let frac = x - (floor + 0.5);
            let right = frac >= self.radius;
            let left = !right && frac <= 1.0 - self.radius;
            let delta = if right { frac - 1.0 } else { frac };
            let single = unit_cdf(delta, self.dx, self.inv_dx) as f32;
            let t_low = frac + 0.5 * self.total - 1.0;
            let rest = self.dx - t_low;
            let split0 = (1.0 - 0.5 * rest * rest * self.inv_dx) as f32;
            let split1 = (0.5 * t_low * t_low * self.inv_dx) as f32;
            w0[k] = if right {
                1.0
            } else if left {
                single
            } else {
                split0
            };
            w1[k] = if right {
                single
            } else if left {
                0.0
            } else {
                split1
            };
            idx[k] = floor as i32;
            step[k] = if right {
                RIGHT_ONLY | 2
            } else if left {
                1
            } else {
                2
            };
        }
    }
}

/// Tinta y armónico (real e imaginario) de una familia a lo largo de la fila.
struct FamilyRow<'a> {
    p: &'a mut [f32],
    wr: &'a mut [f32],
    wi: &'a mut [f32],
}

impl FamilyRow<'_> {
    /// Rellena `range` con la tinta y el armónico vigentes entre dos fronteras.
    #[inline(always)]
    fn fill<const REL: bool>(&mut self, range: std::ops::Range<usize>, ink: f32, w: [f32; 2]) {
        self.p[range.clone()].fill(ink);
        if REL {
            self.wr[range.clone()].fill(w[0]);
            self.wi[range].fill(w[1]);
        }
    }

    /// Rellena desde `from` hasta pasado `to` por bloques fijos; lo que pasa
    /// de `to` queda a la derecha de `pos` y se sobrescribe después. El primer
    /// bloque se escribe siempre: casi todos los tramos caben en él.
    #[inline(always)]
    fn fill_blocks<const REL: bool>(&mut self, from: usize, to: usize, ink: f32, w: [f32; 2]) {
        self.fill::<REL>(from..from + FILL_BLOCK, ink, w);
        let mut at = from + FILL_BLOCK;
        while at < to {
            self.fill::<REL>(at..at + FILL_BLOCK, ink, w);
            at += FILL_BLOCK;
        }
    }

    /// Escribe los dos píxeles de una frontera. Si la frontera solo toca
    /// `idx + 1`, `idx` vale lo vigente si el relleno lo cubrió (`filled`) y
    /// lo ya escrito si no. Si solo toca `idx`, `idx + 1` recibe el valor de
    /// la derecha, que algo posterior sobrescribe.
    #[inline(always)]
    fn write_edge<const REL: bool>(
        &mut self,
        at: usize,
        placed: &PlacedEdge,
        filled: bool,
        edge: &Transition,
        ink: f32,
        w: [f32; 2],
    ) {
        let w1 = placed.w1;
        let right1 = 1.0 - w1;
        pick(
            &mut self.p[at],
            placed,
            filled,
            ink,
            edge.ink_left,
            edge.ink_right,
        );
        self.p[at + 1] = w1 * edge.ink_left + right1 * edge.ink_right;
        if REL {
            let (left, right) = (edge.w_left, edge.w_right);
            pick(&mut self.wr[at], placed, filled, w[0], left[0], right[0]);
            pick(&mut self.wi[at], placed, filled, w[1], left[1], right[1]);
            self.wr[at + 1] = left[0] * w1 + right[0] * right1;
            self.wi[at + 1] = left[1] * w1 + right[1] * right1;
        }
    }
}

/// Valor de `slot` en el píxel `idx` de una frontera: la mezcla con el peso
/// `w0` del lado izquierdo o, si la frontera no lo toca, lo vigente o lo ya
/// escrito.
#[inline(always)]
fn pick(slot: &mut f32, placed: &PlacedEdge, filled: bool, current: f32, left: f32, right: f32) {
    let blended = placed.w0 * left + (1.0 - placed.w0) * right;
    let kept = if filled { current } else { *slot };
    *slot = if placed.right_only { kept } else { blended };
}

#[inline(always)]
fn unit_cdf(delta: f64, dx: f64, inv_dx: f64) -> f64 {
    let total = 1.0 + dx;
    let t = delta + 0.5 * total;
    let q_low = 0.5 * t * t * inv_dx;
    let q_mid = t - 0.5 * dx;
    let rest = total - t;
    let q_high = 1.0 - 0.5 * rest * rest * inv_dx;
    // Selecciones en vez de multiplicar por 0 o 1: mismo valor y se vectoriza.
    let low_value = if t <= dx { q_low } else { q_mid };
    if t <= 1.0 { low_value } else { q_high }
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
    colors: [[f32; 3]; MAX_FAMILIES],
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
    // Copias locales: las escrituras de la fila no pueden tocarlas y el
    // compilador las deja en registros.
    let colors = data.colors;
    let width = data.width;
    let pixels = &mut out.as_chunks_mut::<3>().0[..width];
    let phase_cos = &data.phase_cos[..width];
    let phase_sin = &data.phase_sin[..width];
    let row = MARGIN..MARGIN + width;
    let (p_a, p_b) = (&worker.p_a[row.clone()], &worker.p_b[row.clone()]);
    let (wa_r, wa_i) = (&worker.wa_r[row.clone()], &worker.wa_i[row.clone()]);
    let (wb_r, wb_i) = (&worker.wb_r[row.clone()], &worker.wb_i[row]);
    macro_rules! run {
        ($h:literal) => {
            for x in 0..width {
                let mut wa = [0.0f32; 2];
                let mut wb = [0.0f32; 2];
                let mut phase = [1.0f32, 0.0f32];
                if REL {
                    wa = [wa_r[x], wa_i[x]];
                    wb = [wb_r[x], wb_i[x]];
                    phase = [phase_cos[x], phase_sin[x]];
                }
                let color =
                    compose_pixel::<$h, REL>(colors, &constants, p_a[x], p_b[x], wa, wb, phase);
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
    // Copias locales: las escrituras de la fila no pueden tocarlas y el
    // compilador las deja en registros.
    let colors = data.colors;
    let width = data.width;
    let phase_cos = &data.phase_cos[..width];
    let phase_sin = &data.phase_sin[..width];
    let row = MARGIN..MARGIN + width;
    let (p_a, p_b) = (&worker.p_a[row.clone()], &worker.p_b[row.clone()]);
    let (wa_r, wa_i) = (&worker.wa_r[row.clone()], &worker.wa_i[row.clone()]);
    let (wb_r, wb_i) = (&worker.wb_r[row.clone()], &worker.wb_i[row]);
    macro_rules! run {
        ($h:literal) => {
            for x in 0..width {
                let mut wa = [0.0f32; 2];
                let mut wb = [0.0f32; 2];
                let mut phase = [1.0f32, 0.0f32];
                if REL {
                    wa = [wa_r[x], wa_i[x]];
                    wb = [wb_r[x], wb_i[x]];
                    phase = [phase_cos[x], phase_sin[x]];
                }
                let color =
                    compose_pixel::<$h, REL>(colors, &constants, p_a[x], p_b[x], wa, wb, phase);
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
