//! Reparto: expande la escena en pasos, calcula sus cajas y reparte las
//! operaciones en bandas horizontales.

use super::bbox;
use super::clip::{CLIP_EMPTY, CLIP_NONE, ClipLink, ClipSource, ResolvedClip};
use super::flatten::Region;
use super::glyphs::GlyphBBoxes;
use super::mesh::{self, MeshKey, MeshPartition};
use super::rect_stroke::{self, RectStroke};
use super::tiny::invertible;
use crate::error::Error;
use crate::function::BatchFunction;
use crate::geom::{Matrix, Rect};
use crate::pool;
use crate::scene::{Blend, ClipId, FillRule, NodeId, Op, Paint, Scene, StateId, TilingId};
use crate::view::View;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub(super) const MAX_DEPTH: usize = 300;
/// Presupuesto de operaciones al expandir hijos y mosaicos.
pub(super) const OP_BUDGET: u64 = 50_000_000;
/// Celdas de mosaico admitidas en la página.
pub(super) const MAX_CELLS: u128 = 100_000;
/// Tamaño de banda elegido midiendo los monstruos.
pub(super) const BAND_HEIGHT: usize = 16;
/// Alto de banda con sombreados costosos: hay núcleos lentos y con bandas
/// altas el último tarda demasiado en acabar la suya.
const COSTLY_BAND_HEIGHT: usize = 4;

pub(super) const BUDGET_MESSAGE: &str = "la escena expandida supera 50 millones de operaciones";
pub(super) const MOSAIC_MESSAGE: &str = "mosaico con celdas menores que el píxel";

#[derive(Debug, Clone, Copy)]
pub(super) struct MaskPlan {
    /// Estado que lleva la máscara y matriz del nodo que la usa.
    pub state: StateId,
    pub node_to_device: Matrix,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct GroupPlan {
    pub isolated: bool,
    pub blend: Blend,
    pub alpha: f32,
    pub mask: Option<MaskPlan>,
    pub clip: u32,
    pub bounds: Option<Rect>,
    pub in_cell: bool,
    pub depth: u16,
    /// Relleno y trazo de un `B` translúcido: el alfa del trazo (ver [`pair`]).
    ///
    /// [`pair`]: super::pair
    pub pair: Option<f32>,
}

type ContextKey = ([u64; 6], bool, u16, Option<[u64; 4]>);

#[derive(Debug, Clone, Copy)]
pub(super) struct Context {
    pub node_to_device: Matrix,
    pub in_cell: bool,
    pub depth: u16,
    pub bounds: Option<Rect>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Step {
    Draw {
        op: Op,
        ctx: u32,
        clip: u32,
    },
    GroupStart {
        group: u32,
    },
    /// Entre el relleno y el trazo de una pareja.
    PairSwap {
        group: u32,
    },
    GroupEnd {
        group: u32,
    },
}

/// Estado por defecto de los generadores de escenas.
pub(super) struct Plan {
    pub steps: Vec<Step>,
    pub contexts: Vec<Context>,
    pub groups: Vec<GroupPlan>,
    pub clip_links: Vec<ClipLink>,
    pub boxes: Vec<Region>,
    pub bands: Vec<Vec<u32>>,
    pub band_height: usize,
    /// Página pequeña de rellenos lisos y texto: bandas altas, y un solo hilo si
    /// despertar a los demás sale más caro (véase `adaptive`).
    pub small: bool,
    pub width: u32,
    pub height: u32,
    pub glyph_bbox: GlyphBBoxes,
    pub batches: Vec<Option<BatchFunction>>,
    pub mesh_cache: Mutex<HashMap<MeshKey, Arc<MeshPartition>>>,
    pub stroke_fast: HashMap<u32, Arc<RectStroke>>,
    /// Mosaicos anidados que se pintan con `nest` en vez de celda a celda.
    pub nest: super::nest::Model,
}

impl Plan {
    /// Sombreados que se muestrean una vez por píxel, en su centro. La función
    /// que cifra celdas enteras es una rejilla de colores sueltos: mientras un
    /// píxel mida como mucho celda y media se toma la de su centro, como en una
    /// imagen sin interpolar; más pequeña, se promedia. Se decide por la escala
    /// y no sondeando, que daba una respuesta distinta en cada franja.
    pub(super) fn samples_once(
        &self,
        shading: crate::scene::ShadingId,
        to_domain: &Matrix,
    ) -> bool {
        const MAX_CELLS: f64 = 1.5;
        let Some(batch) = self.batches.get(shading.index()).and_then(Option::as_ref) else {
            return false;
        };
        let m = to_domain;
        let cells = (m.a.abs() + m.c.abs()).max(m.b.abs() + m.d.abs());
        batch.is_escape_iteration() || (batch.is_cell_cipher() && cells <= MAX_CELLS)
    }
}

pub(super) fn matrix_bits(m: &Matrix) -> [u64; 6] {
    [
        m.a.to_bits(),
        m.b.to_bits(),
        m.c.to_bits(),
        m.d.to_bits(),
        m.e.to_bits(),
        m.f.to_bits(),
    ]
}

pub(super) fn intersect_bounds(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(x), Some(y)) => x.intersect(&y),
    }
}

