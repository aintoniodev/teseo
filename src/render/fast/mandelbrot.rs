//! Aceleración del sombreado tipo 1 con la función de Mandelbrot del oráculo.
//!
//! La función se reconoce por la semántica de su bucle compilado y de sus
//! salidas (ver `function::batch::compile`). El interior de la cardioide
//! principal y del disco de periodo 2 se pinta directamente en negro; el
//! resto se evalúa en carriles anchos por filas, y los puntos que aguantan
//! 64 iteraciones pasan a una segunda fase con detección de periodicidad
//! (tipo Brent, con igualdad exacta: si `z` se repite, el bucle no escapa
//! nunca, porque cada paso es determinista). Cada píxel se calcula de forma
//! independiente, así que la imagen es idéntica byte a byte con uno o con todos los hilos.

use crate::error::Error;
use crate::geom::Matrix;
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, Op, Scene};
use crate::shading::ShadingKind;
use crate::view::View;
use std::sync::atomic::Ordering;

/// Carriles de la primera fase (bloques de 8 sobre la fila).
const PHASE1_W: usize = 8;
/// Carriles de la segunda fase (pila activa de 16 carriles).
const PHASE2_W: usize = 16;
/// Iteraciones de la primera fase antes de pasar a la fase con periodicidad.
const CAP: u32 = 64;

#[derive(Clone, Copy)]
struct RenderParams {
    to_domain: Matrix,
    domain: [f64; 4],
    range: [[f64; 2]; 3],
    scale: f64,
    cos_d: [f64; 3],
    sin_d: [f64; 3],
    threshold: u32,
    width: usize,
    height: usize,
}

#[derive(Clone, Copy)]
struct Pending {
    pos: u32,
    cx: f64,
    cy: f64,
    zr: f64,
    zi: f64,
}

/// Si la escena es un único sombreado de función con la función reconocida,
/// la dibuja directamente y devuelve `None` en cualquier otro caso.
pub(super) fn try_render(scene: &Scene, view: &View) -> Option<Result<Image, Error>> {
    let params = recognize(scene, view)?;
    Some(render(&params))
}

fn recognize(scene: &Scene, view: &View) -> Option<RenderParams> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if root.bbox.is_some() || root.group.is_some() || root.ops.len() != 1 {
        return None;
    }
    let Op::Shade {
        shading,
        to_node,
        state,
    } = root.ops[0]
    else {
        return None;
    };
    let state = scene.states.get(state.index())?;
    if state.fill_alpha != 1.0
        || state.blend != Blend::Normal
        || state.clip.is_some()
        || state.soft_mask.is_some()
    {
        return None;
    }
    let shade = scene.shadings.get(shading.index())?;
    if shade.bbox.is_some() {
        return None;
    }
    let ShadingKind::FunctionBased {
        domain,
        matrix,
        function,
    } = &shade.kind
    else {
        return None;
    };
    let to_mat = *scene.matrices.get(to_node.index())?;
    let op_to_device = to_mat.then(view.page_to_pixel);
    let inv_dev = op_to_device.invert()?;
    let inv_matrix = matrix.invert()?;
    let to_domain = inv_dev.then(inv_matrix);
    let batch = function.batch();
    let plan = batch.mandelbrot_plan()?;
    if plan.domain.len() != 2 || plan.range.len() < 3 || !plan.scale.is_finite() {
        return None;
    }
    let mut range = [[0.0f64; 2]; 3];
    for (i, slot) in range.iter_mut().enumerate() {
        *slot = [plan.range[i].0, plan.range[i].1];
    }
    let mut cos_d = [1.0f64; 3];
    let mut sin_d = [0.0f64; 3];
    for i in 0..3 {
        let rad = plan.offsets[i].to_radians();
        cos_d[i] = rad.cos();
        sin_d[i] = rad.sin();
    }
    Some(RenderParams {
        to_domain,
        domain: [domain[0], domain[1], domain[2], domain[3]],
        range,
        scale: plan.scale,
        cos_d,
        sin_d,
        threshold: plan.threshold,
        width: view.width as usize,
        height: view.height as usize,
    })
}

