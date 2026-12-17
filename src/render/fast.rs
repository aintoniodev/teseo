//! Camino general rápido y aceleraciones.
//!
//! Dos etapas: el reparto expande los pasos y los apunta en bandas
//! horizontales, y cada banda los recorre en orden sobre su región.

pub mod coverage;
pub mod flatten;
pub mod hatch;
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
pub use mesh::{MeshTimings, render_timed as render_mesh_timed};
mod plan;
mod rect_stroke;
mod shade;
mod tiling;
mod tiny;

#[cfg(test)]
mod tests;

use crate::error::Error;
use crate::image::Image;
use crate::render::Options;
use crate::scene::Scene;
use crate::view::View;
use std::time::{Duration, Instant};

/// Tiempos de las dos etapas del camino rápido.
#[derive(Debug, Clone, Copy, Default)]
pub struct PhaseTimes {
    pub prepare: Duration,
    pub draw: Duration,
}

/// Lo mismo que `render`, devolviendo además el tiempo de cada etapa.
pub fn render_timed(
    scene: &Scene,
    view: &View,
    _options: &Options,
) -> Result<(Image, PhaseTimes), Error> {
    scene.validate()?;
    if view.width == 0 || view.height == 0 {
        return Ok((
            Image::new(view.width, view.height, Vec::new())?,
            PhaseTimes::default(),
        ));
    }
    if view.page_to_pixel.invert().is_none() {
        let total = (view.width as usize) * (view.height as usize) * 3;
        return Ok((
            Image::new(view.width, view.height, vec![255u8; total])?,
            PhaseTimes::default(),
        ));
    }
    if let Some(hatch) = hatch::recognize(scene, view) {
        let start = Instant::now();
        let image = hatch.render();
        return Ok((
            image,
            PhaseTimes {
                prepare: Duration::ZERO,
                draw: start.elapsed(),
            },
        ));
    }
    let start = Instant::now();
    let plan = plan::prepare(scene, view, plan::BAND_HEIGHT)?;
    let prepare = start.elapsed();
    let start = Instant::now();
    let image = band::render_bands(scene, &plan, view)?;
    Ok((
        image,
        PhaseTimes {
            prepare,
            draw: start.elapsed(),
        },
    ))
}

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
