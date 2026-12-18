//! Dibujo de la página a partir de la pirámide de texturas.

use super::leaf::{self, LeafModel};
use super::plan::{LevelSpec, MaskDef, MaskRef, Plan, TemplateOp};

use super::{LEAF_RESOLUTION, OVERSCALE};
use crate::error::Error;
use crate::function::BatchFunction;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, Op, Scene};
use crate::view::View;
use std::time::Instant;

/// Tiempos por fase del dibujo de la pirámide, en milisegundos.
#[derive(Default, Clone)]
pub struct Timings {
    pub leaf_ms: f64,
    pub levels_ms: Vec<f64>,
    pub top_reduce_ms: f64,
    pub after_ms: f64,
}

pub(super) struct Tex {
    pub width: usize,
    pub height: usize,
    pub x0: f32,
    pub y0: f32,
    pub fx_scale: f32,
    pub fy_scale: f32,
    pub data: Vec<[f32; 4]>,
}

/// Compone un color con alfa sobre un píxel recto, con las fórmulas de `blend.rs`.
#[inline(always)]
pub(super) fn composite_px(canvas: &mut [f32; 4], source: [f32; 3], alpha: f32, mode: Blend) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let cs = [
        source[0].clamp(0.0, 1.0),
        source[1].clamp(0.0, 1.0),
        source[2].clamp(0.0, 1.0),
    ];
    let cb = [canvas[0], canvas[1], canvas[2]];
    let ab = canvas[3];
    let ar = ab + alpha - ab * alpha;
    if ar <= 0.0 {
        *canvas = [0.0; 4];
        return;
    }
    let t = alpha / ar;
    let cr = if mode == Blend::Normal {
        [
            (1.0 - t) * cb[0] + t * cs[0],
            (1.0 - t) * cb[1] + t * cs[1],
            (1.0 - t) * cb[2] + t * cs[2],
        ]
    } else {
        let blended = match mode {
            Blend::Multiply => [
                (cb[0] * cs[0]).clamp(0.0, 1.0),
                (cb[1] * cs[1]).clamp(0.0, 1.0),
                (cb[2] * cs[2]).clamp(0.0, 1.0),
            ],
            Blend::Screen => [
                (cb[0] + cs[0] - cb[0] * cs[0]).clamp(0.0, 1.0),
                (cb[1] + cs[1] - cb[1] * cs[1]).clamp(0.0, 1.0),
                (cb[2] + cs[2] - cb[2] * cs[2]).clamp(0.0, 1.0),
            ],
            Blend::Difference => [
                (cb[0] - cs[0]).abs().clamp(0.0, 1.0),
                (cb[1] - cs[1]).abs().clamp(0.0, 1.0),
                (cb[2] - cs[2]).abs().clamp(0.0, 1.0),
            ],
            other => crate::render::blend::blend(other, cb, cs),
        };
        [
            (1.0 - t) * cb[0] + t * ((1.0 - ab) * cs[0] + ab * blended[0]),
            (1.0 - t) * cb[1] + t * ((1.0 - ab) * cs[1] + ab * blended[1]),
            (1.0 - t) * cb[2] + t * ((1.0 - ab) * cs[2] + ab * blended[2]),
        ]
    };
    canvas[0] = cr[0].clamp(0.0, 1.0);
    canvas[1] = cr[1].clamp(0.0, 1.0);
    canvas[2] = cr[2].clamp(0.0, 1.0);
    canvas[3] = ar.clamp(0.0, 1.0);
}

#[derive(Clone, Copy)]
struct MaskRt {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
    ma: f32,
    mb: f32,
    mc: f32,
    md: f32,
    me: f32,
    mf: f32,
    has_bbox: bool,
    bx0: f32,
    by0: f32,
    bx1: f32,
    by1: f32,
    cx: f32,
    cy: f32,
    inv_r1: f32,
    n: f32,
    alpha: f32,
}

