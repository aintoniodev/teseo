//! Segunda etapa: cada banda recorre sus pasos en orden sobre un lienzo y
//! compone capas aisladas o no aisladas.

use super::canvas::{Layer, intersect, pixel_box};
use super::clip::{CLIP_NONE, ClipMask, ClipSource, ResolvedClip, append_state_clips};
use super::coverage::{Coverage, Rasterizer};
use super::coverage_cache;
use super::draw::{ClipInput, DrawCtx};
use super::flatten::{self, Line, Region};
use super::glyphs::GlyphCache;
use super::mask::{MaskData, MaskKey};
use super::plan::{GroupPlan, MAX_DEPTH, MaskPlan, Plan, Step, op_state};
use crate::error::Error;
use crate::geom::Matrix;
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, FillRule, NodeId, Op, PathRef, Scene};
use crate::view::View;
use std::sync::Arc;
use std::sync::Mutex;

/// Lote de marcas del mismo color: suma su cobertura por píxel y compone una
/// sola vez al cambiar de color o de estado.
pub(super) struct Batch {
    pub active: bool,
    pub multi: bool,
    pub subpixel_ink: bool,
    pub color: [f32; 3],
    pub alpha: f32,
    pub blend: Blend,
    pub buf: Vec<f32>,
    pub color_buf: Vec<f32>,
    pub f_sub: Vec<f32>,
    pub touched: Vec<u32>,
}

impl Default for Batch {
    fn default() -> Self {
        Self {
            active: false,
            multi: false,
            subpixel_ink: false,
            color: [0.0; 3],
            alpha: 1.0,
            blend: Blend::Normal,
            buf: Vec::new(),
            color_buf: Vec::new(),
            f_sub: Vec::new(),
            touched: Vec::new(),
        }
    }
}

impl Batch {
    pub(super) fn ensure(&mut self, len: usize) {
        if self.buf.len() < len {
            self.buf.resize(len, 0.0);
        }
    }

    pub(super) fn ensure_multi(&mut self, len: usize) {
        if self.color_buf.len() < len * 3 {
            self.color_buf.resize(len * 3, 0.0);
        }
        if self.f_sub.len() < len * 4 {
            self.f_sub.resize(len * 4, 0.0);
        }
    }

    fn reset(&mut self) {
        for &idx in &self.touched {
            let i = idx as usize;
            self.buf[i] = 0.0;
            if self.multi {
                self.color_buf[i * 3] = 0.0;
                self.color_buf[i * 3 + 1] = 0.0;
                self.color_buf[i * 3 + 2] = 0.0;
                self.f_sub[i * 4] = 0.0;
                self.f_sub[i * 4 + 1] = 0.0;
                self.f_sub[i * 4 + 2] = 0.0;
                self.f_sub[i * 4 + 3] = 0.0;
            }
        }
        self.touched.clear();
        self.active = false;
    }
}

pub(super) struct BandState {
    pub stack: Vec<Layer>,
    pub free: Vec<Layer>,
    pub lines: Vec<Line>,
    pub rasterizer: Rasterizer,
    pub coverage: Coverage,
    pub clip_cache: Vec<(u32, ClipMask)>,
    pub mask_cache: Vec<(MaskKey, Arc<MaskData>)>,
    pub glyph_cache: GlyphCache,
    pub batch_points: Vec<crate::geom::Point>,
    pub batch_pixels: Vec<(i32, i32)>,
    pub batch_groups: Vec<(i32, i32, u32, u32)>,
    /// Píxeles de un sombreado resueltos con un solo color.
    pub batch_flat: Vec<(i32, i32, [f32; 3])>,
    pub batch_results: Vec<Option<[f32; 3]>>,
    pub mesh_colors: Vec<[f32; 3]>,
    pub mesh_cover: Vec<u8>,
    pub cell_cov: Vec<u16>,
    pub batch: Batch,
    pub base: Vec<f32>,
    pub base_flag: Vec<u8>,
    pub ink_sub: Vec<f32>,
    pub base_ready: bool,
    pub multi_cells: Vec<u64>,
    pub multi_broken: bool,
}

