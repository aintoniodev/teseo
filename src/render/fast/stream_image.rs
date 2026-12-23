//! Reducción de imágenes Flate mientras se descomprimen.
//!
//! Cuando la imagen está alineada con los ejes de píxeles (con espejos y
//! giros de 90°), el peso de cada píxel de la imagen en cada píxel del
//! resultado es el producto de un peso en cada eje. Los pesos se guardan en
//! coma fija y todas las sumas son enteras, así que el resultado no depende
//! del orden de llegada de los trozos ni del número de hilos.

use crate::error::Error;
use crate::filters::{Predictor, inflate_predicted, salvage_predicted};

/// El de las marcas: lo que no se ha podido leer no destapa nada.
const DAMAGED_GRAY: u8 = 191;
/// Bytes de imagen que se reconstruyen como mucho de una cortada.
const SALVAGE_LIMIT: u64 = 128 << 20;
/// Lo que puede dar de sí como mucho un byte de Flate: lo leído que no llega
/// a justificar el tamaño no se rellena.
const DEFLATE_RATIO: u64 = 1032;
use crate::geom::Matrix;
use crate::image::Image;
use crate::scene::{Blend, Cut, ImageData, ImageSource, Op, Scene};
use crate::source::Source;
use crate::view::View;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::Instant;

mod over_budget;
mod placed;
#[cfg(test)]
mod predicted_tests;

/// Bits fraccionarios de los pesos. El producto de dos pesos máximos suma
/// como mucho `4 * 255 * WEIGHT_SCALE^2 = 4,59e18 < u64::MAX`; el margen
/// cubre el redondeo de hasta `2 * WEIGHT_SCALE` pesos por eje.
const WEIGHT_BITS: u32 = 26;
const WEIGHT_ONE: u64 = 1 << WEIGHT_BITS;
const WEIGHT_SCALE: f64 = WEIGHT_ONE as f64;
/// Dimensión máxima de la imagen que sigue teniendo peso distinto de cero.
const MAX_SOURCE_DIM: usize = 1 << (WEIGHT_BITS + 1);
/// Tope de `max_total * 255` para acumular una fila en `u32`, con margen
/// para los dos píxeles de borde de cada racha.
const NARROW_LIMIT: u64 = (u32::MAX as u64 - 1024) / 255;
/// La suma de pesos de un eje, ya redondeados, es como mucho 2 * WEIGHT_ONE
/// (el área de la textura es 1 y el error de redondeo, 0.5 por cada uno de
/// los `MAX_SOURCE_DIM` píxeles). Por tanto el numerador de un canal y los
/// búferes de fila agrupados no pasan de `255 * (2 * WEIGHT_ONE)^2`.
const _: () = assert!(255u64 * 4 * WEIGHT_ONE * WEIGHT_ONE < u64::MAX);
/// Límite del decodificador en memoria del camino rápido para casos no
/// separables.
const FAST_MEMORY_LIMIT: usize = 512 << 20;
/// Bytes que suman como mucho las imágenes Flate de una página decodificadas
/// a la vez; la primera sola puede llegar a `FAST_MEMORY_LIMIT`.
const FAST_TOTAL_LIMIT: u64 = 256 << 20;
/// Límite del modo exacto.
const EXACT_LIMIT: usize = 1 << 30;
/// Tope de píxeles del resultado de una reducción de emergencia para el
/// camino rápido: 3 x 8 bytes por píxel, unos 100 MB de acumuladores.
const FALLBACK_PIXELS: u64 = 1 << 22;

/// Política de salida de la reducción.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Front {
    /// Una imagen sola sobre blanco.
    Alone,
    /// Capa premultiplicada en coma flotante para pintar encima.
    Layer,
    /// Bytes RGB de una imagen reducida para el camino general.
    RawImage,
    /// Bytes RGB y cobertura de un recuadro de la página.
    Placed,
}

#[derive(Clone, Copy, Default)]
struct HotRange {
    start: u32,
    count: u32,
    first: u32,
    mid: u32,
    last: u32,
}

#[derive(Clone, Copy, Default)]
struct OutRange {
    start: usize,
    count: usize,
    total: u64,
    clip: f64,
    lo_s: f64,
    hi_s: f64,
}

/// Mapa de un eje entre píxeles de la imagen y el vector del resultado.
struct VecAxis {
    ranges: Vec<OutRange>,
    hot: Vec<HotRange>,
    n_src: usize,
    n_out: usize,
    slope: f64,
    offset: f64,
    scale: f64,
    active_start: usize,
    active_end: usize,
    narrow: bool,
}

impl VecAxis {
    fn build(n_src: usize, n_out: usize, slope: f64, offset: f64) -> Self {
        let scale = WEIGHT_SCALE / n_src as f64;
        let mut ranges = Vec::with_capacity(n_out);
        let mut hot = Vec::with_capacity(n_out);
        let mut active_start = n_out;
        let mut active_end = 0usize;
        let mut max_total = 0u64;
        for j in 0..n_out {
            let tex0 = slope * j as f64 + offset;
            let tex1 = tex0 + slope;
            let lo_t = tex0.min(tex1);
            let hi_t = tex0.max(tex1);
            let clip = (hi_t.min(1.0) - lo_t.max(0.0)).max(0.0);
            if clip <= 0.0 {
                ranges.push(OutRange::default());
                hot.push(HotRange::default());
                continue;
            }
            let lo_s = lo_t.max(0.0) * n_src as f64;
            let hi_s = hi_t.min(1.0) * n_src as f64;
            let start = (lo_s.floor() as usize).min(n_src - 1);
            let last = (hi_s.ceil() as usize)
                .saturating_sub(1)
                .clamp(start, n_src - 1);
            let count = last - start + 1;
            let first = weight_source(start, lo_s, hi_s, scale);
            let last_w = if count > 1 {
                weight_source(last, lo_s, hi_s, scale)
            } else {
                0
            };
            let mid = if count > 2 { scale.round() as u32 } else { 0 };
            let total = if count == 1 {
                first as u64
            } else {
                first as u64 + last_w as u64 + mid as u64 * (count - 2) as u64
            };
            max_total = max_total.max(total);
            if total > 0 {
                active_start = active_start.min(j);
                active_end = j + 1;
            }
            ranges.push(OutRange {
                start,
                count,
                total,
                clip,
                lo_s,
                hi_s,
            });
            hot.push(HotRange {
                start: start as u32,
                count: count as u32,
                first,
                mid,
                last: last_w,
            });
        }
        Self {
            ranges,
            hot,
            n_src,
            n_out,
            slope,
            offset,
            scale,
            active_start,
            active_end,
            narrow: max_total <= NARROW_LIMIT,
        }
    }

    /// Índices de salida que pueden tocar las columnas `[a, b)`.
    fn candidate_outputs(&self, a: usize, b: usize) -> (usize, usize) {
        let t0 = a as f64 / self.n_src as f64;
        let t1 = b as f64 / self.n_src as f64;
        let d0 = (t0 - self.offset) / self.slope;
        let d1 = (t1 - self.offset) / self.slope;
        let lo = d0.min(d1).max(0.0);
        let hi = d0.max(d1).min(self.n_out as f64);
        if hi <= lo {
            return (0, 0);
        }
        let start = (lo.floor() as isize - 1).max(0) as usize;
        let end = (hi.ceil() as isize + 1).min(self.n_out as isize) as usize;
        (start.min(self.n_out), end)
    }
}

#[inline]
fn weight_source(c: usize, lo_s: f64, hi_s: f64, scale: f64) -> u32 {
    let lo = (c as f64).max(lo_s);
    let hi = ((c + 1) as f64).min(hi_s);
    (((hi - lo).max(0.0) * scale).round()) as u32
}

#[derive(Clone, Copy, Default)]
struct Hits {
    start: usize,
    count: usize,
    first: u32,
    mid: u32,
    last: u32,
}

#[inline]
fn hit_weight(hits: &Hits, k: usize) -> u32 {
    if hits.count == 1 || k == 0 {
        hits.first
    } else if k + 1 == hits.count {
        hits.last
    } else {
        hits.mid
    }
}

/// Mapa de las filas de la imagen a las filas o columnas del resultado.
struct SlabAxis {
    hits: Vec<Hits>,
    totals: Vec<u64>,
    clip: Vec<f64>,
    n_out: usize,
}

