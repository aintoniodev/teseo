//! Camino general rápido y aceleraciones.
//!
//! Solo firmas. La implementación llegará en otra tarea.

pub mod coverage;
pub mod flatten;
pub mod hatch;
pub mod stroke;

use crate::error::Error;
use crate::image::Image;
use crate::render::Options;
use crate::scene::Scene;
use crate::view::View;

/// Dibuja la escena por el camino general rápido.
pub fn render(_scene: &Scene, _view: &View, _options: &Options) -> Result<Image, Error> {
    Err(Error::Unsupported("render::fast sin implementar".into()))
}
