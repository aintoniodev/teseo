//! El final del contenido que el intérprete directo no sabe dibujar, pintado
//! por el camino general encima de lo ya dibujado.

use crate::content::builder::Builder;
use crate::content::parallel::Tail;
use crate::content::resources::ResourceScopeId;
use crate::document::Document;
use crate::image::Image;
use crate::pages::PageInfo;
use crate::view::View;

/// Pinta `tail` sobre `base`. `None` si no se puede: el llamador prueba con
/// el lector general.
pub(super) fn paint_tail(
    doc: &Document,
    page: &PageInfo,
    view: &View,
    base: &Image,
    tail: Tail,
) -> Option<Image> {
    let mut builder = Builder::new(doc);
    builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
    let mut state = Box::new(tail.state);
    if let Some(name) = &tail.font {
        state.font = Some(builder.get_font(ResourceScopeId::Page, name).ok()?);
    }
    let chunks = [tail.bytes];
    let ops = builder
        .execute_content(&chunks, ResourceScopeId::Page, state, 0)
        .ok()?;
    let (mut scene, _, _) = builder.into_parts();
    scene.nodes[0].ops = ops;
    crate::content::deferred::resolve(doc, &mut scene, Some(view)).ok()?;
    // Aquí no se sabe qué hay pintado debajo: que decida la escena entera.
    if scene.paints.contains(&crate::scene::Paint::Mark) {
        return None;
    }
    crate::render::fast::render_over(&scene, view, base)
}
