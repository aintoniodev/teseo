//! Imágenes dañadas que se descubren al leerlas, con la escena ya construida.
//! Se omite cada una sin destapar lo que ocultaba.

use super::footprint::hidden_ops;
use super::{PendingImage, unseen};
use crate::content::lenient::is_damage;
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::{Node, Op, Paint, Scene, SoftMask};
use std::collections::HashSet;

/// Las imágenes que no se han podido leer.
#[derive(Default)]
pub(super) struct Failures {
    ids: HashSet<usize>,
    /// De ellas, las que tapaban lo que tuvieran justo debajo.
    opaque: HashSet<usize>,
    /// El error de la primera que no sea de una anotación.
    first: Option<Error>,
}

impl Failures {
    /// Deja los huecos `ids` sin pintar, o devuelve el error si no es de un
    /// fichero mal escrito.
    pub(super) fn omit(
        &mut self,
        scene: &mut Scene,
        ids: &[usize],
        pending: &PendingImage,
        error: Error,
    ) -> Result<(), Error> {
        if !pending.optional {
            if !is_damage(&error) {
                return Err(error);
            }
            self.first.get_or_insert(error);
        }
        for &id in ids {
            scene.images[id] = unseen();
            self.ids.insert(id);
            if pending.opaque {
                self.opaque.insert(id);
            }
        }
        Ok(())
    }

    /// Con todas leídas: máscaras incompletas en blanco, lo tapado sigue sin
    /// verse y, si no queda nada dibujado, el error.
    pub(super) fn settle(self, scene: &mut Scene) -> Result<(), Error> {
        if self.ids.is_empty() {
            return Ok(());
        }
        scene.skipped = scene.skipped.saturating_add(self.ids.len() as u32);
        self.blank_masks(scene);
        self.keep_hidden(scene);
        let mut ops = scene.nodes.iter().flat_map(|node| &node.ops);
        let nothing = ops.all(|op| match op {
            Op::Child { .. } => true,
            Op::Image { image, .. } => self.ids.contains(&image.index()),
            _ => false,
        });
        match self.first {
            Some(error) if nothing => Err(error),
            _ => Ok(()),
        }
    }

    /// Una máscara a la que le falta una imagen destaparía lo que oculta: no
    /// deja ver nada.
    fn blank_masks(&self, scene: &mut Scene) {
        let mut torn: Vec<bool> = scene
            .nodes
            .iter()
            .map(|node| self.draws_failed(node))
            .collect();
        // Los nodos que usan uno incompleto también lo están.
        let mut spread = true;
        while spread {
            spread = false;
            for (i, node) in scene.nodes.iter().enumerate() {
                if !torn[i] && node.ops.iter().any(|op| uses_torn(scene, op, &torn)) {
                    torn[i] = true;
                    spread = true;
                }
            }
        }
        for state in &mut scene.states {
            if let Some(mask) = &mut state.soft_mask
                && torn[mask.node.index()]
            {
                *mask = SoftMask {
                    node: mask.node,
                    to_node: Matrix::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
                    params: None,
                };
            }
        }
    }

    fn draws_failed(&self, node: &Node) -> bool {
        node.ops
            .iter()
            .any(|op| matches!(op, Op::Image { image, .. } if self.ids.contains(&image.index())))
    }

    fn keep_hidden(&self, scene: &mut Scene) {
        let opaque = |image: usize| self.opaque.contains(&image);
        for i in 0..scene.nodes.len() {
            let hidden = hidden_ops(scene, &scene.nodes[i], &opaque);
            if !hidden.is_empty() {
                let mut at = 0;
                scene.nodes[i].ops.retain(|_| {
                    at += 1;
                    !hidden.contains(&(at - 1))
                });
            }
        }
    }
}

/// Si `op` pinta con un nodo incompleto: hijo, celda de patrón o máscara.
fn uses_torn(scene: &Scene, op: &Op, torn: &[bool]) -> bool {
    let cell = |paint: usize| match scene.paints.get(paint) {
        Some(Paint::Tiling(tiling)) => torn[scene.tilings[tiling.0 as usize].cell.index()],
        _ => false,
    };
    let (state, drawn) = match *op {
        Op::Fill { state, paint, .. } | Op::Stroke { state, paint, .. } => {
            (state, cell(paint.0 as usize))
        }
        Op::Glyphs { run, state } => (state, cell(scene.runs[run.0 as usize].paint.0 as usize)),
        Op::Child { node, state, .. } => (state, torn[node.index()]),
        Op::Shade { state, .. } | Op::Image { state, .. } => (state, false),
    };
    let mask = scene.states[state.index()].soft_mask.as_ref();
    drawn || mask.is_some_and(|mask| torn[mask.node.index()])
}
