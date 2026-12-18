//! Camino raíz simple con búfer de subpíxeles 4×4 por píxel.
//!
//! Para escenas opacas sin grupos ni recortes, cada subcelda de cuarto de
//! píxel acumula color premultiplicado en orden de pintado. Las marcas
//! diminutas depositan la cobertura de cada subcelda y las grandes la reparten
//! por igual; al final se promedia la rejilla para obtener el píxel.

use super::flatten::{Line, Region};
use super::glyphs::{GlyphBBoxes, GlyphCache, GlyphKey, TINY_GLYPH_MAX};
use super::plan::Plan;
use super::rect_stroke::{Corner, RectF, RectStroke, ring_coverage, ring_subcov16};
use super::tiny::{SmallGrid, SubGrid, invertible, polygon_small_grid, polygon_subgrid};
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, FillRule, Op, Paint, RunGlyph, Scene};
use crate::view::View;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const LABEL_MAX: f64 = 0.15;
pub(super) const MIN_OPS: usize = 20_000;
pub(super) const SIMPLE_BAND_HEIGHT: usize = 16;

const SUB: usize = 16;

#[inline]
fn unpack_region(b: [u16; 4]) -> Region {
    Region {
        x0: i32::from(b[0]),
        y0: i32::from(b[1]),
        x1: i32::from(b[2]),
        y1: i32::from(b[3]),
    }
}

/// Plano compacto para una escena simple: sin pasos expandidos ni contextos.
pub(super) struct SimplePlan {
    boxes: Vec<[u16; 4]>,
    bands: Vec<Vec<u32>>,
    band_height: usize,
    glyph_bbox: GlyphBBoxes,
    stroke_fast: HashMap<u32, Arc<RectStroke>>,
    node_to_device: Matrix,
}

/// Prepara el plano compacto si la escena entera es un único nodo opaco sin
/// grupos, recortes ni operaciones compuestas. Devuelve `None` si no encaja.
pub(super) fn try_prepare(scene: &Scene, view: &View) -> Result<Option<SimplePlan>, Error> {
    if scene.nodes.len() != 1 || view.width > u16::MAX as u32 || view.height > u16::MAX as u32 {
        return Ok(None);
    }
    let node = &scene.nodes[0];
    if node.group.is_some() || node.bbox.is_some() || node.ops.len() < MIN_OPS {
        return Ok(None);
    }
    for state in &scene.states {
        if state.clip.is_some()
            || state.blend != Blend::Normal
            || state.fill_alpha != 1.0
            || state.stroke_alpha != 1.0
            || state.soft_mask.is_some()
        {
            return Ok(None);
        }
    }
    if scene.paints.iter().any(|p| !matches!(p, Paint::Rgb(_))) {
        return Ok(None);
    }
    for op in &node.ops {
        let ok = match op {
            Op::Fill { path, to_node, .. } => {
                invertible(&scene.matrices[to_node.index()])
                    && scene
                        .paths
                        .get(*path)
                        .is_some_and(|p| p.segments().next().is_some())
            }
            Op::Stroke { to_node, .. } => invertible(&scene.matrices[to_node.index()]),
            Op::Glyphs { run, .. } => scene
                .runs
                .get(run.index())
                .is_some_and(|r| invertible(&r.to_node)),
            _ => false,
        };
        if !ok {
            return Ok(None);
        }
    }
    let mut want_areas = false;
    for run in &scene.runs {
        let r = run.to_node.then(view.page_to_pixel);
        let scale = r.a.abs().max(r.b.abs()).max(r.c.abs()).max(r.d.abs());
        if scale > 0.0 && scale < TINY_GLYPH_MAX {
            want_areas = true;
            break;
        }
    }
    let glyph_bbox = GlyphBBoxes::from_scene(scene, want_areas)?;
    let boxes = super::bbox::compute_simple_boxes_compact(scene, &glyph_bbox, view);
    let band_height = SIMPLE_BAND_HEIGHT;
    let band_count = (view.height as usize).div_ceil(band_height);
    let stroke_indices: Vec<usize> = node
        .ops
        .iter()
        .enumerate()
        .filter(|(_, op)| matches!(op, Op::Stroke { .. }))
        .map(|(i, _)| i)
        .collect();
    let prepared: Vec<(usize, Option<Arc<RectStroke>>)> =
        pool::parallel_map(stroke_indices.len(), |i| {
            let op_index = stroke_indices[i];
            let fast = super::plan::build_rect_stroke(
                scene,
                &node.ops[op_index],
                &view.page_to_pixel,
                false,
                false,
                band_count,
                band_height,
                view.width,
                view.height,
                None,
            );
            (op_index, fast)
        });
    let mut stroke_fast = HashMap::with_capacity(prepared.len());
    for (op_index, fast) in prepared {
        let Some(fast) = fast else {
            return Ok(None);
        };
        stroke_fast.insert(op_index as u32, fast);
    }
    if view.height > 0 && band_count == 0 {
        return Ok(None);
    }
    let bands = super::plan::route_compact_bands(&boxes, band_count, band_height);
    Ok(Some(SimplePlan {
        boxes,
        bands,
        band_height,
        glyph_bbox,
        stroke_fast,
        node_to_device: view.page_to_pixel,
    }))
}