fn render(params: &RenderParams) -> Result<Image, Error> {
    let total = params
        .width
        .checked_mul(params.height)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| Error::Invalid("imagen demasiado grande".into()))?;
    let rows = pool::parallel_map(params.height, |row| render_row(params, row));
    let mut rgb = Vec::with_capacity(total);
    let mut pending = Vec::new();
    for (row_bytes, row_pending) in rows {
        rgb.extend_from_slice(&row_bytes);
        pending.extend_from_slice(&row_pending);
    }
    fill_pending(params, &pending, &mut rgb);
    Image::new(params.width as u32, params.height as u32, rgb)
}

fn render_row(params: &RenderParams, row: usize) -> (Vec<u8>, Vec<Pending>) {
    let width = params.width;
    let m = params.to_domain;
    let y = row as f64 + 0.5;
    let mut cx = vec![0.0f64; width];
    let mut cy = vec![0.0f64; width];
    let mut kind = vec![0u8; width];
    for col in 0..width {
        let x = col as f64 + 0.5;
        let px = m.a * x + m.c * y + m.e;
        let py = m.b * x + m.d * y + m.f;
        cx[col] = px;
        cy[col] = py;
        let inside_domain = px >= params.domain[0]
            && px <= params.domain[1]
            && py >= params.domain[2]
            && py <= params.domain[3];
        kind[col] = if !inside_domain {
            0
        } else if in_main_components(px, py) {
            1
        } else {
            3
        };
    }
    let mut counts = vec![0u32; width];
    let mut pending = Vec::new();
    let mut start = 0usize;
    while start < width {
        let lanes = (width - start).min(PHASE1_W);
        let mut alive = [0u32; PHASE1_W];
        let mut lane_cx = [0.0f64; PHASE1_W];
        let mut lane_cy = [0.0f64; PHASE1_W];
        let mut zr = [0.0f64; PHASE1_W];
        let mut zi = [0.0f64; PHASE1_W];
        let mut n = [0u32; PHASE1_W];
        let mut done = [0u32; PHASE1_W];
        let mut result_n = [0u32; PHASE1_W];
        for lane in 0..lanes {
            if kind[start + lane] == 3 {
                alive[lane] = 1;
                lane_cx[lane] = cx[start + lane];
                lane_cy[lane] = cy[start + lane];
            }
        }
        if alive.iter().any(|&a| a != 0) {
            let mut iter = 0u32;
            while iter < CAP {
                for lane in 0..PHASE1_W {
                    let active = alive[lane];
                    let zr_v = zr[lane];
                    let zi_v = zi[lane];
                    let zr2 = zr_v * zr_v;
                    let zi2 = zi_v * zi_v;
                    let cond = u32::from(zi2 + zr2 < 4.0);
                    let go = active & cond;
                    let stop = active & (1 - cond);
                    let nzr = (zr2 - zi2) + lane_cx[lane];
                    let nzi = (zr_v * zi_v) * 2.0 + lane_cy[lane];
                    zr[lane] = if go != 0 { nzr } else { zr_v };
                    zi[lane] = if go != 0 { nzi } else { zi_v };
                    n[lane] += go;
                    done[lane] |= stop;
                    let keep = 1 - stop;
                    result_n[lane] = result_n[lane] * keep + n[lane] * stop;
                    alive[lane] = go;
                }
                iter += 1;
                if !alive.iter().any(|&a| a != 0) {
                    break;
                }
            }
        }
        for lane in 0..PHASE1_W {
            if lane >= lanes {
                continue;
            }
            let col = start + lane;
            if done[lane] != 0 {
                kind[col] = 2;
                counts[col] = result_n[lane];
            } else if alive[lane] != 0 {
                pending.push(Pending {
                    pos: (row * width + col) as u32,
                    cx: lane_cx[lane],
                    cy: lane_cy[lane],
                    zr: zr[lane],
                    zi: zi[lane],
                });
            }
        }
        start += PHASE1_W;
    }
    let mut bytes = vec![0u8; width * 3];
    let mut red = vec![0u8; width];
    let mut green = vec![0u8; width];
    let mut blue = vec![0u8; width];
    color_row(&counts, params, &mut red, &mut green, &mut blue);
    for col in 0..width {
        match kind[col] {
            0 => {
                bytes[col * 3] = 255;
                bytes[col * 3 + 1] = 255;
                bytes[col * 3 + 2] = 255;
            }
            1 | 3 => {}
            _ => {
                bytes[col * 3] = red[col];
                bytes[col * 3 + 1] = green[col];
                bytes[col * 3 + 2] = blue[col];
            }
        }
    }
    (bytes, pending)
}

