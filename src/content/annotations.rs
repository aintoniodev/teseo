//! Anotaciones de la página (ISO 32000, 12.5): se dibuja su apariencia normal
//! (`/AP /N`) por encima del contenido. Sin apariencia no se dibuja nada.
//!
//! A diferencia del contenido de la página, una anotación que no se sabe
//! dibujar (`Error::Unsupported`) o está mal formada se salta ella sola: la
//! página sale con el resto, y de la que falla no queda nada en la escena.
//!
//! `NoZoom` (12.5.3) no se aplica: la anotación escala con la página.

use std::collections::HashMap;
use std::sync::Arc;

use crate::content::builder::Builder;
use crate::content::optional::OptionalContent;
use crate::content::resources::{
    ResourceScopeId, get_optional, parse_form_def, parse_number_array, parse_rect_array,
};
use crate::content::state::{GraphicsState, parse_blend_name};
use crate::document::Document;
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::pages::{PageInfo, Rotate};
use crate::scene::{Blend, Group, Node, NodeId, Op, Scene, State};
use crate::syntax::{Dict, Obj, ObjRef};

use rewind::Mark;

mod rewind;

/// Entradas de `/Annots` que se examinan; las siguientes no se miran.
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
    /// `/BM` de la anotación (PDF 2.0).
    blend: Blend,
}

/// Lo que de un Form hace falta para colocarlo; `None` si no se dibuja.
type FormBox = Option<(Rect, Matrix)>;

/// Lo leído que comparten las anotaciones de una página.
#[derive(Default)]
struct Reader {
    layers: Option<OptionalContent>,
    /// Cada apariencia se mira una vez, aunque se repita o se rechace.
    forms: HashMap<ObjRef, FormBox>,
}

impl Reader {
    fn hidden(&mut self, doc: &Document, object: &Obj) -> bool {
        self.layers
            .get_or_insert_with(|| OptionalContent::load(doc))
            .is_hidden(doc, object)
    }

    fn form_box(&mut self, doc: &Document, form: ObjRef) -> Result<FormBox, Error> {
        if let Some(known) = self.forms.get(&form) {
            return Ok(*known);
        }
        let read = lenient(self.read_form(doc, form))?.flatten();
        self.forms.insert(form, read);
        Ok(read)
    }

    fn read_form(&mut self, doc: &Document, form: ObjRef) -> Result<FormBox, Error> {
        let Some(stream) = doc.resolve(form)?.as_stream().cloned() else {
            return Ok(None);
        };
        if let Some(subtype) = get_optional(doc, &stream.dict, b"Subtype")?
            && subtype.as_name() != Some(b"Form")
        {
            return Ok(None);
        }
        if stream
            .dict
            .get(b"OC")
            .is_some_and(|oc| self.hidden(doc, oc))
        {
            return Ok(None);
        }
        let def = parse_form_def(doc, form, Arc::new(stream))?;
        Ok(def.bbox.map(|bbox| (bbox, def.matrix)))
    }
}

/// Lo que no se sabe leer o dibujar se salta; un fallo de lectura, no.
fn lenient<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error @ Error::Io(_)) => Err(error),
        Err(_) => Ok(None),
    }
}

/// Las apariencias que se ven en pantalla, en el orden de `/Annots`. No
/// ejecuta ningún contenido.
fn drawable(doc: &Document, page: &PageInfo) -> Result<Vec<Appearance>, Error> {
    let mut found = Vec::new();
    let Some(raw) = &page.annots else {
        return Ok(found);
    };
    let Some(Obj::Array(items)) = lenient(doc.deref(raw))? else {
        return Ok(found);
    };
    let mut reader = Reader::default();
    for item in items.iter().take(MAX_ANNOTATIONS) {
        found.extend(lenient(appearance(doc, page, &mut reader, item))?.flatten());
    }
    Ok(found)
}

