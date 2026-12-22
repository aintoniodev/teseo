//! Sombreado de función por bloques: donde la función es suave bastan pocas
//! muestras por píxel.
//!
//! La decisión sale de la función (`Function::bend_bound`), no de sondas, y los
//! bloques van alineados con la página: no depende de las franjas. Donde no hay
//! cota quedan las muestras de siempre.

use super::band::BandWorker;
use super::clip::ClipMask;
use super::flatten::Region;
use super::mask::MaskData;
use super::shade::ShadePaint;
use crate::error::Error;
use crate::function::Axis;
use crate::geom::{Matrix, Point, Rect};
use crate::shading::{Shading, ShadingKind};
use std::sync::Arc;

/// Lado del bloque en píxeles.
const BLOCK: i32 = 8;
/// Error de color que se admite en un píxel por la regla del punto medio: un
/// nivel de 8 bits, así que la media de la página no pasa de uno.
const TOLERANCE: f64 = 1.0 / 255.0;
const LEAST_GRID: usize = 2;

/// Lo que hace falta de un sombreado para decidir las muestras de un bloque.
struct Smoothness<'a> {
    shade: &'a Shading,
    to_domain: Matrix,
    to_shading: Matrix,
}

impl Smoothness<'_> {
    /// Muestras por lado en el bloque de píxeles `(x, y)`, sin pasar de `most`.
    fn grid(&self, (x, y): (i32, i32), most: usize) -> usize {
        let pixels = Rect::new(
            f64::from(x),
            f64::from(y),
            f64::from(x + BLOCK),
            f64::from(y + BLOCK),
        );
        self.bend(&pixels).map_or(most, |bend| {
            // Error ≤ curvatura / (12 g²).
            let needed = (bend / (12.0 * TOLERANCE)).sqrt().ceil();
            (needed as usize).clamp(LEAST_GRID, most)
        })
    }

    fn bend(&self, pixels: &Rect) -> Option<f64> {
        let ShadingKind::FunctionBased {
            domain, function, ..
        } = &self.shade.kind
        else {
            return None;
        };
        if let Some(bbox) = self.shade.bbox {
            let covered = pixels.transform_bbox(&self.to_shading);
            let corners = [(covered.x0(), covered.y0()), (covered.x1(), covered.y1())];
            corners
                .iter()
                .all(|&(x, y)| bbox.contains(Point::new(x, y)))
                .then_some(())?;
        }
        let boxed = pixels.transform_bbox(&self.to_domain);
        let inside = boxed.x0() >= domain[0]
            && boxed.x1() <= domain[1]
            && boxed.y0() >= domain[2]
            && boxed.y1() <= domain[3];
        inside.then_some(())?;
        let m = &self.to_domain;
        function.bend_bound(&[
            Axis {
                lo: boxed.x0(),
                hi: boxed.x1(),
                slope: m.a.abs().max(m.c.abs()),
            },
            Axis {
                lo: boxed.y0(),
                hi: boxed.y1(),
                slope: m.b.abs().max(m.d.abs()),
            },
        ])
    }
}

/// Primer borde de bloque después de `v`, sin pasar de `end`.
fn block_end(v: i32, end: i32) -> i32 {
    (v.div_euclid(BLOCK) * BLOCK + BLOCK).min(end)
}

impl BandWorker<'_> {
    /// Pinta `bounds` con `most` muestras por lado o las que pida cada bloque.
    /// Los bloques seguidos de una fila con las mismas van juntos.
    pub(super) fn paint_shade_blocks(
        &mut self,
        paint: &ShadePaint,
        bounds: Region,
        most: usize,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) -> Result<(), Error> {
        let scene = self.scene;
        let smooth = paint.to_domain.map(|to_domain| Smoothness {
            shade: &scene.shadings[paint.shading_id.index()],
            to_domain,
            to_shading: paint.inv_device,
        });
        let Some(smooth) = smooth.filter(|_| most > LEAST_GRID) else {
            return self.paint_shade_slabs(paint, bounds, most, clip, mask);
        };
        let mut top = bounds.y0;
        while top < bounds.y1 {
            let bottom = block_end(top, bounds.y1);
            let row = top.div_euclid(BLOCK) * BLOCK;
            let grid_at = |x: i32| smooth.grid((x.div_euclid(BLOCK) * BLOCK, row), most);
            let mut left = bounds.x0;
            let mut grid = grid_at(left);
            while left < bounds.x1 {
                let mut right = block_end(left, bounds.x1);
                let mut following = grid;
                while right < bounds.x1 {
                    following = grid_at(right);
                    if following != grid {
                        break;
                    }
                    right = block_end(right, bounds.x1);
                }
                let region = Region {
                    x0: left,
                    x1: right,
                    y0: top,
                    y1: bottom,
                };
                self.paint_shade_slabs(paint, region, grid, clip, mask)?;
                (left, grid) = (right, following);
            }
            top = bottom;
        }
        Ok(())
    }
}
