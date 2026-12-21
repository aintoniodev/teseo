//! Una página que solo pinta un Form que no cambia nada (sin grupo, mezcla,
//! opacidad ni recorte que quite algo) es lo mismo que pintar sus operaciones
//! con la matriz compuesta (ISO 32000, 8.10). Los reconocedores solo miran la
//! raíz, así que aquí se les enseña lo de dentro. Solo para tramas de trazos.

use super::{MAX_PIECES, peel};
use crate::error::Error;
use crate::geom::{Point, Rect};
use crate::image::Image;
use crate::render::fast::hatch;
use crate::scene::{Blend, Op, Scene};
use crate::view::View;

/// La vista cabe entera en `rect`, que está en el espacio que `view` dibuja.
fn covers(rect: Rect, view: &View) -> bool {
    let Some(inverse) = view.page_to_pixel.invert() else {
        return false;
    };
    let (w, h) = (f64::from(view.width), f64::from(view.height));
    [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]
        .into_iter()
        .all(|(x, y)| {
            let p = inverse.apply(Point::new(x, y));
            p.x >= rect.x0() && p.x <= rect.x1() && p.y >= rect.y0() && p.y <= rect.y1()
        })
}

/// Las operaciones del único Form de la página y la vista con que se dibujan,
/// si son casi todas trazos.
pub(super) fn page_hatch<'a>(scene: &'a Scene, view: &View) -> Option<(&'a [Op], View)> {
    let root = scene.nodes.get(scene.root.index())?;
    let [
        Op::Child {
            node,
            to_node,
            state,
        },
    ] = root.ops[..]
    else {
        return None;
    };
    let state = scene.states.get(state.index())?;
    let plain = state.blend == Blend::Normal
        && state.fill_alpha == 1.0
        && state.stroke_alpha == 1.0
        && state.soft_mask.is_none()
        && hatch::clip_chain_covers(scene, state.clip, view);
    let child = scene.nodes.get(node.index())?;
    if !plain || root.bbox.is_some() || root.group.is_some() || child.group.is_some() {
        return None;
    }
    let inner = View {
        width: view.width,
        height: view.height,
        page_to_pixel: scene
            .matrices
            .get(to_node.index())?
            .then(view.page_to_pixel),
    };
    if child.bbox.is_some_and(|bbox| !covers(bbox, &inner)) {
        return None;
    }
    let strokes = child
        .ops
        .iter()
        .filter(|op| matches!(op, Op::Stroke { .. }))
        .count();
    (strokes > 2 * MAX_PIECES && strokes + MAX_PIECES >= child.ops.len())
        .then_some((&child.ops[..], inner))
}

/// La trama sola, o con piezas apartadas de sus extremos.
pub(super) fn render(scene: &Scene, view: &View, ops: &[Op]) -> Result<Option<Image>, Error> {
    // `recognize_ops` mira el grupo y la caja de la raíz, que aquí no tienen
    // nada; las operaciones son las del Form.
    if let Some(found) = hatch::recognize_ops(scene, ops, None, view) {
        return Ok(Some(found.render()));
    }
    peel(scene, view, ops)
}
