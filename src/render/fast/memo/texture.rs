//! Texturas de muestras puntuales de los nodos bajos del árbol.

use super::eval::{Scratch, eval_mask, eval_node_point, rect_contains};
use super::types::{ClipData, CompiledOp, MemoPlan, Sample, Texture, composite};
use crate::error::Error;
use crate::function::BatchFunction;
use crate::geom::Point;
use crate::pool;
use crate::render::exact::geometry::Run;
use crate::scene::Scene;
use std::ops::Range;

type BuiltTextures = (Vec<Option<Texture>>, Vec<Option<BatchFunction>>);

/// Construye todas las texturas pedidas por el plan, de hijos a padres.
pub(super) fn build_textures(scene: &Scene, plan: &MemoPlan) -> Result<BuiltTextures, Error> {
    let batches: Vec<Option<BatchFunction>> = scene
        .shadings
        .iter()
        .map(|shade| match &shade.kind {
            crate::shading::ShadingKind::FunctionBased { function, .. }
            | crate::shading::ShadingKind::Axial { function, .. }
            | crate::shading::ShadingKind::Radial { function, .. } => Some(function.batch()),
            crate::shading::ShadingKind::LatticeMesh { .. } => None,
        })
        .collect();
    let mut built = Vec::with_capacity(plan.nodes.len());
    for _ in 0..plan.nodes.len() {
        built.push(None);
    }
    for (idx, node) in plan.nodes.iter().enumerate() {
        let Some(spec) = node.texture else {
            continue;
        };
        let texture = build_one(scene, plan, &batches, &built, idx, spec)?;
        built[idx] = Some(texture);
    }
    Ok((built, batches))
}

fn build_one(
    scene: &Scene,
    plan: &MemoPlan,
    batches: &[Option<BatchFunction>],
    built: &[Option<Texture>],
    node_idx: usize,
    spec: super::types::TextureSpec,
) -> Result<Texture, Error> {
    let node = &plan.nodes[node_idx];
    let bbox = node.bbox;
    let width = spec.width.max(1);
    let height = spec.height.max(1);
    let dx = bbox.width() / f64::from(width);
    let dy = bbox.height() / f64::from(height);
    let xs: Vec<f64> = (0..width)
        .map(|i| bbox.x0() + (f64::from(i) + 0.5) * dx)
        .collect();
    let rows = pool::parallel_map(height as usize, |row| {
        let y = bbox.y0() + (row as f64 + 0.5) * dy;
        build_row(scene, plan, batches, built, node_idx, &xs, y)
    });
    let mut data = Vec::with_capacity(width as usize * height as usize);
    for row in rows {
        data.extend_from_slice(&row);
    }
    Ok(Texture {
        bbox,
        width,
        height,
        dx,
        dy,
        data,
    })
}