impl SlabAxis {
    fn build(n_src: usize, n_out: usize, slope: f64, offset: f64) -> Self {
        let abs_slope = slope.abs();
        let mut hits = Vec::with_capacity(n_src);
        let mut totals = vec![0u64; n_out];
        for s in 0..n_src {
            let tex0 = s as f64 / n_src as f64;
            let tex1 = (s + 1) as f64 / n_src as f64;
            let d0 = (tex0 - offset) / slope;
            let d1 = (tex1 - offset) / slope;
            let lo = d0.min(d1).max(0.0);
            let hi = d0.max(d1).min(n_out as f64);
            if hi <= lo {
                hits.push(Hits::default());
                continue;
            }
            let start = (lo.floor() as usize).min(n_out - 1);
            let last = (hi.ceil() as usize)
                .saturating_sub(1)
                .clamp(start, n_out - 1);
            let count = last - start + 1;
            let first = hit_weight_dev(lo, hi, start, abs_slope);
            let last_w = if count > 1 {
                hit_weight_dev(lo, hi, last, abs_slope)
            } else {
                0
            };
            let mid = if count > 2 {
                (abs_slope * WEIGHT_SCALE).round() as u32
            } else {
                0
            };
            for k in 0..count {
                let o = start + k;
                let w = if count == 1 || k == 0 {
                    first
                } else if k + 1 == count {
                    last_w
                } else {
                    mid
                };
                totals[o] += w as u64;
            }
            hits.push(Hits {
                start,
                count,
                first,
                mid,
                last: last_w,
            });
        }
        let mut clip = Vec::with_capacity(n_out);
        for o in 0..n_out {
            let a = slope * o as f64 + offset;
            let b = a + slope;
            clip.push((a.max(b).min(1.0) - a.min(b).max(0.0)).max(0.0));
        }
        Self {
            hits,
            totals,
            clip,
            n_out,
        }
    }
}

#[inline]
fn hit_weight_dev(lo: f64, hi: f64, o: usize, abs_slope: f64) -> u32 {
    let left = lo.max(o as f64);
    let right = hi.min((o + 1) as f64);
    let overlap = (right - left).max(0.0) * abs_slope;
    ((overlap * WEIGHT_SCALE).round()) as u32
}

#[derive(Clone, Copy, Default)]
struct Partial {
    bytes: [u8; 3],
    mask: u8,
}

thread_local! {
    static ROW_SCRATCH: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

struct Reducer {
    vec_axis: VecAxis,
    slab_axis: SlabAxis,
    slabs: Vec<Mutex<Vec<u64>>>,
    pending: Mutex<HashMap<u64, Partial>>,
    src_w: usize,
    src_h: usize,
    expected_bytes: u64,
    transposed: bool,
    out_w: usize,
    out_h: usize,
    pixel_area: f64,
}

impl Reducer {
    #[allow(clippy::too_many_arguments)]
    fn new(
        src_w: usize,
        src_h: usize,
        out_w: usize,
        out_h: usize,
        transposed: bool,
        ax: f64,
        cx: f64,
        ay: f64,
        cy: f64,
        pixel_area: f64,
        expected_bytes: u64,
    ) -> Result<Self, Error> {
        if src_w > MAX_SOURCE_DIM || src_h > MAX_SOURCE_DIM {
            return Err(Error::Unsupported(
                "imagen demasiado ancha o alta para reducir en streaming".into(),
            ));
        }
        let (vec_axis, slab_axis) = if transposed {
            (
                VecAxis::build(src_w, out_h, ax, cx),
                SlabAxis::build(src_h, out_w, ay, cy),
            )
        } else {
            (
                VecAxis::build(src_w, out_w, ax, cx),
                SlabAxis::build(src_h, out_h, ay, cy),
            )
        };
        let slabs = (0..slab_axis.n_out)
            .map(|_| Mutex::new(vec![0u64; vec_axis.n_out * 3]))
            .collect();
        Ok(Self {
            vec_axis,
            slab_axis,
            slabs,
            pending: Mutex::new(HashMap::new()),
            src_w,
            src_h,
            expected_bytes,
            transposed,
            out_w,
            out_h,
            pixel_area,
        })
    }

    fn feed_bytes(&self, pos: u64, data: &[u8]) {
        let end = pos
            .saturating_add(data.len() as u64)
            .min(self.expected_bytes);
        if pos >= end {
            return;
        }
        let data = &data[..(end - pos) as usize];
        let mut pos = pos;
        let mut off = 0usize;
        let misalign = (pos % 3) as usize;
        if misalign != 0 {
            let take = (3 - misalign).min(data.len());
            self.add_fragment(pos / 3, misalign, &data[..take]);
            pos += take as u64;
            off += take;
            if off >= data.len() {
                return;
            }
        }
        let full = (data.len() - off) / 3;
        if full > 0 {
            self.feed_full_pixels(pos / 3, full, &data[off..off + full * 3]);
            off += full * 3;
            pos += (full * 3) as u64;
        }
        let tail = data.len() - off;
        if tail > 0 {
            self.add_fragment(pos / 3, 0, &data[off..off + tail]);
        }
    }

    fn add_fragment(&self, pixel: u64, channel: usize, bytes: &[u8]) {
        let complete = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let entry = pending.entry(pixel).or_default();
            for (i, &byte) in bytes.iter().enumerate() {
                let ch = channel + i;
                if ch < 3 {
                    entry.bytes[ch] = byte;
                    entry.mask |= 1 << ch;
                }
            }
            if entry.mask == 7 {
                let value = entry.bytes;
                pending.remove(&pixel);
                Some(value)
            } else {
                None
            }
        };
        if let Some(value) = complete {
            let col = (pixel % self.src_w as u64) as usize;
            let row = (pixel / self.src_w as u64) as usize;
            if row < self.src_h {
                self.process_segment(row, col, &value);
            }
        }
    }

    fn process_segment(&self, row: usize, col: usize, bytes: &[u8]) {
        if row >= self.src_h || bytes.len() < 3 || !bytes.len().is_multiple_of(3) {
            return;
        }
        let pixels = bytes.len() / 3;
        let end = col + pixels;
        if end > self.src_w {
            return;
        }
        ROW_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let need = self.vec_axis.n_out * 3;
            if scratch.len() < need {
                scratch.resize(need, 0);
            }
            let touched = self.fill_row_buffer(&mut scratch[..need], col, end, bytes);
            if let Some((first, last)) = touched {
                self.flush_touched(&mut scratch[..need], row, first, last);
            }
        });
    }

    fn feed_full_pixels(&self, first_pixel: u64, mut remaining: usize, bytes: &[u8]) {
        let mut pixel = first_pixel;
        let mut cursor = 0usize;
        ROW_SCRATCH.with(|cell| {
            let mut scratch = cell.borrow_mut();
            let need = self.vec_axis.n_out * 3;
            if scratch.len() < need {
                scratch.resize(need, 0);
            }
            let mut pending: Option<PendingRow> = None;
            while remaining > 0 {
                let col = (pixel % self.src_w as u64) as usize;
                let row = (pixel / self.src_w as u64) as usize;
                let take = remaining.min(self.src_w - col);
                let slice = &bytes[cursor..cursor + take * 3];
                if row >= self.src_h {
                    pixel += take as u64;
                    remaining -= take;
                    cursor += take * 3;
                    continue;
                }
                let hits = self.slab_axis.hits[row];
                if hits.count == 1 {
                    let slab = hits.start;
                    let weight = hits.first as u64;
                    if let Some(p) = &pending
                        && (p.slab != slab || p.weight != weight)
                    {
                        flush_pending(self, &mut scratch[..need], &mut pending);
                    }
                    if let Some((first, last)) =
                        self.fill_row_buffer(&mut scratch[..need], col, col + take, slice)
                    {
                        if let Some(p) = &mut pending {
                            p.first_j = p.first_j.min(first);
                            p.last_j = p.last_j.max(last);
                        } else {
                            pending = Some(PendingRow {
                                slab,
                                weight,
                                first_j: first,
                                last_j: last,
                            });
                        }
                    }
                } else {
                    flush_pending(self, &mut scratch[..need], &mut pending);
                    if let Some((first, last)) =
                        self.fill_row_buffer(&mut scratch[..need], col, col + take, slice)
                    {
                        self.flush_hits_clear(&mut scratch[..need], &hits, first, last);
                    }
                }
                pixel += take as u64;
                remaining -= take;
                cursor += take * 3;
            }
            flush_pending(self, &mut scratch[..need], &mut pending);
        });
    }

    fn fill_full_row(&self, scratch: &mut [u64], bytes: &[u8]) -> Option<(usize, usize)> {
        let axis = &self.vec_axis;
        let start = axis.active_start;
        let end = axis.active_end;
        if start >= end {
            return None;
        }
        if axis.narrow {
            for j in start..end {
                let range = axis.hot[j];
                let slot = &mut scratch[j * 3..j * 3 + 3];
                accumulate_hot_narrow(slot, bytes, 0, range);
            }
        } else {
            for j in start..end {
                let range = axis.hot[j];
                let slot = &mut scratch[j * 3..j * 3 + 3];
                accumulate_hot(slot, bytes, 0, range);
            }
        }
        Some((start, end - 1))
    }

    fn fill_row_buffer(
        &self,
        scratch: &mut [u64],
        src_start: usize,
        src_end: usize,
        bytes: &[u8],
    ) -> Option<(usize, usize)> {
        if src_start == 0 && src_end == self.src_w {
            self.fill_full_row(scratch, bytes)
        } else {
            self.fill_row_partial(scratch, src_start, src_end, bytes)
        }
    }

    fn fill_row_partial(
        &self,
        scratch: &mut [u64],
        src_start: usize,
        src_end: usize,
        bytes: &[u8],
    ) -> Option<(usize, usize)> {
        let axis = &self.vec_axis;
        let (mut j0, mut j1) = axis.candidate_outputs(src_start, src_end);
        while j0 < j1 {
            let r = &axis.ranges[j0];
            let re = r.start + r.count;
            if r.count > 0 && r.start < src_end && re > src_start {
                break;
            }
            j0 += 1;
        }
        while j0 < j1 {
            let r = &axis.ranges[j1 - 1];
            let re = r.start + r.count;
            if r.count > 0 && r.start < src_end && re > src_start {
                break;
            }
            j1 -= 1;
        }
        if j0 >= j1 {
            return None;
        }
        accumulate_clipped(scratch, bytes, src_start, src_end, axis, j0);
        if j1 - 1 > j0 {
            accumulate_clipped(scratch, bytes, src_start, src_end, axis, j1 - 1);
            for j in j0 + 1..j1 - 1 {
                let range = axis.hot[j];
                accumulate_hot(&mut scratch[j * 3..j * 3 + 3], bytes, src_start, range);
            }
        }
        Some((j0, j1 - 1))
    }

    fn flush_touched(&self, scratch: &mut [u64], row: usize, first_j: usize, last_j: usize) {
        let hits = self.slab_axis.hits[row];
        self.flush_hits_clear(scratch, &hits, first_j, last_j);
    }

    fn flush_hits_clear(&self, scratch: &mut [u64], hits: &Hits, first_j: usize, last_j: usize) {
        for index in 0..hits.count {
            let slab_index = hits.start + index;
            let weight = hit_weight(hits, index) as u64;
            if weight != 0 {
                self.flush_to_slab(slab_index, weight, scratch, first_j, last_j);
            }
        }
        scratch[first_j * 3..(last_j + 1) * 3].fill(0);
    }

    fn flush_to_slab(
        &self,
        slab_index: usize,
        weight: u64,
        scratch: &[u64],
        first_j: usize,
        last_j: usize,
    ) {
        let mut acc = self.slabs[slab_index]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut base = first_j * 3;
        let end = (last_j + 1) * 3;
        while base < end {
            acc[base] += scratch[base] * weight;
            acc[base + 1] += scratch[base + 1] * weight;
            acc[base + 2] += scratch[base + 2] * weight;
            base += 3;
        }
    }

    fn finish(self, front: Front) -> FinishResult {
        let Reducer {
            slabs: slab_mutexes,
            vec_axis,
            slab_axis,
            transposed,
            out_w,
            out_h,
            pixel_area,
            ..
        } = self;
        let slabs: Vec<Vec<u64>> = slab_mutexes
            .into_iter()
            .map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()))
            .collect();
        let ctx = FinishCtx {
            slabs: &slabs,
            vec_axis: &vec_axis,
            slab_axis: &slab_axis,
            transposed,
            pixel_area,
            out_w,
            out_h,
        };
        match front {
            Front::Alone => FinishResult::Image(ctx.alone()),
            Front::Layer => FinishResult::Layer(ctx.layer()),
            Front::RawImage => FinishResult::Reduced(ctx.raw_image()),
            Front::Placed => FinishResult::Placed(ctx.raw_image(), ctx.coverage()),
        }
    }
}

