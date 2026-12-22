//! Páginas con grupos knockout (`/K true`).
//!
//! Los dibujantes rápidos funden cobertura y opacidad en un solo alfa, y un
//! grupo knockout las necesita por separado (ISO 32000-1, 11.4.6). Toda la
//! página va entonces por el evaluador exacto con pocas muestras: es el camino
//! general más sencillo que es correcto, no el más veloz.

use super::PhaseTimes;
use crate::error::Error;
use crate::image::Image;
use crate::render::{Mode, Options, exact};
use crate::scene::Scene;
use crate::view::View;
use std::time::{Duration, Instant};

/// Muestras por píxel: con 16 los bordes a medias quedaban fuera de tolerancia.
const SAMPLES: u32 = 64;

/// Si algún grupo de la escena es knockout.
pub(super) fn needed(scene: &Scene) -> bool {
    scene
        .nodes
        .iter()
        .any(|node| node.group.is_some_and(|group| group.knockout))
}

pub(super) fn render(scene: &Scene, view: &View) -> Result<Image, Error> {
    let options = Options {
        mode: Mode::exact(SAMPLES),
    };
    exact::render(scene, view, &options)
}

pub(super) fn render_timed(scene: &Scene, view: &View) -> Result<(Image, PhaseTimes), Error> {
    let start = Instant::now();
    let image = render(scene, view)?;
    let times = PhaseTimes {
        prepare: Duration::ZERO,
        draw: start.elapsed(),
    };
    Ok((image, times))
}
