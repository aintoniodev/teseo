//! Estimador puntual exacto: mismos puntos y misma composición que el modo exacto,
//! bajando por instancias y con la hoja resuelta por consultas puntuales rápidas.

use super::super::eval::shade_color;
use super::super::types::{Sample, composite};
use super::leaf::{LeafKindDef, LeafModelDef};
use super::plan::{Plan, PyState, RootKind, RootOp, TemplateOp};
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::render::exact::geometry::Scratch as GeomScratch;
use crate::scene::{Blend, FillRule, Op, Scene};
use crate::view::View;
use std::time::Instant;

/// Número de muestras por píxel y semilla por omisión del estimador puntual.
const DEFAULT_SAMPLES: u32 = 96;
const DEFAULT_SEED: u32 = 0;

/// Tiempos por fase del dibujo, en milisegundos.
#[derive(Default, Clone)]
pub struct Timings {
    pub draw_ms: f64,
    pub after_ms: f64,
    pub samples: u32,
    pub seed: u32,
}

fn env_u32(name: &str) -> Option<u32> {
    std::env::var(name)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
}

fn sample_settings() -> (u32, u32) {
    let samples = env_u32("TESEO_MEMO_SAMPLES")
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_SAMPLES);
    let seed = env_u32("TESEO_MEMO_SEED").unwrap_or(DEFAULT_SEED);
    (samples, seed)
}

fn frac(x: f64) -> f64 {
    x - x.floor()
}

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn hash_unit(h: u64) -> f64 {
    (h >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
}

fn hash_ry(row: u32, seed: u32) -> u64 {
    let key = u64::from(seed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(row).wrapping_mul(0xD1B5_4A32_D192_ED03))
        .wrapping_add(0x243F_6A88_85A3_08D3);
    mix64(key)
}

fn hash_rx(row: u32, col: u32, seed: u32) -> u64 {
    let key = u64::from(seed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(row).wrapping_mul(0xD1B5_4A32_D192_ED03))
        .wrapping_add(u64::from(col).wrapping_mul(0x94D0_49BB_1331_11EB))
        .wrapping_add(0xB7E1_5162_8AED_2A6B);
    mix64(key)
}

/// Muestra como recta del modo exacto: punto = origin + dir * t.
#[derive(Clone, Copy)]
struct RunState {
    origin: Point,
    dir: Point,
    t: f64,
}

impl RunState {
    #[inline(always)]
    fn point(&self) -> Point {
        Point::new(
            self.origin.x + self.dir.x * self.t,
            self.origin.y + self.dir.y * self.t,
        )
    }

    #[inline(always)]
    fn transform(&self, m: &Matrix) -> Self {
        Self {
            origin: m.apply(self.origin),
            dir: m.apply_vector(self.dir),
            t: self.t,
        }
    }
}

#[inline(always)]
fn rect_contains(rect: &Rect, p: Point) -> bool {
    p.x >= rect.x0() && p.x <= rect.x1() && p.y >= rect.y0() && p.y <= rect.y1()
}

#[derive(Clone, Copy)]
struct Prefix {
    empty: bool,
    depth: u8,
    check_top: bool,
    path: [u8; super::MAX_LEVELS],
}

impl Prefix {
    fn none(check_top: bool) -> Self {
        Self {
            empty: false,
            depth: 0,
            check_top,
            path: [0; super::MAX_LEVELS],
        }
    }
}

#[inline(always)]
fn rect_inside(inner: &Rect, outer: &Rect) -> bool {
    let e = 1e-7;
    inner.x0() >= outer.x0() + e
        && inner.x1() <= outer.x1() - e
        && inner.y0() >= outer.y0() + e
        && inner.y1() <= outer.y1() - e
}

#[inline(always)]
fn rect_disjoint(a: &Rect, b: &Rect) -> bool {
    let e = 1e-7;
    a.x1() < b.x0() - e || a.x0() > b.x1() + e || a.y1() < b.y0() - e || a.y0() > b.y1() + e
}

// La tesela del píxel es la caja en el sistema del nodo superior; se encoge con
// margen para que las decisiones por píxel sean conservadoras.
fn template_prefix(plan: &Plan, tile: &Rect) -> Prefix {
    let bbox = &plan.base_bbox;
    if rect_disjoint(tile, bbox) {
        return Prefix {
            empty: true,
            ..Prefix::none(false)
        };
    }
    if !rect_inside(tile, bbox) {
        return Prefix::none(true);
    }
    let mut current = *tile;
    let mut depth = 0usize;
    let mut path = [0u8; super::MAX_LEVELS];
    while depth < plan.template_count && depth < super::MAX_LEVELS {
        let mut full: Option<usize> = None;
        let mut full_count = 0usize;
        let mut partial = false;
        let mut children: [Option<Rect>; 16] = [None; 16];
        for (i, op) in plan.template.iter().enumerate() {
            let child = current.transform_bbox(&op.inv);
            children[i] = Some(child);
            if rect_disjoint(&child, bbox) {
                continue;
            }
            if rect_inside(&child, bbox) {
                full = Some(i);
                full_count += 1;
            } else {
                partial = true;
            }
        }
        if partial || full_count != 1 {
            break;
        }
        let Some(i) = full else {
            break;
        };
        path[depth] = i as u8;
        depth += 1;
        current = children[i].expect("caja hija");
    }
    Prefix {
        empty: false,
        depth: depth as u8,
        check_top: false,
        path,
    }
}

fn pixel_prefix(plan: &Plan, col: usize, row: usize) -> Prefix {
    let x0 = col as f64;
    let y0 = row as f64;
    let x1 = x0 + 1.0;
    let y1 = y0 + 1.0;
    let m = plan.top_inv;
    let corners = [
        m.apply(Point::new(x0, y0)),
        m.apply(Point::new(x1, y0)),
        m.apply(Point::new(x1, y1)),
        m.apply(Point::new(x0, y1)),
    ];
    let min_x = corners[0]
        .x
        .min(corners[1].x)
        .min(corners[2].x)
        .min(corners[3].x);
    let max_x = corners[0]
        .x
        .max(corners[1].x)
        .max(corners[2].x)
        .max(corners[3].x);
    let min_y = corners[0]
        .y
        .min(corners[1].y)
        .min(corners[2].y)
        .min(corners[3].y);
    let max_y = corners[0]
        .y
        .max(corners[1].y)
        .max(corners[2].y)
        .max(corners[3].y);
    let tile = Rect::new(min_x, min_y, max_x, max_y);
    template_prefix(plan, &tile)
}

#[derive(Default)]
struct Worker {
    geom: GeomScratch,
    ranges: Vec<std::ops::Range<usize>>,
}

struct EvalCtx<'a> {
    scene: &'a Scene,
    plan: &'a Plan,
    width: usize,
}

