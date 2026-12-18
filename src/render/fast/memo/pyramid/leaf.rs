//! Rejilla propia de las hojas (relleno sombreado, relleno liso y trazo).

use super::super::types::{ClipData, ShadeEval};
use super::plan::{self, MaskDef, MaskRef, Plan, PyState};
use super::{LEAF_FLATNESS, LEAF_RESOLUTION};
use crate::function::BatchFunction;
use crate::geom::{Matrix, Point, Rect};
use crate::render::exact::geometry::{FillShape, Run, Scratch as GeomScratch, StrokeShape};
use crate::scene::{FillRule, NodeId, Op, PathId, Scene, Segment};
use crate::shading::ShadingKind;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

enum FillEntry {
    Fill(Vec<Segment>, Arc<FillShape>),
}

enum StrokeEntry {
    Stroke(Vec<Segment>, crate::scene::StrokeStyle, Arc<StrokeShape>),
}

#[derive(Default)]
pub(super) struct ShapeCache {
    fills: Vec<FillEntry>,
    strokes: Vec<StrokeEntry>,
}

enum LeafKindDef {
    Fill {
        shape: Arc<FillShape>,
        inv: Matrix,
        rule: FillRule,
        color: [f32; 3],
    },
    Stroke {
        shape: Arc<StrokeShape>,
        inv: Matrix,
        color: [f32; 3],
    },
    Shade {
        eval: ShadeEval,
    },
}

pub(super) struct LeafOpDef {
    kind: LeafKindDef,
    state: PyState,
}

pub(crate) struct LeafModelDef {
    pub(super) bbox: Rect,
    ops: Vec<LeafOpDef>,
}

fn flat_enough(p0: Point, c1: Point, c2: Point, p3: Point, tol: f64) -> bool {
    let dx = p3.x - p0.x;
    let dy = p3.y - p0.y;
    let len = (dx * dx + dy * dy).sqrt();
    let dist = |p: Point| -> f64 {
        if len > 1e-12 {
            ((p.x - p0.x) * dy - (p.y - p0.y) * dx).abs() / len
        } else {
            (p.x - p0.x).hypot(p.y - p0.y)
        }
    };
    dist(c1).max(dist(c2)) <= tol
}

fn flatten_cubic(
    p0: Point,
    c1: Point,
    c2: Point,
    p3: Point,
    tol: f64,
    depth: u32,
    out: &mut Vec<Segment>,
) {
    if depth >= 16 || flat_enough(p0, c1, c2, p3, tol) {
        if p3.x != p0.x || p3.y != p0.y {
            out.push(Segment::Line(p3));
        }
        return;
    }
    let mid = |a: Point, b: Point| Point::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y));
    let p01 = mid(p0, c1);
    let p12 = mid(c1, c2);
    let p23 = mid(c2, p3);
    let p012 = mid(p01, p12);
    let p123 = mid(p12, p23);
    let center = mid(p012, p123);
    flatten_cubic(p0, p01, p012, center, tol, depth + 1, out);
    flatten_cubic(center, p123, p23, p3, tol, depth + 1, out);
}

fn flatten_segments(segments: &[Segment], tol: f64) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut current = Point::default();
    let mut start = Point::default();
    for seg in segments {
        match *seg {
            Segment::Move(p) => {
                out.push(Segment::Move(p));
                current = p;
                start = p;
            }
            Segment::Line(p) => {
                out.push(Segment::Line(p));
                current = p;
            }
            Segment::Cubic(c1, c2, p) => {
                flatten_cubic(current, c1, c2, p, tol, 0, &mut out);
                current = p;
            }
            Segment::Close => {
                out.push(Segment::Close);
                current = start;
            }
        }
    }
    out
}

impl ShapeCache {
    pub(super) fn fill(&mut self, scene: &Scene, path: PathId) -> Option<Arc<FillShape>> {
        let data = scene.paths.get(path)?;
        let segments: Vec<Segment> = data.segments().collect();
        for FillEntry::Fill(existing, shape) in &self.fills {
            if *existing == segments {
                return Some(shape.clone());
            }
        }
        let lines = flatten_segments(&segments, LEAF_FLATNESS);
        let shape = Arc::new(FillShape::new(lines.into_iter()).ok()?);
        self.fills.push(FillEntry::Fill(segments, shape.clone()));
        Some(shape)
    }

