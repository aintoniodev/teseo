//! A cuántos píxeles por unidad se ve cada mosaico, para aplanar sus curvas.

use crate::geom::Matrix;
use crate::scene::{NodeId, Op, Paint, Scene};

/// Visitas que se hacen como mucho: un fichero hostil comparte nodos y mosaicos
/// en árbol.
const MAX_VISITS: usize = 1 << 14;

/// Para cada mosaico, la mayor escala (píxeles por unidad de su espacio) con la
/// que se pinta desde la página; `None` si no se llegó a él.
pub(super) fn scales(scene: &Scene, page_to_pixel: &Matrix) -> Vec<Option<f64>> {
    let mut out: Vec<Option<f64>> = vec![None; scene.tilings.len()];
    let mut pending: Vec<(NodeId, Matrix)> = vec![(scene.root, *page_to_pixel)];
    let mut visits = 0;
    while let Some((node, to_pixel)) = pending.pop() {
        visits += 1;
        if visits > MAX_VISITS {
            break;
        }
        let Some(node) = scene.nodes.get(node.index()) else {
            continue;
        };
        for op in &node.ops {
            match *op {
                Op::Fill { paint, .. } | Op::Stroke { paint, .. } => {
                    let Some(Paint::Tiling(id)) = scene.paints.get(paint.index()) else {
                        continue;
                    };
                    let Some(tiling) = scene.tilings.get(id.index()) else {
                        continue;
                    };
                    let down = tiling.to_node.then(to_pixel);
                    let scale = down.determinant().abs().sqrt();
                    // Solo se vuelve a bajar si la escala crece de verdad.
                    if scale.is_finite() && out[id.index()].is_none_or(|seen| scale > 1.5 * seen) {
                        out[id.index()] = Some(scale);
                        pending.push((tiling.cell, down));
                    }
                }
                Op::Child { node, to_node, .. } => {
                    if let Some(matrix) = scene.matrices.get(to_node.index()) {
                        pending.push((node, matrix.then(to_pixel)));
                    }
                }
                _ => {}
            }
        }
    }
    out
}