#[inline(always)]
fn mask_value(masks: &[super::plan::MaskDef], mask: super::plan::MaskRef, run: RunState) -> f32 {
    let mask_run = run.transform(&mask.to_mask_node);
    let mp = mask_run.point();
    let Some(def) = masks.get(mask.mask) else {
        return 0.0;
    };
    if let Some(bbox) = def.bbox
        && !bbox.contains(mp)
    {
        return 0.0;
    }
    let q_run = mask_run.transform(&def.to_domain);
    let q = q_run.point();
    let dx = q.x - def.cx;
    let dy = q.y - def.cy;
    let t = ((dx * dx + dy * dy).sqrt() * def.inv_r1).clamp(0.0, 1.0);
    let power = if def.n == 1.5 {
        t * t.sqrt()
    } else {
        t.powf(def.n)
    };
    let value = (1.0 - power).clamp(0.0, 1.0) * f64::from(def.alpha);
    value.clamp(0.0, 1.0) as f32
}

#[inline(always)]
fn state_alpha(state: &PyState, run: RunState, masks: &[super::plan::MaskDef]) -> f32 {
    let mask = match state.mask {
        Some(m) => mask_value(masks, m, run),
        None => 1.0,
    };
    (state.alpha * mask).clamp(0.0, 1.0)
}

#[inline(always)]
fn exact_stroke_run(
    shape: &crate::render::exact::geometry::StrokeShape,
    run: RunState,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) -> bool {
    let t = [run.t];
    let local = crate::render::exact::geometry::Run {
        origin: run.origin,
        dir: run.dir,
        t: &t,
    };
    shape.cover(&local, &mut worker.geom, ranges);
    !ranges.is_empty()
}

