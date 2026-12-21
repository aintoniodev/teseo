//! Anotaciones de la página (ISO 32000, 12.5): se dibuja su apariencia normal
//! (`/AP /N`) por encima del contenido. Sin apariencia no se dibuja nada.
//!
//! `NoZoom` (12.5.3) no se aplica: la anotación escala con la página.

use std::collections::HashSet;
use std::sync::Arc;

use crate::content::builder::Builder;
use crate::content::optional::OptionalContent;
use crate::content::resources::{
    ResourceScopeId, get_optional, parse_form_def, parse_number_array, parse_rect_array,
};
use crate::content::state::GraphicsState;
use crate::document::Document;
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::pages::{PageInfo, Rotate};
use crate::scene::{Node, Op, Scene, State};
use crate::syntax::{Dict, Obj, ObjRef};

/// Anotaciones dibujables que se admiten en una página.
const MAX_ANNOTATIONS: usize = 1 << 16;

const FLAG_INVISIBLE: i64 = 1;
const FLAG_HIDDEN: i64 = 1 << 1;
const FLAG_NO_ROTATE: i64 = 1 << 4;
const FLAG_NO_VIEW: i64 = 1 << 5;

/// Tipos de la norma: `Invisible` solo oculta los que no están aquí.
const STANDARD_SUBTYPES: &[&[u8]] = &[
    b"Text",
    b"Link",
    b"FreeText",
    b"Line",
    b"Square",
    b"Circle",
    b"Polygon",
    b"PolyLine",
    b"Highlight",
    b"Underline",
    b"Squiggly",
    b"StrikeOut",
    b"Stamp",
    b"Caret",
    b"Ink",
    b"FileAttachment",
    b"Sound",
    b"Movie",
    b"Widget",
    b"Screen",
    b"PrinterMark",
    b"TrapNet",
    b"Watermark",
    b"3D",
    b"Redact",
    b"Projection",
    b"RichMedia",
];

/// Una apariencia que hay que pintar.
pub(crate) struct Appearance {
    form: ObjRef,
    /// Del espacio del Form al de la página.
    placement: Matrix,
}

/// Lo mal formado se salta; lo que no se admite sí tira la página.
fn lenient<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error @ (Error::Unsupported(_) | Error::Io(_))) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Las apariencias que se ven en pantalla, en el orden de `/Annots`. No
/// ejecuta ningún contenido.
pub(crate) fn drawable(doc: &Document, page: &PageInfo) -> Result<Vec<Appearance>, Error> {
    let mut found = Vec::new();
    let Some(raw) = &page.annots else {
        return Ok(found);
    };
    let Some(Obj::Array(items)) = lenient(doc.deref(raw))? else {
        return Ok(found);
    };
    let mut layers = None;
    for item in items.iter() {
        let Some(appearance) = lenient(appearance(doc, page, &mut layers, item))?.flatten() else {
            continue;
        };
        if found.len() == MAX_ANNOTATIONS {
            return Err(Error::Unsupported(format!(
                "más de {MAX_ANNOTATIONS} anotaciones en una página"
            )));
        }
        found.push(appearance);
    }
    Ok(found)
}