impl Default for BandState {
    fn default() -> Self {
        Self {
            stack: Vec::new(),
            free: Vec::new(),
            lines: Vec::new(),
            rasterizer: Rasterizer::new(),
            coverage: Coverage::new(),
            clip_cache: Vec::new(),
            mask_cache: Vec::new(),
            glyph_cache: GlyphCache::new(),
            batch_points: Vec::new(),
            batch_pixels: Vec::new(),
            batch_groups: Vec::new(),
            batch_flat: Vec::new(),
            batch_results: Vec::new(),
            mesh_colors: Vec::new(),
            mesh_cover: Vec::new(),
            cell_cov: Vec::new(),
            batch: Batch::default(),
            base: Vec::new(),
            base_flag: Vec::new(),
            ink_sub: Vec::new(),
            base_ready: false,
            multi_cells: Vec::new(),
            multi_broken: false,
        }
    }
}

impl BandState {
    /// Reserva y limpia bajo demanda los búferes de tinta y base de la banda.
    #[inline]
    pub(super) fn ensure_base(&mut self, pixels: usize) {
        if !self.base_ready || self.base_flag.len() < pixels {
            if self.base_flag.len() < pixels {
                self.base_flag.resize(pixels, 0);
                self.base.resize(pixels * 4, 0.0);
                self.ink_sub.resize(pixels * 4, 0.0);
            }
            self.base_flag[..pixels].fill(0);
            self.ink_sub[..pixels * 4].fill(0.0);
            self.base_ready = true;
        }
    }
}

impl BandState {
    /// Cobertura del relleno de `path` en `region`, en `self.coverage`.
    pub(super) fn fill_coverage(
        &mut self,
        path: PathRef<'_>,
        m: &Matrix,
        rule: FillRule,
        region: &Region,
    ) {
        let (lines, rasterizer) = (&mut self.lines, &mut self.rasterizer);
        coverage_cache::coverage(path, m, rule, region, &mut self.coverage, |out| {
            flatten::flatten(path, m, region, lines);
            rasterizer.fill_shape(lines, rule, region, out);
        });
    }
}

pub(super) struct BandWorker<'a> {
    pub scene: &'a Scene,
    pub plan: &'a Plan,
    pub width: usize,
    pub height: usize,
    pub band_index: usize,
    pub band_top: i32,
    pub band_h: usize,
    pub band_region: Region,
    pub st: &'a mut BandState,
}

impl<'a> BandWorker<'a> {
    pub fn new(
        scene: &'a Scene,
        plan: &'a Plan,
        view: &'a View,
        band_index: usize,
        st: &'a mut BandState,
    ) -> Self {
        let band_top = (band_index * plan.band_height) as i32;
        let band_h = (view.height as usize)
            .saturating_sub(band_index * plan.band_height)
            .min(plan.band_height);
        let band_region = Region {
            x0: 0,
            y0: band_top,
            x1: view.width as i32,
            y1: band_top + band_h as i32,
        };
        Self {
            scene,
            plan,
            width: view.width as usize,
            height: view.height as usize,
            band_index,
            band_top,
            band_h,
            band_region,
            st,
        }
    }

    pub fn top_rect(&self) -> Region {
        self.st
            .stack
            .last()
            .map(|l| l.rect)
            .unwrap_or(self.band_region)
    }

    pub fn push_group_plan(&mut self, gp: &GroupPlan) {
        if gp.pair.is_some() {
            // Abajo queda la capa del trazo y arriba la del relleno.
            self.push_group_layer(true, gp.bounds);
            self.push_group_layer(true, gp.bounds);
            return;
        }
        self.push_group_layer(gp.isolated, gp.bounds);
    }

    fn push_group_layer(&mut self, isolated: bool, bounds: Option<crate::geom::Rect>) {
        let parent_rect = self.top_rect();
        let mut rect = self.band_region;
        if let Some(b) = bounds {
            rect = intersect(rect, pixel_box(b, self.width as u32, self.height as u32));
        }
        rect = intersect(rect, parent_rect);
        let mut layer = self.st.free.pop().unwrap_or_default();
        if isolated {
            layer.init_isolated(rect);
        } else {
            let parent = self.st.stack.last().expect("capa padre");
            layer.init_non_isolated(rect, parent);
        }
        self.st.stack.push(layer);
    }

