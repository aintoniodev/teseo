//! Lee las imágenes de la escena. Las que comparten máscara forman un tramo, con
//! sus pesos: la primera la deja leída y las demás van detrás. Pasado el
//! presupuesto, cada una se reduce píxel a píxel mientras se lee, así que las
//! pequeñas, y varios tramos a la vez, se reparten entre hilos.

use super::{Group, unseen};
use crate::color::cmyk;
use crate::content::damage;
use crate::content::image_budget::Shrink;
use crate::content::image_mask::LastWeights;
use crate::content::jpx_image;
use crate::content::resources::{image_header, image_size, parse_image_sharing};
use crate::document::Document;
use crate::error::Error;
use crate::pool::{parallel_map, thread_count};
use crate::scene::{ImageSource, Scene};

/// Hasta aquí una imagen se lee a la vez que otras: lo que retiene cada hilo
/// mientras tanto son unos pocos megas.
const SMALL_PIXELS: u64 = 1 << 20;

/// Píxeles de máscara o de primera imagen de los tramos que se leen a la vez:
/// sus pesos ocupan medio byte por píxel, y leerlos, otro tanto o el doble.
const BATCH_PIXELS: u64 = 1 << 24;

/// Grupos seguidos con la misma máscara.
struct Run {
    at: Vec<usize>,
    weights: LastWeights,
    pixels: u64,
}

/// Las imágenes leídas de los grupos que no son plantillas, en el orden de
/// `groups`; `None` en las plantillas. Con `spread`, entre hilos.
pub(super) fn read(
    doc: &Document,
    scene: &Scene,
    groups: &[(Group, Option<Shrink>)],
    spread: bool,
) -> Result<Vec<Option<ImageSource>>, Error> {
    let one = |at: usize, weights: &LastWeights| -> Result<ImageSource, Error> {
        let (group, shrink) = &groups[at];
        let (dict, input) = group.pending.input.parts();
        // Aquí y no fuera: el modo es de cada hilo.
        let _formula = cmyk::use_device_formula(group.pending.device_formula);
        match parse_image_sharing(doc, dict, input, *shrink, weights) {
            Ok(image) => Ok(image),
            Err(_) if group.pending.optional => Ok(unseen()),
            // Un XObject roto se omite; dentro de una máscara no, que al
            // faltar podría aclararla.
            Err(error)
                if group.pending.reference.is_some()
                    && damage::skippable(&error)
                    && !damage::in_mask(scene, &group.ids) =>
            {
                Ok(unseen())
            }
            Err(error) => Err(error),
        }
    };
    let mut images: Vec<Option<ImageSource>> = groups.iter().map(|_| None).collect();
    let mut runs = runs(doc, groups).into_iter().peekable();
    while let Some(first) = runs.next() {
        let mut pixels = first.pixels;
        let mut batch = vec![first];
        while spread && batch.len() < thread_count() {
            let fits = |run: &Run| pixels.saturating_add(run.pixels) <= BATCH_PIXELS;
            let Some(run) = runs.next_if(fits) else {
                break;
            };
            pixels += run.pixels;
            batch.push(run);
        }
        let firsts = parallel_map(batch.len(), |i| one(batch[i].at[0], &batch[i].weights));
        for (run, image) in batch.iter().zip(firsts) {
            images[run.at[0]] = Some(image?);
        }
        let mut together = Vec::new();
        for run in &batch {
            for &at in &run.at[1..] {
                if spread && is_small(doc, &groups[at].0) {
                    together.push((at, &run.weights));
                } else {
                    images[at] = Some(one(at, &run.weights)?);
                }
            }
        }
        let read = parallel_map(together.len(), |i| one(together[i].0, together[i].1));
        for ((at, _), image) in together.into_iter().zip(read) {
            images[at] = Some(image?);
        }
    }
    Ok(images)
}

fn runs(doc: &Document, groups: &[(Group, Option<Shrink>)]) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut last = None;
    for (at, (group, _)) in groups.iter().enumerate() {
        if group.pending.stencil.is_some() {
            continue;
        }
        match runs.last_mut() {
            Some(run) if last == group.mask => run.at.push(at),
            _ => runs.push(Run {
                at: vec![at],
                weights: LastWeights::default(),
                pixels: first_pixels(doc, group),
            }),
        }
        last = group.mask;
    }
    runs
}

/// Lo que cuesta abrir un tramo: su máscara o su primera imagen, la mayor. Lo
/// que no se sepa medir va solo.
fn first_pixels(doc: &Document, group: &Group) -> u64 {
    let mask = group.mask.map_or(Some(0), |(id, _)| {
        let mask = doc.resolve(id).ok()?;
        pixels(doc, &mask.as_stream()?.dict)
    });
    let image = pixels(doc, group.pending.input.parts().0);
    mask.zip(image).map_or(u64::MAX, |(m, i)| m.max(i))
}

/// Los de una imagen que no sea JPX, cuyo tamaño lo dice su fichero.
fn pixels(doc: &Document, dict: &crate::syntax::Dict) -> Option<u64> {
    if jpx_image::is_jpx(doc, dict).ok()? {
        return None;
    }
    let (w, h) = image_size(doc, dict).ok()?;
    Some(u64::from(w) * u64::from(h))
}

fn is_small(doc: &Document, group: &Group) -> bool {
    let (dict, _) = group.pending.input.parts();
    image_header(doc, dict).is_ok()
        && pixels(doc, dict).is_some_and(|pixels| pixels <= SMALL_PIXELS)
}
