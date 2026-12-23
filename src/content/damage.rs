//! Las piezas rotas que se omiten. En la página se sigue sin ellas; en una
//! máscara no, porque al faltar la pieza podría aclararse y destapar lo que
//! ocultaba.

use crate::error::Error;
use crate::scene::{NodeId, Op, Paint, Scene};
use std::collections::HashSet;

/// Si el error es de una imagen rota, que se puede omitir. Los topes de
/// tamaño no lo son.
pub(crate) fn skippable(error: &Error) -> bool {
    match error {
        Error::Missing(_) => true,
        Error::Invalid(why) => !why.contains("demasiado"),
        _ => false,
    }
}

/// Si alguna de las imágenes `ids` se pinta dentro de una máscara.
pub(crate) fn in_mask(scene: &Scene, ids: &[usize]) -> bool {
    let masks = scene
        .states
        .iter()
        .filter_map(|state| state.soft_mask.as_ref());
    let mut pending: Vec<NodeId> = masks.map(|mask| mask.node).collect();
    let mut seen = HashSet::new();
    while let Some(id) = pending.pop() {
        let Some(node) = scene.nodes.get(id.index()) else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        for op in &node.ops {
            match *op {
                Op::Image { image, .. } if ids.contains(&image.index()) => return true,
                Op::Child { node, .. } => pending.push(node),
                Op::Fill { paint, .. } | Op::Stroke { paint, .. } => {
                    if let Some(Paint::Tiling(tiling)) = scene.paints.get(paint.index()) {
                        pending.extend(scene.tilings.get(tiling.index()).map(|t| t.cell));
                    }
                }
                _ => {}
            }
        }
    }
    false
}

#[derive(Debug, Default)]
pub(crate) struct Damage {
    skipped: usize,
    /// Nodos a los que les falta algo: quien los reutiliza también lo omite.
    nodes: HashSet<NodeId>,
}

impl Damage {
    pub(crate) fn skip(&mut self) {
        self.skipped += 1;
    }

    pub(crate) fn count(&self) -> usize {
        self.skipped
    }

    /// Apunta `node` si desde `before` se omitió algo al construirlo.
    pub(crate) fn mark(&mut self, before: usize, node: NodeId) {
        if self.skipped != before {
            self.nodes.insert(node);
        }
    }

    /// Un nodo ya construido que se vuelve a usar.
    pub(crate) fn recall(&mut self, node: NodeId) {
        if self.nodes.contains(&node) {
            self.skip();
        }
    }

    /// Error si desde `before` se omitió algo.
    pub(crate) fn require_whole(&self, before: usize) -> Result<(), Error> {
        if self.skipped == before {
            Ok(())
        } else {
            Err(Error::Invalid("máscara con una pieza rota".into()))
        }
    }
}
