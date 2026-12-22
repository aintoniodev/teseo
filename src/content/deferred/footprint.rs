//! A cuántos píxeles se dibuja, como mucho, cada imagen de una escena.
//!
//! Cada nodo acumula una cota de su matriz hasta los píxeles: el máximo, en
//! valor absoluto, de todas las veces que se coloca. Así un formulario usado
//! mil veces se recorre una.

use crate::geom::Matrix;
use crate::scene::{Blend, Node, Op, Paint, PaintId, Scene, State};
use crate::view::View;
use std::collections::HashSet;

/// Ancho y alto en píxeles de cada imagen; cero las que no se ven. `opaque`
/// dice cuáles tapan por completo lo que cubren: debajo de una así, en el mismo
/// sitio, otra imagen no se ve.
pub(crate) fn drawn_sizes(
    scene: &Scene,
    view: &View,
    opaque: &dyn Fn(usize) -> bool,
) -> Vec<(f64, f64)> {
    let mut drawn = vec![(0.0f64, 0.0f64); scene.images.len()];
    let mut bounds: Vec<Option<Matrix>> = vec![None; scene.nodes.len()];
    let root = scene.root.index();
    bounds[root] = Some(absolute(view.page_to_pixel));
    let hidden = hidden_ops(scene, &scene.nodes[root], opaque);
    for index in parents_first(scene) {
        let Some(bound) = bounds[index] else {
            continue;
        };
        for (at, op) in scene.nodes[index].ops.iter().enumerate() {
            if let Op::Image { image, to_node, .. } = op
                && !(index == root && hidden.contains(&at))
            {
                let m = absolute(scene.matrices[to_node.index()]).then(bound);
                let size = &mut drawn[image.index()];
                *size = (size.0.max(m.a.hypot(m.b)), size.1.max(m.c.hypot(m.d)));
            }
        }
        children(scene, &scene.nodes[index], &mut |child, placed| {
            let m = absolute(placed).then(bound);
            let bound = &mut bounds[child];
            *bound = Some(bound.map_or(m, |b| {
                let max = f64::max;
                Matrix::new(
                    max(b.a, m.a),
                    max(b.b, m.b),
                    max(b.c, m.c),
                    max(b.d, m.d),
                    0.0,
                    0.0,
                )
            }));
        });
    }
    drawn
}

fn absolute(m: Matrix) -> Matrix {
    Matrix::new(m.a.abs(), m.b.abs(), m.c.abs(), m.d.abs(), 0.0, 0.0)
}

/// Los nodos que `node` coloca, con la matriz de cada uno hasta él.
fn children(scene: &Scene, node: &Node, visit: &mut dyn FnMut(usize, Matrix)) {
    for op in &node.ops {
        let (state, paint) = match *op {
            Op::Child {
                node,
                to_node,
                state,
            } => {
                visit(node.index(), scene.matrices[to_node.index()]);
                (Some(state), None)
            }
            Op::Fill { state, paint, .. } | Op::Stroke { state, paint, .. } => {
                (Some(state), Some(paint))
            }
            Op::Glyphs { run, state } => {
                let run = scene.runs.get(run.index());
                (Some(state), run.map(|run| run.paint))
            }
            Op::Shade { state, .. } | Op::Image { state, .. } => (Some(state), None),
        };
        let state: Option<&State> = state.and_then(|s| scene.states.get(s.index()));
        if let Some(mask) = state.and_then(|s| s.soft_mask.as_ref()) {
            visit(mask.node.index(), mask.to_node);
        }
        tiling(scene, paint, visit);
    }
}

fn tiling(scene: &Scene, paint: Option<PaintId>, visit: &mut dyn FnMut(usize, Matrix)) {
    if let Some(Paint::Tiling(id)) = paint.and_then(|p| scene.paints.get(p.index()))
        && let Some(tiling) = scene.tilings.get(id.index())
    {
        visit(tiling.cell.index(), tiling.to_node);
    }
}

/// Los nodos alcanzables, cada uno después de todos los que lo colocan.
fn parents_first(scene: &Scene) -> Vec<usize> {
    let mut order = Vec::new();
    let mut seen = vec![false; scene.nodes.len()];
    let mut pending = vec![(scene.root.index(), false)];
    while let Some((index, done)) = pending.pop() {
        if done {
            order.push(index);
            continue;
        }
        if std::mem::replace(&mut seen[index], true) {
            continue;
        }
        pending.push((index, true));
        children(scene, &scene.nodes[index], &mut |child, _| {
            if !seen[child] {
                pending.push((child, false));
            }
        });
    }
    order.reverse();
    order
}

/// Las imágenes de `node` que otra opaca, puesta después justo encima, tapa.
fn hidden_ops(scene: &Scene, node: &Node, opaque: &dyn Fn(usize) -> bool) -> HashSet<usize> {
    let (mut covered, mut hidden) = (HashSet::new(), HashSet::new());
    for (at, op) in node.ops.iter().enumerate().rev() {
        let Op::Image {
            image,
            to_node,
            state,
        } = *op
        else {
            continue;
        };
        let m = scene.matrices[to_node.index()];
        let place = [m.a, m.b, m.c, m.d, m.e, m.f].map(f64::to_bits);
        if covered.contains(&place) {
            hidden.insert(at);
        } else if opaque(image.index())
            && scene.states.get(state.index()).is_some_and(|s| {
                s.clip.is_none()
                    && s.blend == Blend::Normal
                    && s.fill_alpha == 1.0
                    && s.soft_mask.is_none()
            })
        {
            covered.insert(place);
        }
    }
    hidden
}
