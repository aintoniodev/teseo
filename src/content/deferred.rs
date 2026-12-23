//! Imágenes que se leen al acabar la escena, cuando ya se sabe a qué tamaño se
//! dibuja cada una: el resultado no depende del orden de pintado ni de cuántos
//! hilos la hayan construido.

use crate::color::Space;
use crate::content::image_budget::Shrink;
use crate::content::jpx_image;
use crate::content::resources::{
    ImageInput, get_optional, image_header, parse_image_source, parse_interpolate,
};
use crate::content::stencil;
use crate::document::Document;
use crate::error::Error;
use crate::scene::{ImageData, ImageSource, Scene};
use crate::syntax::{Dict, ObjRef, Stream};
use crate::view::View;
use std::collections::HashMap;
use std::sync::Arc;

/// Bytes que las anotaciones de una página leen al momento.
const EAGER: usize = 64 << 20;

mod budget;
mod damaged;
mod footprint;
mod reading;
mod stencils;
pub(crate) use footprint::{drawn_sizes, scaled_sizes};

/// Lo que hace falta para leer una imagen más tarde.
pub struct PendingImage {
    /// La misma referencia en varios trozos es una sola imagen.
    reference: Option<ObjRef>,
    input: Input,
    /// Trae `/SMask`, que sustituye a la máscara del estado.
    pub(crate) soft: bool,
    /// No deja ver nada de lo que tenga debajo.
    opaque: bool,
    /// La pinta una anotación y es demasiado grande para leerla al momento: si
    /// falla, no se ve y la página sigue.
    optional: bool,
    /// El color de relleno si es una plantilla.
    stencil: Option<[f32; 3]>,
    /// Está en una máscara de luminosidad: CMYK se convierte como allí.
    device_formula: bool,
}

pub(crate) enum Input {
    Stream(Arc<Stream>),
    Inline(Box<Dict>, Vec<u8>),
}

impl Input {
    fn parts(&self) -> (&Dict, ImageInput<'_>) {
        match self {
            Input::Stream(stream) => (&stream.dict, ImageInput::Stream(stream)),
            Input::Inline(dict, data) => (dict, ImageInput::Inline(data)),
        }
    }
}

/// El hueco de una imagen XObject en la escena. Con `eager`, lo que las
/// anotaciones llevan leído: las que quepan se leen ya, para que un fallo quite
/// la anotación entera.
pub(crate) fn placeholder(
    doc: &Document,
    reference: ObjRef,
    stream: Arc<Stream>,
    eager: Option<&mut usize>,
) -> Result<ImageSource, Error> {
    let optional = eager.is_some();
    if let Some(spent) = eager {
        let ((width, height), _) = image_header(doc, &stream.dict)?;
        // Una JPX mide lo que diga su fichero, no su diccionario.
        let (width, height) = if jpx_image::is_jpx(doc, &stream.dict)? {
            let input = ImageInput::Stream(&stream);
            jpx_image::stored_size(doc, &stream.dict, &input, None)?
        } else {
            (width, height)
        };
        let bytes = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(3);
        if spent.saturating_add(bytes) <= EAGER {
            *spent += bytes;
            let input = ImageInput::Stream(&stream);
            return parse_image_source(doc, &stream.dict, input, None);
        }
    }
    pending(doc, Some(reference), Input::Stream(stream), optional)
}

/// El de una imagen incrustada en el contenido, cuyos datos se copian.
pub(crate) fn inline_placeholder(
    doc: &Document,
    dict: Dict,
    data: &[u8],
    optional: bool,
) -> Result<ImageSource, Error> {
    let input = Input::Inline(Box::new(dict), data.to_vec());
    pending(doc, None, input, optional)
}

fn pending(
    doc: &Document,
    reference: Option<ObjRef>,
    input: Input,
    optional: bool,
) -> Result<ImageSource, Error> {
    let (dict, coded) = input.parts();
    let ((width, height), _) = image_header(doc, dict)?;
    let interpolate = parse_interpolate(doc, dict)?;
    // La opacidad que trae el propio JPX sustituye a la máscara del estado.
    let own_alpha =
        jpx_image::is_jpx(doc, dict)? && jpx_image::own_opacity(doc, dict, &coded).unwrap_or(false);
    let soft = own_alpha
        || get_optional(doc, dict, b"SMask")?.is_some_and(|soft| soft.as_name() != Some(b"None"));
    let opaque = !soft && get_optional(doc, dict, b"Mask")?.is_none();
    let formula = Space::formula_matters(doc, dict);
    Ok(ImageSource {
        width,
        height,
        interpolate,
        data: ImageData::Pending(Arc::new(PendingImage {
            reference,
            input,
            soft,
            opaque,
            optional,
            stencil: None,
            device_formula: formula,
        })),
    })
}

/// El de una plantilla de color liso: se decide con la escena completa si se
/// pinta con rectángulos o como máscara.
pub(crate) fn stencil_placeholder(
    doc: &Document,
    reference: Option<ObjRef>,
    input: Input,
    color: [f32; 3],
    optional: bool,
) -> Result<ImageSource, Error> {
    let (dict, _) = input.parts();
    let (width, height) = stencil::size(doc, dict)?;
    stencil::painted_bit(doc, dict)?;
    Ok(ImageSource {
        width: width as u32,
        height: height as u32,
        interpolate: false,
        data: ImageData::Pending(Arc::new(PendingImage {
            reference,
            input,
            soft: false,
            opaque: false,
            optional,
            stencil: Some(color),
            // El color ya viene convertido.
            device_formula: false,
        })),
    })
}

