//! Conversión de operadores de contenido PDF a `Scene`.

mod annotations;
mod bits;
pub(crate) mod builder;
pub mod compare;
pub mod deferred;
mod embedded_text;
mod extgstate;
pub(crate) mod image_budget;
pub(crate) mod image_mask;
mod images;
mod inline;
mod interp;
mod jpx_image;
mod lenient;
mod lexer;
pub(crate) mod marks;
pub(crate) mod meshes;
mod operands;
pub(crate) mod optional;
pub(crate) mod parallel;
mod pixels;
mod prefetch;
mod room;
pub use parallel::{ParallelOptions, ParallelStats};
pub use parallel::{StreamPhases, last_stream_phases};
pub(crate) mod resources;
mod soft_mask;
pub(crate) mod state;
mod stencil;
pub(crate) mod text;

#[cfg(test)]
mod damage_tests;
#[cfg(test)]
mod leftovers_tests;
#[cfg(test)]
mod omitted_tests;
#[cfg(test)]
mod standard_font_tests;
#[cfg(test)]
mod tests;

use crate::document::Document;
use crate::error::Error;
use crate::pages::PageInfo;
use crate::scene::Scene;
use crate::view::View;
use builder::Builder;
pub use compare::same_scene;

/// Construye la escena de una página: su contenido, sus recursos y, encima, sus
/// anotaciones. Las imágenes quedan enteras: es la referencia de los atajos.
pub fn build_scene(doc: &Document, page: &PageInfo) -> Result<Scene, Error> {
    finish(Builder::new(doc), page, None, |builder| {
        builder.build_page_scene(page)
    })
}

/// La escena para dibujarla con `view`: las imágenes que no caben se leen al
/// doble de los píxeles a los que se dibujan, y las que caen fuera apenas se
/// guardan. Para otra vista hay que construirla de nuevo.
pub fn build_scene_for(doc: &Document, page: &PageInfo, view: &View) -> Result<Scene, Error> {
    finish(Builder::new(doc), page, Some(view), |builder| {
        builder.build_page_scene(page)
    })
}

/// Construye la escena forzando el camino paralelo con la configuración dada,
/// aunque el contenido sea pequeño. Sirve para pruebas y comparadores.
pub fn build_scene_with_options(
    doc: &Document,
    page: &PageInfo,
    options: ParallelOptions,
) -> Result<Scene, Error> {
    finish(Builder::new(doc), page, None, |builder| {
        builder.build_page_scene_with_options(page, options)
    })
}

/// Como `build_scene_for`, por el camino de `build_scene_with_options`.
pub fn build_scene_with_options_for(
    doc: &Document,
    page: &PageInfo,
    options: ParallelOptions,
    view: &View,
) -> Result<Scene, Error> {
    finish(Builder::new(doc), page, Some(view), |builder| {
        builder.build_page_scene_with_options(page, options)
    })
}

/// Igual que `build_scene_with_options`, devolviendo además el recuento de
/// trozos aceptados a la primera y rehechos.
pub fn build_scene_with_options_stats(
    doc: &Document,
    page: &PageInfo,
    options: ParallelOptions,
) -> Result<(Scene, ParallelStats), Error> {
    let mut counts = ParallelStats::default();
    let scene = finish(Builder::new(doc), page, None, |builder| {
        let (scene, stats) = builder.build_page_scene_with_options_stats(page, options)?;
        counts = stats;
        Ok(scene)
    })?;
    Ok((scene, counts))
}

/// Construye el contenido con `build`, le pone las anotaciones y lee las
/// imágenes que hayan quedado pendientes.
fn finish<'d>(
    builder: Builder<'d>,
    page: &PageInfo,
    view: Option<&View>,
    build: impl FnOnce(Builder<'d>) -> Result<Scene, Error>,
) -> Result<Scene, Error> {
    let doc = builder.doc;
    let scene = build(builder)?;
    let mut scene = annotations::append(doc, page, scene)?;
    deferred::resolve(doc, &mut scene, view)?;
    marks::settle(&mut scene, page.crop_box);
    Ok(scene)
}

/// Intenta dibujar la página en flujo directamente a píxeles, sin escena.
/// Devuelve `None` si la página no encaja y hay que usar `build_scene`.
pub fn render_page_streaming(
    doc: &Document,
    page: &PageInfo,
    view: &View,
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

#[cfg(test)]
mod real_color_tests;

#[cfg(test)]
mod real_pixel_tests;