/// La apariencia de una anotación; `None` si no hay que dibujarla.
fn appearance(
    doc: &Document,
    page: &PageInfo,
    layers: &mut Option<OptionalContent>,
    item: &Obj,
) -> Result<Option<Appearance>, Error> {
    let Obj::Dict(dict) = doc.deref(item)? else {
        return Ok(None);
    };
    let Some(flags) = visible_flags(doc, &dict)? else {
        return Ok(None);
    };
    let mut hidden = |object: &Obj| {
        layers
            .get_or_insert_with(|| OptionalContent::load(doc))
            .is_hidden(doc, object)
    };
    if dict.get(b"OC").is_some_and(&mut hidden) {
        return Ok(None);
    }
    let Some(form) = normal_appearance(doc, &dict)? else {
        return Ok(None);
    };
    let Some(stream) = doc.resolve(form)?.as_stream().cloned() else {
        return Ok(None);
    };
    if let Some(subtype) = get_optional(doc, &stream.dict, b"Subtype")?
        && subtype.as_name() != Some(b"Form")
    {
        return Ok(None);
    }
    if stream.dict.get(b"OC").is_some_and(&mut hidden) {
        return Ok(None);
    }
    let def = parse_form_def(doc, form, Arc::new(stream))?;
    let (Some(bbox), Some(rect)) = (def.bbox, annotation_rect(doc, &dict)?) else {
        return Ok(None);
    };
    let Some(mut placement) = fit(bbox, def.matrix, rect) else {
        return Ok(None);
    };
    if flags & FLAG_NO_ROTATE != 0 {
        placement = placement.then(keep_upright(page.rotate, Point::new(rect.x0(), rect.y1())));
    }
    check_blend(doc, &dict)?;
    Ok(Some(Appearance { form, placement }))
}

/// `/F` de una anotación que se ve en pantalla (12.5.3); `None` si no se ve.
fn visible_flags(doc: &Document, dict: &Dict) -> Result<Option<i64>, Error> {
    let subtype = get_optional(doc, dict, b"Subtype")?;
    let Some(subtype) = subtype.as_ref().and_then(Obj::as_name) else {
        return Ok(None);
    };
    // La ventana emergente la enseña el visor al abrir su anotación.
    if subtype == b"Popup" {
        return Ok(None);
    }
    let flags = match get_optional(doc, dict, b"F")? {
        None => 0,
        Some(value) => match value.as_i64() {
            Some(flags) => flags,
            None => return Ok(None),
        },
    };
    let unknown = !STANDARD_SUBTYPES.contains(&subtype);
    if flags & (FLAG_HIDDEN | FLAG_NO_VIEW) != 0 || (unknown && flags & FLAG_INVISIBLE != 0) {
        return Ok(None);
    }
    Ok(Some(flags))
}

/// El Form de `/AP /N`: directo, o el estado que elige `/AS`.
fn normal_appearance(doc: &Document, dict: &Dict) -> Result<Option<ObjRef>, Error> {
    let Some(Obj::Dict(ap)) = get_optional(doc, dict, b"AP")? else {
        return Ok(None);
    };
    let Some(raw) = ap.get(b"N") else {
        return Ok(None);
    };
    match doc.deref(raw)? {
        Obj::Stream(_) => Ok(raw.as_ref()),
        Obj::Dict(states) => {
            let state = get_optional(doc, dict, b"AS")?;
            let name = state.as_ref().and_then(Obj::as_name);
            Ok(name.and_then(|name| states.get(name)).and_then(Obj::as_ref))
        }
        _ => Ok(None),
    }
}

fn annotation_rect(doc: &Document, dict: &Dict) -> Result<Option<Rect>, Error> {
    let Some(raw) = get_optional(doc, dict, b"Rect")? else {
        return Ok(None);
    };
    let values = parse_number_array(doc, &raw, "Rect")?;
    Ok(Some(parse_rect_array(&values, "Rect")?))
}

/// Algoritmo de 12.5.5: la caja de `/BBox` transformado por `/Matrix` se lleva
/// a `/Rect`. `None` si alguna es degenerada.
fn fit(bbox: Rect, matrix: Matrix, rect: Rect) -> Option<Matrix> {
    let corners = [
        (bbox.x0(), bbox.y0()),
        (bbox.x1(), bbox.y0()),
        (bbox.x1(), bbox.y1()),
        (bbox.x0(), bbox.y1()),
    ]
    .map(|(x, y)| matrix.apply(Point::new(x, y)));
    let (mut x0, mut y0) = (f64::INFINITY, f64::INFINITY);
    let (mut x1, mut y1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in corners {
        (x0, y0, x1, y1) = (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y));
    }
    let sx = rect.width() / (x1 - x0);
    let sy = rect.height() / (y1 - y0);
    if !(sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0) {
        return None;
    }
    let to_rect = Matrix::new(sx, 0.0, 0.0, sy, rect.x0() - sx * x0, rect.y0() - sy * y0);
    let placement = matrix.then(to_rect);
    placement.invert().map(|_| placement)
}