fn color_row(
    counts: &[u32],
    params: &RenderParams,
    red: &mut [u8],
    green: &mut [u8],
    blue: &mut [u8],
) {
    for col in 0..counts.len() {
        let q = (counts[col] as f64).sqrt() * params.scale;
        let x = q.to_radians();
        let (s, c) = sin_cos_full(x);
        let raw = [
            (s * params.cos_d[0] + c * params.sin_d[0] + 1.0) * 0.5,
            (s * params.cos_d[1] + c * params.sin_d[1] + 1.0) * 0.5,
            (s * params.cos_d[2] + c * params.sin_d[2] + 1.0) * 0.5,
        ];
        let mut out = [0u8; 3];
        for ch in 0..3 {
            let (lo, hi) = (params.range[ch][0], params.range[ch][1]);
            let clamped = raw[ch].max(lo).min(hi);
            let value = (clamped as f32).clamp(0.0, 1.0);
            out[ch] = (value * 255.0 + 0.5).floor() as u8;
        }
        red[col] = out[0];
        green[col] = out[1];
        blue[col] = out[2];
    }
}

fn fill_pending(params: &RenderParams, pending: &[Pending], rgb: &mut [u8]) {
    if pending.is_empty() {
        return;
    }
    let threads = pool::thread_count().min(pending.len()).max(1);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || run_pending_worker(params, pending, &next);
    let results: Vec<Vec<(u32, [u8; 3])>> = if threads == 1 {
        vec![work()]
    } else {
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(threads);
            for _ in 0..threads {
                let work = &work;
                handles.push(scope.spawn(work));
            }
            handles
                .into_iter()
                .map(|h| h.join().expect("hilo de la fase 2"))
                .collect()
        })
    };
    for part in results {
        for (pos, color) in part {
            let offset = pos as usize * 3;
            rgb[offset..offset + 3].copy_from_slice(&color);
        }
    }
}

struct Phase2Lanes {
    cx: [f64; PHASE2_W],
    cy: [f64; PHASE2_W],
    zr: [f64; PHASE2_W],
    zi: [f64; PHASE2_W],
    snap_r: [f64; PHASE2_W],
    snap_i: [f64; PHASE2_W],
    n: [u32; PHASE2_W],
    pos: [u32; PHASE2_W],
    power: [u32; PHASE2_W],
    lam: [u32; PHASE2_W],
    active: [u32; PHASE2_W],
    finished: [u32; PHASE2_W],
    escaped: [u32; PHASE2_W],
    threshold: u32,
}

impl Phase2Lanes {
    fn new(threshold: u32) -> Self {
        Self {
            cx: [0.0; PHASE2_W],
            cy: [0.0; PHASE2_W],
            zr: [0.0; PHASE2_W],
            zi: [0.0; PHASE2_W],
            snap_r: [0.0; PHASE2_W],
            snap_i: [0.0; PHASE2_W],
            n: [CAP; PHASE2_W],
            pos: [0u32; PHASE2_W],
            power: [1; PHASE2_W],
            lam: [0; PHASE2_W],
            active: [0; PHASE2_W],
            finished: [0; PHASE2_W],
            escaped: [0; PHASE2_W],
            threshold,
        }
    }

