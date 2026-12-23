//! Sombreados de función, axiales y radiales: color en el centro del píxel, evaluado
//! por lotes grandes con la banda visible entera.

use super::band::BandWorker;
use super::canvas::intersect;
use super::draw::{DrawCtx, MaskMul};
use super::flatten::Region;
use super::mask::MaskData;
use crate::error::Error;
use crate::geom::Point;
use crate::scene::{Blend, ShadingId, StateId};
use crate::shading::{Ramp, ShadingKind};

/// Sombreados de una escena con tabla de color como mucho.
const MAX_RAMPS: usize = 512;

/// Puntos que se evalúan de una vez (al menos una fila).
const BATCH_POINTS: usize = 4096;

/// Lo que no cambia entre los lotes de filas de un sombreado.
#[derive(Clone, Copy)]
pub(super) struct ShadePaint {
    pub(super) shading_id: ShadingId,
    pub(super) inv_device: crate::geom::Matrix,
    pub(super) to_domain: Option<crate::geom::Matrix>,
    shading_bbox: Option<crate::geom::Rect>,
    alpha_base: f32,
    blend: Blend,
}

impl BandWorker<'_> {
    pub(super) fn draw_shade(
        &mut self,
        shading_id: ShadingId,
        to_node: crate::scene::MatrixId,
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
        let to_mat = scene.matrices[to_node.index()];
        if to_mat.invert().is_none() {
            return Ok(());
        }
        let clip = self.clip_mask_for(dctx.clips)?;
        if clip.is_empty() {
            return Ok(());
        }
        if state.fill_alpha <= 0.0 {
            return Ok(());
        }
        let Some(region) = self.visible_region(dctx, &clip) else {
            return Ok(());
        };
        let mask = match self.compute_mask_mul(state, dctx, region)? {
            MaskMul::None => None,
            MaskMul::Zero => return Ok(()),
            MaskMul::Values(v) => Some(v),
        };
        let Some(shade) = scene.shadings.get(shading_id.index()) else {
            return Err(Error::Invalid("sombreado inexistente".into()));
        };
        let op_to_device = to_mat.then(dctx.node_to_device);
        match &shade.kind {
            ShadingKind::LatticeMesh { .. } => {
                let hint = dctx.hint;
                self.draw_mesh(shading_id, op_to_device, state, &clip, mask.as_ref(), hint)
            }
            ShadingKind::FunctionBased { matrix, .. } => {
                let Some(inv_matrix) = matrix.invert() else {
                    return Ok(());
                };
                if op_to_device.invert().is_none() {
                    return Ok(());
                }
                let inv_dev = op_to_device.invert().expect("inversible");
                let to_domain = inv_dev.then(inv_matrix);
                self.draw_shade_batch(
                    shading_id,
                    op_to_device,
                    Some(to_domain),
                    shade.bbox,
                    state.fill_alpha,
                    state.blend,
                    &region,
                    &clip,
                    mask.as_ref(),
                    dctx,
                )
            }
            ShadingKind::Axial { .. } | ShadingKind::Radial { .. } => {
                if op_to_device.invert().is_none() {
                    return Ok(());
                }
                self.draw_shade_batch(
                    shading_id,
                    op_to_device,
                    None,
                    shade.bbox,
                    state.fill_alpha,
                    state.blend,
                    &region,
                    &clip,
                    mask.as_ref(),
                    dctx,
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_shade_batch(
        &mut self,
        shading_id: ShadingId,
        op_to_device: crate::geom::Matrix,
        to_domain: Option<crate::geom::Matrix>,
        shading_bbox: Option<crate::geom::Rect>,
        alpha_base: f32,
        blend: Blend,
        region: &Region,
        clip: &super::clip::ClipMask,
        mask: Option<&std::sync::Arc<MaskData>>,
        dctx: &DrawCtx<'_>,
    ) -> Result<(), Error> {
        let scene = self.scene;
        let shade = &scene.shadings[shading_id.index()];
        let Some(inv_device) = op_to_device.invert() else {
            return Ok(());
        };
        let layer_rect = self.top_rect();
        let bounds = intersect(*region, layer_rect);
        if bounds.is_empty() {
            return Ok(());
        }
        let once = |m: &crate::geom::Matrix| self.plan.samples_once(shading_id, m);
        let grid: usize = if to_domain.is_none() {
            8
        } else if to_domain.as_ref().is_some_and(once) {
            1
        } else {
            const THRESHOLD: f32 = 0.05;
            let mut sampled: Vec<(i32, i32)> = Vec::new();
            let bw = bounds.width().max(1);
            let bh = bounds.height().max(1);
            let stepx = (bw / 16).max(1);
            let stepy = (bh / 8).max(1);
            let clip_for_probe = clip;
            let band_top = self.band_top;
            let scan_w = self.width;
            let mut row = bounds.y0;
            while row < bounds.y1 {
                let mut col = bounds.x0;
                while col < bounds.x1 {
                    if clip_for_probe.alpha_at(col, row, band_top, scan_w) > 0.0 {
                        sampled.push((col, row));
                    }
                    col += stepx;
                }
                row += stepy;
            }
            let mut candidates: Vec<(i32, i32)> = Vec::new();
            if sampled.len() <= 32 {
                candidates = sampled;
            } else {
                let n = sampled.len();
                for k in 0..32 {
                    candidates.push(sampled[(k * n) / 32]);
                }
            }
            if candidates.is_empty() {
                let mut row = bounds.y0;
                'full: while row < bounds.y1 {
                    let mut col = bounds.x0;
                    while col < bounds.x1 {
                        if clip_for_probe.alpha_at(col, row, band_top, scan_w) > 0.0 {
                            candidates.push((col, row));
                            if candidates.len() >= 16 {
                                break 'full;
                            }
                        }
                        col += 1;
                    }
                    row += 1;
                }
            }
            self.st.batch_points.clear();
            self.st.batch_groups.clear();
            let pn = 3usize;
            let pstep = 1.0 / pn as f64;
            for &(col, row_abs) in &candidates {
                let start = self.st.batch_points.len() as u32;
                for sy in 0..pn {
                    for sx in 0..pn {
                        let p_dev = Point::new(
                            f64::from(col) + (sx as f64 + 0.5) * pstep,
                            f64::from(row_abs) + (sy as f64 + 0.5) * pstep,
                        );
                        let p_shading = inv_device.apply(p_dev);
                        if let Some(bbox) = shading_bbox
                            && !bbox.contains(p_shading)
                        {
                            continue;
                        }
                        let point = match &to_domain {
                            Some(m) => m.apply(p_dev),
                            None => p_shading,
                        };
                        self.st.batch_points.push(point);
                    }
                }
                let count = self.st.batch_points.len() as u32 - start;
                self.st.batch_groups.push((col, row_abs, start, count));
            }
            let mut varied = candidates.is_empty();
            if !self.st.batch_groups.is_empty() {
                self.st.batch_results.clear();
                self.st
                    .batch_results
                    .resize(self.st.batch_points.len(), None);
                if let Some(batch) = self.plan.batches[shading_id.index()].as_ref() {
                    let st = &mut *self.st;
                    shade.colors_at(batch, &st.batch_points, &mut st.batch_results);
                }
                let mut partial_pixels = 0usize;
                let mut varied_pixels = 0usize;
                let mut painted_pixels = 0usize;
                let total_pixels = self.st.batch_groups.len();
                for &(_, _, start, count) in &self.st.batch_groups {
                    let mut any_some = false;
                    let mut any_none = false;
                    let mut min = [1.0f32; 3];
                    let mut max = [0.0f32; 3];
                    for k in start..start + count {
                        match self.st.batch_results[k as usize] {
                            Some(c) => {
                                any_some = true;
                                for ch in 0..3 {
                                    min[ch] = min[ch].min(c[ch]);
                                    max[ch] = max[ch].max(c[ch]);
                                }
                            }
                            None => any_none = true,
                        }
                    }
                    if any_some {
                        painted_pixels += 1;
                    }
                    if any_some && any_none {
                        partial_pixels += 1;
                    }
                    if any_some && (0..3).any(|ch| max[ch] - min[ch] > THRESHOLD) {
                        varied_pixels += 1;
                    }
                }
                varied = total_pixels > 0
                    && ((painted_pixels > 0 && varied_pixels * 2 >= painted_pixels)
                        || partial_pixels * 2 >= total_pixels);
                if total_pixels == 0 {
                    varied = true;
                }
            }
            if varied { 10 } else { 1 }
        };
        let _ = dctx;
        let paint = ShadePaint {
            shading_id,
            inv_device,
            to_domain,
            shading_bbox,
            alpha_base,
            blend,
        };
        self.paint_shade_blocks(&paint, bounds, grid, clip, mask)
    }
    /// Evalúa el sombreado por lotes: el resultado es el mismo y la memoria
    /// de la evaluación no crece con la franja ni con el ancho.
    pub(super) fn paint_shade_slabs(
        &mut self,
        paint: &ShadePaint,
        bounds: Region,
        grid: usize,
        clip: &super::clip::ClipMask,
        mask: Option<&std::sync::Arc<MaskData>>,
    ) -> Result<(), Error> {
        let per_pixel = grid * grid;
        let per_row = bounds.width() as usize * per_pixel;
        if per_row <= BATCH_POINTS {
            let rows = (BATCH_POINTS / per_row.max(1)).max(1) as i32;
            let mut top = bounds.y0;
            while top < bounds.y1 {
                let slab = Region {
                    y0: top,
                    y1: top.saturating_add(rows).min(bounds.y1),
                    ..bounds
                };
                self.paint_shade_rows(paint, slab, grid, clip, mask)?;
                top = slab.y1;
            }
        } else {
            let cols = (BATCH_POINTS / per_pixel.max(1)).max(1) as i32;
            for row in bounds.y0..bounds.y1 {
                let mut left = bounds.x0;
                while left < bounds.x1 {
                    let slab = Region {
                        x0: left,
                        x1: left.saturating_add(cols).min(bounds.x1),
                        y0: row,
                        y1: row + 1,
                    };
                    self.paint_shade_rows(paint, slab, grid, clip, mask)?;
                    left = slab.x1;
                }
            }
        }
        Ok(())
    }

    /// Evalúa y compone las filas `rows` del sombreado.
    fn paint_shade_rows(
        &mut self,
        paint: &ShadePaint,
        rows: Region,
        grid: usize,
        clip: &super::clip::ClipMask,
        mask: Option<&std::sync::Arc<MaskData>>,
    ) -> Result<(), Error> {
        let index = paint.shading_id.index();
        let shade = &self.scene.shadings[index];
        let batch = self.plan.batches[index].as_ref();
        let ramp = match batch {
            // Con cientos de sombreados, casi todos diminutos, una tabla por
            // cada uno costaría más que las muestras.
            Some(batch)
                if paint.to_domain.is_none()
                    && grid > 2
                    && self.scene.shadings.len() <= MAX_RAMPS =>
            {
                self.plan.ramps[index]
                    .get_or_init(|| Ramp::new(shade, batch))
                    .as_ref()
                    .and_then(|r| r.select(batch, shade.pixel_step(&paint.inv_device)))
            }
            _ => None,
        };
        self.collect_shade_points(paint, rows, grid, ramp);
        self.composite_flat_pixels(paint, clip, mask);
        if self.st.batch_groups.is_empty() {
            return Ok(());
        }
        self.st.batch_results.clear();
        self.st
            .batch_results
            .resize(self.st.batch_points.len(), None);
        let batch =
            batch.ok_or_else(|| Error::Invalid("función de sombreado no preparada".into()))?;
        let st = &mut *self.st;
        match ramp {
            Some(ramp) => {
                shade.ramp_colors_at(ramp, batch, &st.batch_points, &mut st.batch_results)
            }
            None => shade.colors_at(batch, &st.batch_points, &mut st.batch_results),
        }
        self.composite_shade_groups(paint, grid, clip, mask);
        Ok(())
    }

    /// Los puntos a evaluar en las filas `rows`, agrupados por píxel.
    /// Con tabla, los píxeles que se resuelven con un color van aparte.
    fn collect_shade_points(
        &mut self,
        paint: &ShadePaint,
        rows: Region,
        grid: usize,
        ramp: Option<&Ramp>,
    ) {
        let ShadePaint {
            inv_device,
            to_domain,
            shading_bbox,
            ..
        } = *paint;
        let step = 1.0 / grid as f64;
        self.st.batch_points.clear();
        self.st.batch_pixels.clear();
        self.st.batch_groups.clear();
        self.st.batch_flat.clear();
        let shade = &self.scene.shadings[paint.shading_id.index()];
        for row_abs in rows.y0..rows.y1 {
            for col in rows.x0..rows.x1 {
                if let Some(ramp) = ramp {
                    let points = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0), (0.5, 0.5)].map(
                        |(dx, dy)| {
                            inv_device
                                .apply(Point::new(f64::from(col) + dx, f64::from(row_abs) + dy))
                        },
                    );
                    if shading_bbox.is_none_or(|b| points.iter().all(|&p| b.contains(p)))
                        && let Some(color) = shade.ramp_pixel(ramp, points)
                    {
                        self.st.batch_flat.push((col, row_abs, color));
                        continue;
                    }
                }
                let start = self.st.batch_points.len() as u32;
                for sy in 0..grid {
                    for sx in 0..grid {
                        let p_dev = Point::new(
                            f64::from(col) + (sx as f64 + 0.5) * step,
                            f64::from(row_abs) + (sy as f64 + 0.5) * step,
                        );
                        let p_shading = inv_device.apply(p_dev);
                        if let Some(bbox) = shading_bbox
                            && !bbox.contains(p_shading)
                        {
                            continue;
                        }
                        let point = match &to_domain {
                            Some(m) => m.apply(p_dev),
                            None => p_shading,
                        };
                        self.st.batch_points.push(point);
                    }
                }
                let count = self.st.batch_points.len() as u32 - start;
                if count > 0 {
                    self.st.batch_groups.push((col, row_abs, start, count));
                }
            }
        }
    }

    /// Compone los píxeles de un solo color, cubiertos enteros.
    fn composite_flat_pixels(
        &mut self,
        paint: &ShadePaint,
        clip: &super::clip::ClipMask,
        mask: Option<&std::sync::Arc<MaskData>>,
    ) {
        let (width, band_top) = (self.width, self.band_top);
        let layer = self.st.stack.last_mut().expect("capa");
        for &(col, row, color) in &self.st.batch_flat {
            let clip_a = clip.alpha_at(col, row, band_top, width);
            let alpha = paint.alpha_base * clip_a * mask.map_or(1.0, |m| m.at(col, row));
            if clip_a > 0.0 && alpha > 0.0 {
                layer.composite(col, row, color, alpha, paint.blend);
            }
        }
    }

    /// Promedia las muestras de cada píxel y las compone en la capa.
    fn composite_shade_groups(
        &mut self,
        paint: &ShadePaint,
        grid: usize,
        clip: &super::clip::ClipMask,
        mask: Option<&std::sync::Arc<MaskData>>,
    ) {
        let ShadePaint {
            alpha_base, blend, ..
        } = *paint;
        let width = self.width;
        let band_top = self.band_top;
        let group_count = self.st.batch_groups.len();
        let total_samples = (grid * grid) as f32;
        let mut layer = self.st.stack.pop().expect("capa");
        for gi in 0..group_count {
            let (col, row_abs, start, count) = self.st.batch_groups[gi];
            let mut sum = [0.0f32; 3];
            let mut covered = 0u32;
            for k in start..start + count {
                if let Some(color) = self.st.batch_results[k as usize] {
                    sum[0] += color[0];
                    sum[1] += color[1];
                    sum[2] += color[2];
                    covered += 1;
                }
            }
            if covered == 0 {
                continue;
            }
            let clip_a = clip.alpha_at(col, row_abs, band_top, width);
            if clip_a <= 0.0 {
                continue;
            }
            let mask_a = mask.map_or(1.0, |m| m.at(col, row_abs));
            let coverage = covered as f32 / total_samples;
            let inv = 1.0 / covered as f32;
            let color = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
            let alpha = coverage * alpha_base * clip_a * mask_a;
            if alpha > 0.0 {
                layer.composite(col, row_abs, color, alpha, blend);
            }
        }
        self.st.stack.push(layer);
    }
}
