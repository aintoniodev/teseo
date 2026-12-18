//! Hojas del árbol: formas exactas y su consulta puntual acelerada.

use super::super::point_shape::FastFill;
use super::super::types::ShadeEval;
use super::plan::{self, MaskDef, PyState};
use crate::geom::{Matrix, Rect};
use crate::render::exact::geometry::StrokeShape;
use crate::scene::{FillRule, NodeId, Op, PathId, Scene, Segment};
use crate::shading::ShadingKind;
use std::collections::HashMap;
use std::sync::Arc;

struct FillEntry {
    segments: Vec<Segment>,
    fast: Arc<FastFill>,
}

struct StrokeEntry {
    segments: Vec<Segment>,
    style: crate::scene::StrokeStyle,
    shape: Arc<StrokeShape>,
}

#[derive(Default)]
pub(super) struct ShapeCache {
    fills: Vec<FillEntry>,
    strokes: Vec<StrokeEntry>,
    pub(super) tolerance: Option<f64>,
}

pub(crate) enum LeafKindDef {
    Fill {
        fast: Arc<FastFill>,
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

pub(crate) struct LeafOpDef {
    pub(super) kind: LeafKindDef,
    pub(super) state: PyState,
    pub(super) bounds: Option<crate::geom::Rect>,
}

pub(crate) struct LeafModelDef {
    pub(super) content_bounds: Rect,
    pub(super) ops: Vec<LeafOpDef>,
}

impl ShapeCache {
    pub(super) fn fill(&mut self, scene: &Scene, path: PathId) -> Option<Arc<FastFill>> {
        let data = scene.paths.get(path)?;
        let segments: Vec<Segment> = data.segments().collect();
        for entry in &self.fills {
            if entry.segments == segments {
                return Some(entry.fast.clone());
            }
        }
        let fast = match self.tolerance {
            Some(tolerance) => Arc::new(FastFill::build_with_tolerance(&segments, tolerance)),
            None => Arc::new(FastFill::build(&segments)),
        };
        self.fills.push(FillEntry {
            segments,
            fast: fast.clone(),
        });
        Some(fast)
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
        for entry in &self.strokes {
            if entry.segments == segments && entry.style == style_data {
                return Some(entry.shape.clone());
            }
        }
        let shape = Arc::new(StrokeShape::new(segments.iter().copied(), &style_data).ok()?);
        self.strokes.push(StrokeEntry {
            segments,
            style: style_data,
            shape: shape.clone(),
        });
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

fn base_op_bounds(kind: &LeafKindDef) -> Option<Rect> {
    match kind {
        LeafKindDef::Fill { fast, inv, .. } => {
            let bounds = fast.bounds()?;
            Some(bounds.transform_bbox(&inv.invert()?))
        }
        LeafKindDef::Stroke { shape, inv, .. } => {
            let bounds = shape.bounds()?;
            Some(bounds.transform_bbox(&inv.invert()?))
        }
        LeafKindDef::Shade { eval } => {
            let bbox = eval.bbox?;
            let inv = eval.to_shade.invert()?;
            Some(bbox.transform_bbox(&inv))
        }
    }
}

fn op_bounds(kind: &LeafKindDef, state: &PyState) -> Option<Rect> {
    let mut bounds = base_op_bounds(kind);
    for clip in &state.clips {
        let fast = clip.fast.as_ref()?;
        let local = fast.bounds()?;
        let inv = clip.inv.invert()?;
        let node_rect = local.transform_bbox(&inv);
        bounds = Some(match bounds {
            Some(existing) => existing.intersect(&node_rect)?,
            None => node_rect,
        });
    }
    bounds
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
            let fast = cache.fill(scene, path)?;
            let st = plan::compile_state(scene, state, false, Some(cache), masks, map)?;
            let kind = LeafKindDef::Fill {
                fast,
                inv,
                rule,
                color,
            };
            let bounds = op_bounds(&kind, &st);
            Some(LeafOpDef {
                kind,
                state: st,
                bounds,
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
            let st = plan::compile_state(scene, state, true, Some(cache), masks, map)?;
            let shape = cache.stroke(scene, path, style)?;
            let kind = LeafKindDef::Stroke { shape, inv, color };
            let bounds = op_bounds(&kind, &st);
            Some(LeafOpDef {
                kind,
                state: st,
                bounds,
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
            let kind = LeafKindDef::Shade { eval };
            let bounds = op_bounds(&kind, &st);
            Some(LeafOpDef {
                kind,
                state: st,
                bounds,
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
    leaf_scale: f64,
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
        if let Op::Stroke { style, .. } = op {
            let stroke = scene.strokes.get(style.index())?;
            if stroke.width * leaf_scale < 0.01 {
                continue;
            }
        }
        ops.push(compile_leaf_op(scene, op, cache, masks, map)?);
    }
    if ops.is_empty() {
        return None;
    }
    let mut union: Option<Rect> = None;
    for op in &ops {
        let Some(bound) = op.bounds else {
            return Some(LeafModelDef {
                content_bounds: bbox,
                ops,
            });
        };
        union = Some(match union {
            Some(existing) => existing.union(&bound),
            None => bound,
        });
    }
    let _ = union;
    Some(LeafModelDef {
        content_bounds: bbox,
        ops,
    })
}
