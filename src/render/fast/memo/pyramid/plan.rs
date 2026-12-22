//! Reconocimiento y compilación de la cadena uniforme de grupos aislados.

use super::super::point_shape::FastFill;
use super::super::types::{ClipData, ShadeEval, norm};
use super::MAX_LEVELS;
use super::leaf::{self, LeafModelDef, ShapeCache};
use crate::font;
use crate::function::FunctionKind;
use crate::geom::{Matrix, Rect};
use crate::scene::{Blend, Node, NodeId, Op, Paint, Scene, Segment, StateId};
use crate::shading::ShadingKind;
use crate::view::View;
use std::collections::HashMap;
use std::sync::Arc;

/// Máscara de luminosidad reducida a un sombreado radial concéntrico de gris.
pub(crate) struct MaskDef {
    pub bbox: Option<Rect>,
    pub to_domain: Matrix,
    pub cx: f64,
    pub cy: f64,
    pub inv_r1: f64,
    pub n: f64,
    pub alpha: f32,
}

/// Uso de una máscara desde un estado de un nodo.
#[derive(Clone, Copy)]
pub(crate) struct MaskRef {
    pub mask: usize,
    /// Del sistema del nodo al de la máscara.
    pub to_mask_node: Matrix,
}

#[derive(Clone)]
pub(crate) struct PyState {
    pub clips: Vec<ClipData>,
    pub blend: Blend,
    pub alpha: f32,
    pub mask: Option<MaskRef>,
}

#[derive(Clone)]
pub(crate) struct TemplateOp {
    pub inv: Matrix,
    pub placed: Rect,
    pub state: PyState,
}

#[derive(Clone)]
pub(crate) struct BottomOp {
    pub leaf: usize,
    pub inv: Matrix,
    pub placed: Rect,
}

/// Glifo compilado para consultas puntuales.
pub(crate) struct GlyphShape {
    /// Caja del glifo en el sistema de la raíz, para descartar puntos antes de
    /// transformarlos.
    pub(super) placed: Option<Rect>,
    pub(super) inv: Matrix,
    pub(super) bbox: Option<Rect>,
    pub(super) fast: Arc<FastFill>,
}

/// Operación compilada del nodo raíz, fuera del tramo del fractal.
pub(crate) enum RootKind {
    Glyphs {
        shapes: Vec<GlyphShape>,
        bbox: Option<Rect>,
        color: [f32; 3],
    },
    Fill {
        fast: Arc<FastFill>,
        inv: Matrix,
        rule: crate::scene::FillRule,
        color: [f32; 3],
    },
    Stroke {
        shape: Arc<crate::render::exact::geometry::StrokeShape>,
        inv: Matrix,
        color: [f32; 3],
    },
    Shade {
        eval: ShadeEval,
    },
}

pub(crate) struct RootOp {
    pub(super) state: PyState,
    pub(super) kind: RootKind,
}

/// Hojas mínimas para que una cadena compense componerse sobre medias.
pub(crate) const MIN_LEAVES: u64 = 256;

/// Plan completo del estimador puntual.
pub(crate) struct Plan {
    pub top_inv: Matrix,
    pub root_inv: Matrix,
    pub device_to_root: Matrix,
    pub base_bbox: Rect,
    pub template: Vec<TemplateOp>,
    pub bottom: Vec<BottomOp>,
    pub leaves: Vec<LeafModelDef>,
    pub masks: Vec<MaskDef>,
    pub template_count: usize,
    pub root_before: Vec<RootOp>,
    pub root_after: Vec<RootOp>,
}

impl Plan {
    /// Hojas que dibuja la cadena.
    pub(crate) fn leaf_count(&self) -> u64 {
        let levels = u32::try_from(self.template_count).unwrap_or(u32::MAX);
        (self.template.len() as u64)
            .saturating_pow(levels)
            .saturating_mul(self.bottom.len() as u64)
    }

    /// Si la pirámide puede dibujarla. Componer medias es una aproximación que
    /// con mezclas no lineales yerra mucho: solo se admite en cadenas enormes,
    /// o cuando toda la plantilla es `Normal` y sin máscara.
    pub(crate) fn averaging_allowed(&self) -> bool {
        self.leaf_count() >= MIN_LEAVES
            || self
                .template
                .iter()
                .all(|op| op.state.blend == Blend::Normal && op.state.mask.is_none())
    }
}

