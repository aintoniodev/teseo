//! Camino general rápido y aceleraciones.
//!
//! Dos etapas: el reparto expande los pasos y los apunta en bandas
//! horizontales, y cada banda los recorre en orden sobre su región.

pub mod coverage;
pub mod flatten;
pub mod hatch;
pub mod nest;
pub mod stroke;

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
    if let Some(hatch) = hatch::recognize(scene, view) {
        return Ok(hatch.render());
    }
    if let Some(nest) = nest::recognize(scene, view) {
        return Ok(nest.render());
    }
    if let Some(image) = mesh::try_render(scene, view)? {
        return Ok(image);
    }
    let plan = plan::prepare(scene, view, plan::BAND_HEIGHT)?;
    band::render_bands(scene, &plan, view)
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
    let plan = plan::prepare(scene, view, band_height)?;
    band::render_bands(scene, &plan, view)
}
