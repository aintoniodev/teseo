//! Hojas del árbol: formas exactas y su consulta puntual acelerada.

use super::super::point_shape::{Cells, DEFAULT_CELLS, FastFill, path_bbox};
use super::super::types::ShadeEval;
use super::super::types::norm;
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

/// Error de aplanado admitido, en píxeles del dispositivo, en formas que se ven
/// pequeñas en la página.
const FLATTEN_PX: f64 = 0.02;
/// Cota del error de aplanado relativa a la diagonal de la forma. Aunque la
/// forma se vea diminuta, un aplanado más grueso acorta los trazos finos y
/// cambia su cobertura media, que es lo que queda tras integrar por área. Con
/// 3e-4 el sesgo del fractal no crece y se compila un tercio más deprisa que
/// con 1e-4; con 1e-3 el azul ya sube 0,08.
const COARSE_FRACTION: f64 = 3e-4;
/// Lado proyectado (en píxeles) por debajo del cual la forma se consulta pocas
/// veces y basta una rejilla de aristas pequeña.
const SMALL_SHAPE_PX: f64 = 64.0;

/// Tolerancia de aplanado (unidades del trazado) para una forma que se ve a
/// `scale` píxeles por unidad; nunca más fina que `fine`, la del camino exacto.
fn coarse_tolerance(segments: &[Segment], scale: f64, fine_fraction: f64) -> f64 {
    let diagonal = path_bbox(segments).map_or(0.0, |r| r.width().hypot(r.height()));
    let coarse = (FLATTEN_PX / scale).min(COARSE_FRACTION * diagonal);
    coarse.max(fine_fraction * diagonal)
}

/// Rejilla de aristas de las formas pequeñas.
const SMALL_CELLS: Cells = Cells { min: 64, max: 256 };

#[derive(Default)]
pub(super) struct ShapeCache {
    fills: Vec<FillEntry>,
    strokes: Vec<StrokeEntry>,
    /// Píxeles del dispositivo por unidad del nodo que se compila (cota
    /// superior); cero si no se conoce y hay que aplanar con la precisión plena.
    device_scale: f64,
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
    /// Caché para formas que se ven a `device_scale` píxeles por unidad del nodo.
    pub(super) fn with_device_scale(device_scale: f64) -> Self {
        Self {
            device_scale: if device_scale.is_finite() {
                device_scale
            } else {
                0.0
            },
            ..Self::default()
        }
    }

    pub(super) fn set_device_scale(&mut self, device_scale: f64) {
        self.device_scale = if device_scale.is_finite() {
            device_scale
        } else {
            0.0
        };
    }

    /// Forma de relleno de `path`, dibujado con `to_node` dentro del nodo.
    pub(super) fn fill(
        &mut self,
        scene: &Scene,
        path: PathId,
        to_node: &Matrix,
    ) -> Option<Arc<FastFill>> {
        let data = scene.paths.get(path)?;
        let segments: Vec<Segment> = data.segments().collect();
        for entry in &self.fills {
            if entry.segments == segments {
                return Some(entry.fast.clone());
            }
        }
        let fast = Arc::new(self.build_fill(&segments, to_node));
        self.fills.push(FillEntry {
            segments,
            fast: fast.clone(),
        });
        Some(fast)
    }

    /// Forma de relleno aplanada según su tamaño en el dispositivo, sin caché.
    pub(super) fn build_fill(&self, segments: &[Segment], to_node: &Matrix) -> FastFill {
        let scale = self.device_scale * norm(to_node);
        if scale <= 0.0 {
            return FastFill::build(segments);
        }
        let side = path_bbox(segments).map_or(0.0, |r| r.width().max(r.height()) * scale);
        let cells = if side < SMALL_SHAPE_PX {
            SMALL_CELLS
        } else {
            DEFAULT_CELLS
        };
        FastFill::build_with(segments, coarse_tolerance(segments, scale, 0.0), cells)
    }

    /// Forma del trazo de `path`, dibujado con `to_node` dentro del nodo.
    pub(super) fn stroke(
        &mut self,
        scene: &Scene,
        path: PathId,
        style: crate::scene::StrokeId,
        to_node: &Matrix,
    ) -> Option<Arc<StrokeShape>> {
        let data = scene.paths.get(path)?;
        let style_data = scene.strokes.get(style.index())?.clone();
        let segments: Vec<Segment> = data.segments().collect();
        for entry in &self.strokes {
            if entry.segments == segments && entry.style == style_data {
                return Some(entry.shape.clone());
            }
        }
        let scale = self.device_scale * norm(to_node);
        let shape = if scale > 0.0 {
            // El trazo exacto aplana con 0,04 veces la tolerancia del relleno
            // (`2e-6` de la diagonal).
            let tolerance = coarse_tolerance(&segments, scale, 0.04 * 2e-6);
            StrokeShape::new_with_tolerance(segments.iter().copied(), &style_data, tolerance)
        } else {
            StrokeShape::new(segments.iter().copied(), &style_data)
        };
        let shape = Arc::new(shape.ok()?);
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
        ShadingKind::Axial { .. } | ShadingKind::Radial { .. } => inv_to_shade,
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
            let fast = cache.fill(scene, path, &matrix)?;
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
            let shape = cache.stroke(scene, path, style, &matrix)?;
            let st = plan::compile_state(scene, state, true, Some(cache), masks, map)?;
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
    let content_bounds = union
        .and_then(|bounds| bounds.intersect(&bbox))
        .unwrap_or(bbox);
    Some(LeafModelDef {
        content_bounds,
        ops,
    })
}
