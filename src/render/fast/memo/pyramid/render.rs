//! Estimador puntual exacto: mismos puntos y misma composición que el modo exacto,
//! bajando por instancias y con la hoja resuelta por consultas puntuales rápidas.

use super::super::eval::shade_color;
use super::super::types::{Sample, composite};
use super::leaf::{LeafKindDef, LeafModelDef};
use super::plan::{Plan, PyState, RootKind, RootOp};
use crate::error::Error;
use crate::function::BatchFunction;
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
    pub leaf_ms: f64,
    pub levels_ms: f64,
    pub root_ms: f64,
    pub page_ms: f64,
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

pub(super) fn frac(x: f64) -> f64 {
    x - x.floor()
}

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub(super) fn hash_unit(h: u64) -> f64 {
    (h >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
}

pub(super) fn hash_ry(row: u32, seed: u32) -> u64 {
    let key = u64::from(seed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(row).wrapping_mul(0xD1B5_4A32_D192_ED03))
        .wrapping_add(0x243F_6A88_85A3_08D3);
    mix64(key)
}

pub(super) fn hash_rx(row: u32, col: u32, seed: u32) -> u64 {
    let key = u64::from(seed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(row).wrapping_mul(0xD1B5_4A32_D192_ED03))
        .wrapping_add(u64::from(col).wrapping_mul(0x94D0_49BB_1331_11EB))
        .wrapping_add(0xB7E1_5162_8AED_2A6B);
    mix64(key)
}

/// Muestra como recta del modo exacto: punto = origin + dir * t.
#[derive(Clone, Copy)]
pub(super) struct RunState {
    pub(super) origin: Point,
    pub(super) dir: Point,
    pub(super) t: f64,
}

impl RunState {
    #[inline(always)]
    pub(super) fn point(&self) -> Point {
        Point::new(
            self.origin.x + self.dir.x * self.t,
            self.origin.y + self.dir.y * self.t,
        )
    }

    #[inline(always)]
    pub(super) fn transform(&self, m: &Matrix) -> Self {
        Self {
            origin: m.apply(self.origin),
            dir: m.apply_vector(self.dir),
            t: self.t,
        }
    }
}

#[inline(always)]
pub(super) fn rect_contains(rect: &Rect, p: Point) -> bool {
    p.x >= rect.x0() && p.x <= rect.x1() && p.y >= rect.y0() && p.y <= rect.y1()
}

#[derive(Clone, Copy)]
pub(super) struct Prefix {
    pub(super) empty: bool,
    pub(super) depth: u8,
    pub(super) check_top: bool,
    pub(super) path: [u8; super::MAX_LEVELS],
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

// La tesela del píxel es un paralelogramo orientado; se transforma por sus
// cuatro esquinas para que no crezca al girar en cada nivel.
#[derive(Clone, Copy)]
pub(super) struct Tile {
    pub(super) p: [Point; 4],
}

impl Tile {
    fn bbox(&self) -> Rect {
        let min_x = self.p[0]
            .x
            .min(self.p[1].x)
            .min(self.p[2].x)
            .min(self.p[3].x);
        let min_y = self.p[0]
            .y
            .min(self.p[1].y)
            .min(self.p[2].y)
            .min(self.p[3].y);
        let max_x = self.p[0]
            .x
            .max(self.p[1].x)
            .max(self.p[2].x)
            .max(self.p[3].x);
        let max_y = self.p[0]
            .y
            .max(self.p[1].y)
            .max(self.p[2].y)
            .max(self.p[3].y);
        Rect::new(min_x, min_y, max_x, max_y)
    }

    fn transform(&self, m: &Matrix) -> Self {
        Self {
            p: [
                m.apply(self.p[0]),
                m.apply(self.p[1]),
                m.apply(self.p[2]),
                m.apply(self.p[3]),
            ],
        }
    }

    fn disjoint_rect(&self, rect: &Rect) -> bool {
        if rect_disjoint(&self.bbox(), rect) {
            return true;
        }
        let e1 = Point::new(self.p[1].x - self.p[0].x, self.p[1].y - self.p[0].y);
        let e2 = Point::new(self.p[3].x - self.p[0].x, self.p[3].y - self.p[0].y);
        let corners = [
            (rect.x0(), rect.y0()),
            (rect.x1(), rect.y0()),
            (rect.x1(), rect.y1()),
            (rect.x0(), rect.y1()),
        ];
        for (nx, ny) in [(-e1.y, e1.x), (-e2.y, e2.x)] {
            let tol = 1e-7 * (nx.abs() + ny.abs());
            if tol == 0.0 {
                continue;
            }
            let mut min_t = f64::INFINITY;
            let mut max_t = f64::NEG_INFINITY;
            for q in &self.p {
                let v = nx * q.x + ny * q.y;
                min_t = min_t.min(v);
                max_t = max_t.max(v);
            }
            let mut min_r = f64::INFINITY;
            let mut max_r = f64::NEG_INFINITY;
            for &(x, y) in &corners {
                let v = nx * x + ny * y;
                min_r = min_r.min(v);
                max_r = max_r.max(v);
            }
            if max_t < min_r - tol || max_r < min_t - tol {
                return true;
            }
        }
        false
    }

    fn inside_rect(&self, rect: &Rect) -> bool {
        let e = 1e-7;
        self.p.iter().all(|p| {
            p.x >= rect.x0() + e
                && p.x <= rect.x1() - e
                && p.y >= rect.y0() + e
                && p.y <= rect.y1() - e
        })
    }
}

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

pub(super) fn rect_prefix(plan: &Plan, x0: f64, y0: f64, x1: f64, y1: f64) -> (Prefix, Tile) {
    let m = plan.top_inv;
    let mut tile = Tile {
        p: [
            m.apply(Point::new(x0, y0)),
            m.apply(Point::new(x1, y0)),
            m.apply(Point::new(x1, y1)),
            m.apply(Point::new(x0, y1)),
        ],
    };
    let prefix = template_prefix(plan, &tile.bbox());
    if !prefix.empty {
        for level in 0..prefix.depth as usize {
            let op = &plan.template[prefix.path[level] as usize];
            tile = tile.transform(&op.inv);
        }
    }
    (prefix, tile)
}

pub(super) fn pixel_prefix(plan: &Plan, col: usize, row: usize) -> (Prefix, Tile) {
    let x0 = col as f64;
    let y0 = row as f64;
    rect_prefix(plan, x0, y0, x0 + 1.0, y0 + 1.0)
}

/// Nodo del árbol podado por píxel: nivel 0 es una lista de colocaciones de hoja.
#[derive(Clone, Copy)]
pub(super) struct PruneNode {
    pub(super) level: u16,
    pub(super) start: u32,
    pub(super) count: u32,
}

/// Operación hija superviviente de un nodo podado; `child` es el nodo siguiente.
#[derive(Clone, Copy)]
pub(super) struct PruneChild {
    pub(super) op: u8,
    pub(super) flags: u8,
    pub(super) child: u32,
    pub(super) dir: Point,
}

const MAX_PRUNE_BRANCH: usize = 64;

#[derive(Default)]
pub(super) struct Worker {
    pub(super) geom: GeomScratch,
    pub(super) ranges: Vec<std::ops::Range<usize>>,
    pub(super) nodes: Vec<PruneNode>,
    pub(super) edges: Vec<PruneChild>,
    pub(super) prefix_dirs: Vec<Point>,
}

pub(super) struct EvalCtx<'a> {
    pub(super) scene: &'a Scene,
    pub(super) plan: &'a Plan,
    pub(super) width: usize,
    pub(super) prune: bool,
    pub(super) batches: &'a [Option<BatchFunction>],
}

/// Aplica la matriz al estado de la muestra; si es la identidad no toca la aritmética.
pub(super) fn transform_run(run: RunState, m: &Matrix) -> RunState {
    if m.a == 1.0 && m.b == 0.0 && m.c == 0.0 && m.d == 1.0 && m.e == 0.0 && m.f == 0.0 {
        run
    } else {
        run.transform(m)
    }
}

pub(super) fn mask_value(
    masks: &[super::plan::MaskDef],
    mask: super::plan::MaskRef,
    run: RunState,
) -> f32 {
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
pub(super) fn state_alpha(state: &PyState, run: RunState, masks: &[super::plan::MaskDef]) -> f32 {
    let mask = match state.mask {
        Some(m) => mask_value(masks, m, run),
        None => 1.0,
    };
    (state.alpha * mask).clamp(0.0, 1.0)
}

#[inline(always)]
pub(super) fn exact_stroke_run(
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
    shape.point_covered(&local, &mut worker.geom, ranges)
}

#[inline(always)]
pub(super) fn eval_clips(
    state: &PyState,
    run: RunState,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) -> bool {
    for clip in &state.clips {
        let clip_run = transform_run(run, &clip.inv);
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
    let run_point = run.point();
    for op in &leaf.ops {
        let state = &op.state;
        if state.alpha <= 0.0 {
            continue;
        }
        if let Some(bounds) = op.bounds
            && !bounds.contains(run_point)
        {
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
                let q = transform_run(run, inv).point();
                if fast.contains(q, *rule) {
                    composite(out, *color, alpha, state.blend);
                }
            }
            LeafKindDef::Stroke { shape, inv, color } => {
                let local = transform_run(run, inv);
                if exact_stroke_run(shape, local, worker, ranges) {
                    composite(out, *color, alpha, state.blend);
                }
            }
            LeafKindDef::Shade { eval } => {
                let shade_run = transform_run(run, &eval.to_shade);
                let space = shade_run.point();
                if let Some(bbox) = eval.bbox
                    && !bbox.contains(space)
                {
                    continue;
                }
                let domain = transform_run(run, &eval.to_domain).point();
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

/// Evalúa el nodo base (las hojas colocadas) en un punto de su espacio.
pub(super) fn eval_base_point(
    scene: &Scene,
    plan: &Plan,
    p: Point,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
    out: &mut Sample,
) {
    let ctx = EvalCtx {
        scene,
        plan,
        width: 0,
        prune: false,
        batches: &[],
    };
    let run = RunState {
        origin: p,
        dir: Point::new(1.0, 0.0),
        t: 0.0,
    };
    eval_bottom(plan, run, out, &ctx, worker, ranges);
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
        if !rect_contains(&leaf.content_bounds, q) {
            continue;
        }
        eval_leaf_ops(leaf, child_run, out, ctx, worker, ranges);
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
    let parent_point = run.point();
    let base_bbox = &ctx.plan.base_bbox;
    for op in &ctx.plan.template {
        if op.state.alpha <= 0.0 || !rect_contains(&op.placed, parent_point) {
            continue;
        }
        let child_run = run.transform(&op.inv);
        if !rect_contains(base_bbox, child_run.point()) {
            continue;
        }
        let mut child = [0.0f32; 4];
        if level <= 1 {
            eval_bottom(ctx.plan, child_run, &mut child, ctx, worker, ranges);
        } else {
            eval_node(ctx, level - 1, child_run, &mut child, worker, ranges);
        }
        if child[3] <= 0.0 {
            continue;
        }
        let alpha = match op.state.mask {
            Some(_) => state_alpha(&op.state, run, &ctx.plan.masks),
            None => op.state.alpha.clamp(0.0, 1.0),
        };
        let alpha = child[3] * alpha;
        if alpha > 0.0 {
            composite(out, [child[0], child[1], child[2]], alpha, op.state.blend);
        }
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

pub(super) fn eval_root_op(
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
                if let Some(placed) = glyph.placed
                    && !rect_contains(&placed, p)
                {
                    continue;
                }
                let glyph_run = transform_run(page, &glyph.inv);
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
            let q = transform_run(page, inv).point();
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
            let local = transform_run(page, inv);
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

fn build_pruned_node(
    plan: &Plan,
    level: usize,
    tile: &Tile,
    dir: Point,
    nodes: &mut Vec<PruneNode>,
    edges: &mut Vec<PruneChild>,
) -> u32 {
    let index = nodes.len() as u32;
    nodes.push(PruneNode {
        level: level as u16,
        start: 0,
        count: 0,
    });
    if level == 0 {
        let start = edges.len() as u32;
        for (oi, op) in plan.bottom.iter().enumerate() {
            if tile.disjoint_rect(&op.placed) {
                continue;
            }
            let child_tile = tile.transform(&op.inv);
            let leaf = &plan.leaves[op.leaf];
            if child_tile.disjoint_rect(&leaf.content_bounds) {
                continue;
            }
            if oi > u8::MAX as usize {
                return index;
            }
            let mut flags = 0u8;
            if tile.inside_rect(&op.placed) {
                flags |= 1;
            }
            if child_tile.inside_rect(&leaf.content_bounds) {
                flags |= 2;
            }
            let child_dir = op.inv.apply_vector(dir);
            edges.push(PruneChild {
                op: oi as u8,
                flags,
                child: 0,
                dir: child_dir,
            });
        }
        nodes[index as usize].start = start;
        nodes[index as usize].count = (edges.len() as u32) - start;
        return index;
    }
    let mut local = [PruneChild {
        op: 0,
        flags: 0,
        child: 0,
        dir: Point::new(0.0, 0.0),
    }; MAX_PRUNE_BRANCH];
    let mut count = 0usize;
    for (oi, op) in plan.template.iter().enumerate() {
        if op.state.alpha <= 0.0 || tile.disjoint_rect(&op.placed) {
            continue;
        }
        let child_tile = tile.transform(&op.inv);
        if child_tile.disjoint_rect(&plan.base_bbox) {
            continue;
        }
        let child_dir = op.inv.apply_vector(dir);
        let child = build_pruned_node(plan, level - 1, &child_tile, child_dir, nodes, edges);
        if nodes[child as usize].count == 0 {
            continue;
        }
        if count < MAX_PRUNE_BRANCH {
            let mut flags = 0u8;
            if tile.inside_rect(&op.placed) {
                flags |= 1;
            }
            if child_tile.inside_rect(&plan.base_bbox) {
                flags |= 2;
            }
            local[count] = PruneChild {
                op: oi as u8,
                flags,
                child,
                dir: child_dir,
            };
            count += 1;
        }
    }
    let start = edges.len() as u32;
    edges.extend_from_slice(&local[..count]);
    nodes[index as usize].start = start;
    nodes[index as usize].count = count as u32;
    index
}

/// Construye el árbol podado del píxel; devuelve el nodo raíz si queda algo.
pub(super) fn build_pixel_tree(
    ctx: &EvalCtx<'_>,
    prefix: &Prefix,
    tile: &Tile,
    root_dir: Point,
    nodes: &mut Vec<PruneNode>,
    edges: &mut Vec<PruneChild>,
    prefix_dirs: &mut Vec<Point>,
) -> Option<u32> {
    let plan = ctx.plan;
    if prefix.empty {
        return None;
    }
    if plan.template.len() > MAX_PRUNE_BRANCH || plan.bottom.len() > u8::MAX as usize {
        return None;
    }
    if prefix.depth as usize > plan.template_count {
        return None;
    }
    let mut dir = root_dir;
    prefix_dirs.clear();
    prefix_dirs.push(dir);
    for level in 0..prefix.depth as usize {
        let op = &plan.template[prefix.path[level] as usize];
        dir = op.inv.apply_vector(dir);
        prefix_dirs.push(dir);
    }
    let level = plan.template_count - prefix.depth as usize;
    nodes.clear();
    edges.clear();
    let root = build_pruned_node(plan, level, tile, dir, nodes, edges);
    if nodes[root as usize].count == 0 {
        return None;
    }
    Some(root)
}

#[allow(clippy::too_many_arguments)]
fn eval_pruned_node(
    ctx: &EvalCtx<'_>,
    root: u32,
    run: RunState,
    out: &mut Sample,
    nodes: &[PruneNode],
    edges: &[PruneChild],
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    let node = nodes[root as usize];
    let start = node.start as usize;
    let end = start + node.count as usize;
    if node.level == 0 {
        let p = run.point();
        for entry in &edges[start..end] {
            let op = &ctx.plan.bottom[entry.op as usize];
            if entry.flags & 1 == 0 && !rect_contains(&op.placed, p) {
                continue;
            }
            let child_run = RunState {
                origin: op.inv.apply(run.origin),
                dir: entry.dir,
                t: run.t,
            };
            if entry.flags & 2 == 0 {
                let q = child_run.point();
                let leaf = &ctx.plan.leaves[op.leaf];
                if !rect_contains(&leaf.content_bounds, q) {
                    continue;
                }
            }
            let leaf = &ctx.plan.leaves[op.leaf];
            eval_leaf_ops(leaf, child_run, out, ctx, worker, ranges);
        }
        return;
    }
    for entry in &edges[start..end] {
        let op = &ctx.plan.template[entry.op as usize];
        if op.state.alpha <= 0.0 {
            continue;
        }
        if entry.flags & 1 == 0 && !rect_contains(&op.placed, run.point()) {
            continue;
        }
        let child_run = RunState {
            origin: op.inv.apply(run.origin),
            dir: entry.dir,
            t: run.t,
        };
        if entry.flags & 2 == 0 && !rect_contains(&ctx.plan.base_bbox, child_run.point()) {
            continue;
        }
        let mut child = [0.0f32; 4];
        eval_pruned_node(
            ctx,
            entry.child,
            child_run,
            &mut child,
            nodes,
            edges,
            worker,
            ranges,
        );
        if child[3] <= 0.0 {
            continue;
        }
        let alpha = state_alpha(&op.state, run, &ctx.plan.masks);
        let alpha = child[3] * alpha;
        if alpha > 0.0 {
            composite(out, [child[0], child[1], child[2]], alpha, op.state.blend);
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn eval_prefix_pruned(
    ctx: &EvalCtx<'_>,
    root_origin: Point,
    prefix: &Prefix,
    prefix_dirs: &[Point],
    root: Option<u32>,
    nodes: &[PruneNode],
    edges: &[PruneChild],
    t: f64,
    canvas: &mut Sample,
    worker: &mut Worker,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    if prefix.empty {
        return;
    }
    let mut run = RunState {
        origin: root_origin,
        dir: prefix_dirs.first().copied().unwrap_or(Point::new(0.0, 0.0)),
        t,
    };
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
        run = RunState {
            origin: op.inv.apply(run.origin),
            dir: prefix_dirs[level + 1],
            t,
        };
    }
    let Some(root) = root else {
        return;
    };
    let mut sample = [0.0f32; 4];
    eval_pruned_node(ctx, root, run, &mut sample, nodes, edges, worker, ranges);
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

#[inline]
#[allow(clippy::too_many_arguments)]
fn eval_point_pruned(
    ctx: &EvalCtx<'_>,
    page: RunState,
    root_origin: Point,
    prefix: &Prefix,
    prefix_dirs: &[Point],
    root: Option<u32>,
    nodes: &[PruneNode],
    edges: &[PruneChild],
    worker: &mut Worker,
) -> [f32; 4] {
    let mut ranges = std::mem::take(&mut worker.ranges);
    let mut canvas = [0.0f32; 4];
    let has_root = !ctx.plan.root_before.is_empty() || !ctx.plan.root_after.is_empty();
    if has_root {
        for op in &ctx.plan.root_before {
            eval_root_op(op, page, &mut canvas, ctx, worker, &mut ranges);
        }
        eval_prefix_pruned(
            ctx,
            root_origin,
            prefix,
            prefix_dirs,
            root,
            nodes,
            edges,
            page.t,
            &mut canvas,
            worker,
            &mut ranges,
        );
        for op in &ctx.plan.root_after {
            eval_root_op(op, page, &mut canvas, ctx, worker, &mut ranges);
        }
    } else {
        eval_prefix_pruned(
            ctx,
            root_origin,
            prefix,
            prefix_dirs,
            root,
            nodes,
            edges,
            page.t,
            &mut canvas,
            worker,
            &mut ranges,
        );
    }
    ranges.clear();
    worker.ranges = ranges;
    canvas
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
    let page = ctx.plan.device_to_root;
    let page_dir = page.apply_vector(Point::new(1.0, 0.0));
    let root_dir = ctx.plan.root_inv.apply_vector(page_dir);
    let can_prune =
        ctx.plan.template.len() <= MAX_PRUNE_BRANCH && ctx.plan.bottom.len() <= u8::MAX as usize;
    let mut worker = Worker::default();
    if !ctx.prune || !can_prune {
        return render_row_legacy(ctx, row, samples, seed);
    }
    let mut out = Vec::with_capacity(width * 3);
    let mut nodes = std::mem::take(&mut worker.nodes);
    let mut edges = std::mem::take(&mut worker.edges);
    let mut prefix_dirs = std::mem::take(&mut worker.prefix_dirs);
    if samples == 1 {
        let y = f64::from(row) + 0.5;
        let origin = page.apply(Point::new(0.0, y));
        let root_origin = ctx.plan.root_inv.apply(origin);
        for col in 0..width {
            let (prefix, tile) = pixel_prefix(ctx.plan, col, row as usize);
            let root = build_pixel_tree(
                ctx,
                &prefix,
                &tile,
                root_dir,
                &mut nodes,
                &mut edges,
                &mut prefix_dirs,
            );
            let page_run = RunState {
                origin,
                dir: page_dir,
                t: col as f64 + 0.5,
            };
            let mut sums = [0.0f64; 3];
            let sample = eval_point_pruned(
                ctx,
                page_run,
                root_origin,
                &prefix,
                &prefix_dirs,
                root,
                &nodes,
                &edges,
                &mut worker,
            );
            accumulate_sample(&sample, &mut sums);
            push_pixel_bytes(&sums, 1.0, &mut out);
        }
    } else if let Some(result) = super::tiled::render_row_tiled(ctx, row, samples, seed) {
        return result;
    } else if let Some(result) = super::deferred::render_row_batched(ctx, row, samples, seed) {
        return result;
    } else {
        let n = f64::from(samples);
        let ry = hash_unit(hash_ry(row, seed));
        let origins: Vec<Point> = (0..samples)
            .map(|s| {
                let y = f64::from(row) + frac((f64::from(s) + 0.5) / n + ry);
                page.apply(Point::new(0.0, y))
            })
            .collect();
        let root_origins: Vec<Point> = origins
            .iter()
            .map(|&origin| ctx.plan.root_inv.apply(origin))
            .collect();
        let radicals: Vec<f64> = (0..samples)
            .map(|s| f64::from(s.reverse_bits()) / 4_294_967_296.0)
            .collect();
        let inv = 1.0 / f64::from(samples);
        for col in 0..width {
            let base = hash_unit(hash_rx(row, col as u32, seed));
            let (prefix, tile) = pixel_prefix(ctx.plan, col, row as usize);
            let root = build_pixel_tree(
                ctx,
                &prefix,
                &tile,
                root_dir,
                &mut nodes,
                &mut edges,
                &mut prefix_dirs,
            );
            let mut sums = [0.0f64; 3];
            for s in 0..samples as usize {
                let x = col as f64 + frac(radicals[s] + base);
                let page_run = RunState {
                    origin: origins[s],
                    dir: page_dir,
                    t: x,
                };
                let sample = eval_point_pruned(
                    ctx,
                    page_run,
                    root_origins[s],
                    &prefix,
                    &prefix_dirs,
                    root,
                    &nodes,
                    &edges,
                    &mut worker,
                );
                accumulate_sample(&sample, &mut sums);
            }
            push_pixel_bytes(&sums, inv, &mut out);
        }
    }
    worker.nodes = nodes;
    worker.edges = edges;
    worker.prefix_dirs = prefix_dirs;
    out
}

fn render_row_legacy(ctx: &EvalCtx<'_>, row: u32, samples: u32, seed: u32) -> Vec<u8> {
    let width = ctx.width;
    let mut sums = vec![0.0f64; width * 3];
    let prefixes: Vec<Prefix> = (0..width)
        .map(|col| pixel_prefix(ctx.plan, col, row as usize).0)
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
pub(super) fn accumulate_sample(sample: &[f32; 4], sums: &mut [f64; 3]) {
    let alpha = sample[3].clamp(0.0, 1.0);
    for ch in 0..3 {
        let c = sample[ch].clamp(0.0, 1.0);
        let out = (c * alpha + (1.0 - alpha)).clamp(0.0, 1.0);
        sums[ch] += f64::from(out) * 255.0;
    }
}

#[inline]
pub(super) fn push_pixel_bytes(sums: &[f64; 3], inv: f64, out: &mut Vec<u8>) {
    for &value in sums {
        out.push((value * inv).round().clamp(0.0, 255.0) as u8);
    }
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

/// Decide si la poda por píxel compensa: en hojas subpíxel el árbol podado
/// crece mucho más de lo que ahorra y conviene el recorrido directo.
fn choose_pruning(plan: &Plan, width: usize, height: usize) -> bool {
    if plan.template.len() > MAX_PRUNE_BRANCH || plan.bottom.len() > u8::MAX as usize {
        return false;
    }
    let page = plan.device_to_root;
    let page_dir = page.apply_vector(Point::new(1.0, 0.0));
    let root_dir = plan.root_inv.apply_vector(page_dir);
    let samples = [
        (0, 0),
        (width / 2, height / 2),
        (width - 1, height - 1),
        (width / 3, height / 3),
    ];
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut prefix_dirs = Vec::new();
    for (col, row) in samples {
        if col >= width || row >= height {
            continue;
        }
        let (prefix, tile) = pixel_prefix(plan, col, row);
        if prefix.empty {
            continue;
        }
        nodes.clear();
        edges.clear();
        prefix_dirs.clear();
        let mut dir = root_dir;
        prefix_dirs.push(dir);
        for level in 0..prefix.depth as usize {
            let op = &plan.template[prefix.path[level] as usize];
            dir = op.inv.apply_vector(dir);
            prefix_dirs.push(dir);
        }
        let level = plan.template_count.saturating_sub(prefix.depth as usize);
        build_pruned_node(plan, level, &tile, dir, &mut nodes, &mut edges);
        if nodes.len() > 256 {
            return false;
        }
    }
    true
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
    if let Some(result) = super::lod::render_timed(scene, view, plan) {
        return result;
    }
    let mut timings = Timings::default();
    let (samples, seed) = sample_settings();
    timings.samples = samples;
    timings.seed = seed;
    let prune = choose_pruning(plan, view.width as usize, view.height as usize);
    let batches: Vec<Option<BatchFunction>> = scene
        .shadings
        .iter()
        .map(|shading| match &shading.kind {
            crate::shading::ShadingKind::FunctionBased { function, .. }
            | crate::shading::ShadingKind::Axial { function, .. }
            | crate::shading::ShadingKind::Radial { function, .. } => Some(function.batch_fast()),
            crate::shading::ShadingKind::LatticeMesh { .. } => None,
        })
        .collect();
    let ctx = EvalCtx {
        scene,
        plan,
        width: view.width as usize,
        prune,
        batches: &batches,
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
