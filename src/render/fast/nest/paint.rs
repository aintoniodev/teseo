//! Relleno de un trazado con un mosaico anidado, dentro de una banda.

use super::eval::{Block, Instance};
use super::model::{STRIP_ROWS, Strips};
use crate::error::Error;
use crate::geom::Matrix;
use crate::render::fast::band::BandWorker;
use crate::render::fast::clip::ClipMask;
use crate::render::fast::coverage::Coverage;
use crate::render::fast::flatten::Region;
use crate::render::fast::mask::MaskData;
use crate::scene::{Blend, TilingId};
use std::sync::Arc;

impl BandWorker<'_> {
    /// Pinta la cobertura de un relleno de mosaico: con el mosaico anidado si
    /// se compiló y, si no, celda a celda.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::render::fast) fn paint_tiling_coverage(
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
        let args = (&shape_cov, &shape_region);
        if self.paint_nest(
            tiling_id,
            args,
            alpha_base,
            blend,
            node_to_device,
            clip,
            mask,
        )? {
            return Ok(());
        }
        self.paint_tiling_cells(
            tiling_id,
            shape_cov,
            shape_region,
            alpha_base,
            blend,
            node_to_device,
            depth,
            clip,
            mask,
        )
    }

    /// Pinta la cobertura de un relleno con el mosaico anidado `tiling_id`.
    /// Devuelve `false` (sin dibujar nada) si ese mosaico no se compiló.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::render::fast) fn paint_nest(
        &mut self,
        tiling_id: TilingId,
        (shape, region): (&Coverage, &Region),
        alpha_base: f32,
        blend: Blend,
        node_to_device: Matrix,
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
        let instance = instance.on_page(self.width * self.height);
        let key = (root, pattern_to_device_bits(&pattern_to_device));
        let colors = match instance.period(&pattern_to_device) {
            Some(period) => Colors::Periodic {
                instance: &instance,
                strips: plan.nest.strips(key, period),
            },
            None => Colors::Band {
                bytes: self.nest_colors(&instance, shape, region),
                width: self.width,
                band_top: self.band_top,
            },
        };
        let (width, band_top) = (self.width, self.band_top);
        let layer = self.st.stack.last_mut().expect("capa");
        let lut: [f32; 256] = std::array::from_fn(|v| v as f32 / 255.0);
        let opaque = alpha_base >= 1.0 && blend == Blend::Normal && mask.is_none();
        let direct = opaque && matches!(clip, ClipMask::Full);
        for span in shape.spans() {
            let row_abs = region.y0 + span.y as i32;
            let col0 = region.x0 + span.x as i32;
            let full = direct && span.is_full();
            colors.runs(row_abs, col0, span.len as usize, |start, bytes| {
                if full && layer.paint_opaque_run(start, row_abs, bytes, &lut) {
                    return;
                }
                for (k, rgb) in bytes.as_chunks::<3>().0.iter().enumerate() {
                    let col = start + k as i32;
                    let clip_a = clip.alpha_at(col, row_abs, band_top, width);
                    let cov_a = shape.alpha_of(span, (col - col0) as u32) as f32 / 65535.0;
                    let mask_a = mask.map_or(1.0, |m| m.at(col, row_abs));
                    let alpha = cov_a * alpha_base * clip_a * mask_a;
                    if alpha > 0.0 {
                        let color = rgb.map(|v| lut[usize::from(v)]);
                        if alpha >= 1.0 && blend == Blend::Normal {
                            layer.paint_opaque(col, row_abs, color);
                        } else {
                            layer.composite(col, row_abs, color, alpha, blend);
                        }
                    }
                }
            });
        }
        Ok(true)
    }

    /// Columnas de bloques que toca la cobertura.
    fn needed_columns(&self, shape: &Coverage, region: &Region, block: i32) -> Vec<bool> {
        let width = self.width;
        let columns = width.div_ceil(block as usize);
        let mut needed = vec![false; columns];
        for span in shape.spans() {
            let col0 = (region.x0 + span.x as i32).max(0);
            let col1 = (region.x0 + (span.x + span.len) as i32).min(width as i32);
            if col1 > col0 {
                let first = (col0 / block) as usize;
                let last = ((col1 - 1) / block) as usize;
                needed[first..=last].fill(true);
            }
        }
        needed
    }

    /// Colores de los bloques de la banda que toca la cobertura.
    fn nest_colors(&self, instance: &Instance<'_>, shape: &Coverage, region: &Region) -> Vec<u8> {
        let width = self.width;
        let wide = instance.block_width();
        let needed = self.needed_columns(shape, region, wide);
        let mut colors = vec![0u8; width * self.band_h * 3];
        let mut block = Block::new(&mut colors, width, 0, self.band_top);
        let (y0, y1) = (self.band_top, self.band_top + self.band_h as i32);
        let mut column = 0;
        // Columnas seguidas van en un solo bloque: las filas avanzan de golpe.
        for run in needed.chunk_by(|a, b| a == b) {
            let x0 = column as i32 * wide;
            column += run.len();
            let x1 = (column as i32 * wide).min(width as i32);
            if run[0] {
                instance.render_block(&mut block, x0, y0, x1, y1);
            }
        }
        colors
    }
}

fn pattern_to_device_bits(m: &crate::geom::Matrix) -> [u64; 6] {
    [m.a, m.b, m.c, m.d, m.e, m.f].map(f64::to_bits)
}

/// De dónde salen los colores de los píxeles de una fila.
enum Colors<'a> {
    /// Banda ya evaluada, con `width` píxeles por fila.
    Band {
        bytes: Vec<u8>,
        width: usize,
        band_top: i32,
    },
    /// Franjas de un periodo entero en píxeles, que se evalúan al pedirlas.
    Periodic {
        instance: &'a Instance<'a>,
        strips: Arc<Strips>,
    },
}

impl Colors<'_> {
    /// Entrega en tramos contiguos los `len` píxeles de la fila `row` desde
    /// `col0`: `f(columna, rgb)`.
    fn runs(&self, row: i32, col0: i32, len: usize, mut f: impl FnMut(i32, &[u8])) {
        match self {
            Colors::Band {
                bytes,
                width,
                band_top,
            } => {
                let at = ((row - band_top) as usize * width + col0 as usize) * 3;
                f(col0, &bytes[at..at + len * 3]);
            }
            Colors::Periodic { instance, strips } => {
                let (px, py) = strips.period;
                let ty = row.rem_euclid(py as i32) as usize;
                let strip = strip_of(instance, strips, ty);
                let line = &strip[(ty % STRIP_ROWS) * px * 3..][..px * 3];
                let (mut x, end) = (col0, col0 + len as i32);
                while x < end {
                    let tx = x.rem_euclid(px as i32) as usize;
                    let run = ((end - x) as usize).min(px - tx);
                    f(x, &line[tx * 3..(tx + run) * 3]);
                    x += run as i32;
                }
            }
        }
    }
}

/// Franja del periodo que contiene la fila `ty`, evaluada la primera vez.
fn strip_of<'s>(instance: &Instance<'_>, strips: &'s Strips, ty: usize) -> &'s [u8] {
    let (px, py) = strips.period;
    strips.rows[ty / STRIP_ROWS].get_or_init(|| {
        let y0 = (ty / STRIP_ROWS * STRIP_ROWS) as i32;
        let y1 = (y0 + STRIP_ROWS as i32).min(py as i32);
        let mut out = vec![0u8; px * (y1 - y0) as usize * 3];
        let mut block = Block::new(&mut out, px, 0, y0);
        instance.render_block(&mut block, 0, y0, px as i32, y1);
        out
    })
}
