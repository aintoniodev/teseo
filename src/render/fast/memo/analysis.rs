//! Análisis estructural: qué nodos son grupos aislados repetidos y cómo se colocan.

use super::types::{TextureSpec, norm};
use crate::geom::Matrix;
use crate::scene::{Blend, NodeId, Op, Paint, Scene, ShadingId, StateId};
use crate::view::View;
use std::collections::VecDeque;

/// Densidad de textura: muestras por píxel a lo largo de cada eje.
pub(super) const TEXEL_DENSITY: f64 = 16.0;
/// Extensión máxima en píxeles de página de un nodo con textura.
pub(super) const TEXTURE_MAX_EXTENT: f64 = 80.0;
/// Tope de texels por textura para no pasar de memoria.
pub(super) const MAX_TEXELS: u64 = 8_000_000;
/// Lado mínimo de textura para no perder el detalle interno de nodos minúsculos.
const MIN_TEXTURE_SIDE: f64 = 64.0;

pub(super) struct Layout {
    pub(super) before: Vec<Op>,
    pub(super) after: Vec<Op>,
    pub(super) span: Vec<Op>,
    pub(super) node_ids: Vec<NodeId>,
    pub(super) node_index: Vec<usize>,
    pub(super) textures: Vec<Option<TextureSpec>>,
}

#[derive(Default)]
struct Support {
    leaf: Vec<bool>,
    group: Vec<bool>,
    mask: Vec<bool>,
}

fn op_state(op: &Op) -> StateId {
    match *op {
        Op::Fill { state, .. }
        | Op::Stroke { state, .. }
        | Op::Shade { state, .. }
        | Op::Image { state, .. }
        | Op::Glyphs { state, .. }
        | Op::Child { state, .. } => state,
    }
}