    pub(super) fn stroke(
        &mut self,
        scene: &Scene,
        path: PathId,
        style: crate::scene::StrokeId,
    ) -> Option<Arc<StrokeShape>> {
        let data = scene.paths.get(path)?;
        let style_data = scene.strokes.get(style.index())?.clone();
        let segments: Vec<Segment> = data.segments().collect();
        for StrokeEntry::Stroke(existing, existing_style, shape) in &self.strokes {
            if *existing == segments && *existing_style == style_data {
                return Some(shape.clone());
            }
        }
        let lines = flatten_segments(&segments, LEAF_FLATNESS);
        let shape = Arc::new(
            StrokeShape::new_with_tolerance(lines.into_iter(), &style_data, LEAF_FLATNESS).ok()?,
        );
        self.strokes
            .push(StrokeEntry::Stroke(segments, style_data, shape.clone()));
        Some(shape)
    }
}

fn make_shade_eval(
    scene: &Scene,
    shading: crate::scene::ShadingId,
    to_node: Matrix,
) -> Option<ShadeEval> {
    let sh = scene.shadings.get(shading.index())?;
    let inv_to_shade = to_node.invert()?;
    let to_domain = match &sh.kind {
        ShadingKind::FunctionBased { matrix, .. } => inv_to_shade.then(matrix.invert()?),
        ShadingKind::Radial { .. } => inv_to_shade,
        ShadingKind::LatticeMesh { .. } => return None,
    };
    Some(ShadeEval {
        shading: shading.index(),
        to_shade: inv_to_shade,
        to_domain,
        bbox: sh.bbox,
    })
}

fn paint_rgb(scene: &Scene, paint: crate::scene::PaintId) -> Option<[f32; 3]> {
    match scene.paints.get(paint.index())? {
        crate::scene::Paint::Rgb(rgb) => Some(*rgb),
        _ => None,
    }
}

fn compile_leaf_op(
    scene: &Scene,
    op: &Op,
    cache: &mut ShapeCache,
    masks: &mut Vec<MaskDef>,
    map: &mut HashMap<usize, usize>,
) -> Option<LeafOpDef> {
    match *op {
        Op::Fill {
            path,
            to_node,
            rule,
            paint,
            state,
        } => {
            let matrix = *scene.matrices.get(to_node.index())?;
            let inv = matrix.invert()?;
            let color = paint_rgb(scene, paint)?;
            let shape = cache.fill(scene, path)?;
            let st = plan::compile_state(scene, state, false, Some(cache), masks, map)?;
            Some(LeafOpDef {
                kind: LeafKindDef::Fill {
                    shape,
                    inv,
                    rule,
                    color,
                },
                state: st,
            })
        }
        Op::Stroke {
            path,
            to_node,
            style,
            paint,
            state,
        } => {
            let matrix = *scene.matrices.get(to_node.index())?;
            let inv = matrix.invert()?;
            let color = paint_rgb(scene, paint)?;
            let shape = cache.stroke(scene, path, style)?;
            let st = plan::compile_state(scene, state, true, Some(cache), masks, map)?;
            Some(LeafOpDef {
                kind: LeafKindDef::Stroke { shape, inv, color },
                state: st,
            })
        }
        Op::Shade {
            shading,
            to_node,
            state,
        } => {
            let matrix = *scene.matrices.get(to_node.index())?;
            let eval = make_shade_eval(scene, shading, matrix)?;
            let st = plan::compile_state(scene, state, false, Some(cache), masks, map)?;
            Some(LeafOpDef {
                kind: LeafKindDef::Shade { eval },
                state: st,
            })
        }
        _ => None,
    }
}