#[inline]
fn eval_clips(
    state: &PyState,
    run: RunState,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) -> bool {
    for clip in &state.clips {
        let clip_run = run.transform(&clip.inv);
        let inside = if let Some(fast) = &clip.fast {
            fast.contains(clip_run.point(), clip.rule)
        } else if let Some(shape) = &clip.shape {
            let t = [clip_run.t];
            let local = crate::render::exact::geometry::Run {
                origin: clip_run.origin,
                dir: clip_run.dir,
                t: &t,
            };
            shape.cover(&local, clip.rule, &mut worker.geom, ranges);
            !ranges.is_empty()
        } else {
            false
        };
        if !inside {
            return false;
        }
    }
    true
}

fn eval_leaf_ops(
    leaf: &LeafModelDef,
    run: RunState,
    out: &mut Sample,
    ctx: &EvalCtx<'_>,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    for op in &leaf.ops {
        let state = &op.state;
        if state.alpha <= 0.0 {
            continue;
        }
        if !eval_clips(state, run, worker, ranges) {
            continue;
        }
        let alpha = state_alpha(state, run, &ctx.plan.masks);
        if alpha <= 0.0 {
            continue;
        }
        match &op.kind {
            LeafKindDef::Fill {
                fast,
                inv,
                rule,
                color,
            } => {
                let q = run.transform(inv).point();
                if fast.contains(q, *rule) {
                    composite(out, *color, alpha, state.blend);
                }
            }
            LeafKindDef::Stroke { shape, inv, color } => {
                let local = run.transform(inv);
                if exact_stroke_run(shape, local, worker, ranges) {
                    composite(out, *color, alpha, state.blend);
                }
            }
            LeafKindDef::Shade { eval } => {
                let shade_run = run.transform(&eval.to_shade);
                let space = shade_run.point();
                if let Some(bbox) = eval.bbox
                    && !bbox.contains(space)
                {
                    continue;
                }
                let domain = run.transform(&eval.to_domain).point();
                let Some(shading) = ctx.scene.shadings.get(eval.shading) else {
                    continue;
                };
                if let Some(color) = shading.color_at(domain) {
                    composite(out, color, alpha, state.blend);
                }
            }
        }
    }
}

fn eval_bottom(
    plan: &Plan,
    run: RunState,
    out: &mut Sample,
    ctx: &EvalCtx<'_>,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    let p = run.point();
    for op in &plan.bottom {
        if !rect_contains(&op.placed, p) {
            continue;
        }
        let child_run = run.transform(&op.inv);
        let q = child_run.point();
        let leaf = &plan.leaves[op.leaf];
        if !rect_contains(&leaf.bbox, q) {
            continue;
        }
        eval_leaf_ops(leaf, child_run, out, ctx, worker, ranges);
    }
}

fn eval_template_op(
    op: &TemplateOp,
    level: usize,
    run: RunState,
    out: &mut Sample,
    ctx: &EvalCtx<'_>,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    if op.state.alpha <= 0.0 {
        return;
    }
    if !rect_contains(&op.placed, run.point()) {
        return;
    }
    let child_run = run.transform(&op.inv);
    if !rect_contains(&ctx.plan.base_bbox, child_run.point()) {
        return;
    }
    let mut child = [0.0f32; 4];
    if level <= 1 {
        eval_bottom(ctx.plan, child_run, &mut child, ctx, worker, ranges);
    } else {
        eval_node(ctx, level - 1, child_run, &mut child, worker, ranges);
    }
    if child[3] <= 0.0 {
        return;
    }
    let alpha = state_alpha(&op.state, run, &ctx.plan.masks);
    let alpha = child[3] * alpha;
    if alpha > 0.0 {
        composite(out, [child[0], child[1], child[2]], alpha, op.state.blend);
    }
}

fn eval_node(
    ctx: &EvalCtx<'_>,
    level: usize,
    run: RunState,
    out: &mut Sample,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    if level == 0 {
        eval_bottom(ctx.plan, run, out, ctx, worker, ranges);
        return;
    }
    for op in &ctx.plan.template {
        eval_template_op(op, level, run, out, ctx, worker, ranges);
    }
}

