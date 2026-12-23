//! Preparar un bloque en el hilo que lo interpreta.
//!
//! La entrega es en serie, y de lo que prepara casi nada depende de los
//! bloques anteriores: solo los trazos (su estilo puede ser heredado) y la
//! operación que continúa el trazado abierto. Todo lo demás se mide al
//! interpretar; la entrega completa esas operaciones y las mete en el reparto
//! por bandas.

use super::{BandLayout, band_span, route_bands, scene_is_simple};
use super::{MAX_FILL_POINTS, prepare_stroke_any};
use crate::content::parallel::Measure;
use crate::render::fast::bbox;
use crate::render::fast::flatten::Region;
use crate::render::fast::glyphs::GlyphBBoxes;
use crate::render::fast::rect_stroke::{GridSpill, RectStroke};
use crate::render::fast::tiny::invertible;
use crate::scene::{Op, PathData, PathId, Scene};
use crate::view::View;
use std::sync::Arc;

/// Entradas del reparto por bandas que se admiten en un bloque medido al
/// interpretar. Hay hasta 8 bloques adelantados a la vez: con este tope suman
/// 64 MiB como mucho. Uno que las pase lo prepara la entrega, de uno en uno.
const MAX_BLOCK_ENTRIES: usize = 1 << 21;

/// Lo que necesita preparar una operación además de la escena.
#[derive(Clone, Copy)]
pub(super) struct Measurer<'a> {
    pub(super) view: &'a View,
    pub(super) glyph_bbox: &'a GlyphBBoxes,
    pub(super) layout: BandLayout,
}

/// Plan de dibujo de una operación: rejilla rápida, si es un trazo que la
/// tiene, y caja en píxeles.
pub(super) type Planned = (Option<Arc<RectStroke>>, Region);

/// Las cajas y el reparto por bandas de un bloque.
pub(super) struct Layout {
    pub(super) boxes: Vec<Region>,
    pub(super) strokes: Vec<Option<Arc<RectStroke>>>,
    pub(super) band_offsets: Vec<u32>,
    pub(super) band_ops: Vec<u32>,
}

/// Un bloque medido al interpretarlo, a falta de las operaciones `late`.
pub(crate) struct Measured {
    layout: Layout,
    /// Índices, en orden, de lo que solo se sabe al entregar.
    late: Vec<u32>,
}

impl Measurer<'_> {
    /// Plan de `op`. `None` si no se puede dibujar en flujo.
    pub(super) fn plan_op(
        &self,
        scene: &Scene,
        op: &Op,
        ov: Option<(PathId, &PathData)>,
        prefix: &mut Option<GridSpill>,
    ) -> Option<Planned> {
        let mut stroke = None;
        match *op {
            Op::Fill { path, to_node, .. } => {
                if !invertible(&scene.matrices[to_node.index()]) {
                    return None;
                }
                if prefix.is_some() && ov.is_some_and(|(pid, _)| pid == path) {
                    return None;
                }
                let data = match ov {
                    Some((pid, data)) if pid == path => data.path_ref(),
                    _ => scene.paths.get(path)?,
                };
                // Cada banda recorre el trazado entero: un relleno enorme
                // cuesta mucho más aquí que en el camino general.
                if data.segments().next().is_none() || data.point_count() > MAX_FILL_POINTS {
                    return None;
                }
            }
            Op::Stroke { to_node, .. } => {
                if !invertible(&scene.matrices[to_node.index()]) {
                    return None;
                }
                let (fast, whole_page) =
                    prepare_stroke_any(scene, op, self.view, ov, prefix, self.layout)?;
                stroke = fast;
                if whole_page {
                    // Los rectángulos ya leídos no están en el trazado: la
                    // caja es la página entera y cada banda mira los suyos.
                    let page = Region {
                        x0: 0,
                        y0: 0,
                        x1: self.view.width as i32,
                        y1: self.view.height as i32,
                    };
                    return Some((stroke, page));
                }
            }
            Op::Glyphs { run, .. } => {
                if !invertible(&scene.runs.get(run.index())?.to_node) {
                    return None;
                }
            }
            _ => return None,
        }
        let region = bbox::simple_op_box(self.glyph_bbox, scene, op, self.view, ov);
        Some((stroke, region))
    }

    /// El plan de un bloque entero, con todo lo real ya a la vista.
    pub(super) fn plan_all(
        &self,
        scene: &Scene,
        ops: &[Op],
        ov: Option<(PathId, &PathData)>,
        mut prefix: Option<GridSpill>,
    ) -> Option<Layout> {
        if !scene_is_simple(scene) {
            return None;
        }
        let mut boxes = Vec::with_capacity(ops.len());
        let mut strokes = Vec::with_capacity(ops.len());
        for op in ops {
            let (stroke, region) = self.plan_op(scene, op, ov, &mut prefix)?;
            strokes.push(stroke);
            boxes.push(region);
        }
        let (band_offsets, band_ops) = route_bands(&boxes, self.layout.count, self.layout.height)?;
        Some(Layout {
            boxes,
            strokes,
            band_offsets,
            band_ops,
        })
    }

    /// Completa lo medido con las operaciones que faltaban. `None` si alguna
    /// no se puede dibujar en flujo.
    pub(super) fn complete(
        &self,
        measured: Measured,
        scene: &Scene,
        ops: &[Op],
        ov: Option<(PathId, &PathData)>,
        mut prefix: Option<GridSpill>,
    ) -> Option<Layout> {
        let Measured { mut layout, late } = measured;
        if late.is_empty() {
            return Some(layout);
        }
        for &index in &late {
            let op = ops.get(index as usize)?;
            let (stroke, region) = self.plan_op(scene, op, ov, &mut prefix)?;
            layout.strokes[index as usize] = stroke;
            layout.boxes[index as usize] = region;
        }
        let added = late.iter().map(|&index| &layout.boxes[index as usize]);
        let total = layout.band_ops.len() + band_entries(added, self.layout);
        (layout.band_offsets, layout.band_ops) = if total > MAX_BLOCK_ENTRIES {
            // Insertar tendría a la vez el reparto viejo, el nuevo y las
            // listas de lo insertado: se suelta lo viejo y se reparte entero.
            layout.band_ops = Vec::new();
            route_bands(&layout.boxes, self.layout.count, self.layout.height)?
        } else {
            splice_bands(&layout, &late, self.layout)?
        };
        Some(layout)
    }
}

