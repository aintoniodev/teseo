//! Imágenes que se leen al acabar la escena, cuando ya se sabe a qué tamaño se
//! dibuja cada una: el resultado no depende del orden de pintado ni de cuántos
//! hilos la hayan construido.

use crate::content::image_budget::{self, BUDGET, Shrink, Size};
use crate::content::stencil;
use crate::content::resources::{
    ImageInput, get_optional, image_header, image_size, lazy_rgb, parse_image_source,
    parse_interpolate,
};
use crate::document::Document;
use crate::error::Error;
use crate::scene::{ImageData, ImageSource, Scene};
use crate::syntax::{Dict, Obj, ObjRef, Stream};
use crate::view::View;
use std::collections::HashMap;
use std::sync::Arc;

/// Bytes que las anotaciones de una página leen al momento.
const EAGER: usize = 64 << 20;

mod footprint;
mod stencils;
pub(crate) use footprint::drawn_sizes;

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
    let (dict, _) = input.parts();
    let ((width, height), _) = image_header(doc, dict)?;
    let interpolate = parse_interpolate(doc, dict)?;
    let soft =
        get_optional(doc, dict, b"SMask")?.is_some_and(|soft| soft.as_name() != Some(b"None"));
    let opaque = !soft && get_optional(doc, dict, b"Mask")?.is_none();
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
        })),
    })
}

/// Una imagen de la escena y los huecos que la comparten.
struct Group {
    pending: Arc<PendingImage>,
    ids: Vec<usize>,
    drawn: (f64, f64),
}

/// Lee las imágenes pendientes de `scene`. Sin `view`, todas enteras.
pub(crate) fn resolve(doc: &Document, scene: &mut Scene, view: Option<&View>) -> Result<(), Error> {
    stencils::vectorize(doc, scene, view.is_some())?;
    let pending = |image: &ImageSource| matches!(image.data, ImageData::Pending(_));
    if !scene.images.iter().any(pending) {
        return Ok(());
    }
    let drawn = view.map(|view| {
        let opaque = |image: usize| match &scene.images[image].data {
            ImageData::Pending(pending) => pending.opaque,
            _ => false,
        };
        drawn_sizes(scene, view, &opaque)
    });
    let groups = group(scene, drawn.as_deref());
    let factor = match drawn {
        Some(_) => factor_of(doc, &groups)?,
        None => None,
    };
    for group in groups {
        let shrink = factor.map(|factor| Shrink {
            drawn: group.drawn,
            factor,
        });
        if group.pending.stencil.is_some() {
            stencils::masks(doc, scene, &group, shrink)?;
            continue;
        }
        let (dict, input) = group.pending.input.parts();
        let image = match parse_image_source(doc, dict, input, shrink) {
            Ok(image) => image,
            Err(_) if group.pending.optional => unseen(),
            Err(error) => return Err(error),
        };
        for id in group.ids {
            scene.images[id] = image.clone();
        }
    }
    Ok(())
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
                });
            }
        }
    }
    groups
}

/// `None` si todas caben enteras; si no, cuánto reducir.
fn factor_of(doc: &Document, groups: &[Group]) -> Result<Option<f64>, Error> {
    let (mut full, mut least) = (0usize, 0usize);
    for group in groups {
        let shrink = Shrink {
            drawn: group.drawn,
            factor: 1.0,
        };
        for (size, bytes) in planes(doc, &group.pending)? {
            let bytes_of = |(w, h): Size| (w as usize).saturating_mul(h as usize);
            full = full.saturating_add(bytes_of(size).saturating_mul(bytes));
            least = least.saturating_add(bytes_of(shrink.least(size)).saturating_mul(bytes));
        }
    }
    Ok((full > BUDGET).then(|| image_budget::factor(least)))
}

/// Los planos que la imagen dejará en memoria: tamaño y bytes por píxel. Lo que
/// no se pueda saber aquí se cuenta al leerla.
fn planes(doc: &Document, pending: &PendingImage) -> Result<Vec<(Size, usize)>, Error> {
    let (dict, input) = pending.input.parts();
    if pending.stencil.is_some() {
        let (width, height) = stencil::size(doc, dict)?;
        return Ok(vec![((width as u32, height as u32), 1)]);
    }
    let Ok((size, bits)) = image_header(doc, dict) else {
        return Ok(Vec::new());
    };
    let mut planes = Vec::with_capacity(2);
    if !(pending.opaque && lazy_rgb(doc, dict, &input, bits).unwrap_or(false)) {
        planes.push((size, 3));
    }
    for key in [&b"SMask"[..], b"Mask"] {
        match get_optional(doc, dict, key)? {
            Some(Obj::Array(_)) => planes.push((size, 1)),
            Some(mask) => {
                if let Some(Ok(size)) = mask.as_stream().map(|s| image_size(doc, &s.dict)) {
                    planes.push((size, 1));
                }
            }
            None => continue,
        }
        break;
    }
    Ok(planes)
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
            },
        },
    }
}

#[cfg(test)]
pub(crate) mod tests;
