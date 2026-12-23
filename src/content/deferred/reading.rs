//! Lee las imágenes de la escena. Pasado el presupuesto, cada una se reduce
//! píxel a píxel mientras se lee, así que las pequeñas se reparten entre hilos.

use super::{Group, unseen};
use crate::content::image_budget::Shrink;
use crate::content::image_mask::LastWeights;
use crate::content::resources::{image_header, parse_image_sharing};
use crate::document::Document;
use crate::error::Error;
use crate::pool::parallel_map;
use crate::scene::ImageSource;
use std::collections::HashSet;

/// Hasta aquí una imagen se lee a la vez que otras: lo que retiene cada hilo
/// mientras tanto son unos pocos megas.
const SMALL_PIXELS: u64 = 1 << 20;

/// Las imágenes leídas de los grupos que no son plantillas, en el orden de
/// `groups`; `None` en las plantillas.
pub(super) fn read(
    doc: &Document,
    groups: &[(Group, Option<Shrink>)],
    weights: &LastWeights,
    spread: bool,
) -> Result<Vec<Option<ImageSource>>, Error> {
    let one = |at: usize| -> Result<ImageSource, Error> {
        let (group, shrink) = &groups[at];
        let (dict, input) = group.pending.input.parts();
        match parse_image_sharing(doc, dict, input, *shrink, weights) {
            Ok(image) => Ok(image),
            Err(_) if group.pending.optional => Ok(unseen()),
            Err(error) => Err(error),
        }
    };
    let mut images: Vec<Option<ImageSource>> = groups.iter().map(|_| None).collect();
    // La primera de cada máscara va sola: la deja leída para las demás.
    let mut masks = HashSet::new();
    let mut together = Vec::new();
    for (at, (group, _)) in groups.iter().enumerate() {
        if group.pending.stencil.is_some() {
            continue;
        }
        let first = group.mask.is_some_and(|mask| masks.insert(mask));
        if spread && !first && is_small(doc, group) {
            together.push(at);
        } else {
            images[at] = Some(one(at)?);
        }
    }
    let read = parallel_map(together.len(), |i| one(together[i]));
    for (at, image) in together.into_iter().zip(read) {
        images[at] = Some(image?);
    }
    Ok(images)
}

fn is_small(doc: &Document, group: &Group) -> bool {
    let (dict, _) = group.pending.input.parts();
    image_header(doc, dict).is_ok_and(|((w, h), _)| u64::from(w) * u64::from(h) <= SMALL_PIXELS)
}
