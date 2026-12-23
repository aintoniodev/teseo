//! Las plantillas (`ImageMask`) de color liso, resueltas con la escena
//! completa. Las dispersas que juntas caben en `PAGE_RECTS` se vuelven
//! trazados; las densas y las que no quepan, una cobertura de 8 bits al doble de
//! lo dibujado o más, como cualquier imagen con máscara. El reparto sigue el número de objeto, no el orden de pintado, y
//! las repeticiones de una plantilla cuentan una vez.

use super::damaged::Failures;
use super::{Group, PendingImage};
use crate::content::bits::BitReducer;
use crate::content::image_budget::{Shrink, Size};
use crate::content::stencil::{self, DENSE_RECTS, MAX_RECTS, PAGE_RECTS};
use crate::document::Document;
use crate::error::Error;
use crate::scene::{FillRule, ImageAlpha, ImageData, ImageSource, Op, Paint, PathId, Scene};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::Input;

/// Qué plantillas son la misma.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Key {
    Object(u32, u16, bool),
    /// El diccionario y los datos de una incrustada en el contenido.
    Inline(String, Vec<u8>),
}

pub(super) fn key(pending: &PendingImage) -> Option<Key> {
    match (pending.reference, &pending.input) {
        (Some(r), _) => Some(Key::Object(r.num, r.r#gen, pending.device_formula)),
        (None, Input::Inline(dict, data)) if pending.stencil.is_some() => {
            Some(Key::Inline(format!("{dict:?}"), data.clone()))
        }
        _ => None,
    }
}

fn samples<'a>(doc: &Document, pending: &'a PendingImage) -> Result<Cow<'a, [u8]>, Error> {
    Ok(Cow::Owned(match &pending.input {
        Input::Stream(stream) => stencil::stream_samples(doc, stream)?,
        Input::Inline(dict, data) => stencil::inline_samples(doc, dict, data)?,
    }))
}

/// Cambia por rellenos las plantillas que van en rectángulos. `drawn` es a
/// cuántos píxeles se dibuja cada imagen; sin él (escena exacta) van todas, cada
/// una con su propio tope.
pub(super) fn vectorize(
    doc: &Document,
    scene: &mut Scene,
    drawn: Option<&[(f64, f64)]>,
    failed: &mut Failures,
) -> Result<(), Error> {
    let mut stencils: BTreeMap<Key, (Arc<PendingImage>, Vec<usize>)> = BTreeMap::new();
    for (id, image) in scene.images.iter().enumerate() {
        if let ImageData::Pending(pending) = &image.data
            && pending.stencil.is_some()
            && let Some(key) = key(pending)
        {
            let entry = stencils.entry(key);
            let entry = entry.or_insert_with(|| (pending.clone(), Vec::new()));
            entry.1.push(id);
        }
    }
    let (mut left, mut dense) = (PAGE_RECTS, DENSE_RECTS);
    // Las que dejan de ser imagen; `None` las que no pintan nada.
    let mut traced: HashMap<usize, Option<PathId>> = HashMap::new();
    for (pending, ids) in stencils.into_values() {
        let area = drawn.map(|drawn| drawn_area(drawn, &ids));
        let allowed = area.map_or(MAX_RECTS, |area| area.max(dense).min(left).min(MAX_RECTS));
        let path = match trace(doc, &pending, allowed) {
            Ok(Some((path, rects))) => {
                left = left.saturating_sub(rects);
                if area.is_some_and(|area| rects > area) {
                    dense = dense.saturating_sub(rects);
                }
                let empty = path.verbs.is_empty();
                (!empty).then(|| scene.add_path_slice(&path.verbs, &path.points))
            }
            Ok(None) if drawn.is_some() => continue,
            Ok(None) => return Err(Error::Unsupported("plantilla demasiado compleja".into())),
            Err(error) => {
                failed.omit(scene, &ids, &pending, error)?;
                continue;
            }
        };
        traced.extend(ids.into_iter().map(|id| (id, path)));
    }
    if !traced.is_empty() {
        rewrite(scene, &traced, failed);
    }
    Ok(())
}

/// Los píxeles que cubre la mayor colocación de una plantilla.
fn drawn_area(drawn: &[(f64, f64)], ids: &[usize]) -> usize {
    let area = |&id: &usize| drawn.get(id).map_or(0.0, |&(w, h)| w * h);
    ids.iter().map(area).fold(0.0, f64::max).ceil() as usize
}

fn trace(
    doc: &Document,
    pending: &PendingImage,
    allowed: usize,
) -> Result<Option<(crate::scene::PathBuilder, usize)>, Error> {
    let (dict, _) = pending.input.parts();
    let size = stencil::size(doc, dict)?;
    let painted = stencil::painted_bit(doc, dict)?;
    let samples = samples(doc, pending)?;
    Ok(stencil::rectangles(&samples, size, painted, allowed))
}