#[inline(always)]
fn eval_prefix(
    ctx: &EvalCtx<'_>,
    page: RunState,
    prefix: &Prefix,
    canvas: &mut Sample,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    if prefix.empty {
        return;
    }
    let mut run = page.transform(&ctx.plan.root_inv);
    if prefix.check_top && !rect_contains(&ctx.plan.base_bbox, run.point()) {
        return;
    }
    let mut factors = [[0.0f32; 2]; super::MAX_LEVELS];
    for level in 0..prefix.depth as usize {
        let op = &ctx.plan.template[prefix.path[level] as usize];
        if op.state.alpha <= 0.0 {
            return;
        }
        let mask = match op.state.mask {
            Some(m) => mask_value(&ctx.plan.masks, m, run),
            None => 1.0,
        };
        factors[level] = [op.state.alpha, mask];
        run = run.transform(&op.inv);
    }
    let mut sample = [0.0f32; 4];
    eval_node(
        ctx,
        ctx.plan.template_count - prefix.depth as usize,
        run,
        &mut sample,
        worker,
        ranges,
    );
    for level in (0..prefix.depth as usize).rev() {
        let [alpha, mask] = factors[level];
        sample[3] = ((sample[3] * alpha) * mask).clamp(0.0, 1.0);
        if sample[3] <= 0.0 {
            return;
        }
    }
    if sample[3] > 0.0 {
        composite(
            canvas,
            [sample[0], sample[1], sample[2]],
            sample[3],
            Blend::Normal,
        );
    }
}

fn eval_root_op(
    op: &RootOp,
    page: RunState,
    out: &mut Sample,
    ctx: &EvalCtx<'_>,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    let state = &op.state;
    if state.alpha <= 0.0 {
        return;
    }
    match &op.kind {
        RootKind::Glyphs {
            shapes,
            bbox,
            color,
        } => {
            let p = page.point();
            if let Some(bbox) = bbox
                && !rect_contains(bbox, p)
            {
                return;
            }
            if !eval_clips(state, page, worker, ranges) {
                return;
            }
            let alpha = state_alpha(state, page, &ctx.plan.masks);
            if alpha <= 0.0 {
                return;
            }
            for glyph in shapes {
                let glyph_run = page.transform(&glyph.inv);
                let q = glyph_run.point();
                if let Some(bbox) = glyph.bbox
                    && !rect_contains(&bbox, q)
                {
                    continue;
                }
                if glyph.fast.contains(q, FillRule::NonZero) {
                    composite(out, *color, alpha, state.blend);
                }
            }
        }
        RootKind::Fill {
            fast,
            inv,
            rule,
            color,
        } => {
            if !eval_clips(state, page, worker, ranges) {
                return;
            }
            let alpha = state_alpha(state, page, &ctx.plan.masks);
            if alpha <= 0.0 {
                return;
            }
            let q = page.transform(inv).point();
            if fast.contains(q, *rule) {
                composite(out, *color, alpha, state.blend);
            }
        }
        RootKind::Stroke { shape, inv, color } => {
            if !eval_clips(state, page, worker, ranges) {
                return;
            }
            let alpha = state_alpha(state, page, &ctx.plan.masks);
            if alpha <= 0.0 {
                return;
            }
            let local = page.transform(inv);
            if exact_stroke_run(shape, local, worker, ranges) {
                composite(out, *color, alpha, state.blend);
            }
        }
        RootKind::Shade { eval } => {
            if !eval_clips(state, page, worker, ranges) {
                return;
            }
            let alpha = state_alpha(state, page, &ctx.plan.masks);
            if alpha <= 0.0 {
                return;
            }
            let p = page.point();
            if let Some(color) = shade_color(ctx.scene, eval, p) {
                composite(out, color, alpha, state.blend);
            }
        }
    }
}

#[inline]
fn eval_point(ctx: &EvalCtx<'_>, page: RunState, prefix: &Prefix, worker: &mut Worker) -> [f32; 4] {
    let mut ranges = std::mem::take(&mut worker.ranges);
    let mut canvas = [0.0f32; 4];
    let has_root = !ctx.plan.root_before.is_empty() || !ctx.plan.root_after.is_empty();
    if has_root {
        for op in &ctx.plan.root_before {
            eval_root_op(op, page, &mut canvas, ctx, worker, &mut ranges);
        }
        eval_prefix(ctx, page, prefix, &mut canvas, worker, &mut ranges);
        for op in &ctx.plan.root_after {
            eval_root_op(op, page, &mut canvas, ctx, worker, &mut ranges);
        }
    } else {
        eval_prefix(ctx, page, prefix, &mut canvas, worker, &mut ranges);
    }
    ranges.clear();
    worker.ranges = ranges;
    canvas
}