    pub fn pop_group_plan(&mut self, gid: u32) -> Result<(), Error> {
        let gp = self.plan.groups[gid as usize];
        let clip = self.clip_mask_plan(gp.clip)?;
        if gp.pair.is_some() {
            self.composite_pair(gp, &clip);
            return Ok(());
        }
        self.composite_pop(gp, clip)
    }

    fn composite_pop(&mut self, gp: GroupPlan, clip: ClipMask) -> Result<(), Error> {
        let child = self.st.stack.pop().expect("capa de grupo");
        if clip.is_empty() {
            self.st.free.push(child);
            return Ok(());
        }
        let scene = self.scene;
        let soft = gp.mask.and_then(|m| {
            let mask = scene.states[m.state.index()].soft_mask.as_ref()?;
            Some((mask, m.node_to_device))
        });
        if soft.is_some_and(|(mask, _)| mask.is_blank()) {
            self.st.free.push(child);
            return Ok(());
        }
        let mask = match soft {
            Some((mask, node_to_device)) => Some(self.mask_values(
                mask,
                &node_to_device,
                gp.in_cell,
                gp.depth as usize,
                child.rect,
            )?),
            None => None,
        };
        if gp.isolated {
            self.composite_group_isolated(&child, gp, &clip, mask.as_ref());
        } else {
            self.composite_group_non_isolated(&child, gp, &clip, mask.as_ref());
        }
        self.st.free.push(child);
        Ok(())
    }

    fn composite_group_isolated(
        &mut self,
        child: &Layer,
        gp: GroupPlan,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) {
        let width = self.width;
        let band_top = self.band_top;
        let parent = self.st.stack.last_mut().expect("capa padre");
        for row_abs in child.rect.y0..child.rect.y1 {
            for col in child.rect.x0..child.rect.x1 {
                let clip_a = clip.alpha_at(col, row_abs, band_top, width);
                if clip_a <= 0.0 {
                    continue;
                }
                let idx = child.index_of(col, row_abs);
                let base = idx * 4;
                let ca = child.rgba[base + 3].clamp(0.0, 1.0);
                if ca <= 0.0 {
                    continue;
                }
                let cs = [
                    (child.rgba[base] / ca).clamp(0.0, 1.0),
                    (child.rgba[base + 1] / ca).clamp(0.0, 1.0),
                    (child.rgba[base + 2] / ca).clamp(0.0, 1.0),
                ];
                let mask_a = mask.map_or(1.0, |m| m.at(col, row_abs));
                let alpha = ca * gp.alpha * mask_a * clip_a;
                if alpha > 0.0 {
                    parent.composite(col, row_abs, cs, alpha, gp.blend);
                }
            }
        }
    }

    fn composite_group_non_isolated(
        &mut self,
        child: &Layer,
        gp: GroupPlan,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) {
        let width = self.width;
        let band_top = self.band_top;
        let fast_normal = gp.blend == Blend::Normal && gp.alpha == 1.0 && gp.mask.is_none();
        let parent = self.st.stack.last_mut().expect("capa padre");
        for row_abs in child.rect.y0..child.rect.y1 {
            for col in child.rect.x0..child.rect.x1 {
                let cov = clip.alpha_at(col, row_abs, band_top, width);
                if cov <= 0.0 {
                    continue;
                }
                let idx = child.index_of(col, row_abs);
                let cbase = idx * 4;
                let ag = child.own_alpha[idx].clamp(0.0, 1.0);
                if ag <= 0.0 {
                    continue;
                }
                let pidx = parent.index_of(col, row_abs);
                let pbase = pidx * 4;
                if fast_normal {
                    let w = cov;
                    for ch in 0..4 {
                        let p0 = parent.rgba[pbase + ch];
                        let pn = child.rgba[cbase + ch];
                        parent.rgba[pbase + ch] = if w >= 1.0 {
                            pn
                        } else {
                            p0 * (1.0 - w) + pn * w
                        };
                    }
                    if parent.track_own {
                        let a = ag * w;
                        let old = parent.own_alpha[pidx];
                        parent.own_alpha[pidx] = old + a - old * a;
                    }
                } else {
                    let an = child.rgba[cbase + 3];
                    if an <= 0.0 {
                        continue;
                    }
                    let pn = [
                        child.rgba[cbase],
                        child.rgba[cbase + 1],
                        child.rgba[cbase + 2],
                    ];
                    let cn = [pn[0] / an, pn[1] / an, pn[2] / an];
                    let a0 = parent.rgba[pbase + 3];
                    let p0 = [
                        parent.rgba[pbase],
                        parent.rgba[pbase + 1],
                        parent.rgba[pbase + 2],
                    ];
                    let c0 = if a0 > 0.0 {
                        [p0[0] / a0, p0[1] / a0, p0[2] / a0]
                    } else {
                        [0.0; 3]
                    };
                    let coeff = a0 / ag - a0;
                    let c = [
                        cn[0] + (cn[0] - c0[0]) * coeff,
                        cn[1] + (cn[1] - c0[1]) * coeff,
                        cn[2] + (cn[2] - c0[2]) * coeff,
                    ];
                    let mask_a = mask.map_or(1.0, |m| m.at(col, row_abs));
                    let alpha = ag * gp.alpha * mask_a * cov;
                    if alpha > 0.0 {
                        parent.composite(col, row_abs, c, alpha, gp.blend);
                    }
                }
            }
        }
    }

