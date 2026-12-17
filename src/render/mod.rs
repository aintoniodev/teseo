//! Dibujo de una `Scene` sobre una `View`.

pub mod blend;
pub mod exact;
pub mod fast;

use crate::error::Error;
use crate::image::Image;
use crate::scene::Scene;
use crate::view::View;

/// Modo de dibujo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Modo exacto por muestras dentro de cada píxel (ADR 0005).
    Exact { samples: u32, seed: u32 },
    /// Camino general rápido con aceleraciones.
    #[default]
    Fast,
}

impl Mode {
    /// Modo exacto con la semilla por defecto.
    pub fn exact(samples: u32) -> Self {
        Mode::Exact { samples, seed: 0 }
    }
}

/// Opciones del dibujante.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {
    pub mode: Mode,
}

/// Dibuja la escena y devuelve la imagen de la vista.
pub fn render(scene: &Scene, view: &View, options: &Options) -> Result<Image, Error> {
    match options.mode {
        Mode::Exact { .. } => exact::render(scene, view, options),
        Mode::Fast => fast::render(scene, view, options),
    }
}