fn resolve_mask(masks: &[MaskDef], m: MaskRef) -> Option<MaskRt> {
    let def = masks.get(m.mask)?;
    let combined = m.to_mask_node.then(def.to_domain);
    let (has_bbox, bx0, by0, bx1, by1) = match def.bbox {
        Some(r) => (
            true,
            r.x0() as f32,
            r.y0() as f32,
            r.x1() as f32,
            r.y1() as f32,
        ),
        None => (false, 0.0, 0.0, 0.0, 0.0),
    };
    Some(MaskRt {
        a: combined.a as f32,
        b: combined.b as f32,
        c: combined.c as f32,
        d: combined.d as f32,
        e: combined.e as f32,
        f: combined.f as f32,
        ma: m.to_mask_node.a as f32,
        mb: m.to_mask_node.b as f32,
        mc: m.to_mask_node.c as f32,
        md: m.to_mask_node.d as f32,
        me: m.to_mask_node.e as f32,
        mf: m.to_mask_node.f as f32,
        has_bbox,
        bx0,
        by0,
        bx1,
        by1,
        cx: def.cx as f32,
        cy: def.cy as f32,
        inv_r1: def.inv_r1 as f32,
        n: def.n as f32,
        alpha: def.alpha,
    })
}

#[inline(always)]
fn eval_mask_rt(m: &MaskRt, px: f32, py: f32) -> f32 {
    if m.has_bbox {
        let mx = m.ma * px + m.mc * py + m.me;
        let my = m.mb * px + m.md * py + m.mf;
        if mx < m.bx0 || mx > m.bx1 || my < m.by0 || my > m.by1 {
            return 0.0;
        }
    }
    let dx = m.a * px + m.c * py + m.e - m.cx;
    let dy = m.b * px + m.d * py + m.f - m.cy;
    let t = ((dx * dx + dy * dy).sqrt() * m.inv_r1).clamp(0.0, 1.0);
    let power = if m.n == 1.5 {
        t * t.sqrt()
    } else {
        t.powf(m.n)
    };
    ((1.0 - power).clamp(0.0, 1.0) * m.alpha).clamp(0.0, 1.0)
}

#[inline(always)]
fn lookup_xy(tex: &Tex, qx: f32, qy: f32) -> [f32; 4] {
    let fx = (qx - tex.x0) * tex.fx_scale;
    let fy = (qy - tex.y0) * tex.fy_scale;
    let w = tex.width as i32;
    let h = tex.height as i32;
    if fx < 0.0 || fy < 0.0 || fx > w as f32 || fy > h as f32 {
        return [0.0; 4];
    }
    let ix = (fx.floor() as i32).min(w - 1);
    let iy = (fy.floor() as i32).min(h - 1);
    tex.data[iy as usize * tex.width + ix as usize]
}

fn make_tex(bbox: Rect, width: usize, height: usize, dx: f64, dy: f64, data: Vec<[f32; 4]>) -> Tex {
    Tex {
        width,
        height,
        x0: bbox.x0() as f32,
        y0: bbox.y0() as f32,
        fx_scale: (1.0 / dx) as f32,
        fy_scale: (1.0 / dy) as f32,
        data,
    }
}

fn build_base(plan: &Plan, leaves: &[LeafModel]) -> Tex {
    let spec = plan.levels[0];
    let width = spec.width as usize;
    let height = spec.height as usize;
    let q = plan.leaf_q;
    let bbox = spec.bbox;
    let dx = bbox.width() / width as f64;
    let dy = bbox.height() / height as f64;
    let make_row = |row: usize| -> Vec<[f32; 4]> {
        let mut out = vec![[0.0f32; 4]; width];
        for (ix, slot) in out.iter_mut().enumerate() {
            *slot = base_texel(
                bbox.x0() + (ix as f64 + 0.5) * dx,
                bbox.y0() + (row as f64 + 0.5) * dy,
                dx,
                dy,
                q,
                plan,
                leaves,
            );
        }
        out
    };
    let rows: Vec<Vec<[f32; 4]>> = if width * height >= 1024 && pool::thread_count() > 1 {
        pool::parallel_map(height, make_row)
    } else {
        (0..height).map(make_row).collect()
    };
    let mut data = Vec::with_capacity(width * height);
    for row in rows {
        data.extend_from_slice(&row);
    }
    make_tex(bbox, width, height, dx, dy, data)
}