/// Dibuja con el plano compacto de una escena simple.
pub(super) fn render_simple(scene: &Scene, plan: &SimplePlan, view: &View) -> Result<Image, Error> {
    let band_count = plan.bands.len();
    if band_count == 0 {
        return Image::new(view.width, view.height, Vec::new());
    }
    let slots: Vec<Mutex<Worker>> = (0..band_count)
        .map(|_| Mutex::new(Worker::default()))
        .collect();
    type ResultSlot = Mutex<Option<Result<Vec<u8>, Error>>>;
    let results: Vec<ResultSlot> = (0..band_count).map(|_| Mutex::new(None)).collect();
    pool::parallel_chunks(band_count, 1, |worker, range| {
        let band = range.start;
        let mut state = slots[worker].lock().unwrap();
        let result = render_simple_band(scene, plan, view, band, &mut state);
        *results[band].lock().unwrap() = Some(result);
    });
    let mut rgb = Vec::with_capacity((view.width as usize) * (view.height as usize) * 3);
    for slot in &results {
        let value = slot.lock().unwrap().take().expect("resultado de banda");
        rgb.extend_from_slice(&value?);
    }
    Image::new(view.width, view.height, rgb)
}

fn render_simple_band(
    scene: &Scene,
    plan: &SimplePlan,
    view: &View,
    band: usize,
    worker: &mut Worker,
) -> Result<Vec<u8>, Error> {
    let band_top = (band * plan.band_height) as i32;
    let band_h = (view.height as usize)
        .saturating_sub(band * plan.band_height)
        .min(plan.band_height);
    worker.reset_region(view.width as usize, band_top, band_h);
    let ops = &scene.nodes[scene.root.index()].ops;
    for &op_index in &plan.bands[band] {
        let op = &ops[op_index as usize];
        let hint = unpack_region(plan.boxes[op_index as usize]);
        if hint.is_empty() {
            continue;
        }
        match *op {
            Op::Fill {
                path,
                to_node,
                rule,
                paint,
                ..
            } => {
                let color = paint_color(scene, paint);
                let Some(data) = scene.paths.get(path) else {
                    continue;
                };
                draw_fill(
                    worker,
                    scene,
                    plan.node_to_device,
                    data,
                    to_node,
                    rule,
                    hint,
                    color,
                );
            }
            Op::Stroke { paint, .. } => {
                let Some(fast) = plan.stroke_fast.get(&op_index) else {
                    return Err(Error::Invalid("trazo sin rejilla rápida".into()));
                };
                let color = paint_color(scene, paint);
                draw_rect_stroke(worker, fast, band, color);
            }
            Op::Glyphs { run, .. } => {
                draw_glyphs(
                    worker,
                    scene,
                    &plan.glyph_bbox,
                    plan.node_to_device,
                    run,
                    hint,
                )?;
            }
            _ => return Err(Error::Invalid("operación inesperada en subpíxeles".into())),
        }
    }
    worker.flush_batch();
    Ok(worker.finish_band(view.width as usize))
}