fn child_of(op: &Op) -> Option<NodeId> {
    match *op {
        Op::Child { node, .. } => Some(node),
        _ => None,
    }
}

fn valid_group(node: &Node) -> Option<Rect> {
    let group = node.group?;
    if !group.isolated || group.knockout || node.ops.is_empty() {
        return None;
    }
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
    Some(bbox)
}

fn same_matrix(a: &Matrix, b: &Matrix) -> bool {
    a.a.to_bits() == b.a.to_bits()
        && a.b.to_bits() == b.b.to_bits()
        && a.c.to_bits() == b.c.to_bits()
        && a.d.to_bits() == b.d.to_bits()
        && a.e.to_bits() == b.e.to_bits()
        && a.f.to_bits() == b.f.to_bits()
}

fn same_rect(a: &Rect, b: &Rect) -> bool {
    a.x0().to_bits() == b.x0().to_bits()
        && a.y0().to_bits() == b.y0().to_bits()
        && a.x1().to_bits() == b.x1().to_bits()
        && a.y1().to_bits() == b.y1().to_bits()
}

/// Recorre la cadena desde el grupo superior hasta el grupo de hojas.
/// Devuelve los nodos de abajo arriba.
fn chain_nodes(scene: &Scene, top: NodeId) -> Option<Vec<usize>> {
    let mut down = Vec::new();
    let mut current = top;
    loop {
        if down.len() >= MAX_LEVELS {
            return None;
        }
        let node = scene.nodes.get(current.index())?;
        valid_group(node)?;
        if !node.ops.iter().all(|op| matches!(op, Op::Child { .. })) {
            return None;
        }
        let first = child_of(&node.ops[0])?;
        let child_is_group = scene.nodes.get(first.index())?.group.is_some();
        let same = node.ops.iter().all(|op| child_of(op) == Some(first));
        if child_is_group {
            if !same {
                return None;
            }
            down.push(current.index());
            current = first;
        } else {
            down.push(current.index());
            break;
        }
    }
    if down.len() < 2 {
        return None;
    }
    down.reverse();
    Some(down)
}

fn same_optional_mask(
    a: &Option<crate::scene::SoftMask>,
    b: &Option<crate::scene::SoftMask>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.node == b.node && a.params == b.params && same_matrix(&a.to_node, &b.to_node)
        }
        _ => false,
    }
}

fn same_parent_op(scene: &Scene, a: &Op, b: &Op) -> bool {
    let (ma, sa) = match *a {
        Op::Child { to_node, state, .. } => match scene.matrices.get(to_node.index()) {
            Some(m) => (m, state),
            None => return false,
        },
        _ => return false,
    };
    let (mb, sb) = match *b {
        Op::Child { to_node, state, .. } => match scene.matrices.get(to_node.index()) {
            Some(m) => (m, state),
            None => return false,
        },
        _ => return false,
    };
    if !same_matrix(ma, mb) {
        return false;
    }
    let (Some(state_a), Some(state_b)) =
        (scene.states.get(sa.index()), scene.states.get(sb.index()))
    else {
        return false;
    };
    state_a.clip.is_none()
        && state_b.clip.is_none()
        && state_a.blend == state_b.blend
        && state_a.fill_alpha.to_bits() == state_b.fill_alpha.to_bits()
        && same_optional_mask(&state_a.soft_mask, &state_b.soft_mask)
}

fn same_parent_levels(scene: &Scene, chain: &[usize], base: Rect) -> bool {
    let first = chain[1];
    let ops_first = &scene.nodes[first].ops;
    for &parent in &chain[1..] {
        let node = &scene.nodes[parent];
        match node.bbox {
            Some(bbox) if same_rect(&bbox, &base) => {}
            _ => return false,
        }
        if node.ops.len() != ops_first.len() {
            return false;
        }
        for (a, b) in ops_first.iter().zip(&node.ops) {
            if !same_parent_op(scene, a, b) {
                return false;
            }
        }
    }
    true
}