fn base_texel(
    cx: f64,
    cy: f64,
    dx: f64,
    dy: f64,
    q: usize,
    plan: &Plan,
    leaves: &[LeafModel],
) -> [f32; 4] {
    let qf = q as f64;
    let mut sum_a = 0.0f64;
    let mut sum_r = 0.0f64;
    let mut sum_g = 0.0f64;
    let mut sum_b = 0.0f64;
    let x0 = cx - 0.5 * dx;
    let y0 = cy - 0.5 * dy;
    for sy in 0..q {
        let py = y0 + (sy as f64 + 0.5) / qf * dy;
        for sx in 0..q {
            let px = x0 + (sx as f64 + 0.5) / qf * dx;
            let mut canvas = [0.0f32; 4];
            for op in &plan.bottom {
                if px < op.placed.x0()
                    || px > op.placed.x1()
                    || py < op.placed.y0()
                    || py > op.placed.y1()
                {
                    continue;
                }
                let qpt = op.inv.apply(Point::new(px, py));
                let leaf = &leaves[op.leaf];
                if qpt.x < leaf.bbox.x0()
                    || qpt.x > leaf.bbox.x1()
                    || qpt.y < leaf.bbox.y0()
                    || qpt.y > leaf.bbox.y1()
                {
                    continue;
                }
                let mut lx = ((qpt.x - leaf.bbox.x0()) / leaf.dx).floor() as i32;
                let mut ly = ((qpt.y - leaf.bbox.y0()) / leaf.dy).floor() as i32;
                lx = lx.clamp(0, leaf.width as i32 - 1);
                ly = ly.clamp(0, leaf.height as i32 - 1);
                let cell = leaf.cell(lx as usize, ly as usize);
                for lop in &leaf.ops {
                    let s = lop.grid[cell];
                    if s[3] > 0.0 {
                        composite_px(&mut canvas, [s[0], s[1], s[2]], s[3], lop.blend);
                    }
                }
            }
            let a = f64::from(canvas[3]);
            if a > 0.0 {
                sum_a += a;
                sum_r += f64::from(canvas[0]) * a;
                sum_g += f64::from(canvas[1]) * a;
                sum_b += f64::from(canvas[2]) * a;
            }
        }
    }
    let n = qf * qf;
    let alpha = sum_a / n;
    if alpha <= 0.0 || sum_a <= 0.0 {
        return [0.0; 4];
    }
    [
        (sum_r / sum_a) as f32,
        (sum_g / sum_a) as f32,
        (sum_b / sum_a) as f32,
        alpha as f32,
    ]
}

#[allow(clippy::too_many_arguments)]
fn build_level_row(
    prev: &Tex,
    spec: LevelSpec,
    template: &[TemplateOp],
    masks_rt: &[Option<MaskRt>],
    row: usize,
    dx: f64,
    dy: f64,
) -> Vec<[f32; 4]> {
    let width = spec.width as usize;
    let bbox = spec.bbox;
    let y = bbox.y0() + (row as f64 + 0.5) * dy;
    let yf = y as f32;
    let dxf = dx as f32;
    let mut canvas = vec![[0.0f32; 4]; width];
    for (oi, op) in template.iter().enumerate() {
        if y < op.placed.y0() || y > op.placed.y1() {
            continue;
        }
        let start_f = ((op.placed.x0() - bbox.x0()) / dx - 0.5).floor();
        let end_f = ((op.placed.x1() - bbox.x0()) / dx - 0.5).floor() + 1.0;
        let start = (start_f as i64).clamp(0, width as i64) as usize;
        let end = (end_f as i64).clamp(0, width as i64) as usize;
        if start >= end {
            continue;
        }
        let x_start = bbox.x0() + (start as f64 + 0.5) * dx;
        let mut qx = (op.inv.a * x_start + op.inv.c * y + op.inv.e) as f32;
        let mut qy = (op.inv.b * x_start + op.inv.d * y + op.inv.f) as f32;
        let step_x = (op.inv.a * dx) as f32;
        let step_y = (op.inv.b * dx) as f32;
        let mut px = x_start as f32;
        let mask = masks_rt.get(oi).copied().flatten();
        for slot in canvas.iter_mut().take(end).skip(start) {
            let sample = lookup_xy(prev, qx, qy);
            if sample[3] > 0.0 {
                let m = match mask {
                    Some(rt) => eval_mask_rt(&rt, px, yf),
                    None => 1.0,
                };
                let alpha = sample[3] * op.state.alpha * m;
                if alpha > 0.0 {
                    composite_px(
                        slot,
                        [sample[0], sample[1], sample[2]],
                        alpha,
                        op.state.blend,
                    );
                }
            }
            qx += step_x;
            qy += step_y;
            px += dxf;
        }
    }
    canvas
}

