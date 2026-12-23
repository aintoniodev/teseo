//! Conversión de operadores de contenido PDF a `Scene`.

mod annotations;
pub(crate) mod builder;
pub mod compare;
mod embedded_text;
pub(crate) mod image_mask;
mod images;
mod inline;
mod interp;
mod lexer;
mod operands;
pub(crate) mod optional;
pub(crate) mod parallel;
mod pixels;
mod prefetch;
pub use parallel::{ParallelOptions, ParallelStats};
pub use parallel::{StreamPhases, last_stream_phases};
pub(crate) mod resources;
mod soft_mask;
pub(crate) mod state;
mod stencil;
pub(crate) mod text;

#[cfg(test)]
mod standard_font_tests;
#[cfg(test)]
mod tests;

use crate::document::Document;
use crate::error::Error;
use crate::pages::PageInfo;
use crate::scene::{Op, Scene};
use builder::Builder;
pub use compare::same_scene;

/// Construye la escena de una página: su contenido, sus recursos y, encima, sus
/// anotaciones.
pub fn build_scene(doc: &Document, page: &PageInfo) -> Result<Scene, Error> {
    let scene = Builder::new(doc).build_page_scene(page)?;
    complete(doc, page, scene)
}

/// Añade las anotaciones. Una página en blanco porque se saltó todo su texto es
/// un error: se vuelve a interpretar, en serie, solo para saber si fue así.
fn complete(doc: &Document, page: &PageInfo, scene: Scene) -> Result<Scene, Error> {
    let scene = annotations::append(doc, page, scene)?;
    let mut ops = scene.nodes.iter().flat_map(|node| &node.ops);
    if ops.all(|op| matches!(op, Op::Child { .. })) && Builder::new(doc).loses_text(page)? {
        return Err(Error::Unsupported(
            "texto sin letra con que dibujarlo".into(),
        ));
    }
    Ok(scene)
}

/// Construye la escena forzando el camino paralelo con la configuración dada,
/// aunque el contenido sea pequeño. Sirve para pruebas y comparadores.
pub fn build_scene_with_options(
    doc: &Document,
    page: &PageInfo,
    options: ParallelOptions,
) -> Result<Scene, Error> {
    let scene = Builder::new(doc).build_page_scene_with_options(page, options)?;
    complete(doc, page, scene)
}

/// Igual que `build_scene_with_options`, devolviendo además el recuento de
/// trozos aceptados a la primera y rehechos.
pub fn build_scene_with_options_stats(
    doc: &Document,
    page: &PageInfo,
    options: ParallelOptions,
) -> Result<(Scene, ParallelStats), Error> {
    let (scene, stats) = Builder::new(doc).build_page_scene_with_options_stats(page, options)?;
    Ok((complete(doc, page, scene)?, stats))
}

/// Intenta dibujar la página en flujo directamente a píxeles, sin escena.
/// Devuelve `None` si la página no encaja y hay que usar `build_scene`.
pub fn render_page_streaming(
    doc: &Document,
    page: &PageInfo,
    view: &crate::view::View,
) -> Result<Option<crate::image::Image>, Error> {
    let builder = Builder::new(doc);
    let Some(raws) = builder.raw_flate_contents(page) else {
        return Ok(None);
    };
    let total: usize = raws.iter().map(|raw| raw.len()).sum();
    // Las rutas en flujo leen solo el contenido: con anotaciones que dibujar,
    // decide la escena.
    if total >= MIN_SHRINK_STREAM_BYTES && annotations::adds_ink(doc, page)? {
        return Ok(None);
    }
    // Con poco contenido la escena entera es barata, y probar el flujo para
    // abandonarlo después cuesta más de lo que ahorra.
    if total >= MIN_STREAMING_BYTES {
        return crate::render::fast::render_streaming(doc, page, &raws, view);
    }
    if total >= MIN_SHRINK_STREAM_BYTES {
        return Ok(crate::render::fast::render_shrink_streaming(
            doc, page, &raws, view,
        ));
    }
    Ok(None)
}

/// Bytes comprimidos de contenido a partir de los que se prueba el flujo.
const MIN_STREAMING_BYTES: usize = 32 << 20;
/// Bytes comprimidos a partir de los que se prueba el flujo de recortes.
const MIN_SHRINK_STREAM_BYTES: usize = 4 << 20;
