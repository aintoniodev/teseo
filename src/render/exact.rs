//! Modo exacto: evalúa la página punto a punto sin aceleraciones.
//!
//! Solo firmas. La implementación llegará en otra tarea.

pub mod geometry;

use crate::error::Error;
use crate::image::Image;
use crate::render::Options;
use crate::scene::Scene;
use crate::view::View;

/// Dibuja la escena en modo exacto.
pub fn render(_scene: &Scene, _view: &View, _options: &Options) -> Result<Image, Error> {
    Err(Error::Unsupported("render::exact sin implementar".into()))
}