fn radial_gray_function(
    scene: &Scene,
    shade_id: crate::scene::ShadingId,
) -> Option<(f64, f64, f64, f64)> {
    let shade = scene.shadings.get(shade_id.index())?;
    let ShadingKind::Radial {
        coords,
        domain,
        function,
        extend,
    } = &shade.kind
    else {
        return None;
    };
    if coords[0] != coords[3] || coords[1] != coords[4] || coords[2] != 0.0 {
        return None;
    }
    if domain[0] != 0.0 || domain[1] != 1.0 || !extend[1] || coords[5] <= 0.0 {
        return None;
    }
    let FunctionKind::GrayToRgb { inner } = &function.kind else {
        return None;
    };
    let FunctionKind::Type2 {
        domain: d,
        c0,
        c1,
        n,
        range,
    } = &inner.kind
    else {
        return None;
    };
    if d[0] != 0.0 || d[1] != 1.0 || c0.len() != 1 || c1.len() != 1 {
        return None;
    }
    if c0[0] != 1.0 || c1[0] != 0.0 || *n <= 0.0 || range.is_some() {
        return None;
    }
    Some((coords[0], coords[1], *n, coords[5]))
}

/// Compila una máscara simple de tipo radial; devuelve su índice.
pub(super) fn mask_index(
    scene: &Scene,
    node_id: NodeId,
    masks: &mut Vec<MaskDef>,
    map: &mut HashMap<usize, usize>,
) -> Option<usize> {
    if let Some(&idx) = map.get(&node_id.index()) {
        return Some(idx);
    }
    let node = scene.nodes.get(node_id.index())?;
    if node.ops.len() != 1 {
        return None;
    }
    let Op::Shade {
        shading,
        to_node,
        state,
    } = node.ops[0]
    else {
        return None;
    };
    let st = scene.states.get(state.index())?;
    if st.clip.is_some()
        || st.soft_mask.is_some()
        || st.blend != Blend::Normal
        || st.fill_alpha <= 0.0
    {
        return None;
    }
    let to_mat = *scene.matrices.get(to_node.index())?;
    let to_domain = to_mat.invert()?;
    let (cx, cy, n, r1) = radial_gray_function(scene, shading)?;
    let idx = masks.len();
    masks.push(MaskDef {
        bbox: node.bbox,
        to_domain,
        cx,
        cy,
        inv_r1: 1.0 / r1,
        n,
        alpha: st.fill_alpha.clamp(0.0, 1.0),
    });
    map.insert(node_id.index(), idx);
    Some(idx)
}

/// Compila un estado de nodo para el operador o la hoja.
pub(super) fn compile_state(
    scene: &Scene,
    state_id: StateId,
    stroke: bool,
    clip_shapes: Option<&mut ShapeCache>,
    masks: &mut Vec<MaskDef>,
    map: &mut HashMap<usize, usize>,
) -> Option<PyState> {
    let st = scene.states.get(state_id.index())?;
    let mut clips = Vec::new();
    if let Some(cache) = clip_shapes {
        let mut current = st.clip;
        let mut steps = 0usize;
        while let Some(clip_id) = current {
            let clip = scene.clips.get(clip_id.index())?;
            let fast = cache.fill(scene, clip.path, &clip.to_node)?;
            let inv = clip.to_node.invert()?;
            clips.push(ClipData {
                shape: None,
                fast: Some(fast),
                rule: clip.rule,
                inv,
            });
            current = clip.parent;
            steps += 1;
            if steps > scene.clips.len() {
                return None;
            }
        }
    } else if st.clip.is_some() {
        return None;
    }
    let mask = if let Some(m) = &st.soft_mask {
        if m.params.is_some() {
            return None;
        }
        let idx = mask_index(scene, m.node, masks, map)?;
        Some(MaskRef {
            mask: idx,
            to_mask_node: m.to_node.invert()?,
        })
    } else {
        None
    };
    Some(PyState {
        clips,
        blend: st.blend,
        alpha: if stroke {
            st.stroke_alpha
        } else {
            st.fill_alpha
        },
        mask,
    })
}

fn compile_template(
    scene: &Scene,
    parent: usize,
    child_bbox: Rect,
    masks: &mut Vec<MaskDef>,
    map: &mut HashMap<usize, usize>,
) -> Option<Vec<TemplateOp>> {
    let ops = &scene.nodes.get(parent)?.ops;
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        let Op::Child { to_node, state, .. } = *op else {
            return None;
        };
        let matrix = *scene.matrices.get(to_node.index())?;
        let inv = matrix.invert()?;
        let compiled = compile_state(scene, state, false, None, masks, map)?;
        out.push(TemplateOp {
            inv,
            placed: child_bbox.transform_bbox(&matrix),
            state: compiled,
        });
    }
    if out.is_empty() {
        return None;
    }
    Some(out)
}