    pub(super) fn render_node_direct(
        &mut self,
        node_id: NodeId,
        node_to_device: Matrix,
        inherited: &[ResolvedClip],
        in_cell: bool,
        depth: usize,
        skip_bbox: bool,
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
        let mut base_clips: Vec<ResolvedClip> = inherited.to_vec();
        if !skip_bbox && let Some(bbox) = node.bbox {
            base_clips.push(ResolvedClip {
                source: ClipSource::Rect(bbox),
                to_device: node_to_device,
                rule: FillRule::NonZero,
            });
        }
        for op in &node.ops {
            let state = scene
                .states
                .get(op_state(op).index())
                .ok_or_else(|| Error::Invalid("estado inexistente".into()))?;
            match *op {
                Op::Child {
                    node: child,
                    to_node,
                    ..
                } => {
                    if in_cell && state.blend != Blend::Normal {
                        return Err(Error::Unsupported(
                            "mezcla dentro de celda de patrón".into(),
                        ));
                    }
                    let to_mat = scene.matrices[to_node.index()];
                    if to_mat.invert().is_none() {
                        continue;
                    }
                    let child_m = to_mat.then(node_to_device);
                    let child_node = scene
                        .nodes
                        .get(child.index())
                        .ok_or_else(|| Error::Invalid("nodo hijo inexistente".into()))?;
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
                            let mut child_clips = base_clips.clone();
                            if append_state_clips(scene, state, &node_to_device, &mut child_clips) {
                                self.render_node_direct(
                                    child,
                                    child_m,
                                    &child_clips,
                                    in_cell,
                                    depth + 1,
                                    false,
                                )?;
                            }
                        }
                        Some(group) => {
                            if group.knockout {
                                return Err(Error::Unsupported("grupo knockout".into()));
                            }
                            let base_alpha = state.fill_alpha;
                            if base_alpha <= 0.0 {
                                continue;
                            }
                            let mut pop_clips = base_clips.clone();
                            let valid =
                                append_state_clips(scene, state, &node_to_device, &mut pop_clips);
                            if !valid {
                                continue;
                            }
                            if let Some(bbox) = child_node.bbox {
                                pop_clips.push(ResolvedClip {
                                    source: ClipSource::Rect(bbox),
                                    to_device: child_m,
                                    rule: FillRule::NonZero,
                                });
                            }
                            let mask = state.soft_mask.as_ref().map(|_| MaskPlan {
                                state: op_state(op),
                                node_to_device,
                            });
                            let bounds = child_node.bbox.map(|b| b.transform_bbox(&child_m));
                            let gp = GroupPlan {
                                isolated: group.isolated,
                                blend: state.blend,
                                alpha: base_alpha,
                                mask,
                                clip: CLIP_NONE,
                                bounds,
                                in_cell,
                                depth: depth as u16,
                                pair: None,
                            };
                            self.push_group_plan(&gp);
                            self.render_node_direct(child, child_m, &[], in_cell, depth + 1, true)?;
                            let clip_mask = self.clip_mask_direct(&pop_clips)?;
                            self.composite_pop(gp, clip_mask)?;
                        }
                    }
                }
                _ => {
                    let mut op_clips = base_clips.clone();
                    if !append_state_clips(scene, state, &node_to_device, &mut op_clips) {
                        continue;
                    }
                    let dctx = DrawCtx {
                        node_to_device,
                        clips: ClipInput::Direct(&op_clips),
                        in_cell,
                        depth,
                        hint: None,
                        stroke_fast: None,
                    };
                    self.draw_op(op, &dctx)?;
                }
            }
        }
        Ok(())
    }
}

