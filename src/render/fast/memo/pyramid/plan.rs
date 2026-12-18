//! Reconocimiento y compilación de la cadena uniforme de grupos aislados.

use super::super::types::ClipData;
use super::leaf::{self, LeafModelDef, ShapeCache};
use super::{LEAF_RESOLUTION, MAX_LEVELS, OVERSCALE};
use crate::function::FunctionKind;
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{Blend, Node, NodeId, Op, Scene, StateId};
use crate::shading::ShadingKind;
use crate::view::View;
use std::collections::HashMap;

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

impl MaskDef {
    /// Valor de la máscara en un punto del sistema del nodo donde se fija.
    #[inline]
    pub(super) fn eval(&self, p: Point) -> f32 {
        let q = self.to_domain.apply(p);
        let dx = q.x - self.cx;
        let dy = q.y - self.cy;
        let t = ((dx * dx + dy * dy).sqrt() * self.inv_r1).clamp(0.0, 1.0);
        let power = if self.n == 1.5 {
            t * t.sqrt()
        } else {
            t.powf(self.n)
        };
        let value = (1.0 - power).clamp(0.0, 1.0) * f64::from(self.alpha);
        value.clamp(0.0, 1.0) as f32
    }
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

#[derive(Clone, Copy)]
pub(crate) struct LevelSpec {
    pub bbox: Rect,
    pub width: u32,
    pub height: u32,
}

/// Plan completo de la pirámide.
pub(crate) struct Plan {
    pub top_to_device: Matrix,
    pub top_inv: Matrix,
    pub top_bbox: Rect,
    pub template: Vec<TemplateOp>,
    pub bottom: Vec<BottomOp>,
    pub leaves: Vec<LeafModelDef>,
    pub masks: Vec<MaskDef>,
    pub levels: Vec<LevelSpec>,
    pub leaf_q: usize,
    pub axis_aligned_top: bool,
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
        (Some(a), Some(b)) => a.node == b.node && same_matrix(&a.to_node, &b.to_node),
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
            let shape = cache.fill(scene, clip.path)?;
            let inv = clip.to_node.invert()?;
            clips.push(ClipData {
                shape,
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
        let leaf_bbox = leaf_node.bbox?;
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
        bottom.push(BottomOp {
            leaf: leaf_idx,
            inv,
            placed: leaf_bbox.transform_bbox(&matrix),
        });
    }
    if bottom.is_empty() {
        return None;
    }
    Some((bottom, leaves))
}

fn build_levels(
    base: Rect,
    top_scale: f64,
    template: &[TemplateOp],
    bottom: &[BottomOp],
    leaves: &[LeafModelDef],
    level_count: usize,
) -> Option<(Vec<LevelSpec>, usize)> {
    let mut max_child = 0.0f64;
    for op in template {
        max_child = max_child.max(super::super::types::norm(&op.inv.invert()?));
    }
    if !max_child.is_finite() || max_child <= 0.0 || !top_scale.is_finite() || top_scale <= 0.0 {
        return None;
    }
    let mut scales = vec![0.0f64; level_count];
    let mut p = top_scale;
    for slot in scales.iter_mut().rev() {
        p *= max_child;
        *slot = p;
    }
    let mut levels = Vec::with_capacity(level_count);
    for &scale in &scales {
        let w = (base.width() * scale * OVERSCALE).ceil().max(1.0);
        let h = (base.height() * scale * OVERSCALE).ceil().max(1.0);
        if !w.is_finite() || !h.is_finite() || w > 16384.0 || h > 16384.0 {
            return None;
        }
        if w * h > 32_000_000.0 {
            return None;
        }
        levels.push(LevelSpec {
            bbox: base,
            width: w as u32,
            height: h as u32,
        });
    }
    let first = levels.first()?;
    let texel_parent =
        (base.width() / f64::from(first.width)).max(base.height() / f64::from(first.height));
    let mut need = 2.0f64;
    for op in bottom {
        let leaf = leaves.get(op.leaf)?;
        // `inv` lleva del padre a la hoja; su norma es la ampliación inversa.
        let to_leaf = super::super::types::norm(&op.inv);
        let res = LEAF_RESOLUTION as f64;
        let cell_x = leaf.bbox.width() / res;
        let cell_y = leaf.bbox.height() / res;
        let cell = cell_x.min(cell_y);
        need = need.max(texel_parent * to_leaf / cell * 1.25);
    }
    let q = (need.ceil() as usize).clamp(2, 256);
    Some((levels, q))
}

/// Reconoce y compila la pirámide; `None` si la escena no tiene esta forma.
pub(crate) fn compile(
    scene: &Scene,
    view: &View,
    layout: &super::super::analysis::Layout,
) -> Option<Plan> {
    if layout.span.len() != 1 {
        return None;
    }
    let Op::Child {
        node: top,
        to_node,
        state: top_state,
    } = layout.span[0]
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
    let mut cache = ShapeCache::default();
    let (bottom, leaves) = compile_bottom(scene, base_idx, &mut cache, &mut masks, &mut mask_map)?;
    let top_to_device = root_matrix.then(view.page_to_pixel);
    let top_inv = top_to_device.invert()?;
    let top_bbox = scene.nodes.get(chain[chain.len() - 1])?.bbox?;
    let top_scale = super::super::types::norm(&top_to_device);
    let level_count = chain.len() - 1;
    let (levels, leaf_q) = build_levels(
        base_bbox,
        top_scale,
        &template,
        &bottom,
        &leaves,
        level_count,
    )?;
    let axis_aligned_top = top_to_device.b.abs() < 1e-12 && top_to_device.c.abs() < 1e-12;
    Some(Plan {
        top_to_device,
        top_inv,
        top_bbox,
        template,
        bottom,
        leaves,
        masks,
        levels,
        leaf_q,
        axis_aligned_top,
    })
}
