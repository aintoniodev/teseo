//! Imágenes dañadas que se descubren al leerlas, con la escena ya construida.
//! Se omite cada una sin destapar lo que ocultaba.

use super::{PendingImage, unseen};
use crate::content::lenient::{is_broken_piece, is_damage};
use crate::content::marks::{is_mark, mark_op, unit_square};
use crate::error::Error;
use crate::geom::Matrix;
use crate::scene::{ImageData, Node, Op, Paint, Scene, SoftMask};
use std::collections::HashSet;
use std::sync::Arc;

/// Lo que se descomprime como mucho para mirar una imagen de una máscara.
const MASK_IMAGE_BYTES: u64 = 1 << 28;

/// Las imágenes que no se han podido leer, o solo a medias.
#[derive(Default)]
pub(super) struct Failures {
    ids: HashSet<usize>,
    partial: HashSet<usize>,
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
            // Un XObject imagen roto no hace fallar una página sin nada más.
            if pending.reference.is_none() || !is_broken_piece(&error) {
                self.first.get_or_insert(error);
            }
        }
        for &id in ids {
            scene.images[id] = unseen();
            self.ids.insert(id);
        }
        Ok(())
    }

    /// Sigue a las imágenes cuando la escena las cambia de sitio.
    pub(super) fn renumber(&mut self, moved: impl Fn(usize) -> Option<usize>) {
        for ids in [&mut self.ids, &mut self.partial] {
            *ids = ids.iter().filter_map(|&id| moved(id)).collect();
        }
    }

    /// Los huecos `ids` se pintan con lo que se ha podido leer.
    pub(super) fn cut(&mut self, ids: &[usize]) {
        self.partial.extend(ids);
    }

    /// Con todas leídas: máscaras incompletas en blanco, una marca en el sitio
    /// de cada omitida y, si no queda nada dibujado, el error.
    pub(super) fn settle(mut self, scene: &mut Scene) -> Result<(), Error> {
        self.read_mask_images(scene);
        let missing = self.ids.len() + self.partial.len();
        if missing == 0 {
            return Ok(());
        }
        scene.skipped = scene.skipped.saturating_add(missing as u32);
        self.blank_masks(scene);
        self.mark(scene);
        let mut ops = scene.nodes.iter().flat_map(|node| &node.ops);
        let nothing = ops.all(|op| matches!(op, Op::Child { .. }) || is_mark(scene, op));
        match self.first {
            Some(error) if nothing => Err(error),
            _ => Ok(()),
        }
    }

    /// Una imagen de una máscara que se descomprimiría al pintar se lee ya:
    /// si está rota, la máscara tiene que quedar en blanco.
    fn read_mask_images(&mut self, scene: &mut Scene) {
        for id in images_in_masks(scene) {
            let image = &mut scene.images[id];
            let ImageData::Flate {
                source,
                range,
                predictor: None,
            } = &image.data
            else {
                continue;
            };
            let expected = u64::from(image.width) * u64::from(image.height) * 3;
            if expected > MASK_IMAGE_BYTES {
                continue;
            }
            let expected = expected as usize;
            let input = source.get(range.clone()).unwrap_or_default();
            match crate::flate::inflate_limited(input, Some(expected), expected) {
                Ok(mut rgb) if rgb.len() >= expected => {
                    rgb.truncate(expected);
                    image.data = ImageData::Rgb(Arc::from(rgb));
                }
                _ => self.cut(&[id]),
            }
        }
    }

    fn mark(&self, scene: &mut Scene) {
        if self.ids.is_empty() {
            return;
        }
        let square = unit_square(scene);
        for node in 0..scene.nodes.len() {
            for at in 0..scene.nodes[node].ops.len() {
                let Op::Image {
                    image,
                    to_node,
                    state,
                } = scene.nodes[node].ops[at]
                else {
                    continue;
                };
                if self.ids.contains(&image.index()) {
                    let to_node = scene.matrices[to_node.index()];
                    scene.nodes[node].ops[at] = mark_op(scene, square, to_node, state);
                }
            }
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
        node.ops.iter().any(|op| {
            matches!(op, Op::Image { image, .. }
                if self.ids.contains(&image.index()) || self.partial.contains(&image.index()))
        })
    }
}

/// Las imágenes que pintan los grupos de las máscaras, también desde sus
/// hijos y celdas.
fn images_in_masks(scene: &Scene) -> HashSet<usize> {
    let masks = scene.states.iter().filter_map(|s| s.soft_mask.as_ref());
    let mut pending: Vec<usize> = masks.map(|mask| mask.node.index()).collect();
    let mut seen = HashSet::new();
    let mut images = HashSet::new();
    let cell = |paint: usize| match scene.paints.get(paint) {
        Some(Paint::Tiling(tiling)) => Some(scene.tilings[tiling.0 as usize].cell.index()),
        _ => None,
    };
    while let Some(node) = pending.pop() {
        if !seen.insert(node) {
            continue;
        }
        for op in &scene.nodes[node].ops {
            match *op {
                Op::Image { image, .. } => {
                    images.insert(image.index());
                }
                Op::Child { node, .. } => pending.push(node.index()),
                Op::Fill { paint, .. } | Op::Stroke { paint, .. } => {
                    pending.extend(cell(paint.0 as usize));
                }
                Op::Glyphs { run, .. } => {
                    pending.extend(cell(scene.runs[run.0 as usize].paint.0 as usize));
                }
                Op::Shade { .. } => {}
            }
        }
    }
    images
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
