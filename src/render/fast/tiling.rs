//! Mosaicos: se dibujan las celdas que tocan la región visible, en el mismo
//! orden que el modo exacto, con una capa aislada por celda.

use super::band::BandWorker;
use super::canvas::{intersect, pixel_box};
use super::clip::{ClipMask, flatten_rect_edges};
use super::coverage::Coverage;
use super::flatten::Region;
use super::mask::MaskData;
use super::plan::{MAX_CELLS, MOSAIC_MESSAGE, cells_over_interval};
use crate::error::Error;
use crate::geom::{Matrix, Rect};
use crate::scene::{Blend, FillRule, Scene, TilingId};
use std::sync::Arc;

fn fill_shape_dense(
    shape_cov: &Coverage,
    shape_region: &Region,
    width: usize,
    band_top: i32,
    band_h: usize,
    dense: &mut Vec<f32>,
) -> Option<Region> {
    dense.clear();
    dense.resize(width * band_h, 0.0);
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for span in shape_cov.spans() {
        let row_abs = shape_region.y0 + span.y as i32;
        if row_abs < band_top || row_abs >= band_top + band_h as i32 {
            continue;
        }
        let row_rel = (row_abs - band_top) as usize;
        let col0 = shape_region.x0 + span.x as i32;
        for i in 0..span.len {
            let col = col0 + i as i32;
            if col < 0 || col >= width as i32 {
                continue;
            }
            let alpha = shape_cov.alpha_of(span, i) as f32 / 65535.0;
            if alpha <= 0.0 {
                continue;
            }
            dense[row_rel * width + col as usize] = alpha;
            min_x = min_x.min(col);
            max_x = max_x.max(col + 1);
            min_y = min_y.min(row_abs);
            max_y = max_y.max(row_abs + 1);
        }
    }
    if min_x > max_x || min_y > max_y {
        None
    } else {
        Some(Region {
            x0: min_x,
            y0: min_y,
            x1: max_x,
            y1: max_y,
        })
    }
}

fn cell_bbox_coverage(
    worker: &mut BandWorker<'_>,
    shifted: &Rect,
    pattern_to_device: &Matrix,
    layer_rect: &Region,
    buf: &mut Vec<u16>,
) {
    let lw = (layer_rect.x1 - layer_rect.x0).max(0) as usize;
    let lh = (layer_rect.y1 - layer_rect.y0).max(0) as usize;
    let need = lw * lh;
    buf.clear();
    buf.resize(need, 0);
    flatten_rect_edges(shifted, pattern_to_device, layer_rect, &mut worker.st.lines);
    worker.st.rasterizer.fill(
        &worker.st.lines,
        FillRule::NonZero,
        layer_rect,
        &mut worker.st.coverage,
    );
    for span in worker.st.coverage.spans() {
        let row = span.y as usize;
        if row >= lh {
            continue;
        }
        for i in 0..span.len {
            let col = span.x as usize + i as usize;
            if col < lw {
                buf[row * lw + col] = worker.st.coverage.alpha_of(span, i);
            }
        }
    }
}

/// Desplazamiento de una celda; con índice cero no se resta nada.
#[inline]
pub(super) fn cell_offset(index: i64, step: f64) -> f64 {
    if index == 0 { 0.0 } else { index as f64 * step }
}