struct FinishCtx<'a> {
    slabs: &'a [Vec<u64>],
    vec_axis: &'a VecAxis,
    slab_axis: &'a SlabAxis,
    transposed: bool,
    pixel_area: f64,
    out_w: usize,
    out_h: usize,
}

impl FinishCtx<'_> {
    fn values(&self, row: usize, col: usize) -> ([f32; 3], f32) {
        pixel_values(
            self.slabs,
            self.vec_axis,
            self.slab_axis,
            self.transposed,
            self.pixel_area,
            row,
            col,
        )
    }

    fn alone(&self) -> Image {
        let mut rgb = vec![0u8; self.out_w * self.out_h * 3];
        for row in 0..self.out_h {
            for col in 0..self.out_w {
                let (color, cov) = self.values(row, col);
                let base = (row * self.out_w + col) * 3;
                for ch in 0..3 {
                    let value = (color[ch] * cov + (1.0 - cov)).clamp(0.0, 1.0);
                    rgb[base + ch] = (value * 255.0).round() as u8;
                }
            }
        }
        Image {
            width: self.out_w as u32,
            height: self.out_h as u32,
            rgb,
        }
    }

    fn layer(&self) -> Vec<f32> {
        let mut rgba = vec![0.0f32; self.out_w * self.out_h * 4];
        for row in 0..self.out_h {
            for col in 0..self.out_w {
                let (color, cov) = self.values(row, col);
                let base = (row * self.out_w + col) * 4;
                for ch in 0..3 {
                    rgba[base + ch] = color[ch].clamp(0.0, 1.0) * cov;
                }
                rgba[base + 3] = cov;
            }
        }
        rgba
    }

    fn coverage(&self) -> Vec<u8> {
        let mut alpha = Vec::with_capacity(self.out_w * self.out_h);
        for row in 0..self.out_h {
            for col in 0..self.out_w {
                let (_, cov) = self.values(row, col);
                alpha.push((cov * 255.0).round() as u8);
            }
        }
        alpha
    }

    fn raw_image(&self) -> Vec<u8> {
        let mut rgb = vec![0u8; self.out_w * self.out_h * 3];
        for row in 0..self.out_h {
            for col in 0..self.out_w {
                let (color, _) = self.values(row, col);
                let base = (row * self.out_w + col) * 3;
                for ch in 0..3 {
                    rgb[base + ch] = (color[ch].clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
        rgb
    }
}

#[allow(clippy::too_many_arguments)]
fn pixel_values(
    slabs: &[Vec<u64>],
    vec_axis: &VecAxis,
    slab_axis: &SlabAxis,
    transposed: bool,
    pixel_area: f64,
    row: usize,
    col: usize,
) -> ([f32; 3], f32) {
    let (slab_index, vec_index, clip_x, clip_y, total_x, total_y) = if transposed {
        (
            col,
            row,
            vec_axis.ranges[row].clip,
            slab_axis.clip[col],
            vec_axis.ranges[row].total,
            slab_axis.totals[col],
        )
    } else {
        (
            row,
            col,
            vec_axis.ranges[col].clip,
            slab_axis.clip[row],
            vec_axis.ranges[col].total,
            slab_axis.totals[row],
        )
    };
    let denom = total_x.saturating_mul(total_y);
    let base = vec_index * 3;
    let nums = &slabs[slab_index][base..base + 3];
    let color = if denom == 0 {
        [0.0f32; 3]
    } else {
        let d = denom as f64;
        [
            (nums[0] as f64 / d / 255.0) as f32,
            (nums[1] as f64 / d / 255.0) as f32,
            (nums[2] as f64 / d / 255.0) as f32,
        ]
    };
    let coverage = if pixel_area > 0.0 {
        (clip_x * clip_y / pixel_area).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    (color, coverage)
}

struct PendingRow {
    slab: usize,
    weight: u64,
    first_j: usize,
    last_j: usize,
}

fn flush_pending(reducer: &Reducer, scratch: &mut [u64], pending: &mut Option<PendingRow>) {
    if let Some(row) = pending.take() {
        reducer.flush_to_slab(row.slab, row.weight, scratch, row.first_j, row.last_j);
        scratch[row.first_j * 3..(row.last_j + 1) * 3].fill(0);
    }
}

enum FinishResult {
    Image(Image),
    Layer(Vec<f32>),
    Reduced(Vec<u8>),
    Placed(Vec<u8>, Vec<u8>),
}

impl FinishResult {
    fn into_placed(self) -> Result<(Vec<u8>, Vec<u8>), Error> {
        match self {
            Self::Placed(rgb, alpha) => Ok((rgb, alpha)),
            _ => Err(Error::Invalid("resultado inesperado de la imagen".into())),
        }
    }
}

/// Bytes de un bloque de suma con acumuladores de 32 bits: 16 millones de
/// píxeles por canal suman como mucho 255 * 16e6 = 4,08e9 < u32::MAX.
const SUM_CHUNK_BYTES: usize = 48_000_000;

/// Suma una racha de píxeles RGB para el banco de rendimiento.
#[doc(hidden)]
pub(crate) fn sum_row_bench(bytes: &[u8]) -> [u64; 3] {
    sum_rgb_pixels(bytes)
}

#[inline(always)]
fn sum_rgb_pixels(bytes: &[u8]) -> [u64; 3] {
    if bytes.len() <= SUM_CHUNK_BYTES {
        return sum_rgb_u32(bytes);
    }
    let mut total = [0u64; 3];
    let mut rest = bytes;
    while !rest.is_empty() {
        let n = rest.len().min(SUM_CHUNK_BYTES);
        let part = sum_rgb_u32(&rest[..n]);
        for ch in 0..3 {
            total[ch] += part[ch];
        }
        rest = &rest[n..];
    }
    total
}

#[inline(always)]
fn sum_rgb_narrow(bytes: &[u8]) -> [u32; 3] {
    if bytes.len() <= SUM_CHUNK_BYTES {
        return sum_rgb_narrow_block(bytes);
    }
    let mut rest = bytes;
    let mut total = [0u32; 3];
    while !rest.is_empty() {
        let n = rest.len().min(SUM_CHUNK_BYTES);
        let part = sum_rgb_narrow_block(&rest[..n]);
        for ch in 0..3 {
            total[ch] += part[ch];
        }
        rest = &rest[n..];
    }
    total
}

#[inline(always)]
fn sum_rgb_narrow_block(bytes: &[u8]) -> [u32; 3] {
    let (pixels, _) = bytes.as_chunks::<3>();
    let mut sum0 = 0u32;
    let mut sum1 = 0u32;
    let mut sum2 = 0u32;
    for pixel in pixels {
        sum0 += pixel[0] as u32;
        sum1 += pixel[1] as u32;
        sum2 += pixel[2] as u32;
    }
    [sum0, sum1, sum2]
}

#[inline(always)]
fn sum_rgb_u32(bytes: &[u8]) -> [u64; 3] {
    let mut sum0 = 0u32;
    let mut sum1 = 0u32;
    let mut sum2 = 0u32;
    let (pixels, _) = bytes.as_chunks::<3>();
    for pixel in pixels {
        sum0 += pixel[0] as u32;
        sum1 += pixel[1] as u32;
        sum2 += pixel[2] as u32;
    }
    [sum0 as u64, sum1 as u64, sum2 as u64]
}

#[inline(always)]
fn accumulate_hot_narrow(slot: &mut [u64], bytes: &[u8], src_start: usize, range: HotRange) {
    let start = range.start as usize;
    let count = range.count as usize;
    let off = (start - src_start) * 3;
    let first: [u8; 3] = bytes[off..off + 3].try_into().unwrap();
    let first_w = range.first;
    let mut v0 = first[0] as u32 * first_w;
    let mut v1 = first[1] as u32 * first_w;
    let mut v2 = first[2] as u32 * first_w;
    if count > 1 {
        let last_off = off + (count - 1) * 3;
        let last: [u8; 3] = bytes[last_off..last_off + 3].try_into().unwrap();
        let last_w = range.last;
        v0 += last[0] as u32 * last_w;
        v1 += last[1] as u32 * last_w;
        v2 += last[2] as u32 * last_w;
        if count > 2 {
            let sums = sum_rgb_narrow(&bytes[off + 3..last_off]);
            let mid_w = range.mid;
            v0 += sums[0] * mid_w;
            v1 += sums[1] * mid_w;
            v2 += sums[2] * mid_w;
        }
    }
    slot[0] += v0 as u64;
    slot[1] += v1 as u64;
    slot[2] += v2 as u64;
}

fn accumulate_partial_narrow(
    slot: &mut [u64],
    bytes: &[u8],
    src_start: usize,
    a: usize,
    b: usize,
    range: &OutRange,
    scale: f64,
) {
    for c in a..b {
        let lo = (c as f64).max(range.lo_s);
        let hi = ((c + 1) as f64).min(range.hi_s);
        if hi <= lo {
            continue;
        }
        let weight = ((hi - lo) * scale).round() as u32;
        if weight == 0 {
            continue;
        }
        let off = (c - src_start) * 3;
        slot[0] += (bytes[off] as u32 * weight) as u64;
        slot[1] += (bytes[off + 1] as u32 * weight) as u64;
        slot[2] += (bytes[off + 2] as u32 * weight) as u64;
    }
}

#[inline(always)]
fn accumulate_hot(slot: &mut [u64], bytes: &[u8], src_start: usize, range: HotRange) {
    let start = range.start as usize;
    let count = range.count as usize;
    let off = (start - src_start) * 3;
    let first: [u8; 3] = bytes[off..off + 3].try_into().unwrap();
    let first_w = range.first as u64;
    let mut v0 = first[0] as u64 * first_w;
    let mut v1 = first[1] as u64 * first_w;
    let mut v2 = first[2] as u64 * first_w;
    if count > 1 {
        let last_off = off + (count - 1) * 3;
        let last: [u8; 3] = bytes[last_off..last_off + 3].try_into().unwrap();
        let last_w = range.last as u64;
        v0 += last[0] as u64 * last_w;
        v1 += last[1] as u64 * last_w;
        v2 += last[2] as u64 * last_w;
        if count > 2 {
            let sums = sum_rgb_pixels(&bytes[off + 3..last_off]);
            let mid_w = range.mid as u64;
            v0 += sums[0] * mid_w;
            v1 += sums[1] * mid_w;
            v2 += sums[2] * mid_w;
        }
    }
    slot[0] += v0;
    slot[1] += v1;
    slot[2] += v2;
}

fn accumulate_clipped(
    scratch: &mut [u64],
    bytes: &[u8],
    src_start: usize,
    src_end: usize,
    axis: &VecAxis,
    j: usize,
) {
    let range = &axis.ranges[j];
    let rs = range.start;
    let re = rs + range.count;
    let a = src_start.max(rs);
    let b = src_end.min(re);
    if a >= b {
        return;
    }
    let slot = &mut scratch[j * 3..j * 3 + 3];
    if a == rs && b == re {
        if axis.narrow {
            accumulate_hot_narrow(slot, bytes, src_start, axis.hot[j]);
        } else {
            accumulate_hot(slot, bytes, src_start, axis.hot[j]);
        }
    } else if axis.narrow {
        accumulate_partial_narrow(slot, bytes, src_start, a, b, range, axis.scale);
    } else {
        accumulate_partial(slot, bytes, src_start, a, b, range, axis.scale);
    }
}

fn accumulate_partial(
    slot: &mut [u64],
    bytes: &[u8],
    src_start: usize,
    a: usize,
    b: usize,
    range: &OutRange,
    scale: f64,
) {
    for c in a..b {
        let lo = (c as f64).max(range.lo_s);
        let hi = ((c + 1) as f64).min(range.hi_s);
        if hi <= lo {
            continue;
        }
        let weight = ((hi - lo) * scale).round() as u32;
        if weight == 0 {
            continue;
        }
        let off = (c - src_start) * 3;
        let w = weight as u64;
        slot[0] += bytes[off] as u64 * w;
        slot[1] += bytes[off + 1] as u64 * w;
        slot[2] += bytes[off + 2] as u64 * w;
    }
}

#[allow(clippy::too_many_arguments)]
fn run_reduction(
    src_w: usize,
    src_h: usize,
    out_w: usize,
    out_h: usize,
    transposed: bool,
    ax: f64,
    cx: f64,
    ay: f64,
    cy: f64,
    pixel_area: f64,
    source: &Source,
    range: Range<usize>,
    predictor: Option<Predictor>,
    expected_bytes: u64,
    cut: &Cut,
) -> Result<Reducer, Error> {
    let input = source
        .get(range)
        .ok_or_else(|| Error::Invalid("rango de imagen no válido".into()))?;
    let new = |src_w, src_h, expected_bytes| {
        Reducer::new(
            src_w,
            src_h,
            out_w,
            out_h,
            transposed,
            ax,
            cx,
            ay,
            cy,
            pixel_area,
            expected_bytes,
        )
    };
    let reducer = new(src_w, src_h, expected_bytes)?;
    let Err(error) = feed_whole(&reducer, input, predictor, expected_bytes) else {
        return Ok(reducer);
    };
    // Dañada: otra vez, con lo que se pueda leer y el resto en gris. Si no se
    // puede, un solo punto gris en el mismo sitio.
    let salvaged = salvage(input, predictor, expected_bytes).ok_or(error)?;
    cut.set();
    let Some(bytes) = salvaged else {
        let reducer = new(1, 1, 3)?;
        reducer.feed_bytes(0, &[DAMAGED_GRAY; 3]);
        return Ok(reducer);
    };
    let reducer = new(src_w, src_h, expected_bytes)?;
    feed_salvaged(&reducer, &bytes, expected_bytes);
    Ok(reducer)
}

/// De un flujo que ha fallado: `None` si no es Flate; `Some(None)` si no hay
/// que reconstruirlo, porque es demasiado grande para lo que se lee.
fn salvage(input: &[u8], predictor: Option<Predictor>, expected: u64) -> Option<Option<Vec<u8>>> {
    if expected > SALVAGE_LIMIT {
        crate::flate::parse_zlib_header(input).ok()?;
        return Some(None);
    }
    let bytes = salvage_predicted(input, predictor, expected as usize)?;
    let enough = (bytes.len() as u64).saturating_mul(DEFLATE_RATIO) >= expected;
    Some(enough.then_some(bytes))
}

/// Si no se ha cortado ninguna al dibujar.
pub(super) fn whole(scene: &Scene) -> bool {
    let cut =
        |image: &ImageSource| matches!(&image.data, ImageData::Flate { cut, .. } if cut.is_set());
    !scene.images.iter().any(cut)
}

/// Si la imagen llega entera, sin guardarla.
pub(crate) fn flate_is_whole(input: &[u8], predictor: Option<Predictor>, expected: u64) -> bool {
    match predictor {
        Some(predictor) => {
            inflate_predicted(input, predictor, expected, &|_, _| {}).unwrap_or(false)
        }
        None => crate::flate::inflate_chunks(input, |_, _| {}).is_ok_and(|len| len >= expected),
    }
}

/// Pasa al reductor la imagen descomprimida; error si no llega entera.
fn feed_whole(
    reducer: &Reducer,
    input: &[u8],
    predictor: Option<Predictor>,
    expected_bytes: u64,
) -> Result<(), Error> {
    let feed = |pos: u64, bytes: &[u8]| reducer.feed_bytes(pos, bytes);
    let enough = match predictor {
        Some(predictor) => inflate_predicted(input, predictor, expected_bytes, &feed)?,
        None => crate::flate::inflate_chunks(input, feed)? >= expected_bytes,
    };
    if !enough {
        return Err(Error::Invalid(
            "imagen RGB truncada: el flujo Flate termina antes que la imagen".into(),
        ));
    }
    let pending = reducer.pending.lock().unwrap_or_else(|e| e.into_inner());
    if !pending.is_empty() {
        return Err(Error::Invalid(
            "imagen RGB incompleta al terminar el flujo Flate".into(),
        ));
    }
    Ok(())
}

fn feed_salvaged(reducer: &Reducer, bytes: &[u8], expected_bytes: u64) {
    reducer.feed_bytes(0, bytes);
    let gray = [DAMAGED_GRAY; 1 << 16];
    let mut at = bytes.len() as u64;
    while at < expected_bytes {
        let len = (expected_bytes - at).min(gray.len() as u64);
        reducer.feed_bytes(at, &gray[..len as usize]);
        at += len;
    }
}

/// Trabajo de reducción reconocido para la primera imagen de la página.
pub(super) struct StreamJob {
    source: Source,
    range: Range<usize>,
    predictor: Option<Predictor>,
    src_w: usize,
    src_h: usize,
    out_w: usize,
    out_h: usize,
    transposed: bool,
    ax: f64,
    cx: f64,
    ay: f64,
    cy: f64,
    pixel_area: f64,
    expected_bytes: u64,
    cut: Cut,
}

/// Cómo caen los píxeles de la página, contados desde `(x0, y0)`, en el
/// cuadrado de una imagen alineada con los ejes.
struct AxisMap {
    transposed: bool,
    ax: f64,
    cx: f64,
    ay: f64,
    cy: f64,
    pixel_area: f64,
}

impl AxisMap {
    fn new(op_to_device: &Matrix, x0: usize, y0: usize) -> Option<Self> {
        let inv = op_to_device.invert()?;
        if ![inv.a, inv.b, inv.c, inv.d, inv.e, inv.f]
            .iter()
            .all(|v| v.is_finite())
        {
            return None;
        }
        let normal = inv.a != 0.0 && inv.d != 0.0 && inv.b == 0.0 && inv.c == 0.0;
        let transposed = inv.a == 0.0 && inv.d == 0.0 && inv.b != 0.0 && inv.c != 0.0;
        if !normal && !transposed {
            return None;
        }
        let (x0, y0) = (x0 as f64, y0 as f64);
        let (ax, cx, ay, cy) = if normal {
            let cy = 1.0 - (inv.f + inv.d * y0);
            (inv.a, inv.e + inv.a * x0, -inv.d, cy)
        } else {
            let cy = 1.0 - (inv.f + inv.b * x0);
            (inv.c, inv.e + inv.c * y0, -inv.b, cy)
        };
        let pixel_area = (inv.a * inv.d - inv.b * inv.c).abs();
        (pixel_area.is_finite() && pixel_area > 0.0).then_some(Self {
            transposed,
            ax,
            cx,
            ay,
            cy,
            pixel_area,
        })
    }
}

/// Reconoce una primera operación de imagen Flate reducible en streaming.
pub(super) fn recognize(scene: &Scene, view: &View) -> Result<Option<StreamJob>, Error> {
    let root = &scene.nodes[scene.root.index()];
    if root.group.is_some() || root.bbox.is_some() {
        return Ok(None);
    }
    let Some(Op::Image {
        image,
        to_node,
        state,
    }) = root.ops.first()
    else {
        return Ok(None);
    };
    let image_src = &scene.images[image.index()];
    let state = &scene.states[state.index()];
    if state.clip.is_some()
        || state.soft_mask.is_some()
        || state.blend != Blend::Normal
        || state.fill_alpha != 1.0
    {
        return Ok(None);
    }
    if image_src.width == 0 || image_src.height == 0 {
        return Ok(None);
    }
    let ImageData::Flate {
        source,
        range,
        predictor,
        cut,
    } = &image_src.data
    else {
        return Ok(None);
    };
    let op_to_device = scene.matrices[to_node.index()].then(view.page_to_pixel);
    let Some(map) = AxisMap::new(&op_to_device, 0, 0) else {
        return Ok(None);
    };
    build_stream_job(image_src, (source, range, *predictor, cut), view, map).map(Some)
}

fn build_stream_job(
    image_src: &ImageSource,
    (source, range, predictor, cut): (&Source, &Range<usize>, Option<Predictor>, &Cut),
    view: &View,
    map: AxisMap,
) -> Result<StreamJob, Error> {
    let src_w = image_src.width as usize;
    let src_h = image_src.height as usize;
    let expected_bytes = expected_bytes(image_src.width, image_src.height)?;
    Ok(StreamJob {
        source: source.clone(),
        range: range.clone(),
        predictor,
        src_w,
        src_h,
        out_w: view.width as usize,
        out_h: view.height as usize,
        transposed: map.transposed,
        ax: map.ax,
        cx: map.cx,
        ay: map.ay,
        cy: map.cy,
        pixel_area: map.pixel_area,
        expected_bytes,
        cut: cut.clone(),
    })
}

impl StreamJob {
    pub(super) fn render_alone(self) -> Result<Image, Error> {
        let (image, _, _) = self.render_alone_timed()?;
        Ok(image)
    }

    pub(super) fn render_alone_timed(self) -> Result<(Image, f64, f64), Error> {
        let start = Instant::now();
        let reducer = run_reduction(
            self.src_w,
            self.src_h,
            self.out_w,
            self.out_h,
            self.transposed,
            self.ax,
            self.cx,
            self.ay,
            self.cy,
            self.pixel_area,
            &self.source,
            self.range,
            self.predictor,
            self.expected_bytes,
            &self.cut,
        )?;
        let reduce_seconds = start.elapsed().as_secs_f64();
        let start = Instant::now();
        let result = reducer.finish(Front::Alone);
        let finish_seconds = start.elapsed().as_secs_f64();
        match result {
            FinishResult::Image(image) => Ok((image, reduce_seconds, finish_seconds)),
            _ => Err(Error::Invalid("resultado inesperado de la imagen".into())),
        }
    }

    pub(super) fn render_layer(self) -> Result<Vec<f32>, Error> {
        let reducer = run_reduction(
            self.src_w,
            self.src_h,
            self.out_w,
            self.out_h,
            self.transposed,
            self.ax,
            self.cx,
            self.ay,
            self.cy,
            self.pixel_area,
            &self.source,
            self.range,
            self.predictor,
            self.expected_bytes,
            &self.cut,
        )?;
        match reducer.finish(Front::Layer) {
            FinishResult::Layer(layer) => Ok(layer),
            _ => Err(Error::Invalid("resultado inesperado de la imagen".into())),
        }
    }
}

fn expected_bytes(width: u32, height: u32) -> Result<u64, Error> {
    (width as u64)
        .checked_mul(height as u64)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| Error::Invalid("dimensiones de imagen desbordadas".into()))
}

fn used_images(scene: &Scene) -> Vec<usize> {
    let mut used = vec![false; scene.images.len()];
    for node in &scene.nodes {
        for op in &node.ops {
            if let Op::Image { image, .. } = op {
                used[image.index()] = true;
            }
        }
    }
    used.into_iter()
        .enumerate()
        .filter_map(|(i, flag)| flag.then_some(i))
        .collect()
}

/// Las muestras de la imagen. De una dañada, las que se puedan leer y el resto
/// en gris; `None` si no se reconstruye y va entera en gris.
fn decode_in_memory(
    expected: usize,
    source: &Source,
    range: Range<usize>,
    predictor: Option<Predictor>,
    cut: &Cut,
) -> Result<Option<Vec<u8>>, Error> {
    let error = match decode_whole(expected, source, range.clone(), predictor) {
        Ok(bytes) => return Ok(Some(bytes)),
        Err(error) => error,
    };
    let salvaged = source
        .get(range)
        .and_then(|input| salvage(input, predictor, expected as u64));
    let salvaged = salvaged.ok_or(error)?;
    cut.set();
    Ok(salvaged.map(|mut bytes| {
        bytes.resize(expected, DAMAGED_GRAY);
        bytes
    }))
}

/// La imagen ya en memoria; sin muestras, un punto gris que la cubre entera.
fn loaded(image: &ImageSource, bytes: Option<Vec<u8>>) -> ImageSource {
    let (width, height, bytes) = match bytes {
        Some(bytes) => (image.width, image.height, bytes),
        None => (1, 1, vec![DAMAGED_GRAY; 3]),
    };
    ImageSource {
        width,
        height,
        interpolate: image.interpolate,
        data: ImageData::Rgb(Arc::from(bytes)),
    }
}

fn decode_whole(
    expected: usize,
    source: &Source,
    range: Range<usize>,
    predictor: Option<Predictor>,
) -> Result<Vec<u8>, Error> {
    let input = source
        .get(range)
        .ok_or_else(|| Error::Invalid("rango de imagen no válido".into()))?;
    if let Some(predictor) = predictor {
        return unpredicted(input, predictor, expected);
    }
    let mut decoded = crate::flate::inflate_parallel_limited(input, Some(expected), expected)?;
    if decoded.len() < expected {
        return Err(Error::Invalid(
            "imagen RGB truncada: el flujo Flate termina antes que la imagen".into(),
        ));
    }
    decoded.truncate(expected);
    Ok(decoded)
}

/// Como `decode_in_memory`, para un flujo con predictor.
fn unpredicted(input: &[u8], predictor: Predictor, expected: usize) -> Result<Vec<u8>, Error> {
    let out = Mutex::new(vec![0u8; expected]);
    let enough = inflate_predicted(input, predictor, expected as u64, &|pos, bytes| {
        let pos = pos as usize;
        let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
        out[pos..pos + bytes.len()].copy_from_slice(bytes);
    })?;
    if !enough {
        return Err(Error::Invalid(
            "imagen RGB truncada: el flujo Flate termina antes que la imagen".into(),
        ));
    }
    Ok(out.into_inner().unwrap_or_else(|e| e.into_inner()))
}

fn replacement_for_fast(
    index: usize,
    scene: &Scene,
    view: &View,
    limit: u64,
) -> Result<Option<ImageSource>, Error> {
    let image = &scene.images[index];
    if image.width == 0 || image.height == 0 || !matches!(&image.data, ImageData::Flate { .. }) {
        return Ok(None);
    }
    let ImageData::Flate {
        source,
        range,
        predictor,
        cut,
    } = &image.data
    else {
        return Ok(None);
    };
    let expected = expected_bytes(image.width, image.height)?;
    if expected <= limit {
        let bytes = decode_in_memory(expected as usize, source, range.clone(), *predictor, cut)?;
        return Ok(Some(loaded(image, bytes)));
    }
    let flate = (source, range.clone(), *predictor, cut);
    reduce_fallback(image, flate, expected, view).map(Some)
}

fn reduce_fallback(
    image: &ImageSource,
    (source, range, predictor, cut): (&Source, Range<usize>, Option<Predictor>, &Cut),
    expected: u64,
    view: &View,
) -> Result<ImageSource, Error> {
    let src_w = image.width as usize;
    let src_h = image.height as usize;
    let src_side = src_w.max(src_h) as f64;
    let desired = view.width.max(view.height) as f64;
    let src_pixels = (src_w as u64).saturating_mul(src_h as u64).max(1);
    let budget = (FALLBACK_PIXELS as f64 / src_pixels as f64).sqrt();
    let scale = (desired / src_side).min(1.0).min(budget);
    let mut target_w = ((src_w as f64 * scale).floor() as usize).clamp(1, src_w);
    let mut target_h = ((src_h as f64 * scale).floor() as usize).clamp(1, src_h);
    while (target_w as u64).saturating_mul(target_h as u64) > FALLBACK_PIXELS {
        if target_w >= target_h && target_w > 1 {
            target_w -= 1;
        } else if target_h > 1 {
            target_h -= 1;
        } else {
            break;
        }
    }
    let ax = 1.0 / target_w as f64;
    let ay = 1.0 / target_h as f64;
    let pixel_area = ax * ay;
    let reducer = run_reduction(
        src_w, src_h, target_w, target_h, false, ax, 0.0, ay, 0.0, pixel_area, source, range,
        predictor, expected, cut,
    )?;
    let bytes = match reducer.finish(Front::RawImage) {
        FinishResult::Reduced(bytes) => bytes,
        _ => return Err(Error::Invalid("resultado inesperado de la imagen".into())),
    };
    Ok(ImageSource {
        width: target_w as u32,
        height: target_h as u32,
        interpolate: false,
        data: ImageData::Rgb(Arc::from(bytes)),
    })
}

/// Decodifica o reduce las imágenes Flate que no van por el camino streaming.
pub(crate) fn materialize(scene: &Scene, view: &View) -> Result<Option<Scene>, Error> {
    materialize_within(scene, view, FAST_MEMORY_LIMIT as u64)
}

/// Como `materialize`, con `limit` como tope de una imagen descomprimida.
fn materialize_within(scene: &Scene, view: &View, limit: u64) -> Result<Option<Scene>, Error> {
    if !scene
        .images
        .iter()
        .any(|image| matches!(&image.data, ImageData::Flate { .. }))
    {
        return Ok(None);
    }
    let used = used_images(scene);
    let mut cloned: Option<Scene> = None;
    let crowded = over_budget::crowded(scene, view, FAST_TOTAL_LIMIT)?;
    if crowded.is_some() {
        // Lo que el inflado de antes dejó guardado se sumaría a lo que viene.
        crate::flate::clear_pools();
    }
    for index in used {
        let image = &scene.images[index];
        let lazy = matches!(&image.data, ImageData::Flate { .. });
        let expected = expected_bytes(image.width, image.height)?;
        // Una cortada no se puede leer así: sigue por el camino de siempre.
        let shrunk = match &crowded {
            Some(plan) if over_budget::plain(image) && expected <= limit => {
                over_budget::load(image, plan.shrink(index)).ok()
            }
            _ => None,
        };
        let replacement = match shrunk {
            Some(shrunk) => Some(shrunk),
            None => {
                if lazy && expected > limit {
                    let target = cloned.get_or_insert_with(|| scene.clone());
                    if placed::place(target, index, view)? {
                        continue;
                    }
                }
                replacement_for_fast(index, scene, view, limit)?
            }
        };
        let Some(replacement) = replacement else {
            continue;
        };
        let target = cloned.get_or_insert_with(|| scene.clone());
        let image = &mut target.images[index];
        image.width = replacement.width;
        image.height = replacement.height;
        image.data = replacement.data;
    }
    Ok(cloned)
}

/// Decodifica las imágenes Flate para el modo exacto; rechaza las de más de 1 GB.
pub(crate) fn materialize_exact(scene: &Scene) -> Result<Option<Scene>, Error> {
    if !scene
        .images
        .iter()
        .any(|image| matches!(&image.data, ImageData::Flate { .. }))
    {
        return Ok(None);
    }
    let used = used_images(scene);
    let mut cloned: Option<Scene> = None;
    for index in used {
        let image = &scene.images[index];
        if image.width == 0 || image.height == 0 || !matches!(&image.data, ImageData::Flate { .. })
        {
            continue;
        }
        let ImageData::Flate {
            source,
            range,
            predictor,
            cut,
        } = &image.data
        else {
            continue;
        };
        let expected = expected_bytes(image.width, image.height)?;
        if expected > EXACT_LIMIT as u64 {
            return Err(Error::Unsupported(
                "imagen con datos Flate de más de 1 GB en modo exacto".into(),
            ));
        }
        let bytes = decode_in_memory(expected as usize, source, range.clone(), *predictor, cut)?;
        let target = cloned.get_or_insert_with(|| scene.clone());
        target.images[index] = loaded(image, bytes);
    }
    Ok(cloned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;
    use crate::render::{self, Mode, Options};
    use crate::scene::State;
    use crate::scene::{FillRule, Paint, PathBuilder};

    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed.max(1))
        }

        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn adler32(data: &[u8]) -> u32 {
        let mut s1 = 1u32;
        let mut s2 = 0u32;
        for &byte in data {
            s1 = (s1 + u32::from(byte)) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        (s2 << 16) | s1
    }

    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        if data.is_empty() {
            out.extend_from_slice(&[1, 0, 0, 255, 255]);
        } else {
            let mut chunks = data.chunks(65535).peekable();
            while let Some(chunk) = chunks.next() {
                let last = chunks.peek().is_none();
                out.push(if last { 1 } else { 0 });
                let len = chunk.len() as u16;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&(!len).to_le_bytes());
                out.extend_from_slice(chunk);
            }
        }
        out.extend_from_slice(&adler32(data).to_be_bytes());
        out
    }

    fn oriented_matrix(
        x0: f64,
        y0: f64,
        width: f64,
        height: f64,
        swap: bool,
        sx: f64,
        sy: f64,
    ) -> Matrix {
        let ex = if sx > 0.0 { x0 } else { x0 + width };
        let ey = if sy > 0.0 { y0 } else { y0 + height };
        if swap {
            Matrix::new(0.0, sy * height, sx * width, 0.0, ex, ey)
        } else {
            Matrix::new(sx * width, 0.0, 0.0, sy * height, ex, ey)
        }
    }

    fn image_scene(
        width: u32,
        height: u32,
        data: ImageData,
        to_node: Matrix,
        interpolate: bool,
    ) -> Scene {
        let mut scene = Scene::new();
        let image = scene.add_image(ImageSource {
            width,
            height,
            interpolate,
            data,
        });
        let state = scene.add_state(State::default());
        let matrix = scene.add_matrix(to_node);
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Image {
            image,
            to_node: matrix,
            state,
        });
        scene
    }

    fn flate_data(bytes: &[u8]) -> ImageData {
        let z = zlib_stored(bytes);
        ImageData::Flate {
            source: Source::from(z.clone()),
            range: 0..z.len(),
            predictor: None,
            cut: Cut::default(),
        }
    }

    fn view(width: u32, height: u32) -> View {
        View {
            width,
            height,
            page_to_pixel: Matrix::identity(),
        }
    }

    fn fast(scene: &Scene, width: u32, height: u32) -> Result<Image, Error> {
        render::render(scene, &view(width, height), &Options { mode: Mode::Fast })
    }

    fn exact(scene: &Scene, width: u32, height: u32, samples: u32) -> Result<Image, Error> {
        render::render(
            scene,
            &view(width, height),
            &Options {
                mode: Mode::Exact { samples, seed: 7 },
            },
        )
    }

    fn max_diff(a: &Image, b: &Image) -> u8 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        a.rgb
            .iter()
            .zip(&b.rgb)
            .map(|(&x, &y)| x.abs_diff(y))
            .max()
            .unwrap_or(0)
    }

    fn stats(a: &Image, b: &Image) -> (f64, u8, u8) {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let mut sum = 0u64;
        let mut hist = [0u64; 256];
        for (pa, pb) in a
            .rgb
            .as_chunks::<3>()
            .0
            .iter()
            .zip(b.rgb.as_chunks::<3>().0.iter())
        {
            let mut largest = 0u8;
            for ch in 0..3 {
                let d = pa[ch].abs_diff(pb[ch]);
                sum += u64::from(d);
                largest = largest.max(d);
            }
            hist[usize::from(largest)] += 1;
        }
        let samples = a.rgb.len() as f64;
        let pixels = (a.rgb.len() / 3) as u128;
        let cutoff = (pixels * 99).div_ceil(100).max(1);
        let mut acc = 0u128;
        let mut p99 = 0u8;
        for (value, &count) in hist.iter().enumerate() {
            acc += u128::from(count);
            if acc >= cutoff {
                p99 = value as u8;
                break;
            }
        }
        let max = hist.iter().rposition(|&c| c > 0).unwrap_or(0) as u8;
        (sum as f64 / samples, p99, max)
    }

    fn smooth_image(width: usize, height: usize, seed: f64) -> Vec<u8> {
        let mut out = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            let fy = y as f64 / height.max(1) as f64;
            for x in 0..width {
                let fx = x as f64 / width.max(1) as f64;
                let a = (fx * 6.0 + seed).sin() * (fy * 5.0 + 0.3 * seed).cos();
                let b = ((fx + fy) * 7.0 + 1.3 * seed).sin();
                let c = (fx * 3.0 - fy * 4.0 + 2.1 * seed).cos();
                let r = (127.5 + 90.0 * a + 30.0 * b).clamp(0.0, 255.0);
                let g = (120.0 + 80.0 * b + 35.0 * c).clamp(0.0, 255.0);
                let bl = (135.0 + 75.0 * c + 30.0 * a).clamp(0.0, 255.0);
                out.push(r as u8);
                out.push(g as u8);
                out.push(bl as u8);
            }
        }
        out
    }

    fn random_bytes(rng: &mut Rng, len: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            bytes.push((rng.next() >> 24) as u8);
        }
        bytes
    }

    #[test]
    fn random_flate_images_match_memory_path() {
        let mut rng = Rng::new(0x1234_5678_9abc_def1);
        for case in 0..60 {
            let width = 1 + rng.below(300);
            let height = 1 + rng.below(300);
            let bytes = smooth_image(width, height, case as f64 * 0.37);
            let view_w = 24 + rng.below(49);
            let view_h = 24 + rng.below(49);
            let box_w = 4.0 + rng.unit() * (view_w as f64 * 1.1 + 8.0);
            let box_h = 4.0 + rng.unit() * (view_h as f64 * 1.1 + 8.0);
            let x0 = rng.unit() * (view_w as f64 - box_w) + 0.13;
            let y0 = rng.unit() * (view_h as f64 - box_h) + 0.29;
            let swap = rng.next() & 1 == 0;
            let sx = if rng.next() & 1 == 0 { 1.0 } else { -1.0 };
            let sy = if rng.next() & 1 == 0 { 1.0 } else { -1.0 };
            let matrix = oriented_matrix(x0, y0, box_w, box_h, swap, sx, sy);
            let flate = image_scene(
                width as u32,
                height as u32,
                flate_data(&bytes),
                matrix,
                false,
            );
            let memory = image_scene(
                width as u32,
                height as u32,
                ImageData::Rgb(Arc::from(bytes)),
                matrix,
                false,
            );
            let got = fast(&flate, view_w as u32, view_h as u32).unwrap();
            let expected = fast(&memory, view_w as u32, view_h as u32).unwrap();
            let diff = max_diff(&got, &expected);
            assert!(
                diff <= 1,
                "caso {case}: {width}x{height} en {view_w}x{view_h}, max diff {diff}"
            );
        }
    }

    #[test]
    fn random_flate_images_match_exact_mode() {
        let mut rng = Rng::new(0x0fed_cba9_8765_4321);
        for case in 0..60 {
            let width = 1 + rng.below(300);
            let height = 1 + rng.below(300);
            let bytes = smooth_image(width, height, 3.1 + case as f64 * 0.53);
            let view_w = 16 + rng.below(41);
            let view_h = 16 + rng.below(41);
            let box_w = 4.0 + rng.unit() * (view_w as f64 * 1.0 + 10.0);
            let box_h = 4.0 + rng.unit() * (view_h as f64 * 1.0 + 10.0);
            let x0 = rng.unit() * (view_w as f64 - box_w) + 0.17;
            let y0 = rng.unit() * (view_h as f64 - box_h) + 0.31;
            let swap = rng.next() & 1 == 0;
            let sx = if rng.next() & 1 == 0 { 1.0 } else { -1.0 };
            let sy = if rng.next() & 1 == 0 { 1.0 } else { -1.0 };
            let matrix = oriented_matrix(x0, y0, box_w, box_h, swap, sx, sy);
            let flate = image_scene(
                width as u32,
                height as u32,
                flate_data(&bytes),
                matrix,
                false,
            );
            let got = fast(&flate, view_w as u32, view_h as u32).unwrap();
            let reference = exact(&flate, view_w as u32, view_h as u32, 64).unwrap();
            let (mean, p99, max) = stats(&got, &reference);
            assert!(
                mean <= 1.0 && p99 <= 8,
                "caso {case}: {width}x{height} en {view_w}x{view_h}, media {mean:.3} p99 {p99} max {max}"
            );
        }
    }

    #[test]
    fn longer_stream_is_ignored_and_short_stream_errors() {
        let pixels = vec![10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let mut longer = pixels.clone();
        longer.extend_from_slice(&[1, 2, 3, 4, 5]);
        let matrix = Matrix::new(2.0, 0.0, 0.0, -2.0, 0.0, 2.0);
        let flate = image_scene(2, 2, flate_data(&longer), matrix, false);
        let memory = image_scene(
            2,
            2,
            ImageData::Rgb(Arc::from(pixels.clone())),
            matrix,
            false,
        );
        let got = fast(&flate, 2, 2).unwrap();
        let expected = fast(&memory, 2, 2).unwrap();
        assert!(max_diff(&got, &expected) <= 1);

        let short = image_scene(2, 2, flate_data(&pixels[..11]), matrix, false);
        // Se dibuja lo que se ha leído; lo que falta, en gris.
        for image in [fast(&short, 2, 2), exact(&short, 2, 2, 1)] {
            let image = image.unwrap();
            assert_eq!(
                image.rgb[..11],
                [10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110]
            );
            assert_eq!(image.rgb[11], DAMAGED_GRAY);
        }
    }

    /// Una imagen cortada de la que casi no se lee nada.
    fn torn_scene(width: u32, height: u32) -> Scene {
        let mut data = zlib_stored(&[0; 100]);
        data.truncate(50);
        let data = ImageData::Flate {
            range: 0..data.len(),
            source: Source::from(data),
            predictor: None,
            cut: Cut::default(),
        };
        let matrix = Matrix::new(4.0, 0.0, 0.0, -4.0, 0.0, 4.0);
        image_scene(width, height, data, matrix, false)
    }

    #[test]
    fn a_torn_image_too_big_to_rebuild_is_flat_gray() {
        // 3 TB y 192 MB: ni se guardan ni se recorren en gris.
        for (width, height) in [(1_000_000, 1_000_000), (8000, 8000)] {
            let scene = torn_scene(width, height);
            assert!(scene.warnings().is_empty());
            let image = fast(&scene, 4, 4).unwrap();
            assert!(image.rgb.iter().all(|&v| v == DAMAGED_GRAY));
            assert_eq!(scene.warnings().len(), 1);
        }
    }

    #[test]
    fn torn_images_that_do_not_fit_together_are_gray() {
        // Juntas pasan de 256 MB: se intentan leer en serie.
        let mut scene = torn_scene(7000, 7000);
        let second = torn_scene(7000, 7000);
        let image = scene.add_image(second.images[0].clone());
        let mut op = scene.nodes[scene.root.index()].ops[0];
        let Op::Image { image: id, .. } = &mut op else {
            panic!("no es una imagen");
        };
        *id = image;
        let root = scene.root;
        scene.nodes[root.index()].ops.push(op);
        let image = fast(&scene, 4, 4).unwrap();
        assert!(image.rgb.iter().all(|&v| v == DAMAGED_GRAY));
    }

    #[test]
    fn salvage_is_bounded_by_what_was_read() {
        let mut data = zlib_stored(&[0; 100]);
        data.truncate(50);
        assert!(matches!(salvage(&data, None, 1 << 40), Some(None)));
        // Menos de 128 MB, pero 50 bytes no dan para tanto.
        assert!(matches!(salvage(&data, None, 1 << 26), Some(None)));
        let mut long = zlib_stored(&vec![0; 100_000]);
        long.truncate(50_000);
        assert!(matches!(salvage(&long, None, 100_000), Some(Some(_))));
        assert!(salvage(b"no es zlib", None, 120).is_none());
    }

    #[test]
    fn exact_mode_rejects_flate_over_one_gigabyte() {
        let scene = image_scene(
            20000,
            20000,
            ImageData::Flate {
                source: Source::from(Vec::new()),
                range: 0..0,
                predictor: None,
                cut: Cut::default(),
            },
            Matrix::identity(),
            false,
        );
        let err = exact(&scene, 4, 4, 1).unwrap_err();
        assert!(
            matches!(&err, Error::Unsupported(message) if message.contains("1 GB")),
            "{err}"
        );
    }

    #[test]
    fn rotated_flate_image_falls_back_to_memory_path() {
        let mut rng = Rng::new(0xabcdef_12345678);
        let width = 13u32;
        let height = 9u32;
        let bytes = random_bytes(&mut rng, (width * height * 3) as usize);
        let angle = 30.0f64.to_radians();
        let (s, c) = (angle.sin(), angle.cos());
        let scale = 4.0;
        let matrix = Matrix::new(c * scale, s * scale, -s * scale, c * scale, 18.0, 9.0);
        let flate = image_scene(width, height, flate_data(&bytes), matrix, false);
        let memory = image_scene(
            width,
            height,
            ImageData::Rgb(Arc::from(bytes)),
            matrix,
            false,
        );
        let got = fast(&flate, 64, 64).unwrap();
        let expected = fast(&memory, 64, 64).unwrap();
        assert_eq!(got.rgb, expected.rgb);
    }

    #[test]
    fn streaming_base_draws_later_operations_on_top() {
        let width = 17u32;
        let height = 11u32;
        let bytes = smooth_image(width as usize, height as usize, 1.7);
        let matrix = oriented_matrix(1.3, 2.1, 20.4, 15.7, true, -1.0, 1.0);
        let mut flate = image_scene(width, height, flate_data(&bytes), matrix, false);
        let mut memory = image_scene(
            width,
            height,
            ImageData::Rgb(Arc::from(bytes)),
            matrix,
            false,
        );
        let add_overlay = |scene: &mut Scene| {
            let mut builder = PathBuilder::new();
            builder.rect(Rect::new(0.0, 0.0, 32.0, 32.0));
            let path = scene.add_path(builder.finish());
            let state = scene.add_state(State {
                fill_alpha: 0.4,
                ..State::default()
            });
            let paint = scene.add_paint(Paint::Rgb([0.2, 0.7, 0.9]));
            let root = scene.root;
            scene.nodes[root.index()].ops.push(Op::Fill {
                path,
                to_node: crate::scene::MatrixId(0),
                rule: FillRule::NonZero,
                paint,
                state,
            });
        };
        add_overlay(&mut flate);
        add_overlay(&mut memory);
        let got = fast(&flate, 32, 32).unwrap();
        let expected = fast(&memory, 32, 32).unwrap();
        let diff = max_diff(&got, &expected);
        assert!(diff <= 1, "max diff {diff}");
    }

    #[test]
    fn interpolate_does_not_change_reduction() {
        let bytes = smooth_image(8, 8, 0.9);
        let matrix = oriented_matrix(0.0, 0.0, 4.0, 4.0, false, 1.0, -1.0);
        let flate_true = image_scene(8, 8, flate_data(&bytes), matrix, true);
        let memory_false = image_scene(8, 8, ImageData::Rgb(Arc::from(bytes)), matrix, false);
        let got = fast(&flate_true, 4, 4).unwrap();
        let expected = fast(&memory_false, 4, 4).unwrap();
        assert!(max_diff(&got, &expected) <= 1);
    }

    #[test]
    #[ignore]
    fn thread_probe() {
        let mut rng = Rng::new(0xdead_beef_cafe_1234);
        let width = 800usize;
        let height = 700usize;
        let bytes = random_bytes(&mut rng, width * height * 3);
        let matrix = oriented_matrix(-2.7, 1.4, 55.3, 42.6, true, -1.0, 1.0);
        let scene = image_scene(
            width as u32,
            height as u32,
            flate_data(&bytes),
            matrix,
            false,
        );
        let image = fast(&scene, 53, 41).unwrap();
        let hex: String = image.rgb.iter().map(|b| format!("{b:02x}")).collect();
        println!("PROBE:{hex}");
    }

    #[test]
    fn thread_counts_produce_identical_images() {
        let exe = std::env::current_exe().expect("ruta del test");
        let run_probe = |threads: &str| -> String {
            let output = std::process::Command::new(&exe)
                .arg("--exact")
                .arg("render::fast::stream_image::tests::thread_probe")
                .arg("--ignored")
                .arg("--nocapture")
                .env("TESEO_THREADS", threads)
                .output()
                .expect("lanzar sonda");
            assert!(
                output.status.success(),
                "la sonda con {threads} hilos falló: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            stdout
                .lines()
                .find_map(|line| line.strip_prefix("PROBE:"))
                .expect("salida de la sonda")
                .to_string()
        };
        let one = run_probe("1");
        let three = run_probe("3");
        let ten = run_probe("10");
        assert_eq!(one, three);
        assert_eq!(one, ten);
    }
}