pub(super) fn rect_bits(r: &Rect) -> [u64; 4] {
    [
        r.x0().to_bits(),
        r.y0().to_bits(),
        r.x1().to_bits(),
        r.y1().to_bits(),
    ]
}

pub(super) fn op_state(op: &Op) -> StateId {
    match *op {
        Op::Fill { state, .. }
        | Op::Stroke { state, .. }
        | Op::Shade { state, .. }
        | Op::Image { state, .. }
        | Op::Glyphs { state, .. }
        | Op::Child { state, .. } => state,
    }
}

fn op_is_tiling(scene: &Scene, op: &Op) -> Option<TilingId> {
    match *op {
        Op::Fill { paint, .. } | Op::Stroke { paint, .. } => match &scene.paints[paint.index()] {
            Paint::Tiling(t) => Some(*t),
            Paint::Rgb(_) => None,
        },
        _ => None,
    }
}

/// Peso de cada nodo al expandir hijos y mosaicos, sin expandirlos.
pub(super) fn node_weights(scene: &Scene, nest: &super::nest::Model) -> Result<Vec<u64>, Error> {
    let n = scene.nodes.len();
    let mut indegree = vec![0usize; n];
    let mut parents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut base = vec![0u64; n];
    for (ni, node) in scene.nodes.iter().enumerate() {
        for op in &node.ops {
            base[ni] = base[ni].saturating_add(1);
            let mut add_dep = |dep: usize| {
                indegree[ni] += 1;
                parents[dep].push(ni);
            };
            match *op {
                Op::Child { node, .. } => add_dep(node.index()),
                Op::Fill { paint, .. } | Op::Stroke { paint, .. } => {
                    if let Paint::Tiling(t) = &scene.paints[paint.index()]
                        && nest.root(*t).is_none()
                    {
                        add_dep(scene.tilings[t.index()].cell.index());
                    }
                }
                _ => {}
            }
            let state = op_state(op);
            if let Some(st) = scene.states.get(state.index())
                && let Some(mask) = &st.soft_mask
            {
                add_dep(mask.node.index());
            }
        }
    }
    let mut queue: Vec<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    let mut weight = vec![0u64; n];
    let mut head = 0usize;
    let cap = OP_BUDGET + 1;
    let mut done = 0usize;
    while head < queue.len() {
        let u = queue[head];
        head += 1;
        done += 1;
        let w = weight[u].saturating_add(base[u]).min(cap);
        weight[u] = w;
        for &p in &parents[u] {
            weight[p] = weight[p].saturating_add(w).min(cap);
            indegree[p] -= 1;
            if indegree[p] == 0 {
                queue.push(p);
            }
        }
    }
    if done != n {
        return Err(Error::Invalid("ciclo en el grafo de nodos".into()));
    }
    Ok(weight)
}

struct Expander<'a> {
    scene: &'a Scene,
    steps: Vec<Step>,
    contexts: Vec<Context>,
    context_map: HashMap<ContextKey, u32>,
    groups: Vec<GroupPlan>,
    clip_links: Vec<ClipLink>,
    state_clip_cache: HashMap<(u32, u32, [u64; 6]), u32>,
    rect_clip_cache: HashMap<(u32, [u64; 4], [u64; 6]), u32>,
    tiling_steps: Vec<u32>,
    stroke_steps: Vec<u32>,
    draw_count: u64,
}

impl<'a> Expander<'a> {
    fn intern_context(
        &mut self,
        node_to_device: Matrix,
        in_cell: bool,
        depth: usize,
        bounds: Option<Rect>,
    ) -> u32 {
        let key = (
            matrix_bits(&node_to_device),
            in_cell,
            depth as u16,
            bounds.map(|b| rect_bits(&b)),
        );
        if let Some(&id) = self.context_map.get(&key) {
            return id;
        }
        let id = self.contexts.len() as u32;
        self.contexts.push(Context {
            node_to_device,
            in_cell,
            depth: depth as u16,
            bounds,
        });
        self.context_map.insert(key, id);
        id
    }

    fn add_link(&mut self, parent: u32, clip: ResolvedClip) -> u32 {
        if parent == CLIP_EMPTY {
            return CLIP_EMPTY;
        }
        let local = match clip.source {
            ClipSource::Path(p) => self.scene.paths.get(p).and_then(|d| d.bbox()),
            ClipSource::Rect(r) => Some(r),
        };
        let Some(local) = local else {
            return CLIP_EMPTY;
        };
        if local.width() <= 0.0 || local.height() <= 0.0 {
            return CLIP_EMPTY;
        }
        let shape_bounds = local.transform_bbox(&clip.to_device);
        let bounds = if parent == CLIP_NONE {
            shape_bounds
        } else {
            let Some(link) = self.clip_links.get(parent as usize) else {
                return CLIP_EMPTY;
            };
            match link.bounds.intersect(&shape_bounds) {
                Some(r) if r.width() > 0.0 && r.height() > 0.0 => r,
                _ => return CLIP_EMPTY,
            }
        };
        let id = self.clip_links.len() as u32;
        self.clip_links.push(ClipLink {
            parent,
            clip,
            bounds,
        });
        id
    }