/// Una imagen de la escena y los huecos que la comparten.
struct Group {
    pending: Arc<PendingImage>,
    ids: Vec<usize>,
    drawn: (f64, f64),
    mask: Option<budget::MaskRef>,
    /// El mayor tamaño al que se dibuja cualquiera de las que usan `mask`.
    shared: Option<(f64, f64)>,
}

/// Lee las imágenes pendientes de `scene`. Sin `view`, todas enteras.
pub(crate) fn resolve(doc: &Document, scene: &mut Scene, view: Option<&View>) -> Result<(), Error> {
    let is_stencil = |image: &ImageSource| match &image.data {
        ImageData::Pending(pending) => pending.stencil.is_some(),
        _ => false,
    };
    let mut failed = damaged::Failures::default();
    if scene.images.iter().any(is_stencil) {
        // El reparto entre rectángulos y máscaras no puede cambiar de un
        // azulejo a otro: miraría la escala y no lo que cae dentro.
        let drawn = view.map(|view| scaled_sizes(scene, view));
        stencils::vectorize(doc, scene, drawn.as_deref(), &mut failed)?;
    }
    let pending = |image: &ImageSource| matches!(image.data, ImageData::Pending(_));
    if !scene.images.iter().any(pending) {
        return failed.settle(scene);
    }
    // Las plantillas a máscara se reducen por la escala de la página, no por lo
    // que cae en la vista: así todos los azulejos las leen igual.
    let scaled = view.map(|view| scaled_sizes(scene, view));
    let drawn = view.map(|view| sizes(scene, view));
    let mut groups = group(scene, drawn.as_deref());
    let viewed = drawn.is_some();
    let plan = match drawn {
        Some(_) => budget::plan(doc, &mut groups)?,
        None => budget::Plan::default(),
    };
    let groups: Vec<(Group, Option<Shrink>)> = groups
        .into_iter()
        .map(|group| {
            let shrink = viewed.then(|| match plan.factor {
                Some(factor) => Shrink {
                    shared: group.shared,
                    coarse: plan.coarse,
                    ..Shrink::new(group.drawn, factor)
                },
                None => budget::bilevel(doc, &group).unwrap_or_else(|| Shrink {
                    shared: group.shared,
                    coarse: plan.coarse,
                    ..Shrink::unbudgeted(group.drawn)
                }),
            });
            (group, shrink)
        })
        .collect();
    // Las plantillas van antes: sus máscaras no esperan a nadie.
    for (group, _) in &groups {
        if group.pending.stencil.is_some() {
            let shrink = scaled
                .as_deref()
                .map(|scaled| stencils::shrink(scaled, &group.ids, plan.factor));
            stencils::masks(doc, scene, group, shrink, &mut failed)?;
        }
    }
    let images = reading::read(doc, &groups, plan.factor.is_some());
    for ((group, _), image) in groups.into_iter().zip(images) {
        match image {
            None => {}
            Some(Ok(image)) => {
                if let Input::Stream(stream) = &group.pending.input
                    && doc.is_partial(stream)
                {
                    failed.cut(&group.ids);
                }
                for id in group.ids {
                    scene.images[id] = image.clone();
                }
            }
            Some(Err(error)) => failed.omit(scene, &group.ids, &group.pending, error)?,
        }
    }
    failed.settle(scene)
}

/// A cuántos píxeles se dibuja cada imagen de la escena.
fn sizes(scene: &Scene, view: &View) -> Vec<(f64, f64)> {
    let opaque = |image: usize| match &scene.images[image].data {
        ImageData::Pending(pending) => pending.opaque,
        _ => false,
    };
    drawn_sizes(scene, view, &opaque)
}

fn group(scene: &Scene, drawn: Option<&[(f64, f64)]>) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut by_reference = HashMap::new();
    for (id, image) in scene.images.iter().enumerate() {
        let ImageData::Pending(pending) = &image.data else {
            continue;
        };
        let own = drawn.and_then(|d| d.get(id)).copied().unwrap_or_default();
        let key = stencils::key(pending);
        let known = key.as_ref().and_then(|k| by_reference.get(k).copied());
        match known {
            Some(at) => {
                let group: &mut Group = &mut groups[at];
                group.ids.push(id);
                group.drawn = (group.drawn.0.max(own.0), group.drawn.1.max(own.1));
            }
            None => {
                if let Some(key) = key {
                    by_reference.insert(key, groups.len());
                }
                groups.push(Group {
                    pending: pending.clone(),
                    ids: vec![id],
                    drawn: own,
                    mask: None,
                    shared: None,
                });
            }
        }
    }
    groups
}

/// Un píxel transparente.
fn unseen() -> ImageSource {
    ImageSource {
        width: 1,
        height: 1,
        interpolate: false,
        data: ImageData::Masked {
            rgb: Arc::from([0u8; 3]),
            alpha: crate::scene::ImageAlpha {
                width: 1,
                height: 1,
                interpolate: false,
                replaces_soft_mask: false,
                data: Arc::from([0u8]),
                levels: Default::default(),
            },
        },
    }
}

#[cfg(test)]
pub(crate) mod tests;
