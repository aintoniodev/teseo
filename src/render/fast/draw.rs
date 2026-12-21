//! Ejecución de las operaciones de dibujo de una banda.

use super::band::BandWorker;
use super::canvas::intersect;
use super::clip::{CLIP_NONE, ClipMask, ResolvedClip};
use super::coverage::Coverage;
use super::flatten::Region;
use super::glyphs::{GlyphKey, TINY_GLYPH_MAX, emit_translated};
use super::mask::MaskData;
use super::rect_stroke::{Corner, RectF, RectStroke, ring_coverage, ring_subcov};
use super::tiny::{composite_normal, invertible, overlap, polygon_coverage};

use crate::error::Error;
use crate::geom::{Matrix, Rect};
use crate::scene::{Blend, FillRule, Op, Paint, PaintId, PathId, RunId, State, StateId, StrokeId};
use std::sync::Arc;

/// Por debajo de esta escala (px por em) se deposita el área total del rótulo.
const LABEL_MAX: f64 = 0.15;

#[derive(Clone, Copy)]
pub(super) enum ClipInput<'a> {
    Plan(u32),
    Direct(&'a [ResolvedClip]),
}

#[derive(Clone, Copy)]
pub(super) struct DrawCtx<'a> {
    pub node_to_device: Matrix,
    pub clips: ClipInput<'a>,
    pub in_cell: bool,
    pub depth: usize,
    pub hint: Option<Region>,
    pub stroke_fast: Option<&'a RectStroke>,
}

pub(super) enum MaskMul {
    None,
    Zero,
    Values(Arc<MaskData>),
}

impl<'a> BandWorker<'a> {
    pub(super) fn break_multi(&mut self) {
        self.st.multi_broken = true;
    }