impl BandWorker<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_tiling_coverage(
        &mut self,
        tiling_id: TilingId,
        shape_cov: Coverage,
        shape_region: Region,
        alpha_base: f32,
        blend: Blend,
        node_to_device: Matrix,
        depth: usize,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) -> Result<(), Error> {
        if self.paint_nest(
            tiling_id,
            &shape_cov,
            &shape_region,
            alpha_base,
            blend,
            node_to_device,
            clip,
            mask,
        )? {
            return Ok(());
        }
        let scene: &Scene = self.scene;
        let tiling = &scene.tilings[tiling_id.index()];
        let cell_node_id = tiling.cell;
        let tiling_bbox = tiling.bbox;
        let (x_step, y_step) = (tiling.x_step, tiling.y_step);
        let pattern_to_device = tiling.to_node.then(node_to_device);
        if tiling.to_node.invert().is_none() {
            return Ok(());
        }
        if x_step == 0.0 || y_step == 0.0 {
            return Err(Error::Invalid("el paso del patrón es cero".into()));
        }
        let Some(inv_pattern) = pattern_to_device.invert() else {
            return Ok(());
        };
        let Some(clip_bounds) = clip.bounds(self.band_region) else {
            return Ok(());
        };
        let width = self.width;
        let band_h = self.band_h;
        let band_top = self.band_top;
        let mut shape_dense = Vec::new();
        let Some(shape_bbox) = fill_shape_dense(
            &shape_cov,
            &shape_region,
            width,
            band_top,
            band_h,
            &mut shape_dense,
        ) else {
            return Ok(());
        };
        let shape_rect = Rect::new(
            shape_bbox.x0 as f64,
            shape_bbox.y0 as f64,
            shape_bbox.x1 as f64,
            shape_bbox.y1 as f64,
        );
        let pat = shape_rect.transform_bbox(&inv_pattern);
        let (min_cx, max_cx) = cells_over_interval(
            pat.x0(),
            pat.x1(),
            tiling_bbox.x0(),
            tiling_bbox.x1(),
            x_step,
        )?;
        let (min_cy, max_cy) = cells_over_interval(
            pat.y0(),
            pat.y1(),
            tiling_bbox.y0(),
            tiling_bbox.y1(),
            y_step,
        )?;
        if min_cx > max_cx || min_cy > max_cy {
            return Ok(());
        }
        let cell_count =
            ((max_cx - min_cx + 1) as u128).saturating_mul((max_cy - min_cy + 1) as u128);
        if cell_count > MAX_CELLS {
            return Err(Error::Unsupported(MOSAIC_MESSAGE.into()));
        }
        let cell_node = &scene.nodes[cell_node_id.index()];
        let skip_bbox = cell_node.bbox == Some(tiling_bbox);
        let mut cell_cov = std::mem::take(&mut self.st.cell_cov);
        for cy in min_cy..=max_cy {
            for cx in min_cx..=max_cx {
                if let Err(e) = self.paint_one_cell(
                    cx,
                    cy,
                    x_step,
                    y_step,
                    tiling_bbox,
                    &pattern_to_device,
                    cell_node_id,
                    skip_bbox,
                    depth,
                    &shape_dense,
                    &shape_bbox,
                    &clip_bounds,
                    alpha_base,
                    blend,
                    clip,
                    mask,
                    &mut cell_cov,
                ) {
                    self.st.cell_cov = cell_cov;
                    return Err(e);
                }
            }
        }
        self.st.cell_cov = cell_cov;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_one_cell(
        &mut self,
        cx: i64,
        cy: i64,
        x_step: f64,
        y_step: f64,
        tiling_bbox: Rect,
        pattern_to_device: &Matrix,
        cell_node_id: crate::scene::NodeId,
        skip_bbox: bool,
        depth: usize,
        shape_dense: &[f32],
        shape_bbox: &Region,
        clip_bounds: &Region,
        alpha_base: f32,
        blend: Blend,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
        cell_cov: &mut Vec<u16>,
    ) -> Result<(), Error> {
        let dx = cell_offset(cx, x_step);
        let dy = cell_offset(cy, y_step);
        let shifted = Rect::new(
            tiling_bbox.x0() + dx,
            tiling_bbox.y0() + dy,
            tiling_bbox.x1() + dx,
            tiling_bbox.y1() + dy,
        );
        let dev_box = shifted.transform_bbox(pattern_to_device);
        let box_px = pixel_box(dev_box, self.width as u32, self.height as u32);
        let parent_rect = self.top_rect();
        let mut layer_rect = intersect(self.band_region, box_px);
        layer_rect = intersect(layer_rect, *shape_bbox);
        layer_rect = intersect(layer_rect, *clip_bounds);
        layer_rect = intersect(layer_rect, parent_rect);
        if layer_rect.is_empty() {
            return Ok(());
        }
        let cell_m = if dx == 0.0 && dy == 0.0 {
            *pattern_to_device
        } else {
            Matrix::translate(dx, dy).then(*pattern_to_device)
        };
        cell_bbox_coverage(self, &shifted, pattern_to_device, &layer_rect, cell_cov);
        if cell_cov.iter().all(|&v| v == 0) {
            return Ok(());
        }
        let scene = self.scene;
        let cell_node = &scene.nodes[cell_node_id.index()];
        if let Some(group) = cell_node.group
            && group.knockout
        {
            return Err(Error::Unsupported("grupo knockout".into()));
        }
        let mut cell_layer = self.st.free.pop().unwrap_or_default();
        cell_layer.init_isolated(layer_rect);
        self.st.stack.push(cell_layer);
        let render = self.render_node_direct(cell_node_id, cell_m, &[], true, depth + 1, skip_bbox);
        if let Err(e) = render {
            if let Some(l) = self.st.stack.pop() {
                self.st.free.push(l);
            }
            return Err(e);
        }
        let cell_layer = self.st.stack.pop().expect("capa de celda");
        self.composite_cell(
            &cell_layer,
            &layer_rect,
            shape_dense,
            cell_cov,
            alpha_base,
            blend,
            clip,
            mask,
        );
        self.st.free.push(cell_layer);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn composite_cell(
        &mut self,
        cell_layer: &super::canvas::Layer,
        layer_rect: &Region,
        shape_dense: &[f32],
        cell_cov: &[u16],
        alpha_base: f32,
        blend: Blend,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) {
        let width = self.width;
        let band_top = self.band_top;
        let lw = (layer_rect.x1 - layer_rect.x0) as usize;
        let parent = self.st.stack.last_mut().expect("capa padre");
        for row_abs in layer_rect.y0..layer_rect.y1 {
            let row_rel = (row_abs - band_top) as usize;
            let row_local = (row_abs - layer_rect.y0) as usize;
            for col in layer_rect.x0..layer_rect.x1 {
                let shape_a = shape_dense[row_rel * width + col as usize];
                if shape_a <= 0.0 {
                    continue;
                }
                let clip_a = clip.alpha_at(col, row_abs, band_top, width);
                if clip_a <= 0.0 {
                    continue;
                }
                let local = row_local * lw + (col - layer_rect.x0) as usize;
                let bbox_a = cell_cov[local] as f32 / 65535.0;
                if bbox_a <= 0.0 {
                    continue;
                }
                let base = local * 4;
                let ca = cell_layer.rgba[base + 3].clamp(0.0, 1.0);
                if ca <= 0.0 {
                    continue;
                }
                let cs = [
                    (cell_layer.rgba[base] / ca).clamp(0.0, 1.0),
                    (cell_layer.rgba[base + 1] / ca).clamp(0.0, 1.0),
                    (cell_layer.rgba[base + 2] / ca).clamp(0.0, 1.0),
                ];
                let mask_a = mask.map_or(1.0, |m| m.at(col, row_abs));
                let alpha = ca * alpha_base * mask_a * shape_a * clip_a * bbox_a;
                if alpha > 0.0 {
                    parent.composite(col, row_abs, cs, alpha, blend);
                }
            }
        }
    }
}