    fn load(&mut self, lane: usize, p: Pending) {
        self.cx[lane] = p.cx;
        self.cy[lane] = p.cy;
        self.zr[lane] = p.zr;
        self.zi[lane] = p.zi;
        self.snap_r[lane] = p.zr;
        self.snap_i[lane] = p.zi;
        self.n[lane] = CAP;
        self.pos[lane] = p.pos;
        self.power[lane] = 1;
        self.lam[lane] = 0;
        self.active[lane] = 1;
    }
}

/// Un paso de los 16 carriles activos: avance de `z`/`n`, detección de
/// periodicidad de Brent con igualdad exacta y decisión de fin. Sin ramas por
/// carril para que el compilador lo vectorice con NEON.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn phase2_step(
    cx: &[f64; PHASE2_W],
    cy: &[f64; PHASE2_W],
    zr: &mut [f64; PHASE2_W],
    zi: &mut [f64; PHASE2_W],
    snap_r: &mut [f64; PHASE2_W],
    snap_i: &mut [f64; PHASE2_W],
    n: &mut [u32; PHASE2_W],
    power: &mut [u32; PHASE2_W],
    lam: &mut [u32; PHASE2_W],
    active: &[u32; PHASE2_W],
    finished: &mut [u32; PHASE2_W],
    escaped: &mut [u32; PHASE2_W],
    threshold: u32,
) -> u32 {
    for lane in 0..PHASE2_W {
        let a = active[lane];
        let zr_v = zr[lane];
        let zi_v = zi[lane];
        let zr2 = zr_v * zr_v;
        let zi2 = zi_v * zi_v;
        let cond = u32::from(zi2 + zr2 < 4.0);
        let go = a & cond;
        let stop = a & (1 - cond);
        let nzr = (zr2 - zi2) + cx[lane];
        let nzi = (zr_v * zi_v) * 2.0 + cy[lane];
        let new_zr = if go != 0 { nzr } else { zr_v };
        let new_zi = if go != 0 { nzi } else { zi_v };
        zr[lane] = new_zr;
        zi[lane] = new_zi;
        let new_n = n[lane] + go;
        n[lane] = new_n;
        let lam1 = lam[lane] + 1;
        let reset = go & u32::from(lam1 == power[lane]);
        let keep = 1 - reset;
        let reset_f = reset as f64;
        let keep_f = 1.0 - reset_f;
        lam[lane] = lam[lane] * (1 - go) + go * keep * lam1;
        let doubled = power[lane] << 1;
        power[lane] = power[lane] * keep + doubled * reset;
        let sr = snap_r[lane] * keep_f + new_zr * reset_f;
        let si = snap_i[lane] * keep_f + new_zi * reset_f;
        snap_r[lane] = sr;
        snap_i[lane] = si;
        let diff_r = new_zr - sr;
        let diff_i = new_zi - si;
        let det = go
            & keep
            & u32::from(new_n > CAP + 4)
            & u32::from(diff_r == 0.0)
            & u32::from(diff_i == 0.0);
        let black = det | (go & u32::from(new_n >= threshold));
        finished[lane] = stop | black;
        escaped[lane] = stop;
    }
    let mut any = 0u32;
    for &flag in finished.iter() {
        any |= flag;
    }
    any
}

