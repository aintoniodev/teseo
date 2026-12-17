//! Camino general rápido y aceleraciones.
//!
//! Dos etapas: el reparto expande los pasos y los apunta en bandas
//! horizontales, y cada banda los recorre en orden sobre su región.

pub mod coverage;
pub mod flatten;
pub mod hatch;
pub mod stroke;

pub(crate) mod stream_image;

mod band;
mod bbox;
mod canvas;
mod clip;
mod draw;
mod glyphs;
mod image;
mod mask;
mod mesh;
pub use mesh::{MeshTimings, render_timed};
mod plan;
mod shade;
mod tiling;

#[cfg(test)]
mod tests;

use crate::error::Error;
use crate::image::Image;
use crate::render::Options;
use crate::scene::Scene;
use crate::view::View;

/// Dibuja la escena por el camino general rápido.
pub fn render(scene: &Scene, view: &View, _options: &Options) -> Result<Image, Error> {
    scene.validate()?;
    if view.width == 0 || view.height == 0 {
        return Image::new(view.width, view.height, Vec::new());
    }
    if view.page_to_pixel.invert().is_none() {
        let total = (view.width as usize) * (view.height as usize) * 3;
        return Image::new(view.width, view.height, vec![255u8; total]);
    }
    if let Some(job) = stream_image::recognize(scene, view)? {
        let root_ops = scene.nodes[scene.root.index()].ops.len();
        if root_ops == 1 {
            return job.render_alone();
        }
        let base = job.render_layer()?;
        let mut rest = scene.clone();
        rest.nodes[rest.root.index()].ops.remove(0);
        let materialized = stream_image::materialize(&rest, view)?;
        let rest = materialized.as_ref().unwrap_or(&rest);
        let plan = plan::prepare(rest, view, plan::BAND_HEIGHT)?;
        return band::render_bands(rest, &plan, view, Some(&base));
    }
    let materialized = stream_image::materialize(scene, view)?;
    let scene = materialized.as_ref().unwrap_or(scene);
    if let Some(hatch) = hatch::recognize(scene, view) {
        return Ok(hatch.render());
    }
    if let Some(image) = mesh::try_render(scene, view)? {
        return Ok(image);
    }
    let plan = plan::prepare(scene, view, plan::BAND_HEIGHT)?;
    band::render_bands(scene, &plan, view, None)
}

#[cfg(test)]
pub(crate) fn render_with_band_height(
    scene: &Scene,
    view: &View,
    band_height: usize,
) -> Result<Image, Error> {
    scene.validate()?;
    if view.width == 0 || view.height == 0 {
        return Image::new(view.width, view.height, Vec::new());
    }
    if view.page_to_pixel.invert().is_none() {
        let total = (view.width as usize) * (view.height as usize) * 3;
        return Image::new(view.width, view.height, vec![255u8; total]);
    }
    let materialized = stream_image::materialize(scene, view)?;
    let scene = materialized.as_ref().unwrap_or(scene);
    let plan = plan::prepare(scene, view, band_height)?;
    band::render_bands(scene, &plan, view, None)
}

/// Mide por separado la reducción y el cierre de la primera imagen, para el
/// banco de rendimiento.
#[doc(hidden)]
pub fn bench_stream_phases(scene: &Scene, view: &View) -> Result<Option<(Image, f64, f64)>, Error> {
    let Some(job) = stream_image::recognize(scene, view)? else {
        return Ok(None);
    };
    if scene.nodes[scene.root.index()].ops.len() != 1 {
        return Ok(None);
    }
    let (image, reduce, finish) = job.render_alone_timed()?;
    Ok(Some((image, reduce, finish)))
}

/// Mide la suma de una racha de píxeles RGB, para el banco de rendimiento.
#[doc(hidden)]
pub fn bench_row_sum(bytes: &[u8]) -> [u64; 3] {
    stream_image::sum_row_bench(bytes)
}