fn render_row(ctx: &EvalCtx<'_>, row: u32, samples: u32, seed: u32) -> Vec<u8> {
    let width = ctx.width;
    let mut sums = vec![0.0f64; width * 3];
    let prefixes: Vec<Prefix> = (0..width)
        .map(|col| pixel_prefix(ctx.plan, col, row as usize))
        .collect();
    let page = ctx.plan.device_to_root;
    let page_dir = page.apply_vector(Point::new(1.0, 0.0));
    let mut worker = Worker::default();
    if samples == 1 {
        let y = f64::from(row) + 0.5;
        let origin = page.apply(Point::new(0.0, y));
        for (col, prefix) in prefixes.iter().enumerate() {
            let page_run = RunState {
                origin,
                dir: page_dir,
                t: col as f64 + 0.5,
            };
            accumulate_pixel_run(ctx, col, page_run, prefix, &mut sums, &mut worker);
        }
    } else {
        let n = f64::from(samples);
        let ry = hash_unit(hash_ry(row, seed));
        let bases: Vec<f64> = (0..width)
            .map(|col| hash_unit(hash_rx(row, col as u32, seed)))
            .collect();
        for s in 0..samples {
            let y = f64::from(row) + frac((f64::from(s) + 0.5) / n + ry);
            let origin = page.apply(Point::new(0.0, y));
            let radical = f64::from(s.reverse_bits()) / 4_294_967_296.0;
            for (col, (prefix, base)) in prefixes.iter().zip(&bases).enumerate() {
                let x = col as f64 + frac(radical + base);
                let page_run = RunState {
                    origin,
                    dir: page_dir,
                    t: x,
                };
                accumulate_pixel_run(ctx, col, page_run, prefix, &mut sums, &mut worker);
            }
        }
    }
    let inv = 1.0 / f64::from(samples);
    let mut out = Vec::with_capacity(width * 3);
    for value in sums {
        out.push((value * inv).round().clamp(0.0, 255.0) as u8);
    }
    out
}

#[inline]
fn accumulate_pixel_run(
    ctx: &EvalCtx<'_>,
    col: usize,
    page: RunState,
    prefix: &Prefix,
    sums: &mut [f64],
    worker: &mut Worker,
) {
    let sample = eval_point(ctx, page, prefix, worker);
    let alpha = sample[3].clamp(0.0, 1.0);
    let base = col * 3;
    for ch in 0..3 {
        let c = sample[ch].clamp(0.0, 1.0);
        let out = (c * alpha + (1.0 - alpha)).clamp(0.0, 1.0);
        sums[base + ch] += f64::from(out) * 255.0;
    }
}

pub(crate) fn render_plan(
    scene: &Scene,
    view: &View,
    _before: &[Op],
    _after: &[Op],
    plan: &Plan,
) -> Result<Image, Error> {
    let (image, _) = render_timed(scene, view, _before, _after, plan)?;
    Ok(image)
}

/// Dibuja la página con el estimador puntual y devuelve los tiempos por fase.
pub(crate) fn render_timed(
    scene: &Scene,
    view: &View,
    _before: &[Op],
    _after: &[Op],
    plan: &Plan,
) -> Result<(Image, Timings), Error> {
    let mut timings = Timings::default();
    let (samples, seed) = sample_settings();
    timings.samples = samples;
    timings.seed = seed;
    let ctx = EvalCtx {
        scene,
        plan,
        width: view.width as usize,
    };
    let t = Instant::now();
    let rows = pool::parallel_map(view.height as usize, |row| {
        render_row(&ctx, row as u32, samples, seed)
    });
    timings.draw_ms = t.elapsed().as_secs_f64() * 1000.0;
    let mut rgb = Vec::with_capacity(ctx.width * view.height as usize * 3);
    for row in rows {
        rgb.extend_from_slice(&row);
    }
    let img = Image::new(view.width, view.height, rgb)?;
    Ok((img, timings))
}

const _: () = assert!(DEFAULT_SAMPLES > 0);