fn run_pending_worker(
    params: &RenderParams,
    items: &[Pending],
    next_item: &std::sync::atomic::AtomicUsize,
) -> Vec<(u32, [u8; 3])> {
    let mut lanes = Phase2Lanes::new(params.threshold);
    let mut active_count = 0usize;
    for lane in 0..PHASE2_W {
        let index = next_item.fetch_add(1, Ordering::Relaxed);
        if index < items.len() {
            lanes.load(lane, items[index]);
            active_count += 1;
        }
    }
    let mut out = Vec::new();
    let threshold = lanes.threshold;
    while active_count > 0 {
        let any = {
            let l = &mut lanes;
            phase2_step(
                &l.cx,
                &l.cy,
                &mut l.zr,
                &mut l.zi,
                &mut l.snap_r,
                &mut l.snap_i,
                &mut l.n,
                &mut l.power,
                &mut l.lam,
                &l.active,
                &mut l.finished,
                &mut l.escaped,
                threshold,
            )
        };
        if any == 0 {
            continue;
        }
        for lane in 0..PHASE2_W {
            if lanes.finished[lane] == 0 {
                continue;
            }
            if lanes.escaped[lane] != 0 {
                let mut color = [0u8; 3];
                color_from_count_into(lanes.n[lane], params, &mut color);
                out.push((lanes.pos[lane], color));
            }
            lanes.active[lane] = 0;
            active_count -= 1;
            let index = next_item.fetch_add(1, Ordering::Relaxed);
            if index < items.len() {
                lanes.load(lane, items[index]);
                active_count += 1;
            }
        }
    }
    out
}

fn in_main_components(cr: f64, ci: f64) -> bool {
    let x = cr - 0.25;
    let y2 = ci * ci;
    let q = x * x + y2;
    let cardioid = q * (q + x) + 2.0e-12 < 0.25 * y2;
    let x1 = cr + 1.0;
    let disk = x1 * x1 + y2 + 2.0e-12 < 0.0625;
    cardioid || disk
}

#[inline]
fn sin_cos_full(x: f64) -> (f64, f64) {
    const TAU: f64 = std::f64::consts::TAU;
    let k = (x / TAU).round();
    let r = x - k * TAU;
    let r2 = r * r;
    let mut sp = 1.0 / 51_090_942_171_709_440_000.0;
    sp = sp * r2 - 1.0 / 121_645_100_408_832_000.0;
    sp = sp * r2 + 1.0 / 355_687_428_096_000.0;
    sp = sp * r2 - 1.0 / 1_307_674_368_000.0;
    sp = sp * r2 + 1.0 / 6_227_020_800.0;
    sp = sp * r2 - 1.0 / 39_916_800.0;
    sp = sp * r2 + 1.0 / 362_880.0;
    sp = sp * r2 - 1.0 / 5040.0;
    sp = sp * r2 + 1.0 / 120.0;
    sp = sp * r2 - 1.0 / 6.0;
    sp = sp * r2 + 1.0;
    let sin_r = r * sp;
    let mut cp = -1.0 / 1_124_000_727_777_607_680_000.0;
    cp = cp * r2 + 1.0 / 2_432_902_008_176_640_000.0;
    cp = cp * r2 - 1.0 / 6_402_373_705_728_000.0;
    cp = cp * r2 + 1.0 / 20_922_789_888_000.0;
    cp = cp * r2 - 1.0 / 87_178_291_200.0;
    cp = cp * r2 + 1.0 / 479_001_600.0;
    cp = cp * r2 - 1.0 / 3_628_800.0;
    cp = cp * r2 + 1.0 / 40_320.0;
    cp = cp * r2 - 1.0 / 720.0;
    cp = cp * r2 + 1.0 / 24.0;
    cp = cp * r2 - 0.5;
    let cos_r = cp * r2 + 1.0;
    (sin_r, cos_r)
}