    /// Cierra el lote pendiente y lo compone sobre la capa raíz.
    pub(super) fn flush_batch(&mut self) {
        if !self.st.batch.active {
            return;
        }
        if self.st.batch.multi {
            let touched = std::mem::take(&mut self.st.batch.touched);
            if !self.st.stack.is_empty() {
                let layer = &mut self.st.stack[0];
                for &idx in &touched {
                    let i = idx as usize;
                    let mut a = self.st.batch.buf[i];
                    let mut r = self.st.batch.color_buf[i * 3];
                    let mut g = self.st.batch.color_buf[i * 3 + 1];
                    let mut b = self.st.batch.color_buf[i * 3 + 2];
                    let f0 = self.st.batch.f_sub[i * 4];
                    let f1 = self.st.batch.f_sub[i * 4 + 1];
                    let f2 = self.st.batch.f_sub[i * 4 + 2];
                    let f3 = self.st.batch.f_sub[i * 4 + 3];
                    self.st.batch.buf[i] = 0.0;
                    self.st.batch.color_buf[i * 3] = 0.0;
                    self.st.batch.color_buf[i * 3 + 1] = 0.0;
                    self.st.batch.color_buf[i * 3 + 2] = 0.0;
                    self.st.batch.f_sub[i * 4] = 0.0;
                    self.st.batch.f_sub[i * 4 + 1] = 0.0;
                    self.st.batch.f_sub[i * 4 + 2] = 0.0;
                    self.st.batch.f_sub[i * 4 + 3] = 0.0;
                    if a <= 0.0 {
                        continue;
                    }
                    if a > 1.0 {
                        let inv = 1.0 / a;
                        a = 1.0;
                        r *= inv;
                        g *= inv;
                        b *= inv;
                    }
                    let base = i * 4;
                    let old_a = layer.rgba[base + 3];
                    let bp0 = self.st.base[base];
                    let bp1 = self.st.base[base + 1];
                    let bp2 = self.st.base[base + 2];
                    let bp_a = self.st.base[base + 3];
                    let s0 = self.st.ink_sub[base];
                    let s1 = self.st.ink_sub[base + 1];
                    let s2 = self.st.ink_sub[base + 2];
                    let s3 = self.st.ink_sub[base + 3];
                    let old_s = 0.25 * (s0 + s1 + s2 + s3);
                    let overlap = 0.25 * (s0 * f0 + s1 * f1 + s2 * f2 + s3 * f3);
                    let divisor = old_s * a;
                    let h = if divisor > 1e-12 {
                        (overlap / divisor).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    let ar = (old_a + a * (1.0 - bp_a)).clamp(0.0, 1.0);
                    if ar <= 0.0 {
                        layer.rgba[base] = 0.0;
                        layer.rgba[base + 1] = 0.0;
                        layer.rgba[base + 2] = 0.0;
                        layer.rgba[base + 3] = 0.0;
                        continue;
                    }
                    let d0 = layer.rgba[base] - bp0;
                    let d1 = layer.rgba[base + 1] - bp1;
                    let d2 = layer.rgba[base + 2] - bp2;
                    layer.rgba[base] = (layer.rgba[base] + r - a * bp0 - h * a * d0).clamp(0.0, ar);
                    layer.rgba[base + 1] =
                        (layer.rgba[base + 1] + g - a * bp1 - h * a * d1).clamp(0.0, ar);
                    layer.rgba[base + 2] =
                        (layer.rgba[base + 2] + b - a * bp2 - h * a * d2).clamp(0.0, ar);
                    layer.rgba[base + 3] = ar;
                }
            }
            self.st.batch.active = false;
            self.st.batch.multi = false;
            return;
        }
        let color = self.st.batch.color;
        let alpha_base = self.st.batch.alpha;
        let blend = self.st.batch.blend;
        let cs = [
            color[0].clamp(0.0, 1.0),
            color[1].clamp(0.0, 1.0),
            color[2].clamp(0.0, 1.0),
        ];
        let touched = std::mem::take(&mut self.st.batch.touched);
        let subpixel_ink = self.st.batch.subpixel_ink;
        if !self.st.stack.is_empty() {
            let layer = &mut self.st.stack[0];
            if blend == Blend::Normal {
                for &idx in &touched {
                    let cov = self.st.batch.buf[idx as usize];
                    self.st.batch.buf[idx as usize] = 0.0;
                    let cov = cov.clamp(0.0, 1.0);
                    if cov > 0.0 {
                        if !subpixel_ink {
                            let base = idx as usize * 4;
                            for j in 0..4 {
                                let old = self.st.ink_sub[base + j];
                                self.st.ink_sub[base + j] = old + cov - old * cov;
                            }
                        }
                        composite_normal(&mut layer.rgba, idx as usize, cs, cov * alpha_base);
                    }
                }
            } else {
                for &idx in &touched {
                    let cov = self.st.batch.buf[idx as usize];
                    self.st.batch.buf[idx as usize] = 0.0;
                    let cov = cov.clamp(0.0, 1.0);
                    if cov > 0.0 {
                        layer.composite_index(idx as usize, color, cov * alpha_base, blend);
                    }
                }
            }
        }
        self.st.batch.active = false;
    }

    /// Prepara el lote para un color y estado; falso si no se puede agrupar.
    pub(super) fn batch_prepare(&mut self, color: [f32; 3], alpha: f32, blend: Blend) -> bool {
        let current = &self.st.batch;
        if current.active
            && !current.multi
            && current.color[0].to_bits() == color[0].to_bits()
            && current.color[1].to_bits() == color[1].to_bits()
            && current.color[2].to_bits() == color[2].to_bits()
            && current.alpha.to_bits() == alpha.to_bits()
            && current.blend == blend
        {
            return true;
        }
        self.flush_batch();
        if self.st.stack.len() != 1 {
            return false;
        }
        let pixels = self.width * self.plan.band_height;
        self.st.ensure_base(pixels);
        let batch = &mut self.st.batch;
        batch.ensure(pixels);
        batch.active = true;
        batch.multi = false;
        batch.subpixel_ink = false;
        batch.color = color;
        batch.alpha = alpha;
        batch.blend = blend;
        true
    }

    /// Como `batch_prepare` para trazos que ya actualizan su tinta por
    /// subpíxel.
    pub(super) fn batch_prepare_ink(&mut self, color: [f32; 3], alpha: f32, blend: Blend) -> bool {
        let current = &self.st.batch;
        if current.active
            && !current.multi
            && current.subpixel_ink
            && current.color[0].to_bits() == color[0].to_bits()
            && current.color[1].to_bits() == color[1].to_bits()
            && current.color[2].to_bits() == color[2].to_bits()
            && current.alpha.to_bits() == alpha.to_bits()
            && current.blend == blend
        {
            return true;
        }
        self.flush_batch();
        if self.st.stack.len() != 1 {
            return false;
        }
        let pixels = self.width * self.plan.band_height;
        self.st.ensure_base(pixels);
        let batch = &mut self.st.batch;
        batch.ensure(pixels);
        batch.active = true;
        batch.multi = false;
        batch.subpixel_ink = true;
        batch.color = color;
        batch.alpha = alpha;
        batch.blend = blend;
        true
    }

    /// Prepara el lote de marcas opacas de colores distintos que no se solapan.
    pub(super) fn batch_prepare_multi(&mut self) -> bool {
        if self.st.batch.active && self.st.batch.multi {
            return true;
        }
        self.flush_batch();
        if self.st.stack.len() != 1 {
            return false;
        }
        let pixels = self.width * self.plan.band_height;
        self.st.ensure_base(pixels);
        let batch = &mut self.st.batch;
        batch.ensure(pixels);
        batch.ensure_multi(pixels);
        batch.active = true;
        batch.multi = true;
        batch.subpixel_ink = false;
        batch.blend = Blend::Normal;
        batch.alpha = 1.0;
        let word_rows = self.plan.band_height * 8;
        let words_per_row = (self.width * 8).div_ceil(64);
        let cells_len = word_rows * words_per_row;
        if self.st.multi_cells.len() < cells_len {
            self.st.multi_cells.resize(cells_len, 0);
        }
        self.st.multi_cells[..cells_len].fill(0);
        true
    }

    /// Marca la caja de un relleno en la rejilla de 1/8 de píxel del lote;
    /// falso si pisa otra caja ya marcada (posible solape).
    fn multi_claim_bbox(&mut self, bbox: crate::geom::Rect) -> bool {
        let width_sub = self.width * 8;
        let words_per_row = width_sub.div_ceil(64);
        let band_sub_top = self.band_top * 8;
        let band_rows = self.plan.band_height * 8;
        let x0 = (bbox.x0() * 8.0).floor();
        let x1 = (bbox.x1() * 8.0).ceil();
        let y0 = (bbox.y0() * 8.0).floor();
        let y1 = (bbox.y1() * 8.0).ceil();
        if !(x0.is_finite() && x1.is_finite() && y0.is_finite() && y1.is_finite()) {
            return false;
        }
        let xb0 = (x0 as i64).max(0);
        let xb1 = (x1 as i64).min(width_sub as i64);
        let yb0 = (y0 as i64 - band_sub_top as i64).max(0);
        let yb1 = (y1 as i64 - band_sub_top as i64).min(band_rows as i64);
        if xb0 >= xb1 || yb0 >= yb1 {
            return true;
        }
        for row in yb0..yb1 {
            let row_base = row as usize * words_per_row;
            let mut start = xb0 as usize;
            let end = xb1 as usize;
            while start < end {
                let word = start / 64;
                let bit0 = start % 64;
                let take = (64 - bit0).min(end - start);
                let mask = if take == 64 {
                    u64::MAX
                } else {
                    ((1u64 << take) - 1) << bit0
                };
                let slot = &mut self.st.multi_cells[row_base + word];
                if *slot & mask != 0 {
                    return false;
                }
                *slot |= mask;
                start += take;
            }
        }
        true
    }

    #[inline]
    pub(super) fn batch_add_multi_sub(
        &mut self,
        col: i32,
        row_abs: i32,
        quad: usize,
        cov_sub: f32,
        color: [f32; 3],
    ) {
        if cov_sub <= 0.0 {
            return;
        }
        let idx = (row_abs - self.band_top) as usize * self.width + col as usize;
        self.note_base(idx);
        let cov = cov_sub * 0.25;
        let buf = &mut self.st.batch.buf;
        if buf[idx] == 0.0 {
            self.st.batch.touched.push(idx as u32);
        }
        buf[idx] += cov;
        let base = idx * 3;
        let cb = &mut self.st.batch.color_buf;
        cb[base] += cov * color[0];
        cb[base + 1] += cov * color[1];
        cb[base + 2] += cov * color[2];
        self.st.batch.f_sub[idx * 4 + quad] += cov_sub;
    }

    #[inline]
    fn note_base(&mut self, idx: usize) {
        let pixels = self.width * self.plan.band_height;
        self.st.ensure_base(pixels);
        if self.st.base_flag[idx] == 0 {
            self.st.base_flag[idx] = 1;
            let base = idx * 4;
            if let Some(layer) = self.st.stack.first() {
                self.st.base[base..base + 4].copy_from_slice(&layer.rgba[base..base + 4]);
            }
        }
    }

    /// Añade la cobertura de un subpíxel de un trazo y actualiza su tinta.
    #[inline]
    fn batch_add_subpixel_ink(&mut self, col: i32, row_abs: i32, sub: [f32; 4]) {
        let sum = sub[0] + sub[1] + sub[2] + sub[3];
        if sum <= 0.0 {
            return;
        }
        let idx = (row_abs - self.band_top) as usize * self.width + col as usize;
        self.note_base(idx);
        let cov = sum * 0.25;
        let buf = &mut self.st.batch.buf;
        if buf[idx] == 0.0 {
            self.st.batch.touched.push(idx as u32);
        }
        buf[idx] += cov;
        let base = idx * 4;
        for j in 0..4 {
            let old = self.st.ink_sub[base + j];
            let c = sub[j];
            self.st.ink_sub[base + j] = old + c - old * c;
        }
    }

    /// Actualiza la tinta de un píxel de un glifo general, repartida por igual
    /// entre sus cuatro subpíxeles.
    #[inline]
    fn note_ink_uniform(&mut self, idx: usize, cov: f32) {
        self.note_base(idx);
        let base = idx * 4;
        for j in 0..4 {
            let old = self.st.ink_sub[base + j];
            self.st.ink_sub[base + j] = old + cov - old * cov;
        }
    }

    #[inline]
    pub(super) fn batch_add(&mut self, col: i32, row_abs: i32, cov: f32) {
        if cov <= 0.0 {
            return;
        }
        let idx = (row_abs - self.band_top) as usize * self.width + col as usize;
        self.note_base(idx);
        let buf = &mut self.st.batch.buf;
        if buf[idx] == 0.0 {
            self.st.batch.touched.push(idx as u32);
        }
        buf[idx] += cov;
    }

    pub(super) fn clip_mask_for(&mut self, input: ClipInput<'_>) -> Result<ClipMask, Error> {
        match input {
            ClipInput::Plan(id) => self.clip_mask_plan(id),
            ClipInput::Direct(clips) => self.clip_mask_direct(clips),
        }
    }

    pub(super) fn visible_region(&self, dctx: &DrawCtx<'_>, clip: &ClipMask) -> Option<Region> {
        let mut region = intersect(self.band_region, self.top_rect());
        if let Some(hint) = dctx.hint {
            region = intersect(region, hint);
        }
        let cb = clip.bounds(self.band_region)?;
        region = intersect(region, cb);
        if region.is_empty() {
            None
        } else {
            Some(region)
        }
    }

    pub(super) fn compute_mask_mul(
        &mut self,
        state: &State,
        dctx: &DrawCtx<'_>,
        needed: Region,
    ) -> Result<MaskMul, Error> {
        let Some(m) = &state.soft_mask else {
            return Ok(MaskMul::None);
        };
        if m.to_node.invert().is_none() {
            return Ok(MaskMul::Zero);
        }
        let device = m.to_node.then(dctx.node_to_device);
        let values = self.mask_values(m.node, &device, dctx.in_cell, dctx.depth, needed)?;
        Ok(MaskMul::Values(values))
    }

    pub(super) fn draw_op(&mut self, op: &Op, dctx: &DrawCtx<'_>) -> Result<(), Error> {
        match *op {
            Op::Fill {
                path,
                to_node,
                rule,
                paint,
                state,
            } => self.draw_fill(path, to_node, rule, paint, state, dctx),
            Op::Stroke {
                path,
                to_node,
                style,
                paint,
                state,
            } => self.draw_stroke(path, to_node, style, paint, state, dctx),
            Op::Shade {
                shading,
                to_node,
                state,
            } => {
                self.flush_batch();
                self.draw_shade(shading, to_node, state, dctx)
            }
            Op::Image {
                image,
                to_node,
                state,
            } => {
                self.flush_batch();
                self.draw_image(image, to_node, state, dctx)
            }
            Op::Glyphs { run, state } => self.draw_glyphs(run, state, dctx),
            Op::Child { .. } => Ok(()),
        }
    }

    fn draw_fill(
        &mut self,
        path: PathId,
        to_node: crate::scene::MatrixId,
        rule: FillRule,
        paint: PaintId,
        state_id: StateId,
        dctx: &DrawCtx<'_>,
    ) -> Result<(), Error> {
        let scene = self.scene;
        let state = scene
            .states
            .get(state_id.index())
            .ok_or_else(|| Error::Invalid("estado inexistente".into()))?;
        if dctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        if state.fill_alpha <= 0.0 {
            return Ok(());
        }
        if state.soft_mask.is_none()
            && state.blend == Blend::Normal
            && self.st.stack.len() == 1
            && clip_is_full(dctx.clips)
            && let Some(hint) = dctx.hint
            && let Paint::Rgb(color) = &scene.paints[paint.index()]
        {
            let region = intersect(intersect(self.band_region, self.top_rect()), hint);
            if !region.is_empty() && region.width() <= 4 && region.height() <= 4 {
                let to_mat = scene.matrices[to_node.index()];
                let m = to_mat.then(dctx.node_to_device);
                if let Some(data) = scene.paths.get(path) {
                    let cs = [
                        color[0].clamp(0.0, 1.0),
                        color[1].clamp(0.0, 1.0),
                        color[2].clamp(0.0, 1.0),
                    ];
                    if state.fill_alpha == 1.0
                        && region.width() <= 2
                        && region.height() <= 2
                        && self.st.stack.len() == 1
                        && !self.st.multi_broken
                    {
                        let m2 = m.then(Matrix::scale(2.0, 2.0));
                        let region2 = Region {
                            x0: region.x0 * 2,
                            y0: region.y0 * 2,
                            x1: region.x1 * 2,
                            y1: region.y1 * 2,
                        };
                        let path_box = data.bbox();
                        if let Some(cells) = polygon_coverage(data, &m2, rule, region2)
                            && let Some(pb) = path_box
                            && self.batch_prepare_multi()
                        {
                            let dev_box = pb.transform_bbox(&m);
                            if self.multi_claim_bbox(dev_box) {
                                let h2 = region2.height() as usize;
                                let w2 = region2.width() as usize;
                                for (row, cell_row) in cells.iter().enumerate().take(h2) {
                                    let sy = region2.y0 + row as i32;
                                    let row_abs = sy >> 1;
                                    let qy = (sy & 1) * 2;
                                    for (col, &cov_sub) in cell_row.iter().enumerate().take(w2) {
                                        if cov_sub > 0.0 {
                                            let sx = region2.x0 + col as i32;
                                            let px = sx >> 1;
                                            let quad = (qy | (sx & 1)) as usize;
                                            self.batch_add_multi_sub(
                                                px, row_abs, quad, cov_sub, cs,
                                            );
                                        }
                                    }
                                }
                                return Ok(());
                            }
                            self.flush_batch();
                            self.st.multi_broken = true;
                        }
                    }
                    if let Some(cells) = polygon_coverage(data, &m, rule, region) {
                        self.flush_batch();
                        let pixels = self.width * self.plan.band_height;
                        self.st.ensure_base(pixels);
                        let layer = self.st.stack.last_mut().expect("capa");
                        let lw = layer.width() as usize;
                        let lx = layer.rect.x0;
                        let ly = layer.rect.y0;
                        for (row, cell_row) in
                            cells.iter().enumerate().take(region.height() as usize)
                        {
                            let row_abs = region.y0 + row as i32;
                            let row_base = (row_abs - ly) as usize * lw;
                            for (col, &cov) in
                                cell_row.iter().enumerate().take(region.width() as usize)
                            {
                                if cov > 0.0 {
                                    let px = region.x0 + col as i32;
                                    let idx = row_base + (px - lx) as usize;
                                    if self.st.base_flag[idx] == 0 {
                                        self.st.base_flag[idx] = 1;
                                        let base = idx * 4;
                                        let rgba = &layer.rgba[base..base + 4];
                                        self.st.base[base..base + 4].copy_from_slice(rgba);
                                    }
                                    let alpha = cov * state.fill_alpha;
                                    composite_normal(&mut layer.rgba, idx, cs, alpha);
                                }
                            }
                        }
                        return Ok(());
                    }
                }
            }
        }
        self.flush_batch();
        let clip = self.clip_mask_for(dctx.clips)?;
        if clip.is_empty() {
            return Ok(());
        }
        let Some(region) = self.visible_region(dctx, &clip) else {
            return Ok(());
        };
        let to_mat = scene.matrices[to_node.index()];
        if to_mat.invert().is_none() {
            return Ok(());
        }
        let paint_copy = scene.paints[paint.index()].clone();
        if let Paint::Tiling(tid) = paint_copy
            && scene.tilings[tid.index()].to_node.invert().is_none()
        {
            return Ok(());
        }
        let mask = match self.compute_mask_mul(state, dctx, region)? {
            MaskMul::None => None,
            MaskMul::Zero => return Ok(()),
            MaskMul::Values(v) => Some(v),
        };
        let m = to_mat.then(dctx.node_to_device);
        let Some(data) = scene.paths.get(path) else {
            return Err(Error::Invalid("trazado inexistente".into()));
        };
        super::flatten::flatten(data, &m, &region, &mut self.st.lines);
        self.st
            .rasterizer
            .fill_shape(&self.st.lines, rule, &region, &mut self.st.coverage);
        if self.st.coverage.is_empty() {
            return Ok(());
        }
        match paint_copy {
            Paint::Rgb(color) => {
                let cov = std::mem::take(&mut self.st.coverage);
                self.composite_coverage(
                    &cov,
                    &region,
                    color,
                    state.fill_alpha,
                    state.blend,
                    &clip,
                    mask.as_ref(),
                );
                self.st.coverage = cov;
            }
            Paint::Tiling(tid) => {
                let cov = std::mem::take(&mut self.st.coverage);
                self.paint_tiling_coverage(
                    tid,
                    cov,
                    region,
                    state.fill_alpha,
                    state.blend,
                    dctx.node_to_device,
                    dctx.depth,
                    &clip,
                    mask.as_ref(),
                )?;
            }
        }
        Ok(())
    }

    fn draw_stroke(
        &mut self,
        path: PathId,
        to_node: crate::scene::MatrixId,
        style_id: StrokeId,
        paint: PaintId,
        state_id: StateId,
        dctx: &DrawCtx<'_>,
    ) -> Result<(), Error> {
        let scene = self.scene;
        let state = scene
            .states
            .get(state_id.index())
            .ok_or_else(|| Error::Invalid("estado inexistente".into()))?;
        if dctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        if state.stroke_alpha <= 0.0 {
            return Ok(());
        }
        if let Some(fast) = dctx.stroke_fast
            && state.soft_mask.is_none()
            && self.st.stack.len() == 1
            && clip_is_full(dctx.clips)
            && let Paint::Rgb(color) = &scene.paints[paint.index()]
            && let Some(hint) = dctx.hint
        {
            let region = intersect(intersect(self.band_region, self.top_rect()), hint);
            if !region.is_empty() && self.batch_prepare_ink(*color, state.stroke_alpha, state.blend)
            {
                self.draw_rect_stroke(fast, region);
                return Ok(());
            }
        }
        self.flush_batch();
        let clip = self.clip_mask_for(dctx.clips)?;
        if clip.is_empty() {
            return Ok(());
        }
        let Some(region) = self.visible_region(dctx, &clip) else {
            return Ok(());
        };
        let to_mat = scene.matrices[to_node.index()];
        if to_mat.invert().is_none() {
            return Ok(());
        }
        let paint_copy = scene.paints[paint.index()].clone();
        if let Paint::Tiling(tid) = paint_copy
            && scene.tilings[tid.index()].to_node.invert().is_none()
        {
            return Ok(());
        }
        let mask = match self.compute_mask_mul(state, dctx, region)? {
            MaskMul::None => None,
            MaskMul::Zero => return Ok(()),
            MaskMul::Values(v) => Some(v),
        };
        let m = to_mat.then(dctx.node_to_device);
        let Some(data) = scene.paths.get(path) else {
            return Err(Error::Invalid("trazado inexistente".into()));
        };
        let Some(style) = scene.strokes.get(style_id.index()) else {
            return Err(Error::Invalid("estilo de trazo inexistente".into()));
        };
        super::stroke::stroke(data, style, &m, &region, &mut self.st.lines)?;
        self.st.rasterizer.fill(
            &self.st.lines,
            FillRule::NonZero,
            &region,
            &mut self.st.coverage,
        );
        if self.st.coverage.is_empty() {
            return Ok(());
        }
        match paint_copy {
            Paint::Rgb(color) => {
                let cov = std::mem::take(&mut self.st.coverage);
                self.composite_coverage(
                    &cov,
                    &region,
                    color,
                    state.stroke_alpha,
                    state.blend,
                    &clip,
                    mask.as_ref(),
                );
                self.st.coverage = cov;
            }
            Paint::Tiling(tid) => {
                let cov = std::mem::take(&mut self.st.coverage);
                self.paint_tiling_coverage(
                    tid,
                    cov,
                    region,
                    state.stroke_alpha,
                    state.blend,
                    dctx.node_to_device,
                    dctx.depth,
                    &clip,
                    mask.as_ref(),
                )?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn composite_coverage(
        &mut self,
        cov: &Coverage,
        region: &Region,
        color: [f32; 3],
        alpha_base: f32,
        mode: Blend,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) {
        if cov.is_empty() || alpha_base <= 0.0 {
            return;
        }
        let width = self.width;
        let band_top = self.band_top;
        let layer = self.st.stack.last_mut().expect("capa");
        if mode == Blend::Normal
            && mask.is_none()
            && !layer.track_own
            && !matches!(clip, ClipMask::Mask { .. })
        {
            composite_normal_spans(layer, cov, region, color, alpha_base, clip);
            return;
        }
        for span in cov.spans() {
            let row_abs = region.y0 + span.y as i32;
            let col0 = region.x0 + span.x as i32;
            for i in 0..span.len {
                let col = col0 + i as i32;
                let clip_a = clip.alpha_at(col, row_abs, band_top, width);
                if clip_a <= 0.0 {
                    continue;
                }
                let cov_a = cov.alpha_of(span, i) as f32 / 65535.0;
                let mask_a = mask.map_or(1.0, |m| m.at(col, row_abs));
                let alpha = cov_a * alpha_base * clip_a * mask_a;
                if alpha > 0.0 {
                    layer.composite(col, row_abs, color, alpha, mode);
                }
            }
        }
    }

    fn draw_rect_stroke(&mut self, fast: &RectStroke, region: Region) {
        let r = fast.half_width;
        let r2 = r * 2.0;
        let cut = fast.corner != Corner::Miter && r >= 0.08;
        let band_index = self.band_index;
        let rx0 = region.x0 as f64;
        let rx1 = region.x1 as f64;
        let ry0 = region.y0 as f64;
        let ry1 = region.y1 as f64;
        fast.for_each_rect(band_index, |rect| {
            let ox0 = f64::from(rect.x0) - r;
            let ox1 = f64::from(rect.x1) + r;
            let oy0 = f64::from(rect.y0) - r;
            let oy1 = f64::from(rect.y1) + r;
            if oy1 <= ry0 || oy0 >= ry1 || ox1 <= rx0 || ox0 >= rx1 {
                return;
            }
            let srect = RectF {
                x0: (f64::from(rect.x0) * 2.0) as f32,
                y0: (f64::from(rect.y0) * 2.0) as f32,
                x1: (f64::from(rect.x1) * 2.0) as f32,
                y1: (f64::from(rect.y1) * 2.0) as f32,
            };
            let py0 = (oy0.floor() as i64).max(region.y0 as i64) as i32;
            let py1 = ((oy1.ceil() as i64) - 1).min(region.y1 as i64 - 1) as i32;
            if py0 > py1 {
                return;
            }
            let ix0 = f64::from(rect.x0) + r;
            let ix1 = f64::from(rect.x1) - r;
            let iy0 = f64::from(rect.y0) + r;
            let iy1 = f64::from(rect.y1) - r;
            let has_inner = ix1 > ix0 && iy1 > iy0;
            let narrow = has_inner && (ix1 - ix0) < 1.0;
            let full_px0 = (ox0.floor() as i64).max(region.x0 as i64) as i32;
            let full_px1 = ((ox1.ceil() as i64) - 1).min(region.x1 as i64 - 1) as i32;
            for py in py0..=py1 {
                let yo = overlap(py, oy0, oy1);
                if yo <= 0.0 {
                    continue;
                }
                let inside_inner =
                    has_inner && !narrow && py as f64 >= iy0 && py as f64 + 1.0 <= iy1;
                if inside_inner {
                    let left0 = (ox0.floor() as i64).max(region.x0 as i64) as i32;
                    let left1 = ((ix0.ceil() as i64) - 1).min(region.x1 as i64 - 1) as i32;
                    let right0 = (ix1.floor() as i64).max(region.x0 as i64) as i32;
                    let right1 = ((ox1.ceil() as i64) - 1).min(region.x1 as i64 - 1) as i32;
                    for px in left0..=left1 {
                        let cov = if cut {
                            pixel_subcov(&srect, r2, fast.corner, px, py, cut)
                        } else {
                            ring_subcov(&rect, r, px, py)
                        };
                        self.batch_add_subpixel_ink(px, py, cov);
                    }
                    for px in right0..=right1 {
                        let cov = if cut {
                            pixel_subcov(&srect, r2, fast.corner, px, py, cut)
                        } else {
                            ring_subcov(&rect, r, px, py)
                        };
                        self.batch_add_subpixel_ink(px, py, cov);
                    }
                } else {
                    for px in full_px0..=full_px1 {
                        let cov = if cut {
                            pixel_subcov(&srect, r2, fast.corner, px, py, cut)
                        } else {
                            ring_subcov(&rect, r, px, py)
                        };
                        self.batch_add_subpixel_ink(px, py, cov);
                    }
                }
            }
        });
    }

    /// Dibuja una serie muy pequeña con la rejilla de áreas de cada glifo.
    fn draw_tiny_glyph_run(
        &mut self,
        items: &[crate::scene::RunGlyph],
        r: &Matrix,
        region: Region,
    ) {
        let tables = &scene_glyph_tables(self.plan);
        let rx0 = region.x0 as f64;
        let rx1 = region.x1 as f64;
        let ry0 = region.y0 as f64;
        let ry1 = region.y1 as f64;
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
                if dyb <= ry0 || dyt >= ry1 {
                    continue;
                }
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
                    if dxr <= rx0 || dxl >= rx1 {
                        continue;
                    }
                    let px0 = (dxl.floor() as i64).max(region.x0 as i64) as i32;
                    let px1 = ((dxr.ceil() as i64) - 1).min(region.x1 as i64 - 1) as i32;
                    if px0 > px1 {
                        continue;
                    }
                    let density = area_em / cell_area;
                    for py in py0..=py1 {
                        let oy = overlap(py, dyt, dyb);
                        if oy <= 0.0 {
                            continue;
                        }
                        for px in px0..=px1 {
                            let ox = overlap(px, dxl, dxr);
                            if ox > 0.0 {
                                self.batch_add(px, py, (ox * oy * density) as f32);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Deposita el área total de un rótulo diminuto sobre su caja.
    fn draw_label_run(&mut self, items: &[crate::scene::RunGlyph], r: &Matrix, region: Region) {
        let tables = &scene_glyph_tables(self.plan);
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
        if dxr <= region.x0 as f64
            || dxl >= region.x1 as f64
            || dyb <= region.y0 as f64
            || dyt >= region.y1 as f64
        {
            return;
        }
        let px0 = (dxl.floor() as i64).max(region.x0 as i64) as i32;
        let px1 = ((dxr.ceil() as i64) - 1).min(region.x1 as i64 - 1) as i32;
        let py0 = (dyt.floor() as i64).max(region.y0 as i64) as i32;
        let py1 = ((dyb.ceil() as i64) - 1).min(region.y1 as i64 - 1) as i32;
        if px0 > px1 || py0 > py1 {
            return;
        }
        let density = area_em / ((max_x - min_x) * (max_y - min_y));
        for py in py0..=py1 {
            let oy = overlap(py, dyt, dyb);
            if oy <= 0.0 {
                continue;
            }
            for px in px0..=px1 {
                let ox = overlap(px, dxl, dxr);
                if ox > 0.0 {
                    self.batch_add(px, py, (ox * oy * density) as f32);
                }
            }
        }
    }

    fn draw_glyphs(
        &mut self,
        run_id: RunId,
        state_id: StateId,
        dctx: &DrawCtx<'_>,
    ) -> Result<(), Error> {
        let scene = self.scene;
        let state = scene
            .states
            .get(state_id.index())
            .ok_or_else(|| Error::Invalid("estado inexistente".into()))?;
        if dctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        if state.fill_alpha <= 0.0 {
            return Ok(());
        }
        let glyph_run = scene
            .runs
            .get(run_id.index())
            .ok_or_else(|| Error::Invalid("serie de glifos inexistente".into()))?;
        let (start, end) = (
            glyph_run.glyphs.start as usize,
            glyph_run.glyphs.end as usize,
        );
        if start >= end {
            return Ok(());
        }
        if !invertible(&glyph_run.to_node) {
            return Ok(());
        }
        if state.soft_mask.is_none()
            && state.blend == Blend::Normal
            && self.st.stack.len() == 1
            && clip_is_full(dctx.clips)
            && let Some(hint) = dctx.hint
            && let Paint::Rgb(color) = &scene.paints[glyph_run.paint.index()]
        {
            let r = glyph_run.to_node.then(dctx.node_to_device);
            if r.b == 0.0 && r.c == 0.0 {
                let scale_px = r.a.abs().max(r.d.abs());
                if scale_px > 0.0 && scale_px < TINY_GLYPH_MAX && self.plan.glyph_bbox.has_areas() {
                    let region = intersect(intersect(self.band_region, self.top_rect()), hint);
                    if !region.is_empty()
                        && self.batch_prepare(*color, state.fill_alpha, state.blend)
                    {
                        if scale_px < LABEL_MAX {
                            self.draw_label_run(&scene.glyphs[start..end], &r, region);
                        } else {
                            self.draw_tiny_glyph_run(&scene.glyphs[start..end], &r, region);
                        }
                        return Ok(());
                    }
                }
            }
        }
        self.flush_batch();
        let paint_copy = scene.paints[glyph_run.paint.index()].clone();
        if let Paint::Tiling(tid) = paint_copy
            && scene.tilings[tid.index()].to_node.invert().is_none()
        {
            return Ok(());
        }
        let clip = self.clip_mask_for(dctx.clips)?;
        if clip.is_empty() {
            return Ok(());
        }
        let Some(base_region) = self.visible_region(dctx, &clip) else {
            return Ok(());
        };
        let mask = match self.compute_mask_mul(state, dctx, base_region)? {
            MaskMul::None => None,
            MaskMul::Zero => return Ok(()),
            MaskMul::Values(v) => Some(v),
        };
        let r = glyph_run.to_node.then(dctx.node_to_device);
        for &item in &scene.glyphs[start..end] {
            self.draw_one_glyph(
                item,
                &r,
                &paint_copy,
                state,
                dctx,
                &base_region,
                &clip,
                mask.as_ref(),
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_one_glyph(
        &mut self,
        item: crate::scene::RunGlyph,
        r: &Matrix,
        paint: &Paint,
        state: &State,
        dctx: &DrawCtx<'_>,
        base_region: &Region,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) -> Result<(), Error> {
        let key = GlyphKey::new(item.glyph, r);
        let cached = self.st.glyph_cache.get(key)?;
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
        let gbox = super::canvas::pixel_box(translated, self.width as u32, self.height as u32);
        let region = intersect(*base_region, gbox);
        if region.is_empty() {
            return Ok(());
        }
        emit_translated(&cached, tx, ty, &region, &mut self.st.lines);
        if self.st.lines.is_empty() {
            return Ok(());
        }
        self.st.rasterizer.fill(
            &self.st.lines,
            FillRule::NonZero,
            &region,
            &mut self.st.coverage,
        );
        if self.st.coverage.is_empty() {
            return Ok(());
        }
        let cov = std::mem::take(&mut self.st.coverage);
        if state.blend == Blend::Normal
            && state.fill_alpha == 1.0
            && state.soft_mask.is_none()
            && self.st.stack.len() == 1
            && matches!(clip, ClipMask::Full)
            && mask.is_none()
            && matches!(paint, Paint::Rgb(_))
        {
            for span in cov.spans() {
                let row_abs = region.y0 + span.y as i32;
                let col0 = region.x0 + span.x as i32;
                for i in 0..span.len {
                    let col = col0 + i as i32;
                    let a = cov.alpha_of(span, i) as f32 / 65535.0;
                    if a > 0.0 {
                        let idx = (row_abs - self.band_top) as usize * self.width + col as usize;
                        self.note_ink_uniform(idx, a);
                    }
                }
            }
        }
        match paint {
            Paint::Rgb(color) => {
                self.composite_coverage(
                    &cov,
                    &region,
                    *color,
                    state.fill_alpha,
                    state.blend,
                    clip,
                    mask,
                );
                self.st.coverage = cov;
            }
            Paint::Tiling(tid) => {
                self.paint_tiling_coverage(
                    *tid,
                    cov,
                    region,
                    state.fill_alpha,
                    state.blend,
                    dctx.node_to_device,
                    dctx.depth,
                    clip,
                    mask,
                )?;
            }
        }
        Ok(())
    }
}

/// Mezcla en modo normal los tramos de una cobertura, sin máscara de recorte
/// por píxel ni de suavizado. Igual que `Layer::composite` con recorte entero
/// (un tramo lleno y opaco se escribe de una vez); con recorte `Frac` la
/// cobertura se multiplica por la del borde en otro orden y puede diferir en
/// el último bit del `f32`.
fn composite_normal_spans(
    layer: &mut super::canvas::Layer,
    cov: &Coverage,
    region: &Region,
    color: [f32; 3],
    alpha_base: f32,
    clip: &ClipMask,
) {
    let cs = [
        color[0].clamp(0.0, 1.0),
        color[1].clamp(0.0, 1.0),
        color[2].clamp(0.0, 1.0),
    ];
    let clip_rect = match clip {
        ClipMask::Rect(r) => Some(*r),
        ClipMask::Frac { bounds, .. } => Some(*bounds),
        _ => None,
    };
    for span in cov.spans() {
        let row_abs = region.y0 + span.y as i32;
        let mut x0 = region.x0 + span.x as i32;
        let mut x1 = x0 + span.len as i32;
        if let Some(r) = clip_rect {
            if row_abs < r.y0 || row_abs >= r.y1 {
                continue;
            }
            x0 = x0.max(r.x0);
            x1 = x1.min(r.x1);
        }
        if x1 <= x0 {
            continue;
        }
        let origin = region.x0 + span.x as i32;
        let run = |layer: &mut super::canvas::Layer, a: i32, b: i32, factor: f32| {
            if b > a {
                paint_run(
                    layer,
                    cov,
                    span,
                    (a - origin) as u32,
                    (a, b, row_abs),
                    cs,
                    alpha_base * factor,
                );
            }
        };
        match clip.frac_row(row_abs) {
            Some((inner, fy)) => {
                let (ia, ib) = (inner.x0.clamp(x0, x1), inner.x1.clamp(x0, x1));
                if ia >= ib {
                    for x in x0..x1 {
                        run(layer, x, x + 1, clip.alpha_at(x, row_abs, 0, 0));
                    }
                    continue;
                }
                for x in x0..ia {
                    run(layer, x, x + 1, clip.alpha_at(x, row_abs, 0, 0));
                }
                run(layer, ia, ib, fy);
                for x in ib..x1 {
                    run(layer, x, x + 1, clip.alpha_at(x, row_abs, 0, 0));
                }
            }
            None => run(layer, x0, x1, 1.0),
        }
    }
}

/// Pinta `b - a` píxeles de la fila `row` empezando por el desplazamiento
/// `skip` del tramo.
fn paint_run(
    layer: &mut super::canvas::Layer,
    cov: &Coverage,
    span: &super::coverage::Span,
    skip: u32,
    (a, b, row): (i32, i32, i32),
    cs: [f32; 3],
    alpha: f32,
) {
    let first =
        (row - layer.rect.y0) as usize * layer.width() as usize + (a - layer.rect.x0) as usize;
    let count = (b - a) as usize;
    if span.is_full() && alpha >= 1.0 {
        let solid = [cs[0], cs[1], cs[2], 1.0];
        for px in layer.rgba[first * 4..(first + count) * 4]
            .as_chunks_mut::<4>()
            .0
        {
            *px = solid;
        }
        return;
    }
    for i in 0..count {
        let cov_a = cov.alpha_of(span, skip + i as u32) as f32 / 65535.0;
        let value = cov_a * alpha;
        if value > 0.0 {
            composite_normal(&mut layer.rgba, first + i, cs, value);
        }
    }
}

fn clip_is_full(input: ClipInput<'_>) -> bool {
    match input {
        ClipInput::Plan(id) => id == CLIP_NONE,
        ClipInput::Direct(clips) => clips.is_empty(),
    }
}

fn scene_glyph_tables(plan: &super::plan::Plan) -> &super::glyphs::GlyphBBoxes {
    &plan.glyph_bbox
}

#[inline]
fn pixel_subcov(rect: &RectF, r2: f64, corner: Corner, px: i32, py: i32, cut: bool) -> [f32; 4] {
    let sx = px * 2;
    let sy = py * 2;
    let c0 = ring_coverage(rect, r2, corner, sx, sy, cut);
    let c1 = ring_coverage(rect, r2, corner, sx + 1, sy, cut);
    let c2 = ring_coverage(rect, r2, corner, sx, sy + 1, cut);
    let c3 = ring_coverage(rect, r2, corner, sx + 1, sy + 1, cut);
    [c0 as f32, c1 as f32, c2 as f32, c3 as f32]
}