    fn add_state_clip(&mut self, head: u32, clip: Option<ClipId>, node_to_device: &Matrix) -> u32 {
        if head == CLIP_EMPTY {
            return CLIP_EMPTY;
        }
        let Some(cid) = clip else {
            return head;
        };
        // Cada eslabón se guarda por su recorte: la cadena de un `W` tras otro
        // comparte todo lo anterior y no se vuelve a copiar.
        let bits = matrix_bits(node_to_device);
        let mut chain = Vec::new();
        let mut current: Option<ClipId> = Some(cid);
        let mut cur = head;
        while let Some(id) = current {
            if let Some(&link) = self.state_clip_cache.get(&(head, id.0, bits)) {
                cur = link;
                break;
            }
            let Some(clip) = self.scene.clips.get(id.index()) else {
                self.state_clip_cache
                    .insert((head, cid.0, bits), CLIP_EMPTY);
                return CLIP_EMPTY;
            };
            chain.push(id);
            current = clip.parent;
        }
        for id in chain.into_iter().rev() {
            cur = self.add_scene_link(cur, id, node_to_device);
            self.state_clip_cache.insert((head, id.0, bits), cur);
        }
        cur
    }

    fn add_scene_link(&mut self, parent: u32, id: ClipId, node_to_device: &Matrix) -> u32 {
        let clip = &self.scene.clips[id.index()];
        if parent == CLIP_EMPTY || clip.to_node.invert().is_none() {
            return CLIP_EMPTY;
        }
        let resolved = ResolvedClip {
            source: ClipSource::Path(clip.path),
            to_device: clip.to_node.then(*node_to_device),
            rule: clip.rule,
        };
        self.add_link(parent, resolved)
    }

