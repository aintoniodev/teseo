//! Cajas en píxeles de cada operación, calculadas en paralelo.

use super::canvas::pixel_box;
use super::clip::{CLIP_EMPTY, CLIP_NONE};
use super::flatten::Region;
use super::plan::Context;
use super::plan::{Plan, Step, intersect_bounds, op_state};
use crate::geom::Rect;
use crate::pool;
use crate::scene::{Op, Paint, Scene};
use crate::shading::ShadingKind;
use crate::view::View;

fn empty() -> Region {
    Region {
        x0: 0,
        y0: 0,
        x1: 0,
        y1: 0,
    }
}

fn vertices_bbox(vertices: &[crate::shading::MeshVertex]) -> Option<Rect> {
    let first = vertices.first()?;
    let mut min_x = f64::from(first.x);
    let mut max_x = min_x;
    let mut min_y = f64::from(first.y);
    let mut max_y = min_y;
    for v in &vertices[1..] {
        let x = f64::from(v.x);
        let y = f64::from(v.y);
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    Some(Rect::new(min_x, min_y, max_x, max_y))
}

fn clip_bounds(plan: &Plan, clip_id: u32) -> Result<Option<Rect>, ()> {
    if clip_id == CLIP_EMPTY {
        return Err(());
    }
    if clip_id == CLIP_NONE {
        return Ok(None);
    }
    match plan.clip_links.get(clip_id as usize) {
        Some(link) => Ok(Some(link.bounds)),
        None => Err(()),
    }
}

fn finalize(rect: Rect, ctx: &Context, clip: Option<Rect>, width: u32, height: u32) -> Region {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return empty();
    }
    let bounds = intersect_bounds(Some(rect), ctx.bounds);
    let bounds = intersect_bounds(bounds, clip);
    match bounds {
        Some(r) if r.width() > 0.0 && r.height() > 0.0 => pixel_box(r, width, height),
        _ => empty(),
    }
}

fn op_box(
    plan: &Plan,
    scene: &Scene,
    op: &Op,
    ctx: &Context,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Region {
    match *op {
        Op::Fill { path, to_node, .. } => {
            let to_mat = scene.matrices[to_node.index()];
            if to_mat.invert().is_none() {
                return empty();
            }
            let Some(data) = scene.paths.get(path) else {
                return empty();
            };
            let Some(rect) = data.bbox() else {
                return empty();
            };
            let m = to_mat.then(ctx.node_to_device);
            finalize(rect.transform_bbox(&m), ctx, clip, width, height)
        }
        Op::Stroke {
            path,
            to_node,
            style,
            ..
        } => {
            let to_mat = scene.matrices[to_node.index()];
            if to_mat.invert().is_none() {
                return empty();
            }
            let Some(data) = scene.paths.get(path) else {
                return empty();
            };
            let Some(rect) = data.bbox() else {
                return empty();
            };
            let Some(style) = scene.strokes.get(style.index()) else {
                return empty();
            };
            let margin = style.width.abs() * (style.miter_limit.abs().max(2.0) + 1.0);
            let expanded = Rect::new(
                rect.x0() - margin,
                rect.y0() - margin,
                rect.x1() + margin,
                rect.y1() + margin,
            );
            let m = to_mat.then(ctx.node_to_device);
            finalize(expanded.transform_bbox(&m), ctx, clip, width, height)
        }
        Op::Shade {
            shading, to_node, ..
        } => {
            let to_mat = scene.matrices[to_node.index()];
            if to_mat.invert().is_none() {
                return empty();
            }
            let Some(shade) = scene.shadings.get(shading.index()) else {
                return empty();
            };
            let local = if let Some(bbox) = shade.bbox {
                Some(bbox)
            } else if let ShadingKind::LatticeMesh { vertices, .. } = &shade.kind {
                vertices_bbox(vertices)
            } else {
                None
            };
            let m = to_mat.then(ctx.node_to_device);
            let Some(local) = local else {
                let full_rect = Rect::new(0.0, 0.0, width as f64, height as f64);
                return finalize(full_rect, ctx, clip, width, height);
            };
            finalize(local.transform_bbox(&m), ctx, clip, width, height)
        }
        Op::Image { image, to_node, .. } => {
            let to_mat = scene.matrices[to_node.index()];
            if to_mat.invert().is_none() {
                return empty();
            }
            let Some(img) = scene.images.get(image.index()) else {
                return empty();
            };
            if img.width == 0 || img.height == 0 {
                return empty();
            }
            let unit = Rect::new(0.0, 0.0, 1.0, 1.0);
            let m = to_mat.then(ctx.node_to_device);
            finalize(unit.transform_bbox(&m), ctx, clip, width, height)
        }
        Op::Glyphs { run, .. } => {
            let Some(glyph_run) = scene.runs.get(run.index()) else {
                return empty();
            };
            if glyph_run.glyphs.start >= glyph_run.glyphs.end {
                return empty();
            }
            if glyph_run.to_node.invert().is_none() {
                return empty();
            }
            let r = glyph_run.to_node.then(ctx.node_to_device);
            let mut union: Option<Rect> = None;
            for gi in glyph_run.glyphs.start..glyph_run.glyphs.end {
                let Some(item) = scene.glyphs.get(gi as usize) else {
                    continue;
                };
                let Some(bbox) = plan.glyph_bbox.get(item.glyph) else {
                    continue;
                };
                let x = f64::from(item.x);
                let shifted = Rect::new(bbox.x0() + x, bbox.y0(), bbox.x1() + x, bbox.y1());
                let t = shifted.transform_bbox(&r);
                union = Some(match union {
                    Some(current) => current.union(&t),
                    None => t,
                });
            }
            let Some(rect) = union else {
                return empty();
            };
            finalize(rect, ctx, clip, width, height)
        }
        Op::Child { .. } => empty(),
    }
}

fn step_box(plan: &Plan, scene: &Scene, view: &View, index: usize) -> Region {
    let Step::Draw { op, ctx, clip } = plan.steps[index] else {
        return empty();
    };
    let context = &plan.contexts[ctx as usize];
    let _ = op_state(&op);
    let _ = matches!(&scene.paints.first(), Some(Paint::Rgb(_)));
    let clip_rect = match clip_bounds(plan, clip) {
        Ok(r) => r,
        Err(()) => return empty(),
    };
    op_box(
        plan,
        scene,
        &op,
        context,
        clip_rect,
        view.width,
        view.height,
    )
}

/// Calcula en paralelo la caja de píxeles de cada paso.
pub(super) fn compute_boxes(plan: &Plan, scene: &Scene, view: &View) -> Vec<Region> {
    if plan.steps.is_empty() {
        return Vec::new();
    }
    pool::parallel_map(plan.steps.len(), |i| step_box(plan, scene, view, i))
}
