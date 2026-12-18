//! Evaluación puntual de las operaciones compiladas y de las máscaras.

use super::types::{
    CompiledOp, MaskUse, MemoPlan, Sample, ShadeEval, Texture, composite, luminance,
};
use crate::geom::{Point, Rect};
use crate::render::exact::geometry::{Run, Scratch as GeomScratch};
use crate::scene::{FillRule, Scene};
use std::ops::Range;

/// Memoria de trabajo reutilizable por hilo.
#[derive(Default)]
pub(super) struct Scratch {
    pub(super) geom: GeomScratch,
    pub(super) ranges: Vec<Range<usize>>,
    pub(super) temp: Vec<Range<usize>>,
}

#[inline(always)]
pub(super) fn rect_contains(rect: &Rect, p: Point) -> bool {
    p.x >= rect.x0() && p.x <= rect.x1() && p.y >= rect.y0() && p.y <= rect.y1()
}

/// Color de un sombreado en un punto, con su caja `/BBox` si la tiene.
pub(super) fn shade_color(scene: &Scene, eval: &ShadeEval, p: Point) -> Option<[f32; 3]> {
    let space = eval.to_shade.apply(p);
    if let Some(bbox) = eval.bbox
        && !bbox.contains(space)
    {
        return None;
    }
    let domain = eval.to_domain.apply(p);
    scene.shadings.get(eval.shading)?.color_at(domain)
}

fn point_cover_fill(
    shape: &crate::render::exact::geometry::FillShape,
    rule: FillRule,
    p: Point,
    scratch: &mut Scratch,
    out: &mut Vec<Range<usize>>,
) {
    let t = [p.x];
    let run = Run {
        origin: Point::new(0.0, p.y),
        dir: Point::new(1.0, 0.0),
        t: &t,
    };
    shape.cover(&run, rule, &mut scratch.geom, out);
}

fn point_cover_stroke(
    shape: &crate::render::exact::geometry::StrokeShape,
    p: Point,
    scratch: &mut Scratch,
    out: &mut Vec<Range<usize>>,
) {
    let t = [p.x];
    let run = Run {
        origin: Point::new(0.0, p.y),
        dir: Point::new(1.0, 0.0),
        t: &t,
    };
    shape.cover(&run, &mut scratch.geom, out);
}

fn clips_contain(clips: &[super::types::ClipData], p: Point, scratch: &mut Scratch) -> bool {
    if clips.is_empty() {
        return true;
    }
    let mut temp = std::mem::take(&mut scratch.temp);
    let mut ok = true;
    for clip in clips {
        let q = clip.inv.apply(p);
        let Some(shape) = &clip.shape else {
            ok = false;
            break;
        };
        point_cover_fill(shape, clip.rule, q, scratch, &mut temp);
        if temp.is_empty() {
            ok = false;
            break;
        }
    }
    temp.clear();
    scratch.temp = temp;
    ok
}

/// Evalúa la máscara de luminosidad en un punto del sistema del nodo destino.
pub(super) fn eval_mask(
    scene: &Scene,
    plan: &MemoPlan,
    built: &[Option<Texture>],
    mask_use: MaskUse,
    p: Point,
    scratch: &mut Scratch,
) -> f32 {
    let mask_p = mask_use.inv.apply(p);
    let Some(mask) = plan.masks.get(mask_use.mask) else {
        return 0.0;
    };
    if let Some(bbox) = mask.bbox
        && !rect_contains(&bbox, mask_p)
    {
        return 0.0;
    }
    if let Some(simple) = &mask.simple {
        let Some(color) = shade_color(scene, &simple.eval, mask_p) else {
            return 0.0;
        };
        let a = simple.alpha.clamp(0.0, 1.0);
        let r = color[0].clamp(0.0, 1.0);
        let g = color[1].clamp(0.0, 1.0);
        let b = color[2].clamp(0.0, 1.0);
        return (0.30 * r * a + 0.59 * g * a + 0.11 * b * a).clamp(0.0, 1.0);
    }
    let mut canvas = [0.0f32; 4];
    eval_ops_into(&mask.ops, mask_p, scene, plan, built, scratch, &mut canvas);
    luminance(&canvas)
}