    fn add_rect_clip(&mut self, head: u32, rect: Option<Rect>, node_to_device: &Matrix) -> u32 {
        let Some(rect) = rect else {
            return head;
        };
        if head == CLIP_EMPTY || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return CLIP_EMPTY;
        }
        let key = (head, rect_bits(&rect), matrix_bits(node_to_device));
        if let Some(&id) = self.rect_clip_cache.get(&key) {
            return id;
        }
        let resolved = ResolvedClip {
            source: ClipSource::Rect(rect),
            to_device: *node_to_device,
            rule: FillRule::NonZero,
        };
        let id = self.add_link(head, resolved);
        self.rect_clip_cache.insert(key, id);
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_node(
        &mut self,
        node_id: NodeId,
        node_to_device: Matrix,
        base_clips: u32,
        in_cell: bool,
        depth: usize,
        apply_bbox: bool,
        outer_bounds: Option<Rect>,
    ) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(Error::Invalid(format!(
                "la escena supera los {MAX_DEPTH} niveles de anidamiento"
            )));
        }
        let scene = self.scene;
        let node = scene
            .nodes
            .get(node_id.index())
            .ok_or_else(|| Error::Invalid("nodo inexistente".into()))?;
        let node_bounds = if apply_bbox {
            node.bbox.map(|b| b.transform_bbox(&node_to_device))
        } else {
            None
        };
        let bounds = intersect_bounds(outer_bounds, node_bounds);
        let clips = if apply_bbox {
            self.add_rect_clip(base_clips, node.bbox, &node_to_device)
        } else {
            base_clips
        };
        let ctx = self.intern_context(node_to_device, in_cell, depth, bounds);
        let pair = node.group.is_some_and(|g| g.knockout);
        let group = self.groups.len().saturating_sub(1) as u32;
        for (index, op) in node.ops.iter().enumerate() {
            if pair && index == 1 {
                self.steps.push(Step::PairSwap { group });
            }
            self.expand_op(*op, ctx, clips, node_to_device, in_cell, depth, bounds)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_op(
        &mut self,
        op: Op,
        ctx: u32,
        clips: u32,
        node_to_device: Matrix,
        in_cell: bool,
        depth: usize,
        outer_bounds: Option<Rect>,
    ) -> Result<(), Error> {
        let scene = self.scene;
        let state_ref = scene
            .states
            .get(op_state(&op).index())
            .ok_or_else(|| Error::Invalid("estado inexistente".into()))?;
        if in_cell && state_ref.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        let state_clip = state_ref.clip;
        match op {
            Op::Child {
                node: child,
                to_node,
                ..
            } => {
                let to_mat = scene.matrices[to_node.index()];
                if to_mat.invert().is_none() {
                    return Ok(());
                }
                let child_m = to_mat.then(node_to_device);
                let child_node = scene
                    .nodes
                    .get(child.index())
                    .ok_or_else(|| Error::Invalid("nodo hijo inexistente".into()))?;
                let state = scene
                    .states
                    .get(op_state(&op).index())
                    .expect("estado ya comprobado")
                    .clone();
                match child_node.group {
                    None => {
                        if state.blend != Blend::Normal
                            || state.fill_alpha != 1.0
                            || state.stroke_alpha != 1.0
                            || state.soft_mask.is_some()
                        {
                            return Err(Error::Unsupported(
                                "hijo sin grupo con mezcla, alfa o máscara".into(),
                            ));
                        }
                        let child_clips = self.add_state_clip(clips, state.clip, &node_to_device);
                        if child_clips != CLIP_EMPTY {
                            self.expand_node(
                                child,
                                child_m,
                                child_clips,
                                in_cell,
                                depth + 1,
                                true,
                                outer_bounds,
                            )?;
                        }
                    }
                    Some(group) => {
                        // La pareja se compone a mano: fuera, nada que mezclar.
                        let pair = group.knockout && super::pair::is_pair(scene, child_node);
                        let plain = state.blend == Blend::Normal
                            && state.fill_alpha == 1.0
                            && state.soft_mask.is_none();
                        if group.knockout && !(pair && plain) {
                            return Err(Error::Unsupported("grupo knockout".into()));
                        }
                        let stroke_alpha = pair.then(|| {
                            let stroke = op_state(&child_node.ops[1]);
                            scene.states[stroke.index()].stroke_alpha
                        });
                        let base_alpha = state.fill_alpha;
                        if base_alpha <= 0.0 {
                            return Ok(());
                        }
                        let base = self.add_state_clip(clips, state.clip, &node_to_device);
                        let pop_clip = self.add_rect_clip(base, child_node.bbox, &child_m);
                        if pop_clip == CLIP_EMPTY {
                            return Ok(());
                        }
                        let mask = state.soft_mask.as_ref().map(|_| MaskPlan {
                            state: op_state(&op),
                            node_to_device,
                        });
                        let bounds = intersect_bounds(
                            outer_bounds,
                            child_node.bbox.map(|b| b.transform_bbox(&child_m)),
                        );
                        let gid = self.groups.len() as u32;
                        self.groups.push(GroupPlan {
                            isolated: group.isolated,
                            blend: state.blend,
                            alpha: base_alpha,
                            mask,
                            clip: pop_clip,
                            bounds,
                            in_cell,
                            depth: depth as u16,
                            pair: stroke_alpha,
                        });
                        let start = self.steps.len();
                        self.steps.push(Step::GroupStart { group: gid });
                        let child_outer = intersect_bounds(
                            outer_bounds,
                            child_node.bbox.map(|b| b.transform_bbox(&child_m)),
                        );
                        self.expand_node(
                            child,
                            child_m,
                            CLIP_NONE,
                            in_cell,
                            depth + 1,
                            false,
                            child_outer,
                        )?;
                        self.steps.push(Step::GroupEnd { group: gid });
                        let _ = start;
                    }
                }
                Ok(())
            }
            _ => {
                self.op_leaf(op, node_to_device, state_clip, ctx, clips)?;
                Ok(())
            }
        }
    }

    fn op_leaf(
        &mut self,
        op: Op,
        node_to_device: Matrix,
        state_clip: Option<ClipId>,
        ctx: u32,
        clips: u32,
    ) -> Result<bool, Error> {
        let scene = self.scene;
        let effective = self.add_state_clip(clips, state_clip, &node_to_device);
        if effective == CLIP_EMPTY {
            return Ok(false);
        }
        let skip = match op {
            Op::Fill { to_node, .. }
            | Op::Stroke { to_node, .. }
            | Op::Shade { to_node, .. }
            | Op::Image { to_node, .. } => !invertible(&scene.matrices[to_node.index()]),
            Op::Glyphs { run, .. } => !invertible(&scene.runs[run.index()].to_node),
            Op::Child { .. } => true,
        };
        if skip {
            return Ok(false);
        }
        let index = self.steps.len() as u32;
        if op_is_tiling(scene, &op).is_some() {
            self.tiling_steps.push(index);
        }
        if matches!(op, Op::Stroke { .. }) {
            self.stroke_steps.push(index);
        }
        self.steps.push(Step::Draw {
            op,
            ctx,
            clip: effective,
        });
        self.draw_count = self.draw_count.saturating_add(1);
        if self.draw_count > OP_BUDGET {
            return Err(Error::Unsupported(BUDGET_MESSAGE.into()));
        }
        Ok(true)
    }
}

pub(super) fn cells_over_interval(
    p_min: f64,
    p_max: f64,
    b0: f64,
    b1: f64,
    step: f64,
) -> Result<(i64, i64), Error> {
    const MAX_INDEX: f64 = 9_007_199_254_740_992.0;
    let a = (p_min - b1) / step;
    let b = (p_max - b0) / step;
    if !a.is_finite() || !b.is_finite() {
        return Err(Error::Unsupported(
            "índice de celda de patrón no finito".into(),
        ));
    }
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    if lo.abs() > MAX_INDEX || hi.abs() > MAX_INDEX {
        return Err(Error::Unsupported(
            "índice de celda de patrón mayor que 2^53".into(),
        ));
    }
    let eps = 1e-12 * (1.0 + lo.abs().max(hi.abs()));
    let low = (lo - eps).max(-MAX_INDEX);
    let high = (hi + eps).min(MAX_INDEX);
    let i_min = low.ceil();
    let i_max = high.floor();
    if !i_min.is_finite() || !i_max.is_finite() || i_min > MAX_INDEX || i_max < -MAX_INDEX {
        return Err(Error::Unsupported(
            "índice de celda de patrón fuera de rango".into(),
        ));
    }
    Ok((i_min as i64, i_max as i64))
}

