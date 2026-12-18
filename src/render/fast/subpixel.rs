//! Camino raíz simple con búfer de subpíxeles 4×4 por píxel.
//!
//! Para escenas opacas sin grupos ni recortes, cada subcelda de cuarto de
//! píxel acumula color premultiplicado en orden de pintado. Las marcas
//! diminutas depositan la cobertura de cada subcelda y las grandes la reparten
//! por igual; al final se promedia la rejilla para obtener el píxel.

use super::flatten::{Line, Region};
use super::glyphs::{GlyphCache, GlyphKey, TINY_GLYPH_MAX, emit_translated};
use super::plan::Plan;
use super::rect_stroke::{Corner, RectF, RectStroke, ring_coverage, ring_subcov16};
use super::tiny::{SubGrid, invertible, polygon_subgrid};
use crate::error::Error;
use crate::geom::{Matrix, Rect};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, FillRule, Op, Paint, RunGlyph, Scene};
use crate::view::View;
use std::sync::Mutex;

const LABEL_MAX: f64 = 0.15;
const MIN_OPS: usize = 20_000;

const SUB: usize = 16;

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

#[derive(Default)]
struct Worker {
    rgba: Vec<f32>,
    width: usize,
    band_top: i32,
    band_h: usize,
    band_region: Region,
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
        self.width = view.width as usize;
        let band_top = (band * plan.band_height) as i32;
        let band_h = (view.height as usize)
            .saturating_sub(band * plan.band_height)
            .min(plan.band_height);
        self.band_top = band_top;
        self.band_h = band_h;
        self.band_region = Region {
            x0: 0,
            y0: band_top,
            x1: view.width as i32,
            y1: band_top + band_h as i32,
        };
        let len = self.width * band_h * SUB * 4;
        self.rgba.clear();
        self.rgba.resize(len, 0.0);
        let cells = self.width * band_h * SUB;
        if self.batch_cov.len() < cells {
            self.batch_cov.resize(cells, 0.0);
        }
        self.batch_color = None;
        self.batch_touched.clear();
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
        let base = cell * 4;
        let old_a = self.rgba[base + 3];
        let ar = (old_a + a - old_a * a).clamp(0.0, 1.0);
        let inv = 1.0 - a;
        self.rgba[base] = (self.rgba[base] * inv + a * color[0]).clamp(0.0, ar);
        self.rgba[base + 1] = (self.rgba[base + 1] * inv + a * color[1]).clamp(0.0, ar);
        self.rgba[base + 2] = (self.rgba[base + 2] * inv + a * color[2]).clamp(0.0, ar);
        self.rgba[base + 3] = ar;
    }

    #[inline]
    fn add_batch(&mut self, px: i32, py: i32, sub: usize, color: [f32; 3], alpha: f32) {
        if alpha <= 0.0 || px < 0 || px >= self.width as i32 || !self.row_ok(py) {
            return;
        }
        if self.batch_color != Some(color) {
            self.flush_batch();
            self.batch_color = Some(color);
        }
        let row = (py - self.band_top) as usize;
        let cell = ((row * self.width) + px as usize) * SUB + sub;
        if self.batch_cov[cell] == 0.0 {
            self.batch_touched.push(cell);
        }
        self.batch_cov[cell] += alpha.clamp(0.0, 1.0);
    }

    fn flush_batch(&mut self) {
        let Some(color) = self.batch_color.take() else {
            return;
        };
        let touched = std::mem::take(&mut self.batch_touched);
        for &cell in &touched {
            let a = self.batch_cov[cell].clamp(0.0, 1.0);
            self.batch_cov[cell] = 0.0;
            self.composite_sub_index(cell, color, a);
        }
        self.batch_touched = touched;
        self.batch_touched.clear();
    }

    fn composite_pixel(&mut self, px: i32, py: i32, color: [f32; 3], alpha: f32) {
        if alpha <= 0.0 || px < 0 || px >= self.width as i32 || !self.row_ok(py) {
            return;
        }
        self.flush_batch();
        let row = (py - self.band_top) as usize;
        let pixel = ((row * self.width) + px as usize) * SUB;
        if alpha >= 1.0 - 1e-6 {
            for sub in 0..SUB {
                let base = (pixel + sub) * 4;
                self.rgba[base] = color[0];
                self.rgba[base + 1] = color[1];
                self.rgba[base + 2] = color[2];
                self.rgba[base + 3] = 1.0;
            }
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        for sub in 0..SUB {
            let base = (pixel + sub) * 4;
            let old_a = self.rgba[base + 3];
            let ar = (old_a + a - old_a * a).clamp(0.0, 1.0);
            self.rgba[base] = (self.rgba[base] * inv + a * color[0]).clamp(0.0, ar);
            self.rgba[base + 1] = (self.rgba[base + 1] * inv + a * color[1]).clamp(0.0, ar);
            self.rgba[base + 2] = (self.rgba[base + 2] * inv + a * color[2]).clamp(0.0, ar);
            self.rgba[base + 3] = ar;
        }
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
                    self.add_batch(px, py, iy * 4 + ix, color, cov);
                }
            }
        }
    }

    fn finish_band(&self, width: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(width * self.band_h * 3);
        let inv_sub = 1.0f32 / SUB as f32;
        for pixel in 0..width * self.band_h {
            let base = pixel * SUB * 4;
            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            let mut a = 0.0f32;
            for sub in 0..SUB {
                let i = base + sub * 4;
                r += self.rgba[i];
                g += self.rgba[i + 1];
                b += self.rgba[i + 2];
                a += self.rgba[i + 3];
            }
            let alpha = (a * inv_sub).clamp(0.0, 1.0);
            let white = 1.0 - alpha;
            out.push(((r * inv_sub + white).clamp(0.0, 1.0) * 255.0).round() as u8);
            out.push(((g * inv_sub + white).clamp(0.0, 1.0) * 255.0).round() as u8);
            out.push(((b * inv_sub + white).clamp(0.0, 1.0) * 255.0).round() as u8);
        }
        out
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
                draw_fill(
                    worker,
                    scene,
                    context.node_to_device,
                    path,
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
                draw_glyphs(worker, scene, plan, context.node_to_device, run, hint)?;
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
    path: crate::scene::PathId,
    to_node: crate::scene::MatrixId,
    rule: FillRule,
    hint: Region,
    color: [f32; 3],
) {
    let to_mat = scene.matrices[to_node.index()];
    let m = to_mat.then(node_to_device);
    let Some(data) = scene.paths.get(path) else {
        return;
    };
    let region = super::canvas::intersect(worker.band_region, hint);
    if region.is_empty() {
        return;
    }
    if region.width() <= 4
        && region.height() <= 4
        && rule == FillRule::NonZero
        && let Some(grid) = polygon_subgrid(data, &m.then(Matrix::scale(4.0, 4.0)), rule)
    {
        draw_subgrid(worker, &grid, color);
        return;
    }
    super::flatten::flatten(data, &m, &region, &mut worker.lines);
    worker
        .rasterizer
        .fill(&worker.lines, rule, &region, &mut worker.coverage);
    let coverage = std::mem::take(&mut worker.coverage);
    draw_coverage(worker, &coverage, &region, color);
    worker.coverage = coverage;
}

fn draw_subgrid(worker: &mut Worker, grid: &SubGrid, color: [f32; 3]) {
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
            let sub = sub_y * 4 + sx.rem_euclid(4) as usize;
            worker.add_batch(px, py, sub, color, cov);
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
    let r = fast.half_width;
    let r4 = r * 4.0;
    let cut = fast.corner != Corner::Miter && r >= 0.08;
    let region = worker.band_region;
    let rx0 = region.x0 as f64;
    let rx1 = region.x1 as f64;
    let ry0 = region.y0 as f64;
    let ry1 = region.y1 as f64;
    for rect in &fast.bands[band] {
        let ox0 = rect.x0 - r;
        let ox1 = rect.x1 + r;
        let oy0 = rect.y0 - r;
        let oy1 = rect.y1 + r;
        if oy1 <= ry0 || oy0 >= ry1 || ox1 <= rx0 || ox0 >= rx1 {
            continue;
        }
        let srect = RectF {
            x0: rect.x0 * 4.0,
            y0: rect.y0 * 4.0,
            x1: rect.x1 * 4.0,
            y1: rect.y1 * 4.0,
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
        for py in py0..=py1 {
            for px in px0..=px1 {
                let sub = if cut {
                    pixel_subcov16(&srect, r4, fast.corner, px, py, cut)
                } else {
                    ring_subcov16(rect, r, px, py)
                };
                for (index, &cov) in sub.iter().enumerate() {
                    if cov > 0.0 {
                        worker.add_batch(px, py, index, color, cov);
                    }
                }
            }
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
    plan: &Plan,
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
    let region = super::canvas::intersect(worker.band_region, hint);
    if region.is_empty() {
        return Ok(());
    }
    if r.b == 0.0 && r.c == 0.0 && plan.glyph_bbox.has_areas() {
        let scale_px = r.a.abs().max(r.d.abs());
        if scale_px > 0.0 && scale_px < TINY_GLYPH_MAX {
            if scale_px < LABEL_MAX {
                draw_label_run(worker, plan, &scene.glyphs[start..end], &r, region, color);
            } else {
                draw_tiny_glyphs(worker, plan, &scene.glyphs[start..end], &r, region, color);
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
    plan: &Plan,
    items: &[RunGlyph],
    r: &Matrix,
    region: Region,
    color: [f32; 3],
) {
    let tables = &plan.glyph_bbox;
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
    for py in py0..=py1 {
        for px in px0..=px1 {
            worker.composite_rect(px, py, dxl, dxr, dyt, dyb, density, color);
        }
    }
}

fn draw_tiny_glyphs(
    worker: &mut Worker,
    plan: &Plan,
    items: &[RunGlyph],
    r: &Matrix,
    region: Region,
    color: [f32; 3],
) {
    let tables = &plan.glyph_bbox;
    let sx = r.a.abs();
    let sy = r.d.abs();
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
    let gbox = super::canvas::pixel_box(translated, worker.width as u32, u32::MAX);
    let region = super::canvas::intersect(*base_region, gbox);
    if region.is_empty() {
        return Ok(());
    }
    emit_translated(&cached, tx, ty, &region, &mut worker.lines);
    if worker.lines.is_empty() {
        return Ok(());
    }
    worker.rasterizer.fill(
        &worker.lines,
        FillRule::NonZero,
        &region,
        &mut worker.coverage,
    );
    let coverage = std::mem::take(&mut worker.coverage);
    draw_coverage(worker, &coverage, &region, color);
    worker.coverage = coverage;
    Ok(())
}