impl Measured {
    /// Si lo medido sigue valiendo para estas operaciones: al casar el estado
    /// se quitan las que pintaban un trazado que no existía.
    pub(super) fn fits(&self, ops: usize) -> bool {
        self.layout.boxes.len() == ops
    }
}

impl Measure for Measurer<'_> {
    fn measure(&self, scene: &Scene, ops: &[Op], prior: Option<PathId>) -> Option<Measured> {
        if !scene_is_simple(scene) {
            return None;
        }
        let mut boxes = Vec::with_capacity(ops.len());
        let mut late = Vec::new();
        for (index, op) in ops.iter().enumerate() {
            let continues = matches!(*op, Op::Fill { path, .. } if Some(path) == prior);
            if continues || matches!(op, Op::Stroke { .. }) {
                late.push(u32::try_from(index).ok()?);
                boxes.push(Region {
                    x0: 0,
                    y0: 0,
                    x1: 0,
                    y1: 0,
                });
                continue;
            }
            boxes.push(self.plan_op(scene, op, None, &mut None)?.1);
        }
        // Antes de reservar nada: en una página alta, muchas figuras grandes
        // dan miles de millones de entradas.
        if band_entries(boxes.iter(), self.layout) > MAX_BLOCK_ENTRIES {
            return None;
        }
        let (band_offsets, band_ops) = route_bands(&boxes, self.layout.count, self.layout.height)?;
        let layout = Layout {
            strokes: vec![None; boxes.len()],
            boxes,
            band_offsets,
            band_ops,
        };
        Some(Measured { layout, late })
    }
}

/// Entradas que ocupa el reparto de `boxes`: una por banda que toca cada una.
fn band_entries<'a>(boxes: impl Iterator<Item = &'a Region>, bands: BandLayout) -> usize {
    boxes
        .filter_map(|b| band_span(b, bands.count, bands.height))
        .map(|span| span.end() - span.start() + 1)
        .fold(0, usize::saturating_add)
}

/// El reparto de `layout` más las operaciones `late`, que se repartieron como
/// vacías, cada una en su sitio del orden de pintado.
fn splice_bands(layout: &Layout, late: &[u32], bands: BandLayout) -> Option<(Vec<u32>, Vec<u32>)> {
    let mut extra: Vec<Vec<u32>> = vec![Vec::new(); bands.count];
    for &index in late {
        let region = layout.boxes[index as usize];
        if let Some(span) = band_span(&region, bands.count, bands.height) {
            for list in &mut extra[span] {
                list.push(index);
            }
        }
    }
    let added: usize = extra.iter().map(Vec::len).sum();
    let mut ops = Vec::with_capacity(layout.band_ops.len() + added);
    let mut offsets = Vec::with_capacity(bands.count + 1);
    offsets.push(0u32);
    for (band, list) in extra.iter().enumerate() {
        let (from, to) = (layout.band_offsets[band], layout.band_offsets[band + 1]);
        let mut old = &layout.band_ops[from as usize..to as usize];
        for &index in list {
            let before = old.partition_point(|&other| other < index);
            ops.extend_from_slice(&old[..before]);
            ops.push(index);
            old = &old[before..];
        }
        ops.extend_from_slice(old);
        offsets.push(u32::try_from(ops.len()).ok()?);
    }
    Some((offsets, ops))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(y0: i32, y1: i32) -> Region {
        Region {
            x0: 0,
            y0,
            x1: 9,
            y1,
        }
    }

    #[test]
    fn splicing_late_ops_gives_the_same_routing_as_routing_everything() {
        let bands = BandLayout {
            height: 8,
            count: 5,
        };
        let mut seed = 7u64;
        let mut roll = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        for _ in 0..200 {
            let count = roll(30) as usize;
            let boxes: Vec<Region> = (0..count)
                .map(|_| {
                    let top = roll(50) as i32 - 5;
                    region(top, top + roll(20) as i32)
                })
                .collect();
            let late: Vec<u32> = (0..count as u32).filter(|_| roll(4) == 0).collect();
            let mut early = boxes.clone();
            for &index in &late {
                early[index as usize] = region(0, 0);
            }
            let (band_offsets, band_ops) = route_bands(&early, bands.count, bands.height).unwrap();
            let layout = Layout {
                boxes: boxes.clone(),
                strokes: vec![None; count],
                band_offsets,
                band_ops,
            };
            assert_eq!(
                splice_bands(&layout, &late, bands),
                route_bands(&boxes, bands.count, bands.height)
            );
        }
    }
}
