//! Recorte que solo se va estrechando (`W n` seguidos).
//!
//! Vale para cualquier página hecha de rellenos de color liso y recortes. Cada
//! banda lleva el recorte vigente como intervalos por subfila: lo que un
//! recorte nuevo deja fuera ya tiene su color final y se acumula en el píxel,
//! así que el coste sigue a lo que todavía se ve y no a la cadena de recortes.

mod band;
mod program;
mod shape;
pub(crate) mod stream;

use crate::image::Image;
use crate::pool;
use crate::scene::Scene;
use crate::view::View;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use program::Program;

/// Alto de banda en píxeles.
const BAND_ROWS: usize = 16;
/// Recortes a partir de los que compensa este camino.
const MIN_CLIPS: usize = 256;

/// Página ya convertida en instrucciones de recorte y relleno.
pub struct Shrink<'a> {
    scene: &'a Scene,
    program: Program,
    width: usize,
    height: usize,
}

/// Reconoce una página de rellenos lisos con muchos recortes.
pub fn recognize<'a>(scene: &'a Scene, view: &View) -> Option<Shrink<'a>> {
    recognize_with(scene, view, MIN_CLIPS)
}

/// Como `recognize`, con el mínimo de recortes dado.
pub(crate) fn recognize_with<'a>(
    scene: &'a Scene,
    view: &View,
    min_clips: usize,
) -> Option<Shrink<'a>> {
    if scene.clips.len() < min_clips {
        return None;
    }
    Some(Shrink {
        scene,
        program: program::build(scene, view)?,
        width: view.width as usize,
        height: view.height as usize,
    })
}

impl Shrink<'_> {
    /// Dibuja la página. `None` si la memoria de tramos se pasaría del tope y
    /// hay que seguir por el camino general.
    pub fn render(&self) -> Option<Image> {
        render_program(self.scene, &self.program, self.width, self.height)
    }
}

fn render_program(scene: &Scene, program: &Program, width: usize, height: usize) -> Option<Image> {
    let mut pixels = vec![255u8; width * height * 3];
    let overflow = AtomicBool::new(false);
    let bands: Vec<Mutex<&mut [u8]>> = pixels
        .chunks_mut(width * BAND_ROWS * 3)
        .map(Mutex::new)
        .collect();
    pool::parallel_chunks(bands.len(), 1, |_, range| {
        for index in range {
            if overflow.load(Ordering::Relaxed) {
                return;
            }
            let mut out = bands[index].lock().expect("banda");
            let top = index * BAND_ROWS;
            if !band::draw(scene, program, top, width, &mut out) {
                overflow.store(true, Ordering::Relaxed);
            }
        }
    });
    drop(bands);
    if overflow.load(Ordering::Relaxed) {
        return None;
    }
    Image::new(width as u32, height as u32, pixels).ok()
}

#[cfg(test)]
mod tests;