fn run_band(
    scene: &Scene,
    plan: &Plan,
    view: &View,
    band_index: usize,
    st: &mut BandState,
    base: Option<&[f32]>,
    out_rgb: &mut [u8],
) -> Result<(), Error> {
    let band_h = (view.height as usize)
        .saturating_sub(band_index * plan.band_height)
        .min(plan.band_height);
    if base.is_none() && plan.bands[band_index].is_empty() {
        // Una franja sin pasos ni fondo queda transparente sobre blanco.
        out_rgb.fill(255);
        return Ok(());
    }
    st.clip_cache.clear();
    st.mask_cache.clear();
    st.batch.reset();
    st.base_ready = false;
    st.multi_broken = false;
    while let Some(layer) = st.stack.pop() {
        st.free.push(layer);
    }
    let band_top = (band_index * plan.band_height) as i32;
    let band_region = Region {
        x0: 0,
        y0: band_top,
        x1: view.width as i32,
        y1: band_top + band_h as i32,
    };
    let result = (|| -> Result<(), Error> {
        let mut root = st.free.pop().unwrap_or_default();
        root.init_isolated(band_region);
        if let Some(base) = base {
            let width = view.width as usize;
            let start = band_top as usize * width * 4;
            let len = width * band_h * 4;
            root.rgba.copy_from_slice(&base[start..start + len]);
        }
        st.stack.push(root);
        {
            let mut worker = BandWorker::new(scene, plan, view, band_index, st);
            let steps = &plan.bands[band_index];
            for &step_index in steps {
                match plan.steps[step_index as usize] {
                    Step::Draw { op, ctx, clip } => {
                        let context = &plan.contexts[ctx as usize];
                        let stroke_fast = if matches!(op, crate::scene::Op::Stroke { .. }) {
                            plan.stroke_fast.get(&step_index).map(|s| s.as_ref())
                        } else {
                            None
                        };
                        let dctx = DrawCtx {
                            node_to_device: context.node_to_device,
                            clips: ClipInput::Plan(clip),
                            in_cell: context.in_cell,
                            depth: context.depth as usize,
                            hint: Some(plan.boxes[step_index as usize]),
                            stroke_fast,
                        };
                        worker.draw_op(&op, &dctx)?;
                    }
                    Step::GroupStart { group } => {
                        worker.flush_batch();
                        worker.break_multi();
                        let gp = plan.groups[group as usize];
                        worker.push_group_plan(&gp);
                    }
                    Step::PairSwap { .. } => {
                        worker.flush_batch();
                        worker.break_multi();
                        worker.swap_pair();
                    }
                    Step::GroupEnd { group } => {
                        worker.flush_batch();
                        worker.pop_group_plan(group)?;
                    }
                }
            }
            worker.flush_batch();
        }
        let root = st.stack.pop().expect("capa raíz");
        super::canvas::band_to_rgb(&root, band_top, view.width as usize, out_rgb);
        st.free.push(root);
        Ok(())
    })();
    while let Some(layer) = st.stack.pop() {
        st.free.push(layer);
    }
    result
}

/// Coste estimado, en ns de un hilo, por debajo del cual una página de
/// rellenos lisos se dibuja entera en el hilo que llama: despertar a otros
/// hilos cuesta más de lo que ahorra.
const SMALL_PAGE_NS: u64 = 3_500_000;
const COST_PER_POINT_NS: u64 = 150;
const COST_PER_GLYPH_NS: u64 = 700;
/// Milésimas de ns por píxel de la caja de un relleno.
const COST_PER_PIXEL_MILLI_NS: u64 = 1_500;