/// La apariencia de una anotación; `None` si no hay que dibujarla.
fn appearance(
    doc: &Document,
    page: &PageInfo,
    reader: &mut Reader,
    item: &Obj,
) -> Result<Option<Appearance>, Error> {
    let Obj::Dict(dict) = doc.deref(item)? else {
        return Ok(None);
    };
    let Some(flags) = visible_flags(doc, &dict)? else {
        return Ok(None);
    };
    if dict.get(b"OC").is_some_and(|oc| reader.hidden(doc, oc)) {
        return Ok(None);
    }
    let Some(form) = normal_appearance(doc, &dict)? else {
        return Ok(None);
    };
    let Some((bbox, matrix)) = reader.form_box(doc, form)? else {
        return Ok(None);
    };
    let Some(rect) = annotation_rect(doc, &dict)? else {
        return Ok(None);
    };
    let Some(mut placement) = fit(bbox, matrix, rect) else {
        return Ok(None);
    };
    if flags & FLAG_NO_ROTATE != 0 {
        placement = placement.then(keep_upright(page.rotate, Point::new(rect.x0(), rect.y1())));
    }
    let blend = blend_mode(doc, &dict)?;
    Ok(Some(Appearance {
        form,
        placement,
        blend,
    }))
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
    // Las notas de texto nunca giran con la página (12.5.6.4).
    let fixed = if subtype == b"Text" {
        FLAG_NO_ROTATE
    } else {
        0
    };
    Ok(Some(flags | fixed))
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

fn blend_mode(doc: &Document, dict: &Dict) -> Result<Blend, Error> {
    let Some(mode) = get_optional(doc, dict, b"BM")? else {
        return Ok(Blend::Normal);
    };
    mode.as_name()
        .and_then(parse_blend_name)
        .ok_or_else(|| Error::Unsupported("anotación con /BM desconocido".into()))
}

/// Si al dibujar la página hay que poner alguna anotación: las rutas que no
/// construyen la escena renuncian entonces.
pub(crate) fn adds_ink(doc: &Document, page: &PageInfo) -> Result<bool, Error> {
    let scene = append(doc, page, Scene::new())?;
    Ok(!scene.nodes[scene.root.index()].ops.is_empty())
}

/// Pinta las anotaciones de la página encima de la escena de su contenido.
pub(crate) fn append(doc: &Document, page: &PageInfo, scene: Scene) -> Result<Scene, Error> {
    let found = drawable(doc, page)?;
    if found.is_empty() {
        return Ok(scene);
    }
    let (mut scene, ops) = paint(builder_for(doc, page, scene), page, &found)?;
    if !ops.is_empty() {
        isolate_page_group(&mut scene);
        scene.nodes[scene.root.index()].ops.extend(ops);
    }
    Ok(scene)
}

fn builder_for<'d>(doc: &'d Document, page: &PageInfo, scene: Scene) -> Builder<'d> {
    let mut builder = Builder::new_seeded(doc, Vec::new(), Vec::new(), scene);
    builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
    builder.annotation_bytes = Some(0);
    builder
}

/// Cada apariencia es un Form con el estado gráfico por defecto. La que falla
/// o no pinta nada se deshace: se recorta la escena y se olvidan las cachés.
fn paint<'d>(
    mut builder: Builder<'d>,
    page: &PageInfo,
    found: &[Appearance],
) -> Result<(Scene, Vec<Op>), Error> {
    let mut ops = Vec::with_capacity(found.len());
    // Lo omitido por los constructores que se deshacen.
    let mut skipped = 0u32;
    // El nodo de cada Form no depende de dónde se ponga.
    let mut nodes = HashMap::new();
    for appearance in found {
        let node = match nodes.get(&appearance.form) {
            Some(known) => *known,
            None => {
                let mark = Mark::of(&builder.scene);
                let before = builder.skips.count();
                let node = lenient(form_node(&mut builder, appearance))?.flatten();
                if node.is_none() {
                    skipped = skipped.saturating_add(before);
                    let builder_doc = builder.doc;
                    let (mut scene, _, _) = builder.into_parts();
                    mark.rewind(&mut scene);
                    builder = builder_for(builder_doc, page, scene);
                }
                nodes.insert(appearance.form, node);
                node
            }
        };
        if let Some(node) = node {
            ops.push(child(&mut builder, node, appearance));
        }
    }
    let skipped = skipped.saturating_add(builder.skips.count());
    let (mut scene, _, _) = builder.into_parts();
    scene.skipped = scene.skipped.saturating_add(skipped);
    Ok((scene, ops))
}

/// El nodo del Form; `None` si no tiene ninguna operación.
fn form_node(builder: &mut Builder<'_>, appearance: &Appearance) -> Result<Option<NodeId>, Error> {
    let def = builder.get_form_def(appearance.form)?;
    let node = builder.build_form_node(
        &def,
        ResourceScopeId::Page,
        &GraphicsState::default(),
        appearance.placement,
        1,
    )?;
    Ok((!builder.scene.nodes[node.index()].ops.is_empty()).then_some(node))
}

/// La operación que pone el nodo en la página. Para mezclar, el nodo necesita
/// grupo: a un Form sin él se le da uno no aislado (12.5.5).
fn child(builder: &mut Builder<'_>, mut node: NodeId, appearance: &Appearance) -> Op {
    let blend = appearance.blend;
    if blend != Blend::Normal && builder.scene.nodes[node.index()].group.is_none() {
        let inner = Op::Child {
            node,
            to_node: builder.intern_matrix(Matrix::identity()),
            state: builder.intern_state(State::default()),
        };
        node = builder.scene.add_node(Node {
            bbox: builder.scene.nodes[node.index()].bbox,
            group: Some(Group {
                isolated: false,
                knockout: false,
            }),
            ops: vec![inner],
        });
    }
    Op::Child {
        node,
        to_node: builder.intern_matrix(appearance.placement),
        state: builder.intern_state(State {
            blend,
            ..State::default()
        }),
    }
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