pub(super) fn compile_leaf(
    scene: &Scene,
    node_id: NodeId,
    cache: &mut ShapeCache,
    masks: &mut Vec<MaskDef>,
    map: &mut HashMap<usize, usize>,
) -> Option<LeafModelDef> {
    let node = scene.nodes.get(node_id.index())?;
    let bbox = node.bbox?;
    if !(bbox.x0().is_finite()
        && bbox.y0().is_finite()
        && bbox.x1().is_finite()
        && bbox.y1().is_finite()
        && bbox.width() > 0.0
        && bbox.height() > 0.0)
    {
        return None;
    }
    let mut ops = Vec::with_capacity(node.ops.len());
    for op in &node.ops {
        ops.push(compile_leaf_op(scene, op, cache, masks, map)?);
    }
    if ops.is_empty() {
        return None;
    }
    Some(LeafModelDef { bbox, ops })
}

/// Color y alfa finales por celda de la rejilla de una operación.
pub(super) struct LeafOpGrid {
    pub blend: crate::scene::Blend,
    pub grid: Vec<[f32; 4]>,
}

pub(super) struct LeafModel {
    pub bbox: Rect,
    pub width: usize,
    pub height: usize,
    pub dx: f64,
    pub dy: f64,
    pub ops: Vec<LeafOpGrid>,
}

impl LeafModel {
    /// Muestra la operación en un punto local de la hoja.
    #[inline]
    pub(super) fn cell(&self, ix: usize, iy: usize) -> usize {
        iy * self.width + ix
    }
}

fn intersect_ranges(a: &[Range<usize>], b: &[Range<usize>], out: &mut Vec<Range<usize>>) {
    out.clear();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < a.len() && j < b.len() {
        let start = a[i].start.max(b[j].start);
        let end = a[i].end.min(b[j].end);
        if start < end {
            out.push(start..end);
        }
        if a[i].end < b[j].end {
            i += 1;
        } else {
            j += 1;
        }
    }
}

fn clip_ranges(
    clips: &[ClipData],
    width: usize,
    row: &Run<'_>,
    geom: &mut GeomScratch,
) -> Vec<Range<usize>> {
    let mut current = Vec::new();
    current.push(0..width);
    if clips.is_empty() {
        return current;
    }
    let mut temp = Vec::new();
    let mut next = Vec::new();
    for clip in clips {
        let path_run = row.transform(&clip.inv);
        clip.shape.cover(&path_run, clip.rule, geom, &mut temp);
        intersect_ranges(&current, &temp, &mut next);
        std::mem::swap(&mut current, &mut next);
        if current.is_empty() {
            break;
        }
    }
    current
}

#[inline]
pub(super) fn eval_mask(masks: &[MaskDef], m: MaskRef, p: Point) -> f32 {
    let mp = m.to_mask_node.apply(p);
    let Some(def) = masks.get(m.mask) else {
        return 0.0;
    };
    if let Some(bbox) = def.bbox
        && !bbox.contains(mp)
    {
        return 0.0;
    }
    def.eval(mp)
}

fn alpha_at(state: &PyState, masks: &[MaskDef], p: Point) -> f32 {
    let m = match state.mask {
        Some(m) => eval_mask(masks, m, p),
        None => 1.0,
    };
    (state.alpha.clamp(0.0, 1.0) * m).clamp(0.0, 1.0)
}

