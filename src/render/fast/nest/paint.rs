//! Relleno de un trazado con un mosaico anidado, dentro de una banda.

use super::eval::{Block, Instance};
use super::model::{STRIP_ROWS, Strips};
use crate::error::Error;
use crate::render::fast::band::BandWorker;
use crate::render::fast::clip::ClipMask;
use crate::render::fast::coverage::Coverage;
use crate::render::fast::flatten::Region;
use crate::render::fast::mask::MaskData;
use crate::scene::{Blend, TilingId};
use std::sync::Arc;

/// Ancho en píxeles de los bloques que se evalúan juntos.
const BLOCK_WIDTH: i32 = 16;

impl BandWorker<'_> {
    /// Pinta la cobertura de un relleno con el mosaico anidado `tiling_id`.
    /// Devuelve `false` (sin dibujar nada) si ese mosaico no se compiló.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::render::fast) fn paint_nest(
        &mut self,
        tiling_id: TilingId,
        shape: &Coverage,
        region: &Region,
        alpha_base: f32,
        blend: Blend,
        node_to_device: crate::geom::Matrix,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) -> Result<bool, Error> {
        let plan = self.plan;
        let Some(root) = plan.nest.root(tiling_id) else {
            return Ok(false);
        };
        let tiling = &self.scene.tilings[tiling_id.index()];
        let pattern_to_device = tiling.to_node.then(node_to_device);
        let Some(instance) = Instance::new(&plan.nest, root, &pattern_to_device) else {
            return Ok(true);
        };
        let key = (root, pattern_to_device_bits(&pattern_to_device));
        let colors = match instance.period(&pattern_to_device) {
            Some(period) => {
                self.nest_colors_periodic(&instance, plan.nest.strips(key, period), shape, region)
            }
            None => self.nest_colors(&instance, shape, region),
        };
        let (width, band_top) = (self.width, self.band_top);
        let layer = self.st.stack.last_mut().expect("capa");
        let lut: [f32; 256] = std::array::from_fn(|v| v as f32 / 255.0);
        let opaque = alpha_base >= 1.0 && blend == Blend::Normal && mask.is_none();
        for span in shape.spans() {
            let row_abs = region.y0 + span.y as i32;
            let col0 = region.x0 + span.x as i32;
            let row = (row_abs - band_top) as usize * width;
            if opaque && span.is_full() && matches!(clip, ClipMask::Full) && col0 >= 0 {
                let from = (row + col0 as usize) * 3;
                let to = from + span.len as usize * 3;
                if to <= colors.len()
                    && layer.paint_opaque_run(col0, row_abs, &colors[from..to], &lut)
                {
                    continue;
                }
            }
            for i in 0..span.len {
                let col = col0 + i as i32;
                let clip_a = clip.alpha_at(col, row_abs, band_top, width);
                let cov_a = shape.alpha_of(span, i) as f32 / 65535.0;
                let mask_a = mask.map_or(1.0, |m| m.at(col, row_abs));
                let alpha = cov_a * alpha_base * clip_a * mask_a;
                if alpha > 0.0 {
                    let at = (row + col as usize) * 3;
                    let color =
                        [colors[at], colors[at + 1], colors[at + 2]].map(|v| f32::from(v) / 255.0);
                    if alpha >= 1.0 && blend == Blend::Normal {
                        layer.paint_opaque(col, row_abs, color);
                    } else {
                        layer.composite(col, row_abs, color, alpha, blend);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Colores de la banda copiados de las franjas del periodo.
    fn nest_colors_periodic(
        &self,
        instance: &Instance<'_>,
        strips: Arc<Strips>,
        shape: &Coverage,
        region: &Region,
    ) -> Vec<u8> {
        let width = self.width;
        let (px, py) = strips.period;
        let needed = self.needed_columns(shape, region);
        let mut colors = vec![0u8; width * self.band_h * 3];
        for (row, dst) in colors.chunks_exact_mut(width * 3).enumerate() {
            let ty = (self.band_top + row as i32).rem_euclid(py as i32) as usize;
            let strip = strips.rows[ty / STRIP_ROWS].get_or_init(|| {
                let y0 = (ty / STRIP_ROWS * STRIP_ROWS) as i32;
                let y1 = (y0 + STRIP_ROWS as i32).min(py as i32);
                let mut out = vec![0u8; px * (y1 - y0) as usize * 3];
                let mut block = Block {
                    out: &mut out,
                    stride: px,
                    x_base: 0,
                    y_base: y0,
                };
                for x0 in (0..px as i32).step_by(BLOCK_WIDTH as usize) {
                    instance.render_block(
                        &mut block,
                        x0,
                        y0,
                        (x0 + BLOCK_WIDTH).min(px as i32),
                        y1,
                    );
                }
                out
            });
            let line = &strip[(ty % STRIP_ROWS) * px * 3..][..px * 3];
            for (column, _) in needed.iter().enumerate().filter(|(_, need)| **need) {
                let mut x = column * BLOCK_WIDTH as usize;
                let end = (x + BLOCK_WIDTH as usize).min(width);
                while x < end {
                    let tx = x % px;
                    let run = (end - x).min(px - tx);
                    dst[x * 3..(x + run) * 3].copy_from_slice(&line[tx * 3..(tx + run) * 3]);
                    x += run;
                }
            }
        }
        colors
    }

    /// Columnas de bloques que toca la cobertura.
    fn needed_columns(&self, shape: &Coverage, region: &Region) -> Vec<bool> {
        let width = self.width;
        let columns = width.div_ceil(BLOCK_WIDTH as usize);
        let mut needed = vec![false; columns];
        for span in shape.spans() {
            let col0 = (region.x0 + span.x as i32).max(0);
            let col1 = (region.x0 + (span.x + span.len) as i32).min(width as i32);
            if col1 > col0 {
                let first = (col0 / BLOCK_WIDTH) as usize;
                let last = ((col1 - 1) / BLOCK_WIDTH) as usize;
                needed[first..=last].fill(true);
            }
        }
        needed
    }

    /// Colores de los bloques de la banda que toca la cobertura.
    fn nest_colors(&self, instance: &Instance<'_>, shape: &Coverage, region: &Region) -> Vec<u8> {
        let width = self.width;
        let needed = self.needed_columns(shape, region);
        let mut colors = vec![0u8; width * self.band_h * 3];
        let mut block = Block {
            out: &mut colors,
            stride: width,
            x_base: 0,
            y_base: self.band_top,
        };
        for (column, _) in needed.iter().enumerate().filter(|(_, need)| **need) {
            let x0 = column as i32 * BLOCK_WIDTH;
            let x1 = (x0 + BLOCK_WIDTH).min(width as i32);
            let (y0, y1) = (self.band_top, self.band_top + self.band_h as i32);
            instance.render_block(&mut block, x0, y0, x1, y1);
        }
        colors
    }
}

fn pattern_to_device_bits(m: &crate::geom::Matrix) -> [u64; 6] {
    [m.a, m.b, m.c, m.d, m.e, m.f].map(f64::to_bits)
}