fn build_level(prev: &Tex, spec: LevelSpec, template: &[TemplateOp], masks: &[MaskDef]) -> Tex {
    let width = spec.width as usize;
    let height = spec.height as usize;
    let bbox = spec.bbox;
    let dx = bbox.width() / width as f64;
    let dy = bbox.height() / height as f64;
    let masks_rt: Vec<Option<MaskRt>> = template
        .iter()
        .map(|op| op.state.mask.and_then(|m| resolve_mask(masks, m)))
        .collect();
    let rows: Vec<Vec<[f32; 4]>> = if width * height >= 20_000 && pool::thread_count() > 1 {
        pool::parallel_map(height, |row| {
            build_level_row(prev, spec, template, &masks_rt, row, dx, dy)
        })
    } else {
        (0..height)
            .map(|row| build_level_row(prev, spec, template, &masks_rt, row, dx, dy))
            .collect()
    };
    let mut data = Vec::with_capacity(width * height);
    for row in rows {
        data.extend_from_slice(&row);
    }
    make_tex(bbox, width, height, dx, dy, data)
}

#[derive(Clone, Copy)]
struct TopOp {
    inv: Matrix,
    dev: (f32, f32, f32, f32),
    alpha: f32,
    blend: Blend,
    mask: Option<MaskRt>,
}

fn top_ops(plan: &Plan) -> Vec<TopOp> {
    let mut out = Vec::with_capacity(plan.template.len());
    for op in &plan.template {
        let region = if plan.axis_aligned_top {
            match op.placed.intersect(&plan.top_bbox) {
                Some(r) => r,
                None => continue,
            }
        } else {
            op.placed
        };
        let dev = region.transform_bbox(&plan.top_to_device);
        let mask = op.state.mask.and_then(|m| resolve_mask(&plan.masks, m));
        out.push(TopOp {
            inv: op.inv,
            dev: (
                dev.x0() as f32,
                dev.y0() as f32,
                dev.x1() as f32,
                dev.y1() as f32,
            ),
            alpha: op.state.alpha,
            blend: op.state.blend,
            mask,
        });
    }
    out
}

#[inline]
fn background_at(background: Option<&[u8]>, width: usize, col: usize, row: usize) -> [f32; 3] {
    let Some(bytes) = background else {
        return [1.0; 3];
    };
    let off = (row * width + col) * 3;
    if off + 2 >= bytes.len() {
        return [1.0; 3];
    }
    [
        f32::from(bytes[off]) / 255.0,
        f32::from(bytes[off + 1]) / 255.0,
        f32::from(bytes[off + 2]) / 255.0,
    ]
}

#[allow(clippy::too_many_arguments)]
fn top_subrow(
    plan: &Plan,
    ops: &[TopOp],
    prev: &Tex,
    row: usize,
    sj: usize,
    sf: f32,
    canvas: &mut [[f32; 4]],
) {
    let samples_per_row = canvas.len();
    let dev_y = row as f32 + (sj as f32 + 0.5) / sf;
    let top_inv = plan.top_inv;
    let p_step = top_inv.apply_vector(Point::new(1.0 / f64::from(sf), 0.0));
    let p_step_x = p_step.x as f32;
    let p_step_y = p_step.y as f32;
    let tb = plan.top_bbox;
    let skip_top = plan.axis_aligned_top;
    for op in ops {
        if dev_y < op.dev.1 || dev_y > op.dev.3 {
            continue;
        }
        let sx0 = ((op.dev.0 * sf - 0.5).ceil()).clamp(0.0, samples_per_row as f32) as usize;
        let sx1 =
            (((op.dev.2 * sf - 0.5).floor() + 1.0).clamp(0.0, samples_per_row as f32)) as usize;
        if sx0 >= sx1 {
            continue;
        }
        let dev_x0 = (sx0 as f32 + 0.5) / sf;
        let p0 = top_inv.apply(Point::new(dev_x0 as f64, dev_y as f64));
        let mut px = p0.x as f32;
        let mut py = p0.y as f32;
        let q0 = op.inv.apply(p0);
        let q_step = op.inv.apply_vector(p_step);
        let mut qx = q0.x as f32;
        let mut qy = q0.y as f32;
        let qsx = q_step.x as f32;
        let qsy = q_step.y as f32;
        for slot in canvas.iter_mut().take(sx1).skip(sx0) {
            if skip_top
                || (px >= tb.x0() as f32
                    && px <= tb.x1() as f32
                    && py >= tb.y0() as f32
                    && py <= tb.y1() as f32)
            {
                let sample = lookup_xy(prev, qx, qy);
                if sample[3] > 0.0 {
                    let m = match &op.mask {
                        Some(rt) => eval_mask_rt(rt, px, py),
                        None => 1.0,
                    };
                    let alpha = sample[3] * op.alpha * m;
                    if alpha > 0.0 {
                        composite_px(slot, [sample[0], sample[1], sample[2]], alpha, op.blend);
                    }
                }
            }
            px += p_step_x;
            py += p_step_y;
            qx += qsx;
            qy += qsy;
        }
    }
}