#[inline]
fn color_from_count_into(n: u32, params: &RenderParams, out: &mut [u8; 3]) {
    let q = (n as f64).sqrt() * params.scale;
    let r = q.to_radians();
    let (s, c) = sin_cos_full(r);
    for ch in 0..3 {
        let sv = s * params.cos_d[ch] + c * params.sin_d[ch];
        let raw = (sv + 1.0) / 2.0;
        let (lo, hi) = (params.range[ch][0], params.range[ch][1]);
        let clamped = if raw < lo {
            lo
        } else if raw > hi {
            hi
        } else {
            raw
        };
        let value = (clamped as f32).clamp(0.0, 1.0);
        out[ch] = (value * 255.0).round() as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THRESHOLD: u32 = 10_000;

    struct SplitMix64 {
        state: u64,
    }

    impl SplitMix64 {
        fn new(seed: u64) -> Self {
            Self { state: seed }
        }

        fn next_u64(&mut self) -> u64 {
            self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn next_unit(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
        }
    }

    fn pixel_center(row: usize, col: usize) -> (f64, f64) {
        let cx = (col as f64 + 0.5) * 2.8 / 2000.0 - 1.4 - 0.7;
        let cy = 1.4 - (row as f64 + 0.5) * 2.8 / 2000.0;
        (cx, cy)
    }

    fn reference_iterations(cx: f64, cy: f64) -> (u32, bool) {
        let mut zr = 0.0f64;
        let mut zi = 0.0f64;
        let mut n = 0u32;
        while n < THRESHOLD {
            let zr2 = zr * zr;
            let zi2 = zi * zi;
            if zi2 + zr2 >= 4.0 {
                return (n, true);
            }
            let next_zr = (zr2 - zi2) + cx;
            let next_zi = (zr * zi) * 2.0 + cy;
            zr = next_zr;
            zi = next_zi;
            n += 1;
        }
        (n, false)
    }

    fn fast_iterations(cx: f64, cy: f64) -> (u32, bool) {
        let mut zr = 0.0f64;
        let mut zi = 0.0f64;
        for completed in 0..CAP {
            let zr2 = zr * zr;
            let zi2 = zi * zi;
            if zi2 + zr2 >= 4.0 {
                return (completed, true);
            }
            let next_zr = (zr2 - zi2) + cx;
            let next_zi = (zr * zi) * 2.0 + cy;
            zr = next_zr;
            zi = next_zi;
        }
        let mut lanes = Phase2Lanes::new(THRESHOLD);
        lanes.load(
            0,
            Pending {
                pos: 0,
                cx,
                cy,
                zr,
                zi,
            },
        );
        loop {
            let l = &mut lanes;
            let any = phase2_step(
                &l.cx,
                &l.cy,
                &mut l.zr,
                &mut l.zi,
                &mut l.snap_r,
                &mut l.snap_i,
                &mut l.n,
                &mut l.power,
                &mut l.lam,
                &l.active,
                &mut l.finished,
                &mut l.escaped,
                THRESHOLD,
            );
            if any != 0 {
                break;
            }
        }
        (lanes.n[0], lanes.escaped[0] != 0)
    }

    fn assert_fast_matches_reference(cx: f64, cy: f64) {
        let reference = reference_iterations(cx, cy);
        let fast = fast_iterations(cx, cy);
        if reference.1 {
            assert_eq!(
                fast, reference,
                "c = ({cx:?}, {cy:?}) debe escapar con las mismas iteraciones"
            );
        } else {
            assert!(
                !fast.1,
                "c = ({cx:?}, {cy:?}) no debe escapar en la ruta rápida"
            );
            assert!(
                fast.0 <= THRESHOLD,
                "c = ({cx:?}, {cy:?}) debe terminar como máximo en {THRESHOLD} iteraciones"
            );
        }
    }

    #[test]
    fn late_escaping_pixels_match_scalar_reference() {
        let pixels = [
            (338, 1424),
            (378, 1436),
            (533, 1293),
            (740, 1767),
            (813, 675),
            (854, 891),
        ];
        for (row, col) in pixels {
            let (cx, cy) = pixel_center(row, col);
            assert_fast_matches_reference(cx, cy);
        }
    }

    #[test]
    fn random_boundary_ring_matches_scalar_reference() {
        let mut rng = SplitMix64::new(0x5EED_1234);
        for _ in 0..1_000 {
            let angle = rng.next_unit() * std::f64::consts::TAU;
            let radius = 0.9 + 0.25 * rng.next_unit();
            let cx = -0.75 + radius * angle.cos();
            let cy = radius * angle.sin();
            assert_fast_matches_reference(cx, cy);
        }
    }
}