/// `NoRotate`: deshace `/Rotate` girando alrededor de la esquina superior
/// izquierda del `/Rect`, que no se mueve.
fn keep_upright(rotate: Rotate, corner: Point) -> Matrix {
    let (cos, sin) = match rotate {
        Rotate::Deg0 => return Matrix::identity(),
        Rotate::Deg90 => (0.0, 1.0),
        Rotate::Deg180 => (-1.0, 0.0),
        Rotate::Deg270 => (0.0, -1.0),
    };
    Matrix::translate(-corner.x, -corner.y)
        .then(Matrix::new(cos, sin, -sin, cos, 0.0, 0.0))
        .then(Matrix::translate(corner.x, corner.y))
}

/// El `/BM` de la anotación (PDF 2.0) solo se admite si es el normal.
fn check_blend(doc: &Document, dict: &Dict) -> Result<(), Error> {
    let Some(mode) = get_optional(doc, dict, b"BM")? else {
        return Ok(());
    };
    match mode.as_name() {
        Some(b"Normal" | b"Compatible") => Ok(()),
        _ => Err(Error::Unsupported("anotación con /BM".into())),
    }
}

/// Pinta las anotaciones de la página encima de la escena de su contenido.
pub(crate) fn append(doc: &Document, page: &PageInfo, scene: Scene) -> Result<Scene, Error> {
    let found = drawable(doc, page)?;
    if found.is_empty() {
        return Ok(scene);
    }
    let mut builder = Builder::new_seeded(doc, Vec::new(), Vec::new(), scene);
    builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
    let ops = paint(&mut builder, &found)?;
    let (mut scene, _, _) = builder.into_parts();
    if !ops.is_empty() {
        isolate_page_group(&mut scene);
        scene.nodes[scene.root.index()].ops.extend(ops);
    }
    Ok(scene)
}

/// Cada apariencia es un Form con el estado gráfico por defecto.
fn paint(builder: &mut Builder<'_>, found: &[Appearance]) -> Result<Vec<Op>, Error> {
    let initial = GraphicsState::default();
    let mut ops = Vec::with_capacity(found.len());
    // Un Form que falla no se vuelve a ejecutar.
    let mut failed = HashSet::new();
    for appearance in found {
        if failed.contains(&appearance.form) {
            continue;
        }
        let built = builder.get_form_def(appearance.form).and_then(|def| {
            let page = ResourceScopeId::Page;
            builder.build_form_node(&def, page, &initial, appearance.placement, 1)
        });
        let Some(node) = lenient(built)? else {
            failed.insert(appearance.form);
            continue;
        };
        let state = builder.intern_state(State::default());
        let to_node = builder.intern_matrix(appearance.placement);
        ops.push(Op::Child {
            node,
            to_node,
            state,
        });
    }
    Ok(ops)
}

/// El grupo de la página compone su contenido, no las anotaciones: pasa a un
/// nodo hijo para que ellas queden fuera.
fn isolate_page_group(scene: &mut Scene) {
    let root = scene.root.index();
    let Some(group) = scene.nodes[root].group.take() else {
        return;
    };
    let ops = std::mem::take(&mut scene.nodes[root].ops);
    let node = scene.add_node(Node {
        bbox: None,
        group: Some(group),
        ops,
    });
    let state = scene.add_state(State::default());
    let to_node = scene.add_matrix(Matrix::identity());
    scene.nodes[root].ops.push(Op::Child {
        node,
        to_node,
        state,
    });
}

#[cfg(test)]
mod tests;