fn build_row(
    scene: &Scene,
    plan: &MemoPlan,
    batches: &[Option<BatchFunction>],
    built: &[Option<Texture>],
    node_idx: usize,
    xs: &[f64],
    y: f64,
) -> Vec<Sample> {
    let mut canvas = vec![[0.0f32; 4]; xs.len()];
    let row = Run {
        origin: Point::new(0.0, y),
        dir: Point::new(1.0, 0.0),
        t: xs,
    };
    let mut scratch = Scratch::default();
    for op in &plan.nodes[node_idx].ops {
        apply_row(
            op,
            scene,
            plan,
            batches,
            built,
            xs,
            y,
            &row,
            &mut canvas,
            &mut scratch,
        );
    }
    canvas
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

fn row_clip_ranges(
    clips: &[ClipData],
    width: usize,
    row: &Run<'_>,
    scratch: &mut Scratch,
) -> Vec<Range<usize>> {
    let mut cur = Vec::new();
    cur.push(0..width);
    if clips.is_empty() {
        return cur;
    }
    let mut temp = Vec::new();
    let mut next = Vec::new();
    for clip in clips {
        let run_path = row.transform(&clip.inv);
        let Some(shape) = &clip.shape else {
            return Vec::new();
        };
        shape.cover(&run_path, clip.rule, &mut scratch.geom, &mut temp);
        intersect_ranges(&cur, &temp, &mut next);
        std::mem::swap(&mut cur, &mut next);
        if cur.is_empty() {
            break;
        }
    }
    cur
}

#[allow(clippy::too_many_arguments)]
fn apply_row(
    op: &CompiledOp,
    scene: &Scene,
    plan: &MemoPlan,
    batches: &[Option<BatchFunction>],
    built: &[Option<Texture>],
    xs: &[f64],
    y: f64,
    row: &Run<'_>,
    canvas: &mut [Sample],
    scratch: &mut Scratch,
) {
    let state = match op {
        CompiledOp::Child { state, .. }
        | CompiledOp::Fill { state, .. }
        | CompiledOp::Stroke { state, .. }
        | CompiledOp::Shade { state, .. } => state,
    };
    let clip_ranges = row_clip_ranges(&state.clips, xs.len(), row, scratch);
    if clip_ranges.is_empty() {
        return;
    }
    match op {
        CompiledOp::Child {
            child,
            inv,
            placed,
            state,
        } => apply_child_row(
            *child,
            inv,
            placed,
            state,
            scene,
            plan,
            built,
            xs,
            y,
            &clip_ranges,
            canvas,
            scratch,
        ),
        CompiledOp::Fill {
            shape,
            inv,
            rule,
            color,
            state,
        } => {
            let run_path = row.transform(inv);
            let mut shape_ranges = Vec::new();
            shape.cover(&run_path, *rule, &mut scratch.geom, &mut shape_ranges);
            let mut eff = Vec::new();
            intersect_ranges(&clip_ranges, &shape_ranges, &mut eff);
            apply_solid_ranges(
                &eff, *color, state, scene, plan, built, xs, y, canvas, scratch,
            );
        }
        CompiledOp::Stroke {
            shape,
            inv,
            color,
            state,
        } => {
            let run_path = row.transform(inv);
            let mut shape_ranges = Vec::new();
            shape.cover(&run_path, &mut scratch.geom, &mut shape_ranges);
            let mut eff = Vec::new();
            intersect_ranges(&clip_ranges, &shape_ranges, &mut eff);
            apply_solid_ranges(
                &eff, *color, state, scene, plan, built, xs, y, canvas, scratch,
            );
        }
        CompiledOp::Shade { eval, state } => apply_shade_row(
            eval,
            state,
            scene,
            plan,
            batches,
            built,
            xs,
            y,
            &clip_ranges,
            canvas,
            scratch,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_child_row(
    child: usize,
    inv: &crate::geom::Matrix,
    placed: &crate::geom::Rect,
    state: &super::types::CompiledState,
    scene: &Scene,
    plan: &MemoPlan,
    built: &[Option<Texture>],
    xs: &[f64],
    y: f64,
    ranges: &[Range<usize>],
    canvas: &mut [Sample],
    scratch: &mut Scratch,
) {
    for range in ranges {
        for idx in range.clone() {
            let p = Point::new(xs[idx], y);
            if !rect_contains(placed, p) {
                continue;
            }
            let child_p = inv.apply(p);
            let sample = eval_node_point(scene, plan, built, child, child_p, scratch);
            if sample[3] <= 0.0 {
                continue;
            }
            let mask = match state.mask {
                Some(m) => eval_mask(scene, plan, built, m, p, scratch),
                None => 1.0,
            };
            let alpha = sample[3] * state.alpha * mask;
            if alpha > 0.0 {
                composite(
                    &mut canvas[idx],
                    [sample[0], sample[1], sample[2]],
                    alpha,
                    state.blend,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_solid_ranges(
    ranges: &[Range<usize>],
    color: [f32; 3],
    state: &super::types::CompiledState,
    scene: &Scene,
    plan: &MemoPlan,
    built: &[Option<Texture>],
    xs: &[f64],
    y: f64,
    canvas: &mut [Sample],
    scratch: &mut Scratch,
) {
    for range in ranges {
        for idx in range.clone() {
            let mask = match state.mask {
                Some(m) => eval_mask(scene, plan, built, m, Point::new(xs[idx], y), scratch),
                None => 1.0,
            };
            let alpha = state.alpha * mask;
            if alpha > 0.0 {
                composite(&mut canvas[idx], color, alpha, state.blend);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_shade_row(
    eval: &super::types::ShadeEval,
    state: &super::types::CompiledState,
    scene: &Scene,
    plan: &MemoPlan,
    batches: &[Option<BatchFunction>],
    built: &[Option<Texture>],
    xs: &[f64],
    y: f64,
    ranges: &[Range<usize>],
    canvas: &mut [Sample],
    scratch: &mut Scratch,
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
        let mask = match state.mask {
            Some(m) => eval_mask(scene, plan, built, m, Point::new(xs[idx], y), scratch),
            None => 1.0,
        };
        let alpha = state.alpha * mask;
        if alpha > 0.0 {
            composite(&mut canvas[idx], color, alpha, state.blend);
        }
    }
}