fn tiling_cell_count(
    scene: &Scene,
    ctx: &Context,
    tiling_id: TilingId,
    bbox: Region,
) -> Result<u128, Error> {
    if bbox.is_empty() {
        return Ok(0);
    }
    let tiling = &scene.tilings[tiling_id.index()];
    if tiling.to_node.invert().is_none() {
        return Ok(0);
    }
    let pattern_to_device = tiling.to_node.then(ctx.node_to_device);
    let Some(inv) = pattern_to_device.invert() else {
        return Ok(0);
    };
    let device_rect = Rect::new(
        bbox.x0 as f64,
        bbox.y0 as f64,
        bbox.x1 as f64,
        bbox.y1 as f64,
    );
    let pat = device_rect.transform_bbox(&inv);
    let (min_x, max_x) = cells_over_interval(
        pat.x0(),
        pat.x1(),
        tiling.bbox.x0(),
        tiling.bbox.x1(),
        tiling.x_step,
    )?;
    let (min_y, max_y) = cells_over_interval(
        pat.y0(),
        pat.y1(),
        tiling.bbox.y0(),
        tiling.bbox.y1(),
        tiling.y_step,
    )?;
    if min_x > max_x || min_y > max_y {
        return Ok(0);
    }
    let cx = (max_x - min_x + 1) as u128;
    let cy = (max_y - min_y + 1) as u128;
    Ok(cx.saturating_mul(cy))
}

fn check_tilings(
    plan: &Plan,
    scene: &Scene,
    tiling_steps: &[u32],
    weights: &[u64],
    draw_count: u64,
) -> Result<(), Error> {
    let mut total_cells: u128 = 0;
    let mut expanded: u64 = draw_count;
    for &step_index in tiling_steps {
        let Step::Draw { op, ctx, .. } = plan.steps[step_index as usize] else {
            continue;
        };
        let Some(tid) = op_is_tiling(scene, &op).filter(|t| plan.nest.root(*t).is_none()) else {
            continue;
        };
        let context = &plan.contexts[ctx as usize];
        let cells = tiling_cell_count(scene, context, tid, plan.boxes[step_index as usize])?;
        total_cells = total_cells.saturating_add(cells);
        if total_cells > MAX_CELLS {
            return Err(Error::Unsupported(MOSAIC_MESSAGE.into()));
        }
        let cell = scene.tilings[tid.index()].cell;
        let extra = (cells.min(u64::MAX as u128) as u64).saturating_mul(weights[cell.index()]);
        expanded = expanded.saturating_add(extra);
        if expanded > OP_BUDGET {
            return Err(Error::Unsupported(BUDGET_MESSAGE.into()));
        }
    }
    Ok(())
}

/// Cambia el alto de banda de un plan ya preparado y reparte los pasos de nuevo.
pub(super) fn relayout(plan: &mut Plan, band_height: usize) {
    plan.band_height = band_height;
    layout_bands(plan);
}