/// Una página hecha solo de rellenos de color liso y texto, cuyo coste
/// estimado cabe en un hilo. Todo lo demás se reparte como siempre.
pub(super) fn is_small_page(scene: &Scene, plan: &Plan) -> bool {
    let mut cost_milli = 0u64;
    for (index, step) in plan.steps.iter().enumerate() {
        let Step::Draw { op, .. } = step else {
            return false;
        };
        match *op {
            Op::Fill { path, paint, .. } => {
                if !matches!(scene.paints[paint.index()], crate::scene::Paint::Rgb(_)) {
                    return false;
                }
                let points = scene.paths.get(path).map_or(0, |p| p.point_count()) as u64;
                let b = plan.boxes[index];
                let area = (b.width() as u64) * (b.height() as u64);
                cost_milli += points * COST_PER_POINT_NS * 1000 + area * COST_PER_PIXEL_MILLI_NS;
            }
            Op::Glyphs { run, .. } => {
                let glyphs = scene.runs[run.index()].glyphs.len() as u64;
                cost_milli += glyphs * COST_PER_GLYPH_NS * 1000;
            }
            _ => return false,
        }
        if cost_milli > SMALL_PAGE_NS * 1000 {
            return false;
        }
    }
    true
}

/// Bytes que suman como mucho las capas de todos los hilos.
const LAYER_BYTES: usize = 256 << 20;

/// Hilos cuyas capas caben a la vez: cada uno guarda una por nivel de grupo.
fn layer_workers(plan: &Plan, view: &View) -> usize {
    let depth = plan.groups.iter().map(|g| g.depth as usize + 1).max();
    // Color en `f32` y opacidad propia.
    let layer = view.width as usize * plan.band_height * 20;
    LAYER_BYTES / (depth.unwrap_or(1) * layer).max(1)
}

pub(super) fn render_bands(
    scene: &Scene,
    plan: &Plan,
    view: &View,
    base: Option<&[f32]>,
) -> Result<Image, Error> {
    if !plan.small {
        return render_bands_with(scene, plan, view, base, false);
    }
    let serial = super::adaptive::choose_serial();
    let start = std::time::Instant::now();
    let image = render_bands_with(scene, plan, view, base, serial);
    super::adaptive::record(serial, start.elapsed());
    image
}

fn render_bands_with(
    scene: &Scene,
    plan: &Plan,
    view: &View,
    base: Option<&[f32]>,
    serial: bool,
) -> Result<Image, Error> {
    let band_count = plan.bands.len();
    if band_count == 0 {
        return Image::new(view.width, view.height, Vec::new());
    }
    let threads = pool::thread_count().min(band_count).max(1);
    let workers = if serial {
        1
    } else {
        layer_workers(plan, view).clamp(1, threads)
    };
    let slots: Vec<Mutex<BandState>> = (0..workers)
        .map(|_| Mutex::new(BandState::default()))
        .collect();
    let stride = (view.width as usize) * plan.band_height * 3;
    let mut rgb = vec![0u8; (view.width as usize) * (view.height as usize) * 3];
    let band_slices: Vec<Mutex<&mut [u8]>> = rgb.chunks_mut(stride).map(Mutex::new).collect();
    let errors: Vec<Mutex<Option<Error>>> = (0..band_count).map(|_| Mutex::new(None)).collect();
    // Sin pasos en ninguna franja no merece la pena arrancar hilos.
    let chunk =
        if workers == 1 || (base.is_none() && plan.bands.iter().all(|steps| steps.is_empty())) {
            band_count
        } else if workers < threads {
            // El pool numera tantos hilos como trozos: no más que huecos.
            band_count.div_ceil(workers)
        } else {
            1
        };
    pool::parallel_chunks(band_count, chunk, |worker, range| {
        for band in range {
            let mut st = slots[worker].lock().unwrap();
            let mut out = band_slices[band].lock().unwrap();
            if let Err(err) = run_band(scene, plan, view, band, &mut st, base, &mut out) {
                *errors[band].lock().unwrap() = Some(err);
            }
        }
    });
    drop(band_slices);
    for slot in &errors {
        if let Some(err) = slot.lock().unwrap().take() {
            return Err(err);
        }
    }
    Image::new(view.width, view.height, rgb)
}