#[inline]
fn apply_op_point(
    op: &CompiledOp,
    p: Point,
    canvas: &mut Sample,
    scene: &Scene,
    plan: &MemoPlan,
    built: &[Option<Texture>],
    scratch: &mut Scratch,
) {
    match op {
        CompiledOp::Child {
            child,
            inv,
            placed,
            state,
        } => {
            if !rect_contains(placed, p) || state.alpha <= 0.0 {
                return;
            }
            if !state.clips.is_empty() && !clips_contain(&state.clips, p, scratch) {
                return;
            }
            let child_p = inv.apply(p);
            let sample = if let Some(Some(texture)) = built.get(*child) {
                texture.lookup(child_p)
            } else {
                eval_node_point(scene, plan, built, *child, child_p, scratch)
            };
            if sample[3] <= 0.0 {
                return;
            }
            let mask = match state.mask {
                Some(m) => eval_mask(scene, plan, built, m, p, scratch),
                None => 1.0,
            };
            let alpha = sample[3] * state.alpha * mask;
            if alpha > 0.0 {
                composite(
                    canvas,
                    [sample[0], sample[1], sample[2]],
                    alpha,
                    state.blend,
                );
            }
        }
        CompiledOp::Fill {
            shape,
            inv,
            rule,
            color,
            state,
        } => {
            if state.alpha <= 0.0 {
                return;
            }
            let q = inv.apply(p);
            let mut out = std::mem::take(&mut scratch.ranges);
            point_cover_fill(shape, *rule, q, scratch, &mut out);
            let inside = !out.is_empty();
            out.clear();
            scratch.ranges = out;
            if !inside {
                return;
            }
            if !state.clips.is_empty() && !clips_contain(&state.clips, p, scratch) {
                return;
            }
            let mask = match state.mask {
                Some(m) => eval_mask(scene, plan, built, m, p, scratch),
                None => 1.0,
            };
            let alpha = state.alpha * mask;
            if alpha > 0.0 {
                composite(canvas, *color, alpha, state.blend);
            }
        }
        CompiledOp::Stroke {
            shape,
            inv,
            color,
            state,
        } => {
            if state.alpha <= 0.0 {
                return;
            }
            let q = inv.apply(p);
            let mut out = std::mem::take(&mut scratch.ranges);
            point_cover_stroke(shape, q, scratch, &mut out);
            let inside = !out.is_empty();
            out.clear();
            scratch.ranges = out;
            if !inside {
                return;
            }
            if !state.clips.is_empty() && !clips_contain(&state.clips, p, scratch) {
                return;
            }
            let mask = match state.mask {
                Some(m) => eval_mask(scene, plan, built, m, p, scratch),
                None => 1.0,
            };
            let alpha = state.alpha * mask;
            if alpha > 0.0 {
                composite(canvas, *color, alpha, state.blend);
            }
        }
        CompiledOp::Shade { eval, state } => {
            if state.alpha <= 0.0
                || (!state.clips.is_empty() && !clips_contain(&state.clips, p, scratch))
            {
                return;
            }
            let Some(color) = shade_color(scene, eval, p) else {
                return;
            };
            let mask = match state.mask {
                Some(m) => eval_mask(scene, plan, built, m, p, scratch),
                None => 1.0,
            };
            let alpha = state.alpha * mask;
            if alpha > 0.0 {
                composite(canvas, color, alpha, state.blend);
            }
        }
    }
}

pub(super) fn eval_ops_into(
    ops: &[CompiledOp],
    p: Point,
    scene: &Scene,
    plan: &MemoPlan,
    built: &[Option<Texture>],
    scratch: &mut Scratch,
    canvas: &mut Sample,
) {
    for op in ops {
        apply_op_point(op, p, canvas, scene, plan, built, scratch);
    }
}

/// Evalúa un nodo de grupo en un punto; usa su textura si ya está construida.
#[inline]
pub(super) fn eval_node_point(
    scene: &Scene,
    plan: &MemoPlan,
    built: &[Option<Texture>],
    node_idx: usize,
    p: Point,
    scratch: &mut Scratch,
) -> Sample {
    if let Some(Some(texture)) = built.get(node_idx) {
        return texture.lookup(p);
    }
    let Some(node) = plan.nodes.get(node_idx) else {
        return [0.0; 4];
    };
    if !rect_contains(&node.bbox, p) {
        return [0.0; 4];
    }
    let mut canvas = [0.0f32; 4];
    eval_ops_into(&node.ops, p, scene, plan, built, scratch, &mut canvas);
    canvas
}