fn layout_bands(plan: &mut Plan) {
    let width = plan.width;
    let height = plan.height;
    let bh = plan.band_height.max(1);
    let band_count = (height as usize).div_ceil(bh);
    if plan.groups.is_empty() && plan.steps.len() > 50_000 && pool::thread_count() > 1 {
        let threads = pool::thread_count();
        let chunks = (threads * 4).min(plan.steps.len().div_ceil(10_000)).max(1);
        if chunks > 1 {
            let chunk_len = plan.steps.len().div_ceil(chunks);
            let boxes = &plan.boxes;
            let parts: Vec<Vec<Vec<u32>>> = pool::parallel_map(chunks, |ci| {
                let mut local: Vec<Vec<u32>> = (0..band_count).map(|_| Vec::new()).collect();
                let start = ci * chunk_len;
                if start >= boxes.len() {
                    return local;
                }
                let end = (start + chunk_len).min(boxes.len());
                for (i, b) in boxes[start..end].iter().enumerate() {
                    if b.is_empty() {
                        continue;
                    }
                    let b0 = (b.y0.max(0) as usize) / bh;
                    let b1 = (((b.y1.max(1) as usize) - 1) / bh).min(band_count - 1);
                    for slot in &mut local[b0..=b1] {
                        slot.push((start + i) as u32);
                    }
                }
                local
            });
            let mut bands: Vec<Vec<u32>> = (0..band_count).map(|_| Vec::new()).collect();
            for part in parts {
                for (band, values) in bands.iter_mut().zip(part) {
                    band.extend_from_slice(&values);
                }
            }
            plan.bands = bands;
            return;
        }
    }
    let words = band_count.div_ceil(64).max(1);
    let mut group_bands: Vec<Vec<u64>> = vec![vec![0u64; words]; plan.groups.len()];
    let mut stack: Vec<u32> = Vec::new();
    if !plan.groups.is_empty() {
        for (i, step) in plan.steps.iter().enumerate() {
            match *step {
                Step::Draw { .. } => {
                    if stack.is_empty() {
                        continue;
                    }
                    let b = plan.boxes[i];
                    if b.is_empty() {
                        continue;
                    }
                    let b0 = (b.y0.max(0) as usize) / bh;
                    let b1 = ((b.y1.max(1) as usize) - 1) / bh;
                    for band in b0..=b1.min(band_count.saturating_sub(1)) {
                        let word = band / 64;
                        let bit = 1u64 << (band % 64);
                        for &gid in &stack {
                            group_bands[gid as usize][word] |= bit;
                        }
                    }
                }
                Step::PairSwap { .. } => {}
                Step::GroupStart { group } => stack.push(group),
                Step::GroupEnd { .. } => {
                    stack.pop();
                }
            }
        }
    }
    let mut bands: Vec<Vec<u32>> = vec![Vec::new(); band_count];
    for (i, step) in plan.steps.iter().enumerate() {
        match *step {
            Step::Draw { .. } => {
                let b = plan.boxes[i];
                if b.is_empty() {
                    continue;
                }
                let b0 = (b.y0.max(0) as usize) / bh;
                let b1 = ((b.y1.max(1) as usize) - 1) / bh;
                let last = b1.min(band_count.saturating_sub(1));
                for slot in &mut bands[b0..=last] {
                    slot.push(i as u32);
                }
            }
            Step::GroupStart { group } | Step::PairSwap { group } | Step::GroupEnd { group } => {
                let bits = &group_bands[group as usize];
                for band in 0..band_count {
                    if bits[band / 64] & (1u64 << (band % 64)) != 0 {
                        bands[band].push(i as u32);
                    }
                }
            }
        }
    }
    let _ = width;
    plan.bands = bands;
}

/// Con sombreados costosos hay núcleos lentos: bandas bajas reparten mejor.
/// Pero la rejilla de los demás sombreados de tipo 1 se sondea por banda y su
/// dibujo cambiaría con el alto: si hay alguno, las bandas se quedan.
fn band_for(scene: &Scene, batches: &[Option<BatchFunction>], band_height: usize) -> usize {
    let cheap_probe = scene.shadings.iter().zip(batches).any(|(shade, batch)| {
        matches!(
            shade.kind,
            crate::shading::ShadingKind::FunctionBased { .. }
        ) && !batch.as_ref().is_some_and(BatchFunction::is_costly)
    });
    if !cheap_probe && batches.iter().flatten().any(BatchFunction::is_costly) {
        band_height.min(COSTLY_BAND_HEIGHT)
    } else {
        band_height
    }
}

/// Las tablas de los sombreados de tipo 1, antes de repartir las bandas.
fn precompute_tables(scene: &Scene, view: &View, batches: &[Option<BatchFunction>]) {
    let pixels = view.width as usize * view.height as usize;
    for (shade, batch) in scene.shadings.iter().zip(batches) {
        if let (crate::shading::ShadingKind::FunctionBased { .. }, Some(batch)) =
            (&shade.kind, batch)
        {
            batch.precompute(pixels, crate::pool::thread_count());
        }
    }
}

pub(super) fn prepare(scene: &Scene, view: &View, band_height: usize) -> Result<Plan, Error> {
    prepare_with(scene, view, band_height, super::nest::Model::build(scene))
}

/// Como `prepare`, con los mosaicos anidados ya compilados.
pub(super) fn prepare_with(
    scene: &Scene,
    view: &View,
    band_height: usize,
    nest: super::nest::Model,
) -> Result<Plan, Error> {
    mesh::validate_scene(scene)?;
    let weights = node_weights(scene, &nest)?;
    if weights.get(scene.root.index()).copied().unwrap_or(0) > OP_BUDGET {
        return Err(Error::Unsupported(BUDGET_MESSAGE.into()));
    }
    if let Some(group) = scene.nodes.get(scene.root.index()).and_then(|n| n.group)
        && group.knockout
    {
        return Err(Error::Unsupported("grupo knockout".into()));
    }
    let mut want_areas = false;
    for run in &scene.runs {
        let r = run.to_node.then(view.page_to_pixel);
        let scale = r.a.abs().max(r.b.abs()).max(r.c.abs()).max(r.d.abs());
        if scale > 0.0 && scale < super::glyphs::TINY_GLYPH_MAX {
            want_areas = true;
            break;
        }
    }
    let glyph_bbox = GlyphBBoxes::from_scene(scene, want_areas)?;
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
    precompute_tables(scene, view, &batches);
    let band_height = band_for(scene, &batches, band_height);
    let base_ops: usize = scene.nodes.iter().map(|n| n.ops.len()).sum();
    let reserved = base_ops.min(OP_BUDGET as usize);
    let mut expander = Expander {
        scene,
        steps: Vec::with_capacity(reserved),
        contexts: Vec::new(),
        context_map: HashMap::new(),
        groups: Vec::new(),
        clip_links: Vec::new(),
        state_clip_cache: HashMap::new(),
        rect_clip_cache: HashMap::new(),
        tiling_steps: Vec::new(),
        stroke_steps: Vec::new(),
        draw_count: 0,
    };
    expander.expand_node(
        scene.root,
        view.page_to_pixel,
        CLIP_NONE,
        false,
        0,
        true,
        None,
    )?;
    let Expander {
        steps,
        contexts,
        groups,
        clip_links,
        tiling_steps,
        stroke_steps,
        draw_count,
        ..
    } = expander;
    let mut plan = Plan {
        steps,
        contexts,
        groups,
        clip_links,
        boxes: Vec::new(),
        bands: Vec::new(),
        band_height,
        small: false,
        width: view.width,
        height: view.height,
        glyph_bbox,
        batches,
        mesh_cache: Mutex::new(HashMap::new()),
        stroke_fast: HashMap::new(),
        nest,
    };
    plan.boxes = bbox::compute_boxes(&plan, scene, view);
    super::pair::bound_pairs(&mut plan);
    plan.stroke_fast = prepare_stroke_fast(&plan, scene, &stroke_steps);
    check_tilings(&plan, scene, &tiling_steps, &weights, draw_count)?;
    layout_bands(&mut plan);
    Ok(plan)
}