fn fill_flat_row(
    ranges: &[Range<usize>],
    xs: &[f64],
    y: f64,
    color: [f32; 3],
    state: &PyState,
    masks: &[MaskDef],
    out: &mut [[f32; 4]],
) {
    for range in ranges {
        for idx in range.clone() {
            let alpha = alpha_at(state, masks, Point::new(xs[idx], y));
            if alpha > 0.0 {
                out[idx] = [color[0], color[1], color[2], alpha];
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn shade_row(
    plan: &Plan,
    batches: &[Option<BatchFunction>],
    scene: &Scene,
    eval: &ShadeEval,
    state: &PyState,
    xs: &[f64],
    y: f64,
    ranges: &[Range<usize>],
    out: &mut [[f32; 4]],
) {
    let mut points = Vec::new();
    let mut indices = Vec::new();
    for range in ranges {
        for idx in range.clone() {
            let p = Point::new(xs[idx], y);
            let space = eval.to_shade.apply(p);
            if let Some(bbox) = eval.bbox
                && !bbox.contains(space)
            {
                continue;
            }
            points.push(eval.to_domain.apply(p));
            indices.push(idx);
        }
    }
    if points.is_empty() {
        return;
    }
    let mut colors = vec![None; points.len()];
    if let Some(Some(batch)) = batches.get(eval.shading)
        && let Some(shading) = scene.shadings.get(eval.shading)
    {
        shading.colors_at(batch, &points, &mut colors);
    }
    for (k, &idx) in indices.iter().enumerate() {
        let Some(color) = colors[k] else {
            continue;
        };
        let alpha = alpha_at(state, &plan.masks, Point::new(xs[idx], y));
        if alpha > 0.0 {
            out[idx] = [color[0], color[1], color[2], alpha];
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_leaf_op_grid(
    scene: &Scene,
    plan: &Plan,
    batches: &[Option<BatchFunction>],
    def: &LeafOpDef,
    xs: &[f64],
    rows: usize,
    y0: f64,
    dy: f64,
) -> Vec<[f32; 4]> {
    let width = xs.len();
    let mut grid = vec![[0.0f32; 4]; width * rows];
    let mut geom = GeomScratch::default();
    for row in 0..rows {
        let y = y0 + (row as f64 + 0.5) * dy;
        let run = Run {
            origin: Point::new(0.0, y),
            dir: Point::new(1.0, 0.0),
            t: xs,
        };
        let clip = clip_ranges(&def.state.clips, width, &run, &mut geom);
        if clip.is_empty() {
            continue;
        }
        let out = &mut grid[row * width..(row + 1) * width];
        match &def.kind {
            LeafKindDef::Fill {
                shape,
                inv,
                rule,
                color,
            } => {
                let path_run = run.transform(inv);
                let mut shape_ranges = Vec::new();
                shape.cover(&path_run, *rule, &mut geom, &mut shape_ranges);
                let mut eff = Vec::new();
                intersect_ranges(&clip, &shape_ranges, &mut eff);
                fill_flat_row(&eff, xs, y, *color, &def.state, &plan.masks, out);
            }
            LeafKindDef::Stroke { shape, inv, color } => {
                let path_run = run.transform(inv);
                let mut shape_ranges = Vec::new();
                shape.cover(&path_run, &mut geom, &mut shape_ranges);
                let mut eff = Vec::new();
                intersect_ranges(&clip, &shape_ranges, &mut eff);
                fill_flat_row(&eff, xs, y, *color, &def.state, &plan.masks, out);
            }
            LeafKindDef::Shade { eval } => {
                shade_row(plan, batches, scene, eval, &def.state, xs, y, &clip, out);
            }
        }
    }
    grid
}

/// Construye las rejillas de todas las hojas del plan.
pub(super) fn build_leaves(
    scene: &Scene,
    plan: &Plan,
    batches: &[Option<BatchFunction>],
) -> Vec<LeafModel> {
    let mut models = Vec::with_capacity(plan.leaves.len());
    for def in &plan.leaves {
        let width = LEAF_RESOLUTION;
        let height = LEAF_RESOLUTION;
        let bbox = def.bbox;
        let dx = bbox.width() / width as f64;
        let dy = bbox.height() / height as f64;
        let xs: Vec<f64> = (0..width)
            .map(|i| bbox.x0() + (i as f64 + 0.5) * dx)
            .collect();
        let mut ops = Vec::with_capacity(def.ops.len());
        for op in &def.ops {
            let grid = build_leaf_op_grid(scene, plan, batches, op, &xs, height, bbox.y0(), dy);
            ops.push(LeafOpGrid {
                blend: op.state.blend,
                grid,
            });
        }
        models.push(LeafModel {
            bbox,
            width,
            height,
            dx,
            dy,
            ops,
        });
    }
    models
}