/// Lo que ocupa una imagen que ha pasado a ser trazado.
enum Place {
    Image(crate::scene::ImageId),
    Fill(Option<(PathId, crate::scene::PaintId)>),
}

/// Quita de la escena las imágenes de `traced` y pone rellenos en su lugar.
fn rewrite(scene: &mut Scene, traced: &HashMap<usize, Option<PathId>>, failed: &mut Failures) {
    let mut paints = HashMap::new();
    let images = std::mem::take(&mut scene.images);
    let places: Vec<Place> = images
        .into_iter()
        .enumerate()
        .map(|(id, image)| {
            let Some(path) = traced.get(&id) else {
                return Place::Image(scene.add_image(image));
            };
            let color = match &image.data {
                ImageData::Pending(pending) => pending.stencil.unwrap_or_default(),
                _ => Default::default(),
            };
            Place::Fill(path.map(|path| {
                let paint = paints.entry(color.map(f32::to_bits));
                (
                    path,
                    *paint.or_insert_with(|| scene.add_paint(Paint::Rgb(color))),
                )
            }))
        })
        .collect();
    failed.renumber(|id| match places[id] {
        Place::Image(moved) => Some(moved.index()),
        Place::Fill(_) => None,
    });
    for node in &mut scene.nodes {
        node.ops.retain_mut(|op| {
            let Op::Image {
                image,
                to_node,
                state,
            } = *op
            else {
                return true;
            };
            match places[image.index()] {
                Place::Image(moved) => {
                    *op = Op::Image {
                        image: moved,
                        to_node,
                        state,
                    };
                }
                Place::Fill(Some((path, paint))) => {
                    *op = Op::Fill {
                        path,
                        to_node,
                        rule: FillRule::NonZero,
                        paint,
                        state,
                    };
                }
                Place::Fill(None) => return false,
            }
            true
        });
    }
}

/// A cuánto leer la máscara de una plantilla que se dibuja en `ids`: al doble
/// de su mayor tamaño, quepa o no la página. Sin reducirla, un píxel que cubre
/// miles de celdas solo puede muestrear unas pocas.
pub(super) fn shrink(scaled: &[(f64, f64)], ids: &[usize], factor: Option<f64>) -> Shrink {
    let largest = ids
        .iter()
        .filter_map(|&id| scaled.get(id))
        .fold((0.0f64, 0.0f64), |most, &(w, h)| {
            (most.0.max(w), most.1.max(h))
        });
    Shrink::new(largest, factor.map_or(1.0, |factor| factor.min(1.0)))
}

/// La cobertura de una plantilla que no cabe en rectángulos, entera o reducida
/// por áreas, puesta con su color en cada hueco del grupo.
pub(super) fn masks(
    doc: &Document,
    scene: &mut Scene,
    group: &Group,
    shrink: Option<Shrink>,
    failed: &mut Failures,
) -> Result<(), Error> {
    let alpha = match coverage(doc, &group.pending, shrink) {
        Ok(alpha) => alpha,
        Err(error) => return failed.omit(scene, &group.ids, &group.pending, error),
    };
    for &id in &group.ids {
        let ImageData::Pending(pending) = &scene.images[id].data else {
            continue;
        };
        let color = pending.stencil.unwrap_or_default();
        scene.images[id] = ImageSource {
            width: 1,
            height: 1,
            interpolate: false,
            data: ImageData::Masked {
                rgb: Arc::from(color.map(|v| (v * 255.0).round() as u8)),
                alpha: alpha.clone(),
            },
        };
    }
    Ok(())
}

fn coverage(
    doc: &Document,
    pending: &PendingImage,
    shrink: Option<Shrink>,
) -> Result<ImageAlpha, Error> {
    let (dict, _) = pending.input.parts();
    let (width, height) = stencil::size(doc, dict)?;
    let painted = stencil::painted_bit(doc, dict)?;
    let samples = samples(doc, pending)?;
    let full: Size = (width as u32, height as u32);
    let target = shrink.and_then(|s| s.target(full)).unwrap_or(full);
    let levels = if painted { (0, 255) } else { (255, 0) };
    let mut reducer = BitReducer::new(full, target, levels, 1);
    let row_bytes = width.div_ceil(8);
    // Lo que falte de unos datos cortados no pinta.
    let blank = if painted { 0x00 } else { 0xff };
    let mut last = vec![blank; row_bytes];
    for y in 0..height {
        let row = samples.get(y * row_bytes..).unwrap_or_default();
        match row.get(..row_bytes) {
            Some(row) => reducer.push(row),
            None => {
                last.fill(blank);
                last[..row.len()].copy_from_slice(row);
                reducer.push(&last);
            }
        }
    }
    Ok(ImageAlpha {
        width: target.0,
        height: target.1,
        interpolate: false,
        replaces_soft_mask: false,
        data: reducer.finish(),
        levels: Default::default(),
    })
}