/// Prepara los trazos que son rejillas de rectángulos alineados con los ejes.
fn prepare_stroke_fast(
    plan: &Plan,
    scene: &Scene,
    stroke_steps: &[u32],
) -> HashMap<u32, Arc<RectStroke>> {
    let band_count = (plan.height as usize).div_ceil(plan.band_height);
    let items: Vec<(u32, Option<Arc<RectStroke>>)> = pool::parallel_map(stroke_steps.len(), |i| {
        let step_index = stroke_steps[i];
        let Step::Draw { op, ctx, clip } = plan.steps[step_index as usize] else {
            return (step_index, None);
        };
        if clip != CLIP_NONE {
            return (step_index, None);
        }
        let context = &plan.contexts[ctx as usize];
        let fast = build_rect_stroke(
            scene,
            &op,
            &context.node_to_device,
            context.in_cell,
            context.bounds.is_some(),
            band_count,
            plan.band_height,
            plan.width,
            plan.height,
            None,
        );
        (step_index, fast)
    });
    let mut out = HashMap::with_capacity(items.len());
    for (step_index, fast) in items {
        if let Some(fast) = fast {
            out.insert(step_index, fast);
        }
    }
    out
}

/// Comprobaciones comunes de un trazo de rejilla: matriz de usuario a
/// dispositivo, semiancho en píxeles y forma de las esquinas.
fn rect_stroke_setup(
    scene: &Scene,
    op: &Op,
    node_to_device: &Matrix,
) -> Option<(Matrix, f64, rect_stroke::Corner)> {
    let Op::Stroke {
        to_node,
        style,
        paint,
        state,
        ..
    } = *op
    else {
        return None;
    };
    let state = scene.states.get(state.index())?;
    if state.soft_mask.is_some() {
        return None;
    }
    if !matches!(scene.paints.get(paint.index()), Some(Paint::Rgb(_))) {
        return None;
    }
    let style = scene.strokes.get(style.index())?;
    if !style.dash.is_empty()
        || !style.width.is_finite()
        || style.width <= 0.0
        || !style.dash_phase.is_finite()
    {
        return None;
    }
    let to_mat = scene.matrices[to_node.index()];
    if !invertible(&to_mat) {
        return None;
    }
    let m = to_mat.then(*node_to_device);
    // Con la matriz alineada, el medio ancho va en píxeles; si no, en unidades
    // de usuario, como los rectángulos.
    let scale = if grid_matrix(&m) { m.a.abs() } else { 1.0 };
    let half_width = style.width * 0.5 * scale;
    if !half_width.is_finite() || !(grid_matrix(&m) || tilted_matrix(&m)) {
        return None;
    }
    Some((m, half_width, rect_stroke::corner_for(style)))
}

/// Una matriz invertible y finita que no lleva ejes a ejes con la misma escala.
pub(super) fn tilted_matrix(m: &Matrix) -> bool {
    !grid_matrix(m) && invertible(m) && m.e.is_finite() && m.f.is_finite()
}

/// Las dos matrices, bit a bit.
pub(super) fn same_matrix(a: &Matrix, b: &Matrix) -> bool {
    let bits = |m: &Matrix| [m.a, m.b, m.c, m.d, m.e, m.f].map(f64::to_bits);
    bits(a) == bits(b)
}