/// Orden con hijos y máscaras antes que sus padres; `None` si algo falla.
fn topo_order(scene: &Scene) -> Option<Vec<usize>> {
    let n = scene.nodes.len();
    let mut waiting = vec![0usize; n];
    let mut parents: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (ni, node) in scene.nodes.iter().enumerate() {
        for op in &node.ops {
            let mut add = |child: usize| {
                waiting[ni] += 1;
                parents[child].push(ni);
            };
            if let Op::Child { node: child, .. } = *op {
                if child.index() >= n {
                    return None;
                }
                add(child.index());
            }
            let state = op_state(op);
            if let Some(st) = scene.states.get(state.index())
                && let Some(mask) = &st.soft_mask
            {
                if mask.node.index() >= n {
                    return None;
                }
                add(mask.node.index());
            }
        }
    }
    let mut queue: VecDeque<usize> = (0..n).filter(|&i| waiting[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(u) = queue.pop_front() {
        order.push(u);
        for &p in &parents[u] {
            waiting[p] -= 1;
            if waiting[p] == 0 {
                queue.push_back(p);
            }
        }
    }
    if order.len() == n { Some(order) } else { None }
}

fn clip_chain_valid(scene: &Scene, clip_id: Option<crate::scene::ClipId>) -> bool {
    let mut current = clip_id;
    let mut steps = 0usize;
    while let Some(id) = current {
        let Some(clip) = scene.clips.get(id.index()) else {
            return false;
        };
        if clip.to_node.invert().is_none()
            || scene.paths.get(clip.path).is_none()
            || steps > scene.clips.len()
        {
            return false;
        }
        current = clip.parent;
        steps += 1;
    }
    true
}

fn state_supported(scene: &Scene, id: StateId, mask: &[bool]) -> bool {
    let Some(st) = scene.states.get(id.index()) else {
        return false;
    };
    if !clip_chain_valid(scene, st.clip) {
        return false;
    }
    if let Some(m) = &st.soft_mask
        && (m.params.is_some()
            || m.to_node.invert().is_none()
            || !mask.get(m.node.index()).copied().unwrap_or(false))
    {
        return false;
    }
    true
}

fn simple_child_state(scene: &Scene, id: StateId) -> bool {
    let Some(st) = scene.states.get(id.index()) else {
        return false;
    };
    st.blend == Blend::Normal
        && st.fill_alpha == 1.0
        && st.stroke_alpha == 1.0
        && st.soft_mask.is_none()
        && clip_chain_valid(scene, st.clip)
}

fn paint_rgb(scene: &Scene, paint: crate::scene::PaintId) -> bool {
    matches!(scene.paints.get(paint.index()), Some(Paint::Rgb(_)))
}

fn direct_op_supported(scene: &Scene, op: &Op, mask: &[bool]) -> bool {
    match op {
        Op::Fill {
            path,
            to_node,
            paint,
            state,
            ..
        } => {
            scene.paths.get(*path).is_some()
                && scene.matrices.get(to_node.index()).is_some_and(invertible)
                && paint_rgb(scene, *paint)
                && state_supported(scene, *state, mask)
        }
        Op::Stroke {
            path,
            to_node,
            style,
            paint,
            state,
            ..
        } => {
            scene.paths.get(*path).is_some()
                && scene.matrices.get(to_node.index()).is_some_and(invertible)
                && scene.strokes.get(style.index()).is_some()
                && paint_rgb(scene, *paint)
                && state_supported(scene, *state, mask)
        }
        Op::Shade {
            shading,
            to_node,
            state,
        } => shade_supported(scene, *shading, *to_node) && state_supported(scene, *state, mask),
        _ => false,
    }
}

fn shade_supported(scene: &Scene, shading: ShadingId, to_node: crate::scene::MatrixId) -> bool {
    let Some(mat) = scene.matrices.get(to_node.index()) else {
        return false;
    };
    if mat.invert().is_none() {
        return false;
    }
    let Some(sh) = scene.shadings.get(shading.index()) else {
        return false;
    };
    match &sh.kind {
        crate::shading::ShadingKind::FunctionBased { matrix, .. } => matrix.invert().is_some(),
        crate::shading::ShadingKind::Axial { .. } | crate::shading::ShadingKind::Radial { .. } => {
            true
        }
        crate::shading::ShadingKind::LatticeMesh { .. } => false,
    }
}

fn invertible(m: &Matrix) -> bool {
    m.invert().is_some()
}

fn child_op_supported(scene: &Scene, op: &Op, allow_group_child: bool, support: &Support) -> bool {
    let Op::Child {
        node,
        to_node,
        state,
    } = op
    else {
        return false;
    };
    let Some(child) = scene.nodes.get(node.index()) else {
        return false;
    };
    let Some(mat) = scene.matrices.get(to_node.index()) else {
        return false;
    };
    if mat.invert().is_none() {
        return false;
    }
    if child.group.is_some() {
        allow_group_child
            && support.group.get(node.index()).copied().unwrap_or(false)
            && state_supported(scene, *state, &support.mask)
    } else {
        simple_child_state(scene, *state)
            && support.leaf.get(node.index()).copied().unwrap_or(false)
    }
}

fn op_supported_leaf(scene: &Scene, op: &Op, support: &Support) -> bool {
    if matches!(op, Op::Child { .. }) {
        child_op_supported(scene, op, false, support)
    } else {
        direct_op_supported(scene, op, &support.mask)
    }
}

fn op_supported_group(scene: &Scene, op: &Op, support: &Support) -> bool {
    if matches!(op, Op::Child { .. }) {
        child_op_supported(scene, op, true, support)
    } else {
        direct_op_supported(scene, op, &support.mask)
    }
}

fn compute_support(scene: &Scene, order: &[usize]) -> Support {
    let n = scene.nodes.len();
    let mut support = Support {
        leaf: vec![false; n],
        group: vec![false; n],
        mask: vec![false; n],
    };
    for &ni in order {
        let node = &scene.nodes[ni];
        let leaf_ok = node
            .ops
            .iter()
            .all(|op| op_supported_leaf(scene, op, &support));
        let mask_ok = !node.group.is_some_and(|g| g.knockout) && leaf_ok;
        let group_ok = node.group.is_some_and(|g| g.isolated && !g.knockout)
            && node.bbox.is_some_and(|r| {
                r.x0().is_finite()
                    && r.y0().is_finite()
                    && r.x1().is_finite()
                    && r.y1().is_finite()
                    && r.width() > 0.0
                    && r.height() > 0.0
            })
            && !node.ops.is_empty()
            && node
                .ops
                .iter()
                .all(|op| op_supported_group(scene, op, &support));
        support.leaf[ni] = leaf_ok;
        support.mask[ni] = mask_ok;
        support.group[ni] = group_ok;
    }
    support
}

fn split_root(scene: &Scene, support: &Support) -> Option<(Vec<Op>, Vec<Op>, Vec<Op>)> {
    let root = scene.nodes.get(scene.root.index())?;
    let mut candidates = Vec::new();
    for (i, op) in root.ops.iter().enumerate() {
        if let Op::Child { node, .. } = op
            && scene.nodes[node.index()].group.is_some()
            && support.group[node.index()]
            && op_supported_group(scene, op, support)
        {
            candidates.push(i);
        }
    }
    let first = *candidates.first()?;
    let last = *candidates.last()?;
    for op in &root.ops[first..=last] {
        if !op_supported_group(scene, op, support) {
            return None;
        }
    }
    Some((
        root.ops[..first].to_vec(),
        root.ops[first..=last].to_vec(),
        root.ops[last + 1..].to_vec(),
    ))
}

fn compute_eff(scene: &Scene, order: &[usize], support: &Support, span: &[Op]) -> Vec<u64> {
    let mut eff = vec![0u64; scene.nodes.len()];
    for op in span {
        if let Op::Child { node, .. } = op {
            eff[node.index()] = eff[node.index()].saturating_add(1);
        }
    }
    for &u in order.iter().rev() {
        let w = eff[u];
        if w == 0 {
            continue;
        }
        for op in &scene.nodes[u].ops {
            if let Op::Child { node, .. } = op
                && scene.nodes[node.index()].group.is_some()
                && support.group[node.index()]
            {
                eff[node.index()] = eff[node.index()].saturating_add(w);
            }
        }
    }
    eff
}

fn reachable_nodes(
    scene: &Scene,
    order: &[usize],
    support: &Support,
    eff: &[u64],
) -> (Vec<NodeId>, Vec<usize>) {
    let mut ids = Vec::new();
    let mut index = vec![usize::MAX; scene.nodes.len()];
    for &ni in order {
        if eff[ni] > 0 && support.group[ni] {
            index[ni] = ids.len();
            ids.push(NodeId(ni as u32));
        }
    }
    (ids, index)
}

fn compute_scales(
    scene: &Scene,
    view: &View,
    node_ids: &[NodeId],
    map: &[usize],
    support: &Support,
    span: &[Op],
) -> Vec<f64> {
    let mut scales = vec![0.0f64; node_ids.len()];
    let root_scale = norm(&view.page_to_pixel);
    for op in span {
        if let Op::Child { node, to_node, .. } = op
            && support.group[node.index()]
        {
            let idx = map[node.index()];
            if idx != usize::MAX {
                let m = scene.matrices[to_node.index()];
                scales[idx] = scales[idx].max(root_scale * norm(&m));
            }
        }
    }
    for idx in (0..node_ids.len()).rev() {
        let s = scales[idx];
        if s <= 0.0 || !s.is_finite() {
            continue;
        }
        for op in &scene.nodes[node_ids[idx].index()].ops {
            if let Op::Child { node, to_node, .. } = op
                && support.group[node.index()]
            {
                let cidx = map[node.index()];
                if cidx != usize::MAX {
                    let m = scene.matrices[to_node.index()];
                    scales[cidx] = scales[cidx].max(s * norm(&m));
                }
            }
        }
    }
    scales
}

fn texture_for(scene: &Scene, id: NodeId, eff: u64, scale: f64) -> Option<TextureSpec> {
    if eff < 2 || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let bbox = scene.nodes[id.index()].bbox?;
    let extent = bbox.width().max(bbox.height()) * scale;
    if !extent.is_finite() || extent > TEXTURE_MAX_EXTENT {
        return None;
    }
    let density = TEXEL_DENSITY;
    let min_side = MIN_TEXTURE_SIDE;
    let w = (bbox.width() * density * scale).ceil().max(min_side);
    let h = (bbox.height() * density * scale).ceil().max(min_side);
    if !w.is_finite() || !h.is_finite() || w * h > MAX_TEXELS as f64 || w > u32::MAX as f64 {
        return None;
    }
    Some(TextureSpec {
        width: w as u32,
        height: h as u32,
    })
}

fn has_leaf_ops(scene: &Scene, id: NodeId) -> bool {
    scene.nodes[id.index()].ops.iter().any(|op| match op {
        Op::Fill { .. } | Op::Stroke { .. } | Op::Shade { .. } => true,
        Op::Child { node, .. } => scene.nodes[node.index()].group.is_none(),
        _ => false,
    })
}

fn choose_textures(
    scene: &Scene,
    layout_span: &[Op],
    map: &[usize],
    node_ids: &[NodeId],
    specs: &[Option<TextureSpec>],
) -> Vec<Option<TextureSpec>> {
    let n = node_ids.len();
    let mut untextured_path = vec![false; n];
    for op in layout_span {
        if let Op::Child { node, .. } = op {
            let idx = map[node.index()];
            if idx != usize::MAX {
                untextured_path[idx] = true;
            }
        }
    }
    let mut chosen = vec![None; n];
    for idx in (0..n).rev() {
        if !untextured_path[idx] {
            continue;
        }
        if specs[idx].is_some() {
            chosen[idx] = specs[idx];
            continue;
        }
        for op in &scene.nodes[node_ids[idx].index()].ops {
            if let Op::Child { node, .. } = op {
                let cidx = map[node.index()];
                if cidx != usize::MAX {
                    untextured_path[cidx] = true;
                }
            }
        }
    }
    for idx in 0..n {
        if specs[idx].is_some() && has_leaf_ops(scene, node_ids[idx]) {
            chosen[idx] = specs[idx];
        }
    }
    chosen
}

/// Construye el reparto estructural o devuelve `None` si no toca este camino.
pub(super) fn analyze(scene: &Scene, view: &View) -> Option<Layout> {
    if scene.nodes.len() < 2 {
        return None;
    }
    let has_candidate = scene.nodes.iter().enumerate().any(|(ni, node)| {
        ni != scene.root.index()
            && node.group.is_some_and(|g| g.isolated && !g.knockout)
            && node.bbox.is_some()
            && !node.ops.is_empty()
    });
    if !has_candidate {
        return None;
    }
    let order = topo_order(scene)?;
    let support = compute_support(scene, &order);
    let (before, span, after) = split_root(scene, &support)?;
    let eff = compute_eff(scene, &order, &support, &span);
    if !eff.iter().any(|&e| e >= 2) {
        return None;
    }
    let (node_ids, node_index) = reachable_nodes(scene, &order, &support, &eff);
    if node_ids.is_empty() {
        return None;
    }
    let scales = compute_scales(scene, view, &node_ids, &node_index, &support, &span);
    let specs: Vec<Option<TextureSpec>> = node_ids
        .iter()
        .enumerate()
        .map(|(i, &id)| texture_for(scene, id, eff[id.index()], scales[i]))
        .collect();
    let textures = choose_textures(scene, &span, &node_index, &node_ids, &specs);
    Some(Layout {
        before,
        after,
        span,
        node_ids,
        node_index,
        textures,
    })
}
