//! El final del contenido que el intérprete directo no sabe dibujar, pintado
//! por el camino general encima de lo ya dibujado.

use crate::content::builder::Builder;
use crate::content::parallel::Tail;
use crate::content::resources::ResourceScopeId;
use crate::document::Document;
use crate::geom::Point;
use crate::image::Image;
use crate::pages::PageInfo;
use crate::render::Options;
use crate::scene::{Blend, FillRule, Op, Paint, PathBuilder, Scene, State};
use crate::view::View;

/// Pinta `tail` sobre `base`. `None` si no se puede: el llamador sigue por el
/// camino general.
pub(super) fn paint_tail(
    doc: &Document,
    page: &PageInfo,
    view: &View,
    base: &Image,
    tail: Tail,
) -> Option<Image> {
    let mut builder = Builder::new(doc);
    builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
    let chunks = [tail.bytes];
    let state = Box::new(tail.state);
    let ops = builder
        .execute_content(&chunks, ResourceScopeId::Page, state, 0)
        .ok()?;
    let (mut scene, _, _) = builder.into_parts();
    scene.nodes[0].ops = ops;
    // Con solo la mezcla normal, el final es lineal en el fondo: dibujado
    // sobre blanco y sobre negro da su resultado sobre cualquier otro.
    if scene.states.iter().any(|s| s.blend != Blend::Normal) {
        return None;
    }
    let options = Options::default();
    let on_white = crate::render::fast::render(&scene, view, &options).ok()?;
    put_black_under(&mut scene, view)?;
    let on_black = crate::render::fast::render(&scene, view, &options).ok()?;
    compose(view, base, &on_white, &on_black)
}

/// Primera operación de la raíz: un negro que cubre la página entera.
fn put_black_under(scene: &mut Scene, view: &View) -> Option<()> {
    let back = view.page_to_pixel.invert()?;
    let (w, h) = (f64::from(view.width) + 1.0, f64::from(view.height) + 1.0);
    let mut path = PathBuilder::new();
    path.move_to(back.apply(Point::new(-1.0, -1.0)));
    for (x, y) in [(w, -1.0), (w, h), (-1.0, h)] {
        path.line_to(back.apply(Point::new(x, y)));
    }
    path.close();
    let path = scene.add_path_slice(&path.verbs, &path.points);
    let to_node = scene.add_matrix(crate::geom::Matrix::identity());
    let paint = scene.add_paint(Paint::Rgb([0.0; 3]));
    let state = scene.add_state(State::default());
    let black = Op::Fill {
        path,
        to_node,
        rule: FillRule::NonZero,
        paint,
        state,
    };
    scene.nodes[0].ops.insert(0, black);
    Some(())
}

fn compose(view: &View, base: &Image, on_white: &Image, on_black: &Image) -> Option<Image> {
    let rgb = base
        .rgb
        .iter()
        .zip(&on_white.rgb)
        .zip(&on_black.rgb)
        .map(|((&under, &white), &black)| {
            let through = u32::from(white.saturating_sub(black));
            let kept = (through * u32::from(under) + 127) / 255;
            (u32::from(black) + kept).min(255) as u8
        })
        .collect();
    Image::new(view.width, view.height, rgb).ok()
}