/// Como `build_rect_stroke`, para una rejilla con la matriz girada, sesgada o
/// reflejada. Solo la dibuja el camino de subpíxeles.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_framed_stroke(
    scene: &Scene,
    op: &Op,
    node_to_device: &Matrix,
    band_count: usize,
    band_height: usize,
    view: &View,
    path_override: Option<&crate::scene::PathData>,
) -> Option<Arc<RectStroke>> {
    let (m, half_width, corner) = rect_stroke_setup(scene, op, node_to_device)?;
    let Op::Stroke { path, .. } = *op else {
        return None;
    };
    if !tilted_matrix(&m) {
        return None;
    }
    let data = match path_override {
        Some(data) => data.path_ref(),
        None => scene.paths.get(path)?,
    };
    let (bands, frame) = rect_stroke::parse_grid(
        data,
        &m,
        half_width,
        band_count,
        band_height,
        view.width,
        view.height,
    )?;
    Some(Arc::new(RectStroke {
        half_width,
        corner,
        bands,
        compact: None,
        frame,
    }))
}

/// La matriz lleva rectángulos alineados a rectángulos alineados, con la
/// misma escala en los dos ejes.
pub(super) fn grid_matrix(m: &Matrix) -> bool {
    m.b == 0.0
        && m.c == 0.0
        && m.a != 0.0
        && m.a.abs() == m.d.abs()
        && m.e.is_finite()
        && m.f.is_finite()
}

/// Prepara un trazo que sea una rejilla de rectángulos alineados con los ejes.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_rect_stroke(
    scene: &Scene,
    op: &Op,
    node_to_device: &Matrix,
    in_cell: bool,
    has_bounds: bool,
    band_count: usize,
    band_height: usize,
    width: u32,
    height: u32,
    path_override: Option<&crate::scene::PathData>,
) -> Option<Arc<RectStroke>> {
    if in_cell || has_bounds {
        return None;
    }
    let (m, half_width, corner) = rect_stroke_setup(scene, op, node_to_device)?;
    if !grid_matrix(&m) {
        return None;
    }
    let Op::Stroke { path, .. } = *op else {
        return None;
    };
    let data = match path_override {
        Some(data) => data.path_ref(),
        None => scene.paths.get(path)?,
    };
    let (bands, frame) =
        rect_stroke::parse_grid(data, &m, half_width, band_count, band_height, width, height)?;
    Some(Arc::new(RectStroke {
        frame,
        half_width,
        corner,
        bands,
        compact: None,
    }))
}

/// Igual que `build_rect_stroke` para un trazado cuya primera parte ya se
/// leyó en `spill`; `rest` es lo que queda.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_spilled_rect_stroke(
    scene: &Scene,
    op: &Op,
    node_to_device: &Matrix,
    spill: rect_stroke::GridSpill,
    rest: &crate::scene::PathData,
    band_count: usize,
    band_height: usize,
    _width: u32,
    height: u32,
) -> Option<Arc<RectStroke>> {
    let (m, half_width, corner) = rect_stroke_setup(scene, op, node_to_device)?;
    if !same_matrix(&m, &spill.matrix()) {
        return None;
    }
    let (compact, frame) =
        spill.finish_compact(rest.path_ref(), half_width, band_count, band_height, height)?;
    Some(Arc::new(RectStroke {
        half_width,
        corner,
        bands: Vec::new(),
        compact: Some(compact),
        frame,
    }))
}

/// Reparte cajas por bandas horizontales, en paralelo cuando hay muchas.
pub(super) fn route_compact_bands(
    boxes: &[[u16; 4]],
    band_count: usize,
    band_height: usize,
) -> Vec<Vec<u32>> {
    let bh = band_height.max(1);
    let len = boxes.len();
    if band_count == 0 {
        return Vec::new();
    }
    if len > 50_000 && pool::thread_count() > 1 {
        let threads = pool::thread_count();
        let chunks = (threads * 4).min(len.div_ceil(10_000)).max(1);
        if chunks > 1 {
            let chunk_len = len.div_ceil(chunks);
            let parts: Vec<Vec<Vec<u32>>> = pool::parallel_map(chunks, |ci| {
                let mut local: Vec<Vec<u32>> = (0..band_count).map(|_| Vec::new()).collect();
                let start = ci * chunk_len;
                if start >= len {
                    return local;
                }
                let end = (start + chunk_len).min(len);
                for (i, b) in boxes[start..end].iter().enumerate() {
                    if b[2] <= b[0] || b[3] <= b[1] {
                        continue;
                    }
                    let b0 = (b[1] as usize) / bh;
                    let b1 = (((b[3].max(1) as usize) - 1) / bh).min(band_count - 1);
                    for slot in &mut local[b0..=b1] {
                        slot.push((start + i) as u32);
                    }
                }
                local
            });
            let mut bands: Vec<Vec<u32>> = (0..band_count).map(|_| Vec::new()).collect();
            for part in parts {
                for (band, values) in bands.iter_mut().zip(part) {
                    band.extend_from_slice(&values);
                }
            }
            return bands;
        }
    }
    let mut bands: Vec<Vec<u32>> = vec![Vec::new(); band_count];
    for (i, b) in boxes.iter().enumerate() {
        if b[2] <= b[0] || b[3] <= b[1] {
            continue;
        }
        let b0 = (b[1] as usize) / bh;
        let b1 = (((b[3].max(1) as usize) - 1) / bh).min(band_count.saturating_sub(1));
        for slot in &mut bands[b0..=b1] {
            slot.push(i as u32);
        }
    }
    bands
}