fn top_row(
    plan: &Plan,
    ops: &[TopOp],
    prev: &Tex,
    width: usize,
    row: usize,
    background: Option<&[u8]>,
) -> Vec<u8> {
    let s = OVERSCALE as usize;
    let sf = s as f32;
    let samples_per_row = width * s;
    let mut accum = vec![0.0f32; width * 3];
    let mut canvas = vec![[0.0f32; 4]; samples_per_row];
    let mut bg = vec![[0.0f32; 3]; width];
    for (col, slot) in bg.iter_mut().enumerate() {
        *slot = background_at(background, width, col, row);
    }
    for sj in 0..s {
        canvas.fill([0.0; 4]);
        top_subrow(plan, ops, prev, row, sj, sf, &mut canvas);
        for col in 0..width {
            let mut sum = [0.0f32; 3];
            for k in 0..s {
                let sample = canvas[col * s + k];
                let a = sample[3].clamp(0.0, 1.0);
                for ch in 0..3 {
                    let c = sample[ch].clamp(0.0, 1.0);
                    sum[ch] += c * a + (1.0 - a) * bg[col][ch];
                }
            }
            accum[col * 3] += sum[0];
            accum[col * 3 + 1] += sum[1];
            accum[col * 3 + 2] += sum[2];
        }
    }
    let inv = 255.0 / (sf * sf);
    let mut out = Vec::with_capacity(width * 3);
    for value in accum {
        out.push((value * inv).round().clamp(0.0, 255.0) as u8);
    }
    out
}

fn render_page(
    plan: &Plan,
    prev: &Tex,
    view: &View,
    background: Option<&[u8]>,
) -> Result<Image, Error> {
    let ops = top_ops(plan);
    let width = view.width as usize;
    let height = view.height as usize;
    let rows = pool::parallel_map(height, |row| {
        top_row(plan, &ops, prev, width, row, background)
    });
    let mut rgb = Vec::with_capacity(width * height * 3);
    for row in rows {
        rgb.extend_from_slice(&row);
    }
    Image::new(view.width, view.height, rgb)
}

/// Dibuja la página con la pirámide y palizas de tiempo por fase.
pub(crate) fn render_timed(
    scene: &Scene,
    view: &View,
    before: &[Op],
    after: &[Op],
    plan: &Plan,
) -> Result<(Image, Timings), Error> {
    let mut timings = Timings::default();
    let before_img = if before.is_empty() {
        None
    } else {
        Some(super::super::render::render_general_subset(
            scene, view, before, None,
        )?)
    };
    let background = before_img.as_ref().map(|img| img.rgb.as_slice());

    let t = Instant::now();
    let batches: Vec<Option<BatchFunction>> = scene
        .shadings
        .iter()
        .map(|shade| match &shade.kind {
            crate::shading::ShadingKind::FunctionBased { function, .. }
            | crate::shading::ShadingKind::Radial { function, .. } => Some(function.batch()),
            crate::shading::ShadingKind::LatticeMesh { .. } => None,
        })
        .collect();
    let leaves = leaf::build_leaves(scene, plan, &batches);
    let mut tex = build_base(plan, &leaves);
    timings.leaf_ms = t.elapsed().as_secs_f64() * 1000.0;

    for (idx, spec) in plan.levels.iter().enumerate().skip(1) {
        let t = Instant::now();
        tex = build_level(&tex, *spec, &plan.template, &plan.masks);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        timings.levels_ms.push(ms);
        let _ = idx;
    }
    let t = Instant::now();
    let img = render_page(plan, &tex, view, background)?;
    timings.top_reduce_ms = t.elapsed().as_secs_f64() * 1000.0;

    if !after.is_empty() {
        let t = Instant::now();
        let final_img =
            super::super::render::render_general_subset(scene, view, after, Some(&img.rgb))?;
        timings.after_ms = t.elapsed().as_secs_f64() * 1000.0;
        return Ok((final_img, timings));
    }
    Ok((img, timings))
}

/// Dibuja la página con la pirámide.
pub(crate) fn render(
    scene: &Scene,
    view: &View,
    before: &[Op],
    after: &[Op],
    plan: &Plan,
) -> Result<Image, Error> {
    let (image, _) = render_timed(scene, view, before, after, plan)?;
    Ok(image)
}

const _: () = assert!(LEAF_RESOLUTION >= 16);
