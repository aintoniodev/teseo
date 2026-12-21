//! Dibujo de la página: muestras adaptativas por píxel y resto por el camino general.

use super::eval::{Scratch, eval_node_point};
use super::texture::build_textures;
use super::types::MemoPlan;
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, Op, Scene};
use crate::view::View;

const INITIAL_SAMPLES: u32 = 16;
const SAMPLE_BATCH: u32 = 16;
const MAX_SAMPLES: u32 = 256;
/// Desviación estándar máxima de la media, en niveles de 0 a 255.
const STDERR_TOLERANCE: f64 = 0.6;
const R2_ALPHA_X: f64 = 0.7548776662466927;
const R2_ALPHA_Y: f64 = 0.5698402909980532;

struct PageCtx<'a> {
    scene: &'a Scene,
    plan: &'a MemoPlan,
    built: &'a [Option<super::types::Texture>],
    width: u32,
    device_to_root: Matrix,
    root_fast: Option<(usize, Matrix)>,
    background: Option<&'a [u8]>,
}

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn unit(h: u64) -> f64 {
    (h >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
}

fn offsets(col: u32, row: u32) -> (f64, f64) {
    let key = mix64(
        u64::from(col)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(u64::from(row).wrapping_mul(0xD1B5_4A32_D192_ED03))
            .wrapping_add(0x243F_6A88_85A3_08D3),
    );
    (unit(key), unit(mix64(key ^ 0xA076_1D64_78BD_642F)))
}

#[inline]
fn frac(x: f64) -> f64 {
    x - x.floor()
}

#[inline]
fn sample_point(index: u32, off: (f64, f64)) -> (f64, f64) {
    let n = f64::from(index + 1);
    (frac(off.0 + n * R2_ALPHA_X), frac(off.1 + n * R2_ALPHA_Y))
}

fn background_rgb(ctx: &PageCtx<'_>, col: usize, row: usize) -> [f64; 3] {
    let Some(bytes) = ctx.background else {
        return [1.0; 3];
    };
    let off = (row * ctx.width as usize + col) * 3;
    if off + 2 >= bytes.len() {
        return [1.0; 3];
    }
    [
        f64::from(bytes[off]) / 255.0,
        f64::from(bytes[off + 1]) / 255.0,
        f64::from(bytes[off + 2]) / 255.0,
    ]
}

fn sample_pixel(
    ctx: &PageCtx<'_>,
    col: u32,
    row: u32,
    index: u32,
    off: (f64, f64),
    scratch: &mut Scratch,
) -> [f64; 3] {
    let (u, v) = sample_point(index, off);
    let device = Point::new(f64::from(col) + u, f64::from(row) + v);
    let mut canvas = [0.0f32; 4];
    if let Some((child, device_to_child)) = ctx.root_fast {
        let p = device_to_child.apply(device);
        canvas = eval_node_point(ctx.scene, ctx.plan, ctx.built, child, p, scratch);
    } else {
        let root_p = ctx.device_to_root.apply(device);
        super::eval::eval_ops_into(
            &ctx.plan.root_ops,
            root_p,
            ctx.scene,
            ctx.plan,
            ctx.built,
            scratch,
            &mut canvas,
        );
    }
    let a = canvas[3].clamp(0.0, 1.0);
    let bg = background_rgb(ctx, col as usize, row as usize);
    let mut out = [0.0f64; 3];
    for ch in 0..3 {
        let value = (f64::from(canvas[ch].clamp(0.0, 1.0)) * f64::from(a)
            + (1.0 - f64::from(a)) * bg[ch])
            .clamp(0.0, 1.0);
        out[ch] = value;
    }
    out
}

fn stderr_levels(sum: [f64; 3], sumsq: [f64; 3], n: u32) -> f64 {
    let nf = f64::from(n);
    let mut max = 0.0f64;
    for ch in 0..3 {
        let mean = sum[ch] / nf;
        let var = ((sumsq[ch] - nf * mean * mean) / (nf - 1.0)).max(0.0);
        max = max.max((var / nf).sqrt() * 255.0);
    }
    max
}

fn render_pixel(ctx: &PageCtx<'_>, col: u32, row: u32, out: &mut Vec<u8>, scratch: &mut Scratch) {
    let off = offsets(col, row);
    let mut sum = [0.0f64; 3];
    let mut sumsq = [0.0f64; 3];
    let mut n = 0u32;
    loop {
        let end = if n == 0 {
            INITIAL_SAMPLES.min(MAX_SAMPLES)
        } else {
            (n + SAMPLE_BATCH).min(MAX_SAMPLES)
        };
        while n < end {
            let value = sample_pixel(ctx, col, row, n, off, scratch);
            for ch in 0..3 {
                sum[ch] += value[ch];
                sumsq[ch] += value[ch] * value[ch];
            }
            n += 1;
        }
        if n >= MAX_SAMPLES || stderr_levels(sum, sumsq, n) <= STDERR_TOLERANCE {
            break;
        }
    }
    let nf = f64::from(n);
    for &value in &sum {
        let mean = value / nf;
        let byte = (mean * 255.0).round().clamp(0.0, 255.0) as u8;
        out.push(byte);
    }
}

fn root_fast_path(plan: &MemoPlan, device_to_root: Matrix) -> Option<(usize, Matrix)> {
    if plan.root_ops.len() != 1 {
        return None;
    }
    let super::types::CompiledOp::Child {
        child, inv, state, ..
    } = &plan.root_ops[0]
    else {
        return None;
    };
    if state.blend != Blend::Normal
        || state.alpha != 1.0
        || state.mask.is_some()
        || !state.clips.is_empty()
    {
        return None;
    }
    Some((*child, device_to_root.then(*inv)))
}

fn render_memo_page(
    scene: &Scene,
    view: &View,
    plan: &MemoPlan,
    built: &[Option<super::types::Texture>],
    background: Option<&[u8]>,
) -> Result<Image, Error> {
    let device_to_root = view
        .page_to_pixel
        .invert()
        .ok_or_else(|| Error::Invalid("vista no invertible en memo".into()))?;
    let root_fast = root_fast_path(plan, device_to_root);
    let ctx = PageCtx {
        scene,
        plan,
        built,
        width: view.width,
        device_to_root,
        root_fast,
        background,
    };
    let rows = pool::parallel_map(view.height as usize, |row| {
        let mut out = Vec::with_capacity(view.width as usize * 3);
        let mut scratch = Scratch::default();
        for col in 0..view.width {
            render_pixel(&ctx, col, row as u32, &mut out, &mut scratch);
        }
        out
    });
    let mut rgb = Vec::with_capacity((view.width as usize) * (view.height as usize) * 3);
    for row in rows {
        rgb.extend_from_slice(&row);
    }
    Image::new(view.width, view.height, rgb)
}

pub(super) fn render_general_subset(
    scene: &Scene,
    view: &View,
    ops: &[Op],
    background: Option<&[u8]>,
) -> Result<Image, Error> {
    let mut sub = scene.clone();
    let root_idx = scene.root.index();
    sub.nodes[root_idx].ops = ops.to_vec();
    let plan = super::super::plan::prepare(&sub, view, super::super::plan::BAND_HEIGHT)?;
    let base: Option<Vec<f32>> = background.map(|rgb| {
        let mut layer = Vec::with_capacity(rgb.len() / 3 * 4);
        for pixel in rgb.as_chunks::<3>().0 {
            layer.push(f32::from(pixel[0]) / 255.0);
            layer.push(f32::from(pixel[1]) / 255.0);
            layer.push(f32::from(pixel[2]) / 255.0);
            layer.push(1.0);
        }
        layer
    });
    super::super::band::render_bands(&sub, &plan, view, base.as_deref())
}

/// Entrada del dibujo memorizado.
pub(super) fn render(scene: &Scene, view: &View, plan: &MemoPlan) -> Result<Image, Error> {
    if let Some(stack) = &plan.stack {
        return super::layered::render(scene, view, stack);
    }
    if let Some(pyramid) = &plan.pyramid {
        return super::pyramid::render_plan(scene, view, &plan.before, &plan.after, pyramid);
    }
    let (built, _batches) = build_textures(scene, plan)?;
    if !plan.before.is_empty() {
        let before = render_general_subset(scene, view, &plan.before, None)?;
        let img = render_memo_page(scene, view, plan, &built, Some(&before.rgb))?;
        if plan.after.is_empty() {
            return Ok(img);
        }
        return render_general_subset(scene, view, &plan.after, Some(&img.rgb));
    }
    let img = render_memo_page(scene, view, plan, &built, None)?;
    if plan.after.is_empty() {
        return Ok(img);
    }
    render_general_subset(scene, view, &plan.after, Some(&img.rgb))
}