fn compile_bottom(
    scene: &Scene,
    base: usize,
    cache: &mut ShapeCache,
    masks: &mut Vec<MaskDef>,
    mask_map: &mut HashMap<usize, usize>,
) -> Option<(Vec<BottomOp>, Vec<LeafModelDef>)> {
    let ops = &scene.nodes.get(base)?.ops;
    let mut leaf_ids: Vec<usize> = Vec::new();
    let mut leaves: Vec<LeafModelDef> = Vec::new();
    let mut bottom = Vec::with_capacity(ops.len());
    for op in ops {
        let Op::Child {
            node,
            to_node,
            state,
        } = *op
        else {
            return None;
        };
        let st = scene.states.get(state.index())?;
        if st.blend != Blend::Normal
            || st.fill_alpha != 1.0
            || st.stroke_alpha != 1.0
            || st.clip.is_some()
            || st.soft_mask.is_some()
        {
            return None;
        }
        let leaf_node = scene.nodes.get(node.index())?;
        if leaf_node.group.is_some() {
            return None;
        }
        leaf_node.bbox?;
        let matrix = *scene.matrices.get(to_node.index())?;
        let inv = matrix.invert()?;
        let leaf_idx = if let Some(pos) = leaf_ids.iter().position(|&id| id == node.index()) {
            pos
        } else {
            let model = leaf::compile_leaf(scene, node, cache, masks, mask_map)?;
            leaf_ids.push(node.index());
            leaves.push(model);
            leaves.len() - 1
        };
        let leaf_bounds = leaves[leaf_idx].content_bounds;
        bottom.push(BottomOp {
            leaf: leaf_idx,
            inv,
            placed: leaf_bounds.transform_bbox(&matrix),
        });
    }
    if bottom.is_empty() {
        return None;
    }
    Some((bottom, leaves))
}

