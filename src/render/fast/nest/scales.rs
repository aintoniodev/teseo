//! A cuántos píxeles por unidad se ve cada mosaico, para aplanar sus curvas.

use crate::geom::Matrix;
use crate::scene::{NodeId, Op, Paint, PaintId, Scene};

/// Operaciones que se miran como mucho: un fichero hostil comparte nodos y
/// mosaicos en árbol, y repite un XObject grande con `Do`.
const MAX_VISITS: usize = 1 << 20;

/// Para cada mosaico, la mayor escala (píxeles por unidad de su espacio) con la
/// que se pinta desde la página; `None` si no se llegó a él.
pub(super) fn scales(scene: &Scene, page_to_pixel: &Matrix) -> Vec<Option<f64>> {
    let mut walk = Walk {
        scene,
        scales: vec![None; scene.tilings.len()],
        pending: vec![(scene.root, *page_to_pixel)],
    };
    if scene.tilings.is_empty() {
        return walk.scales;
    }
    let mut visits = 0;
    while let Some((node, to_pixel)) = walk.pending.pop() {
        let Some(node) = scene.nodes.get(node.index()) else {
            continue;
        };
        // La página se mira entera; lo demás, mientras quede.
        if visits > MAX_VISITS {
            break;
        }
        visits += 1 + node.ops.len();
        for op in &node.ops {
            walk.visit(op, &to_pixel);
        }
    }
    walk.scales
}

struct Walk<'a> {
    scene: &'a Scene,
    scales: Vec<Option<f64>>,
    pending: Vec<(NodeId, Matrix)>,
}

impl Walk<'_> {
    fn visit(&mut self, op: &Op, to_pixel: &Matrix) {
        let scene = self.scene;
        let state = match *op {
            Op::Fill { paint, state, .. } | Op::Stroke { paint, state, .. } => {
                self.paint(paint, to_pixel);
                state
            }
            Op::Glyphs { run, state } => {
                if let Some(run) = scene.runs.get(run.index()) {
                    self.paint(run.paint, to_pixel);
                }
                state
            }
            Op::Child {
                node,
                to_node,
                state,
            } => {
                if let Some(matrix) = scene.matrices.get(to_node.index()) {
                    self.pending.push((node, matrix.then(*to_pixel)));
                }
                state
            }
            Op::Shade { state, .. } | Op::Image { state, .. } => state,
        };
        let mask = scene
            .states
            .get(state.index())
            .and_then(|s| s.soft_mask.as_ref());
        if let Some(mask) = mask {
            self.pending.push((mask.node, mask.to_node.then(*to_pixel)));
        }
    }

    fn paint(&mut self, paint: PaintId, to_pixel: &Matrix) {
        let Some(Paint::Tiling(id)) = self.scene.paints.get(paint.index()) else {
            return;
        };
        let Some(tiling) = self.scene.tilings.get(id.index()) else {
            return;
        };
        let down = tiling.to_node.then(*to_pixel);
        // La mayor de las dos columnas: con una matriz alargada, la raíz del
        // determinante se queda corta.
        let scale = down.a.hypot(down.b).max(down.c.hypot(down.d));
        // Solo se vuelve a bajar si la escala crece de verdad.
        let seen = &mut self.scales[id.index()];
        if scale.is_finite() && seen.is_none_or(|seen| scale > 1.5 * seen) {
            *seen = Some(scale);
            self.pending.push((tiling.cell, down));
        }
    }
}
