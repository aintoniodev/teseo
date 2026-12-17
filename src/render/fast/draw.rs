//! Ejecución de las operaciones de dibujo de una banda.

use super::band::BandWorker;
use super::canvas::intersect;
use super::clip::{ClipMask, ResolvedClip};
use super::coverage::Coverage;
use super::flatten::Region;
use super::glyphs::{GlyphKey, emit_translated};
use super::mask::MaskData;

use crate::error::Error;
use crate::geom::{Matrix, Rect};
use crate::scene::{Blend, FillRule, Op, Paint, PaintId, PathId, RunId, State, StateId, StrokeId};
use std::sync::Arc;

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
}

pub(super) enum MaskMul {
    None,
    Zero,
    Values(Arc<MaskData>),
}

impl<'a> BandWorker<'a> {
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
            } => self.draw_shade(shading, to_node, state, dctx),
            Op::Image {
                image,
                to_node,
                state,
            } => self.draw_image(image, to_node, state, dctx),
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
            .fill(&self.st.lines, rule, &region, &mut self.st.coverage);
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
        if glyph_run.to_node.invert().is_none() {
            return Ok(());
        }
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
        match paint {
            Paint::Rgb(color) => {
                let cov = std::mem::take(&mut self.st.coverage);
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
                let cov = std::mem::take(&mut self.st.coverage);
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