fn make_root_shade_eval(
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

fn compile_root_ops(
    scene: &Scene,
    ops: &[Op],
    cache: &mut ShapeCache,
    masks: &mut Vec<MaskDef>,
    mask_map: &mut HashMap<usize, usize>,
) -> Option<Vec<RootOp>> {
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        match *op {
            Op::Glyphs { run, state } => {
                let st = compile_state(scene, state, false, Some(cache), masks, mask_map)?;
                let run_ref = scene.runs.get(run.index())?;
                let Paint::Rgb(color) = scene.paints.get(run_ref.paint.index())? else {
                    return None;
                };
                let color = *color;
                let mut shapes = Vec::new();
                let mut union: Option<Rect> = None;
                let start = run_ref.glyphs.start as usize;
                let end = run_ref.glyphs.end as usize;
                for item in &scene.glyphs[start..end] {
                    let item = *item;
                    let matrix = Matrix::translate(f64::from(item.x), 0.0).then(run_ref.to_node);
                    let inv = matrix.invert()?;
                    let path = font::outline(item.glyph).ok()?;
                    let bbox = path.bbox();
                    let segments: Vec<Segment> = path.segments().collect();
                    let fast = Arc::new(cache.build_fill(&segments, &matrix));
                    let placed = bbox.map(|b| b.transform_bbox(&matrix));
                    if let Some(page_bbox) = placed {
                        union = Some(match union {
                            Some(existing) => existing.union(&page_bbox),
                            None => page_bbox,
                        });
                    }
                    shapes.push(GlyphShape {
                        placed,
                        inv,
                        bbox,
                        fast,
                    });
                }
                out.push(RootOp {
                    state: st,
                    kind: RootKind::Glyphs {
                        shapes,
                        bbox: union,
                        color,
                    },
                });
            }
            Op::Fill {
                path,
                to_node,
                rule,
                paint,
                state,
            } => {
                let Paint::Rgb(color) = scene.paints.get(paint.index())? else {
                    return None;
                };
                let matrix = *scene.matrices.get(to_node.index())?;
                let inv = matrix.invert()?;
                let fast = cache.fill(scene, path, &matrix)?;
                let st = compile_state(scene, state, false, Some(cache), masks, mask_map)?;
                out.push(RootOp {
                    state: st,
                    kind: RootKind::Fill {
                        fast,
                        inv,
                        rule,
                        color: *color,
                    },
                });
            }
            Op::Stroke {
                path,
                to_node,
                style,
                paint,
                state,
            } => {
                let Paint::Rgb(color) = scene.paints.get(paint.index())? else {
                    return None;
                };
                let matrix = *scene.matrices.get(to_node.index())?;
                let inv = matrix.invert()?;
                let shape = cache.stroke(scene, path, style, &matrix)?;
                let st = compile_state(scene, state, true, Some(cache), masks, mask_map)?;
                out.push(RootOp {
                    state: st,
                    kind: RootKind::Stroke {
                        shape,
                        inv,
                        color: *color,
                    },
                });
            }
            Op::Shade {
                shading,
                to_node,
                state,
            } => {
                let matrix = *scene.matrices.get(to_node.index())?;
                let eval = make_root_shade_eval(scene, shading, matrix)?;
                let st = compile_state(scene, state, false, Some(cache), masks, mask_map)?;
                out.push(RootOp {
                    state: st,
                    kind: RootKind::Shade { eval },
                });
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Cota superior de los píxeles del dispositivo por unidad de una hoja: la
/// escala mayor de cada colocación, compuesta por todos los niveles.
fn leaf_device_scale(scene: &Scene, chain: &[usize], top_to_device: &Matrix) -> Option<f64> {
    let largest = |node: usize| -> Option<f64> {
        let mut scale = 0.0f64;
        for op in &scene.nodes.get(node)?.ops {
            if let Op::Child { to_node, .. } = *op {
                scale = scale.max(norm(scene.matrices.get(to_node.index())?));
            }
        }
        Some(scale)
    };
    let template = largest(*chain.get(1)?)?;
    let bottom = largest(chain[0])?;
    let levels = i32::try_from(chain.len() - 1).ok()?;
    Some(norm(top_to_device) * template.powi(levels) * bottom)
}

/// Reconoce y compila la pirámide; `None` si la escena no tiene esta forma.
pub(crate) fn compile(
    scene: &Scene,
    view: &View,
    layout: &super::super::analysis::Layout,
) -> Option<Plan> {
    let [span] = layout.span.as_slice() else {
        return None;
    };
    compile_parts(scene, view, span, &layout.before, &layout.after)
}

/// Pirámide de la Form `span` con las operaciones de la raíz que la rodean.
pub(crate) fn compile_parts(
    scene: &Scene,
    view: &View,
    span: &Op,
    before: &[Op],
    after: &[Op],
) -> Option<Plan> {
    let Op::Child {
        node: top,
        to_node,
        state: top_state,
    } = *span
    else {
        return None;
    };
    let st = scene.states.get(top_state.index())?;
    if st.blend != Blend::Normal
        || st.fill_alpha != 1.0
        || st.clip.is_some()
        || st.soft_mask.is_some()
    {
        return None;
    }
    let root_matrix = *scene.matrices.get(to_node.index())?;
    let chain = chain_nodes(scene, top)?;
    let base_idx = chain[0];
    let base_bbox = valid_group(scene.nodes.get(base_idx)?)?;
    if !same_parent_levels(scene, &chain, base_bbox) {
        return None;
    }
    let mut masks = Vec::new();
    let mut mask_map = HashMap::new();
    let template = compile_template(scene, chain[1], base_bbox, &mut masks, &mut mask_map)?;
    let top_to_device = root_matrix.then(view.page_to_pixel);
    let mut cache =
        ShapeCache::with_device_scale(leaf_device_scale(scene, &chain, &top_to_device)?);
    let (bottom, leaves) = compile_bottom(scene, base_idx, &mut cache, &mut masks, &mut mask_map)?;
    cache.set_device_scale(norm(&view.page_to_pixel));
    let root_before = compile_root_ops(scene, before, &mut cache, &mut masks, &mut mask_map)?;
    let root_after = compile_root_ops(scene, after, &mut cache, &mut masks, &mut mask_map)?;
    let top_inv = top_to_device.invert()?;
    let root_inv = root_matrix.invert()?;
    let device_to_root = view.page_to_pixel.invert()?;
    let template_count = chain.len() - 1;
    Some(Plan {
        top_inv,
        root_inv,
        device_to_root,
        base_bbox,
        template,
        bottom,
        leaves,
        masks,
        template_count,
        root_before,
        root_after,
    })
}