/// Comprueba que la escena y el plan admiten el camino de subpíxeles.
pub(super) fn eligible(scene: &Scene, plan: &Plan) -> bool {
    if scene.nodes.len() != 1 || plan.contexts.len() != 1 || !plan.groups.is_empty() {
        return false;
    }
    if plan.steps.len() != scene.nodes[0].ops.len() || plan.steps.len() < MIN_OPS {
        return false;
    }
    if scene.nodes[0].group.is_some() || scene.nodes[0].bbox.is_some() {
        return false;
    }
    for state in &scene.states {
        if state.clip.is_some()
            || state.blend != Blend::Normal
            || state.fill_alpha != 1.0
            || state.stroke_alpha != 1.0
            || state.soft_mask.is_some()
        {
            return false;
        }
    }
    if scene.paints.iter().any(|p| !matches!(p, Paint::Rgb(_))) {
        return false;
    }
    for (index, step) in plan.steps.iter().enumerate() {
        let super::plan::Step::Draw { op, ctx, clip } = *step else {
            return false;
        };
        if ctx != 0 || clip != super::clip::CLIP_NONE {
            return false;
        }
        let ok = match op {
            Op::Fill { path, to_node, .. } => {
                invertible(&scene.matrices[to_node.index()])
                    && scene
                        .paths
                        .get(path)
                        .is_some_and(|p| p.segments().next().is_some())
            }
            Op::Stroke { to_node, .. } => {
                invertible(&scene.matrices[to_node.index()])
                    && plan.stroke_fast.contains_key(&(index as u32))
            }
            Op::Glyphs { run, .. } => scene
                .runs
                .get(run.index())
                .is_some_and(|r| invertible(&r.to_node)),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

pub(super) fn render(scene: &Scene, plan: &Plan, view: &View) -> Result<Image, Error> {
    let band_count = plan.bands.len();
    if band_count == 0 {
        return Image::new(view.width, view.height, Vec::new());
    }
    let slots: Vec<Mutex<Worker>> = (0..band_count)
        .map(|_| Mutex::new(Worker::default()))
        .collect();
    type ResultSlot = Mutex<Option<Result<Vec<u8>, Error>>>;
    let results: Vec<ResultSlot> = (0..band_count).map(|_| Mutex::new(None)).collect();
    pool::parallel_chunks(band_count, 1, |worker, range| {
        let band = range.start;
        let mut state = slots[worker].lock().unwrap();
        let result = render_band(scene, plan, view, band, &mut state);
        *results[band].lock().unwrap() = Some(result);
    });
    let mut rgb = Vec::with_capacity((view.width as usize) * (view.height as usize) * 3);
    for slot in &results {
        let value = slot.lock().unwrap().take().expect("resultado de banda");
        rgb.extend_from_slice(&value?);
    }
    Image::new(view.width, view.height, rgb)
}

/// Acumulador persistente de una banda: rejilla fina de color premultiplicado
/// sobre blanco opaco.
#[derive(Default)]
pub(super) struct BandBuffer {
    /// RGB premultiplicado sobre blanco opaco: cada subcelda empieza blanca.
    rgb: Vec<f32>,
    width: usize,
    band_top: i32,
    band_h: usize,
    band_region: Region,
    /// Lote de un mismo color aún sin componer cuando la banda se guarda
    /// entre bloques del camino en flujo: celda y cobertura acumulada.
    pending: Vec<(u32, f32)>,
    pending_color: Option<[f32; 3]>,
}

impl BandBuffer {
    pub(super) fn new(width: usize, band_top: i32, band_h: usize) -> Self {
        let mut band = Self::default();
        band.reset_region(width, band_top, band_h);
        band
    }

    fn reset_region(&mut self, width: usize, band_top: i32, band_h: usize) {
        self.width = width;
        self.band_top = band_top;
        self.band_h = band_h;
        self.band_region = Region {
            x0: 0,
            y0: band_top,
            x1: width as i32,
            y1: band_top + band_h as i32,
        };
        let len = self.width * band_h * SUB * 3;
        self.rgb.clear();
        self.rgb.resize(len, 1.0);
    }

    #[inline]
    fn row_ok(&self, py: i32) -> bool {
        py >= self.band_top && py < self.band_top + self.band_h as i32
    }

    #[inline]
    fn composite_sub_index(&mut self, cell: usize, color: [f32; 3], alpha: f32) {
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let base = cell * 3;
        let inv = 1.0 - a;
        self.rgb[base] = (self.rgb[base] * inv + a * color[0]).clamp(0.0, 1.0);
        self.rgb[base + 1] = (self.rgb[base + 1] * inv + a * color[1]).clamp(0.0, 1.0);
        self.rgb[base + 2] = (self.rgb[base + 2] * inv + a * color[2]).clamp(0.0, 1.0);
    }

    fn composite_pixel(&mut self, px: i32, py: i32, color: [f32; 3], alpha: f32) {
        let row = (py - self.band_top) as usize;
        let pixel = ((row * self.width) + px as usize) * SUB;
        if alpha >= 1.0 - 1e-6 {
            for sub in 0..SUB {
                let base = (pixel + sub) * 3;
                self.rgb[base] = color[0];
                self.rgb[base + 1] = color[1];
                self.rgb[base + 2] = color[2];
            }
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        for sub in 0..SUB {
            let base = (pixel + sub) * 3;
            self.rgb[base] = (self.rgb[base] * inv + a * color[0]).clamp(0.0, 1.0);
            self.rgb[base + 1] = (self.rgb[base + 1] * inv + a * color[1]).clamp(0.0, 1.0);
            self.rgb[base + 2] = (self.rgb[base + 2] * inv + a * color[2]).clamp(0.0, 1.0);
        }
    }

    /// Compone una cobertura por subpíxel de cuarto de píxel sobre la rejilla
    /// fina: cada subcelda recibe la cobertura de su subpíxel. La región y la
    /// cobertura están en coordenadas de subpíxel (píxel por 4).
    fn composite_subcoverage(
        &mut self,
        color: [f32; 3],
        region: &Region,
        coverage: &super::coverage::Coverage,
    ) {
        let width = self.width as i32;
        let bottom = self.band_top + self.band_h as i32;
        for span in coverage.spans() {
            let sy = region.y0 + span.y as i32;
            let py = sy.div_euclid(4);
            if py < self.band_top || py >= bottom {
                continue;
            }
            let sub_y = sy.rem_euclid(4) as usize;
            let sx0 = region.x0 + span.x as i32;
            for i in 0..span.len {
                let cov = coverage.alpha_of(span, i) as f32 / 65535.0;
                if cov <= 0.0 {
                    continue;
                }
                let sx = sx0 + i as i32;
                let px = sx.div_euclid(4);
                if px < 0 || px >= width {
                    continue;
                }
                let sub = sub_y * 4 + sx.rem_euclid(4) as usize;
                let row = (py - self.band_top) as usize;
                let cell = ((row * self.width) + px as usize) * SUB + sub;
                self.composite_sub_index(cell, color, cov);
            }
        }
    }

    pub(super) fn finish(&self, width: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(width * self.band_h * 3);
        let inv_sub = 1.0f32 / SUB as f32;
        for pixel in 0..width * self.band_h {
            let base = pixel * SUB * 3;
            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            for sub in 0..SUB {
                let i = base + sub * 3;
                r += self.rgb[i];
                g += self.rgb[i + 1];
                b += self.rgb[i + 2];
            }
            out.push(((r * inv_sub).clamp(0.0, 1.0) * 255.0).round() as u8);
            out.push(((g * inv_sub).clamp(0.0, 1.0) * 255.0).round() as u8);
            out.push(((b * inv_sub).clamp(0.0, 1.0) * 255.0).round() as u8);
        }
        out
    }
}

#[derive(Default)]
struct Worker {
    band: BandBuffer,
    lines: Vec<Line>,
    rasterizer: super::coverage::Rasterizer,
    coverage: super::coverage::Coverage,
    glyph_cache: GlyphCache,
    batch_cov: Vec<f32>,
    batch_color: Option<[f32; 3]>,
    batch_touched: Vec<usize>,
}

impl Worker {
    fn reset(&mut self, view: &View, plan: &Plan, band: usize) {
        let band_top = (band * plan.band_height) as i32;
        let band_h = (view.height as usize)
            .saturating_sub(band * plan.band_height)
            .min(plan.band_height);
        self.reset_region(view.width as usize, band_top, band_h);
    }

    fn reset_region(&mut self, width: usize, band_top: i32, band_h: usize) {
        self.band.reset_region(width, band_top, band_h);
        let cells = width * band_h * SUB;
        if self.batch_cov.len() < cells {
            self.batch_cov.resize(cells, 0.0);
        }
        self.batch_color = None;
        self.batch_touched.clear();
    }

    #[inline]
    fn row_ok(&self, py: i32) -> bool {
        self.band.row_ok(py)
    }

    #[inline]
    fn ensure_batch_color(&mut self, color: [f32; 3]) {
        if self.batch_color != Some(color) {
            self.flush_batch();
            self.batch_color = Some(color);
        }
    }

    #[inline]
    fn add_batch_ready(&mut self, px: i32, py: i32, sub: usize, alpha: f32) {
        if alpha <= 0.0 {
            return;
        }
        let row = (py - self.band.band_top) as usize;
        let cell = ((row * self.band.width) + px as usize) * SUB + sub;
        if self.batch_cov[cell] == 0.0 {
            self.batch_touched.push(cell);
        }
        self.batch_cov[cell] += alpha.clamp(0.0, 1.0);
    }

    /// Guarda en la banda el lote pendiente, sin componerlo, para retomarlo
    /// en el bloque siguiente igual que si no hubiera corte entre bloques.
    fn suspend_batch(&mut self) {
        self.band.pending_color = self.batch_color.take();
        let mut pending = Vec::with_capacity(self.batch_touched.len());
        for &cell in &self.batch_touched {
            // Las celdas de una banda caben de sobra en `u32`.
            pending.push((cell as u32, self.batch_cov[cell]));
            self.batch_cov[cell] = 0.0;
        }
        self.band.pending = pending;
        self.batch_touched.clear();
    }

    /// Recupera el lote que dejó `suspend_batch` en la banda activa.
    fn resume_batch(&mut self) {
        self.batch_color = self.band.pending_color.take();
        for (cell, cov) in std::mem::take(&mut self.band.pending) {
            self.batch_cov[cell as usize] = cov;
            self.batch_touched.push(cell as usize);
        }
    }

    fn flush_batch(&mut self) {
        let Some(color) = self.batch_color.take() else {
            return;
        };
        let touched = std::mem::take(&mut self.batch_touched);
        for &cell in &touched {
            let a = self.batch_cov[cell].clamp(0.0, 1.0);
            self.batch_cov[cell] = 0.0;
            self.band.composite_sub_index(cell, color, a);
        }
        self.batch_touched = touched;
        self.batch_touched.clear();
    }

    fn composite_pixel(&mut self, px: i32, py: i32, color: [f32; 3], alpha: f32) {
        if alpha <= 0.0 || px < 0 || px >= self.band.width as i32 || !self.band.row_ok(py) {
            return;
        }
        self.flush_batch();
        self.band.composite_pixel(px, py, color, alpha);
    }

    fn composite_subcoverage(
        &mut self,
        color: [f32; 3],
        region: &Region,
        coverage: &super::coverage::Coverage,
    ) {
        self.flush_batch();
        self.band.composite_subcoverage(color, region, coverage);
    }

    #[allow(clippy::too_many_arguments)]
    fn composite_rect(
        &mut self,
        px: i32,
        py: i32,
        x0: f64,
        x1: f64,
        y0: f64,
        y1: f64,
        density: f64,
        color: [f32; 3],
    ) {
        let pxf = px as f64;
        let pyf = py as f64;
        if x1 <= pxf || x0 >= pxf + 1.0 || y1 <= pyf || y0 >= pyf + 1.0 || density <= 0.0 {
            return;
        }
        let mut ox = [0.0f64; 4];
        let mut oy = [0.0f64; 4];
        for i in 0..4 {
            let ax = pxf + i as f64 * 0.25;
            ox[i] = (x1.min(ax + 0.25) - x0.max(ax)).max(0.0);
            let ay = pyf + i as f64 * 0.25;
            oy[i] = (y1.min(ay + 0.25) - y0.max(ay)).max(0.0);
        }
        self.ensure_batch_color(color);
        for (iy, &oyv) in oy.iter().enumerate() {
            if oyv <= 0.0 {
                continue;
            }
            for (ix, &oxv) in ox.iter().enumerate() {
                if oxv <= 0.0 {
                    continue;
                }
                let cov = (oxv * oyv * density * 16.0).clamp(0.0, 1.0) as f32;
                if cov > 0.0 {
                    self.add_batch_ready(px, py, iy * 4 + ix, cov);
                }
            }
        }
    }

    fn finish_band(&self, width: usize) -> Vec<u8> {
        self.band.finish(width)
    }
}

fn paint_color(scene: &Scene, paint: crate::scene::PaintId) -> [f32; 3] {
    match &scene.paints[paint.index()] {
        Paint::Rgb(c) => [
            c[0].clamp(0.0, 1.0),
            c[1].clamp(0.0, 1.0),
            c[2].clamp(0.0, 1.0),
        ],
        Paint::Tiling(_) => [0.0, 0.0, 0.0],
    }
}

fn render_band(
    scene: &Scene,
    plan: &Plan,
    view: &View,
    band: usize,
    worker: &mut Worker,
) -> Result<Vec<u8>, Error> {
    worker.reset(view, plan, band);
    let context = &plan.contexts[0];
    let steps = &plan.bands[band];
    for &step_index in steps {
        let super::plan::Step::Draw { op, .. } = plan.steps[step_index as usize] else {
            continue;
        };
        let hint = plan.boxes[step_index as usize];
        if hint.is_empty() {
            continue;
        }
        match op {
            Op::Fill {
                path,
                to_node,
                rule,
                paint,
                ..
            } => {
                let color = paint_color(scene, paint);
                let Some(data) = scene.paths.get(path) else {
                    continue;
                };
                draw_fill(
                    worker,
                    scene,
                    context.node_to_device,
                    data,
                    to_node,
                    rule,
                    hint,
                    color,
                );
            }
            Op::Stroke {
                path,
                to_node,
                style,
                paint,
                ..
            } => {
                let Some(fast) = plan.stroke_fast.get(&step_index) else {
                    return Err(Error::Invalid("trazo sin rejilla rápida".into()));
                };
                let color = paint_color(scene, paint);
                let _ = (path, to_node, style);
                draw_rect_stroke(worker, fast, band, color);
            }
            Op::Glyphs { run, .. } => {
                draw_glyphs(
                    worker,
                    scene,
                    &plan.glyph_bbox,
                    context.node_to_device,
                    run,
                    hint,
                )?;
            }
            _ => return Err(Error::Invalid("operación inesperada en subpíxeles".into())),
        }
    }
    worker.flush_batch();
    Ok(worker.finish_band(view.width as usize))
}

#[allow(clippy::too_many_arguments)]
fn draw_fill(
    worker: &mut Worker,
    scene: &Scene,
    node_to_device: Matrix,
    data: crate::scene::PathRef<'_>,
    to_node: crate::scene::MatrixId,
    rule: FillRule,
    hint: Region,
    color: [f32; 3],
) {
    let to_mat = scene.matrices[to_node.index()];
    let m = to_mat.then(node_to_device);
    let region = super::canvas::intersect(worker.band.band_region, hint);
    if region.is_empty() {
        return;
    }
    if rule == FillRule::NonZero {
        let m4 = m.then(Matrix::scale(4.0, 4.0));
        if let Some(grid) = polygon_small_grid(data, &m4, rule) {
            draw_small_grid(worker, &grid, color);
            return;
        }
        if region.width() <= 4
            && region.height() <= 4
            && let Some(grid) = polygon_subgrid(data, &m4, rule)
        {
            draw_subgrid(worker, &grid, color);
            return;
        }
    }
    super::flatten::flatten(data, &m, &region, &mut worker.lines);
    worker
        .rasterizer
        .fill(&worker.lines, rule, &region, &mut worker.coverage);
    let coverage = std::mem::take(&mut worker.coverage);
    draw_coverage(worker, &coverage, &region, color);
    worker.coverage = coverage;
}

fn draw_small_grid(worker: &mut Worker, grid: &SmallGrid, color: [f32; 3]) {
    worker.ensure_batch_color(color);
    for row in 0..grid.height {
        let sy = grid.oy + row as i32;
        let py = sy.div_euclid(4);
        if !worker.row_ok(py) {
            continue;
        }
        let sub_y = sy.rem_euclid(4) as usize;
        for col in 0..grid.width {
            let cov = grid.cells[row][col];
            if cov <= 0.0 {
                continue;
            }
            let sx = grid.ox + col as i32;
            let px = sx.div_euclid(4);
            if px < 0 || px >= worker.band.width as i32 {
                continue;
            }
            let sub = sub_y * 4 + sx.rem_euclid(4) as usize;
            worker.add_batch_ready(px, py, sub, cov);
        }
    }
}

fn draw_subgrid(worker: &mut Worker, grid: &SubGrid, color: [f32; 3]) {
    worker.ensure_batch_color(color);
    for row in 0..grid.height {
        let sy = grid.oy + row as i32;
        let py = sy.div_euclid(4);
        if !worker.row_ok(py) {
            continue;
        }
        let sub_y = sy.rem_euclid(4) as usize;
        for col in 0..grid.width {
            let cov = grid.cells[row][col];
            if cov <= 0.0 {
                continue;
            }
            let sx = grid.ox + col as i32;
            let px = sx.div_euclid(4);
            if px < 0 || px >= worker.band.width as i32 {
                continue;
            }
            let sub = sub_y * 4 + sx.rem_euclid(4) as usize;
            worker.add_batch_ready(px, py, sub, cov);
        }
    }
}

fn draw_coverage(
    worker: &mut Worker,
    coverage: &super::coverage::Coverage,
    region: &Region,
    color: [f32; 3],
) {
    for span in coverage.spans() {
        let py = region.y0 + span.y as i32;
        let col0 = region.x0 + span.x as i32;
        for i in 0..span.len {
            let cov = coverage.alpha_of(span, i) as f32 / 65535.0;
            if cov > 0.0 {
                worker.composite_pixel(col0 + i as i32, py, color, cov);
            }
        }
    }
}

fn draw_rect_stroke(worker: &mut Worker, fast: &RectStroke, band: usize, color: [f32; 3]) {
    worker.ensure_batch_color(color);
    let r = fast.half_width;
    let r4 = r * 4.0;
    let cut = fast.corner != Corner::Miter && r >= 0.08;
    let region = worker.band.band_region;
    let rx0 = region.x0 as f64;
    let rx1 = region.x1 as f64;
    let ry0 = region.y0 as f64;
    let ry1 = region.y1 as f64;
    for rect in &fast.bands[band] {
        let ox0 = f64::from(rect.x0) - r;
        let ox1 = f64::from(rect.x1) + r;
        let oy0 = f64::from(rect.y0) - r;
        let oy1 = f64::from(rect.y1) + r;
        if oy1 <= ry0 || oy0 >= ry1 || ox1 <= rx0 || ox0 >= rx1 {
            continue;
        }
        let srect = RectF {
            x0: (f64::from(rect.x0) * 4.0) as f32,
            y0: (f64::from(rect.y0) * 4.0) as f32,
            x1: (f64::from(rect.x1) * 4.0) as f32,
            y1: (f64::from(rect.y1) * 4.0) as f32,
        };
        let py0 = (oy0.floor() as i64).max(region.y0 as i64) as i32;
        let py1 = ((oy1.ceil() as i64) - 1).min(region.y1 as i64 - 1) as i32;
        if py0 > py1 {
            continue;
        }
        let px0 = (ox0.floor() as i64).max(region.x0 as i64) as i32;
        let px1 = ((ox1.ceil() as i64) - 1).min(region.x1 as i64 - 1) as i32;
        if px0 > px1 {
            continue;
        }
        let ix0 = f64::from(rect.x0) + r;
        let ix1 = f64::from(rect.x1) - r;
        let iy0 = f64::from(rect.y0) + r;
        let iy1 = f64::from(rect.y1) - r;
        let has_hole = ix1 > ix0 && iy1 > iy0;
        let cx0 = f64::from(rect.x0);
        let cx1 = f64::from(rect.x1);
        let cy0 = f64::from(rect.y0);
        let cy1 = f64::from(rect.y1);
        for py in py0..=py1 {
            let pyf = py as f64;
            if has_hole && pyf >= iy0 && pyf + 1.0 <= iy1 {
                for px in px0..=px1 {
                    let pxf = px as f64;
                    if pxf >= ix0 && pxf + 1.0 <= ix1 {
                        continue;
                    }
                    add_ring_pixel(worker, rect, &srect, r, r4, fast.corner, cut, px, py, color);
                }
                continue;
            }
            let near_y0 = cut && pyf < cy0 && pyf + 1.0 > cy0 - r;
            let near_y1 = cut && pyf < cy1 + r && pyf + 1.0 > cy1;
            for px in px0..=px1 {
                let pxf = px as f64;
                if has_hole && pxf >= ix0 && pxf + 1.0 <= ix1 && pyf >= iy0 && pyf + 1.0 <= iy1 {
                    continue;
                }
                let near_x0 = pxf < cx0 && pxf + 1.0 > cx0 - r;
                let near_x1 = pxf < cx1 + r && pxf + 1.0 > cx1;
                let near_corner =
                    (near_y0 && (near_x0 || near_x1)) || (near_y1 && (near_x0 || near_x1));
                add_ring_pixel_corner(
                    worker,
                    rect,
                    &srect,
                    r,
                    r4,
                    fast.corner,
                    near_corner,
                    px,
                    py,
                    color,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn add_ring_pixel(
    worker: &mut Worker,
    rect: &RectF,
    _srect: &RectF,
    r: f64,
    _r4: f64,
    _corner: Corner,
    _cut: bool,
    px: i32,
    py: i32,
    color: [f32; 3],
) {
    let _ = color;
    let sub = ring_subcov16(rect, r, px, py);
    for (index, &cov) in sub.iter().enumerate() {
        if cov > 0.0 {
            worker.add_batch_ready(px, py, index, cov);
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn add_ring_pixel_corner(
    worker: &mut Worker,
    rect: &RectF,
    srect: &RectF,
    r: f64,
    r4: f64,
    corner: Corner,
    near_corner: bool,
    px: i32,
    py: i32,
    color: [f32; 3],
) {
    let sub = if near_corner {
        pixel_subcov16(srect, r4, corner, px, py, true)
    } else {
        ring_subcov16(rect, r, px, py)
    };
    let _ = color;
    for (index, &cov) in sub.iter().enumerate() {
        if cov > 0.0 {
            worker.add_batch_ready(px, py, index, cov);
        }
    }
}

#[inline]
fn pixel_subcov16(rect: &RectF, r4: f64, corner: Corner, px: i32, py: i32, cut: bool) -> [f32; 16] {
    let sx = px * 4;
    let sy = py * 4;
    let mut out = [0.0f32; 16];
    for j in 0..4 {
        for i in 0..4 {
            out[j * 4 + i] =
                ring_coverage(rect, r4, corner, sx + i as i32, sy + j as i32, cut) as f32;
        }
    }
    out
}

fn draw_glyphs(
    worker: &mut Worker,
    scene: &Scene,
    glyph_bbox: &GlyphBBoxes,
    node_to_device: Matrix,
    run_id: crate::scene::RunId,
    hint: Region,
) -> Result<(), Error> {
    let run = &scene.runs[run_id.index()];
    let start = run.glyphs.start as usize;
    let end = run.glyphs.end as usize;
    if start >= end {
        return Ok(());
    }
    let color = paint_color(scene, run.paint);
    let r = run.to_node.then(node_to_device);
    let region = super::canvas::intersect(worker.band.band_region, hint);
    if region.is_empty() {
        return Ok(());
    }
    if r.b == 0.0 && r.c == 0.0 && glyph_bbox.has_areas() {
        let scale_px = r.a.abs().max(r.d.abs());
        if scale_px > 0.0 && scale_px < TINY_GLYPH_MAX {
            if scale_px < LABEL_MAX {
                draw_label_run(
                    worker,
                    glyph_bbox,
                    &scene.glyphs[start..end],
                    &r,
                    region,
                    color,
                );
            } else {
                draw_tiny_glyphs(
                    worker,
                    glyph_bbox,
                    &scene.glyphs[start..end],
                    &r,
                    region,
                    color,
                );
            }
            return Ok(());
        }
    }
    for &item in &scene.glyphs[start..end] {
        draw_one_glyph(worker, item, &r, color, &region)?;
    }
    Ok(())
}

fn draw_label_run(
    worker: &mut Worker,
    tables: &GlyphBBoxes,
    items: &[RunGlyph],
    r: &Matrix,
    region: Region,
    color: [f32; 3],
) {
    let mut area_em = 0.0f64;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &item in items {
        let Some(info) = tables.area(item.glyph) else {
            continue;
        };
        let a = f64::from(info.area_em);
        if a <= 0.0 {
            continue;
        }
        area_em += a;
        let x = f64::from(item.x);
        let b = info.bbox;
        min_x = min_x.min(x + b.x0());
        max_x = max_x.max(x + b.x1());
        min_y = min_y.min(b.y0());
        max_y = max_y.max(b.y1());
    }
    if area_em <= 0.0 || max_x <= min_x || max_y <= min_y {
        return;
    }
    let bx0 = r.a * min_x + r.e;
    let bx1 = r.a * max_x + r.e;
    let (dxl, dxr) = if bx0 <= bx1 { (bx0, bx1) } else { (bx1, bx0) };
    let by0 = r.d * min_y + r.f;
    let by1 = r.d * max_y + r.f;
    let (dyt, dyb) = if by0 <= by1 { (by0, by1) } else { (by1, by0) };
    let px0 = (dxl.floor() as i64).max(region.x0 as i64) as i32;
    let px1 = ((dxr.ceil() as i64) - 1).min(region.x1 as i64 - 1) as i32;
    let py0 = (dyt.floor() as i64).max(region.y0 as i64) as i32;
    let py1 = ((dyb.ceil() as i64) - 1).min(region.y1 as i64 - 1) as i32;
    let density = area_em / ((max_x - min_x) * (max_y - min_y));
    worker.ensure_batch_color(color);
    for py in py0..=py1 {
        for px in px0..=px1 {
            worker.composite_rect(px, py, dxl, dxr, dyt, dyb, density, color);
        }
    }
}

fn draw_tiny_glyphs(
    worker: &mut Worker,
    tables: &GlyphBBoxes,
    items: &[RunGlyph],
    r: &Matrix,
    region: Region,
    color: [f32; 3],
) {
    let sx = r.a.abs();
    let sy = r.d.abs();
    worker.ensure_batch_color(color);
    for &item in items {
        let Some(info) = tables.area(item.glyph) else {
            continue;
        };
        if info.area_em <= 0.0 {
            continue;
        }
        let bbox = info.bbox;
        let max_dev = (bbox.width() * sx).max(bbox.height() * sy);
        let (cells, g): (&[f32], usize) = if max_dev >= 0.45 {
            (&info.cells8, 8)
        } else if max_dev >= 0.20 {
            (&info.cells4, 4)
        } else {
            (&info.cells2, 2)
        };
        let cw = bbox.width() / g as f64;
        let ch = bbox.height() / g as f64;
        let cell_area = cw * ch;
        let item_x = f64::from(item.x);
        for gy in 0..g {
            let ya = bbox.y0() + gy as f64 * ch;
            let dy0 = r.d * ya + r.f;
            let dy1 = r.d * (ya + ch) + r.f;
            let (dyt, dyb) = if dy0 <= dy1 { (dy0, dy1) } else { (dy1, dy0) };
            let py0 = (dyt.floor() as i64).max(region.y0 as i64) as i32;
            let py1 = ((dyb.ceil() as i64) - 1).min(region.y1 as i64 - 1) as i32;
            if py0 > py1 {
                continue;
            }
            for gx in 0..g {
                let area_em = f64::from(cells[gy * g + gx]);
                if area_em <= 0.0 {
                    continue;
                }
                let xa = bbox.x0() + gx as f64 * cw;
                let dx0 = r.a * (item_x + xa) + r.e;
                let dx1 = r.a * (item_x + xa + cw) + r.e;
                let (dxl, dxr) = if dx0 <= dx1 { (dx0, dx1) } else { (dx1, dx0) };
                let px0 = (dxl.floor() as i64).max(region.x0 as i64) as i32;
                let px1 = ((dxr.ceil() as i64) - 1).min(region.x1 as i64 - 1) as i32;
                if px0 > px1 {
                    continue;
                }
                let density = area_em / cell_area;
                for py in py0..=py1 {
                    for px in px0..=px1 {
                        worker.composite_rect(px, py, dxl, dxr, dyt, dyb, density, color);
                    }
                }
            }
        }
    }
}

fn draw_one_glyph(
    worker: &mut Worker,
    item: RunGlyph,
    r: &Matrix,
    color: [f32; 3],
    base_region: &Region,
) -> Result<(), Error> {
    let key = GlyphKey::new(item.glyph, r);
    let cached = worker.glyph_cache.get(key)?;
    let Some(bbox) = cached.bbox else {
        return Ok(());
    };
    let x = f64::from(item.x);
    let tx = x * r.a + r.e;
    let ty = x * r.b + r.f;
    let translated = Rect::new(
        bbox.x0() + tx,
        bbox.y0() + ty,
        bbox.x1() + tx,
        bbox.y1() + ty,
    );
    let gbox = super::canvas::pixel_box(translated, worker.band.width as u32, u32::MAX);
    let region = super::canvas::intersect(*base_region, gbox);
    if region.is_empty() {
        return Ok(());
    }
    let region_sub = Region {
        x0: region.x0 * 4,
        y0: region.y0 * 4,
        x1: region.x1 * 4,
        y1: region.y1 * 4,
    };
    worker.lines.clear();
    for edge in &cached.edges {
        let p0 = Point::new(
            (f64::from(edge.x0) + tx) * 4.0,
            (f64::from(edge.y0) + ty) * 4.0,
        );
        let p1 = Point::new(
            (f64::from(edge.x1) + tx) * 4.0,
            (f64::from(edge.y1) + ty) * 4.0,
        );
        super::flatten::emit_clipped(p0, p1, &region_sub, &mut worker.lines);
    }
    if worker.lines.is_empty() {
        return Ok(());
    }
    worker.rasterizer.fill(
        &worker.lines,
        FillRule::NonZero,
        &region_sub,
        &mut worker.coverage,
    );
    let coverage = std::mem::take(&mut worker.coverage);
    worker.composite_subcoverage(color, &region_sub, &coverage);
    worker.coverage = coverage;
    Ok(())
}

/// Rejilla de bandas de un hilo en el camino en flujo. Cada banda conserva su
/// color acumulado entre bloques; el lote de cobertura se vuelca al final de
/// cada bloque, así que el búfer de lote se comparte entre bandas.
pub(super) struct StreamBands {
    scratch: Worker,
    /// Bandas de este hilo; cada una se reserva la primera vez que se pinta.
    bands: Vec<Option<BandBuffer>>,
    first: usize,
    width: usize,
    height: usize,
    band_height: usize,
}

impl StreamBands {
    pub(super) fn new(view: &View, first: usize, end: usize, band_height: usize) -> Self {
        let width = view.width as usize;
        let scratch = Worker {
            batch_cov: vec![0.0; width * band_height * SUB],
            ..Worker::default()
        };
        Self {
            scratch,
            bands: (first..end).map(|_| None).collect(),
            first,
            width,
            height: view.height as usize,
            band_height,
        }
    }

    /// Banda blanca nueva para el índice global `band`.
    fn blank_band(&self, band: usize) -> BandBuffer {
        let top = band * self.band_height;
        let rows = self.height.saturating_sub(top).min(self.band_height);
        BandBuffer::new(self.width, top as i32, rows)
    }

    /// Aplica las operaciones de un bloque a las bandas de este hilo. El
    /// reparto `offsets`/`band_ops` da, para cada banda, los índices de las
    /// operaciones que la tocan en el orden original.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_chunk(
        &mut self,
        scene: &Scene,
        ops: &[Op],
        boxes: &[Region],
        glyph_bbox: &GlyphBBoxes,
        strokes: &[Option<Arc<RectStroke>>],
        view: &View,
        offsets: &[u32],
        band_ops: &[u32],
        path_override: Option<(crate::scene::PathId, &crate::scene::PathData)>,
    ) -> Result<(), Error> {
        for slot in 0..self.bands.len() {
            let band = self.first + slot;
            let start = offsets[band] as usize;
            let end = offsets[band + 1] as usize;
            if start == end {
                continue;
            }
            if self.bands[slot].is_none() {
                self.bands[slot] = Some(self.blank_band(band));
            }
            let Some(buffer) = self.bands[slot].as_mut() else {
                continue;
            };
            std::mem::swap(&mut self.scratch.band, buffer);
            self.scratch.resume_batch();
            let result = self.draw_band_ops(
                scene,
                ops,
                boxes,
                glyph_bbox,
                strokes,
                view,
                band,
                &band_ops[start..end],
                path_override,
            );
            self.scratch.suspend_batch();
            if let Some(buffer) = self.bands[slot].as_mut() {
                std::mem::swap(&mut self.scratch.band, buffer);
            }
            result?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_band_ops(
        &mut self,
        scene: &Scene,
        ops: &[Op],
        boxes: &[Region],
        glyph_bbox: &GlyphBBoxes,
        strokes: &[Option<Arc<RectStroke>>],
        view: &View,
        band: usize,
        indices: &[u32],
        path_override: Option<(crate::scene::PathId, &crate::scene::PathData)>,
    ) -> Result<(), Error> {
        let worker = &mut self.scratch;
        for &raw_index in indices {
            let op_index = raw_index as usize;
            let hint = boxes[op_index];
            match *ops
                .get(op_index)
                .ok_or(Error::Invalid("índice fuera de rango".into()))?
            {
                Op::Fill {
                    path,
                    to_node,
                    rule,
                    paint,
                    ..
                } => {
                    let color = paint_color(scene, paint);
                    let data = match path_override {
                        Some((pid, data)) if pid == path => data.path_ref(),
                        _ => match scene.paths.get(path) {
                            Some(data) => data,
                            None => continue,
                        },
                    };
                    draw_fill(
                        worker,
                        scene,
                        view.page_to_pixel,
                        data,
                        to_node,
                        rule,
                        hint,
                        color,
                    );
                }
                Op::Stroke { paint, .. } => {
                    let Some(Some(fast)) = strokes.get(op_index) else {
                        return Err(Error::Invalid("trazo sin rejilla rápida".into()));
                    };
                    let color = paint_color(scene, paint);
                    draw_rect_stroke(worker, fast, band, color);
                }
                Op::Glyphs { run, .. } => {
                    draw_glyphs(worker, scene, glyph_bbox, view.page_to_pixel, run, hint)?;
                }
                _ => return Err(Error::Invalid("operación inesperada en subpíxeles".into())),
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Vec<(usize, Vec<u8>)> {
        let mut out = Vec::with_capacity(self.bands.len());
        for slot in 0..self.bands.len() {
            let band = self.first + slot;
            let mut buffer = match self.bands[slot].take() {
                Some(buffer) => buffer,
                None => self.blank_band(band),
            };
            std::mem::swap(&mut self.scratch.band, &mut buffer);
            self.scratch.resume_batch();
            self.scratch.flush_batch();
            let bytes = self.scratch.band.finish(self.width);
            std::mem::swap(&mut self.scratch.band, &mut buffer);
            out.push((self.first + slot, bytes));
        }
        out
    }
}
