//! Recorte que solo se va estrechando (`W n` seguidos).
//!
//! Vale para cualquier página hecha de rellenos de color liso y recortes. Cada
//! banda lleva el recorte vigente como intervalos por subfila: lo que un
//! recorte nuevo deja fuera ya tiene su color final y se acumula en el píxel,
//! así que el coste sigue a lo que todavía se ve y no a la cadena de recortes.

mod band;
mod polygon;
mod program;
mod shape;
pub(crate) mod stream;

use crate::image::Image;
use crate::pool;
use crate::scene::{Op, Scene};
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

/// Como `recognize`, sobre un tramo de las operaciones de la raíz.
pub(super) fn recognize_ops<'a>(scene: &'a Scene, ops: &[Op], view: &View) -> Option<Shrink<'a>> {
    recognize_in(scene, ops, view, MIN_CLIPS)
}

/// Como `recognize`, con el mínimo de recortes dado.
pub(crate) fn recognize_with<'a>(
    scene: &'a Scene,
    view: &View,
    min_clips: usize,
) -> Option<Shrink<'a>> {
    recognize_in(
        scene,
        &scene.nodes.get(scene.root.index())?.ops,
        view,
        min_clips,
    )
}

fn recognize_in<'a>(
    scene: &'a Scene,
    ops: &[Op],
    view: &View,
    min_clips: usize,
) -> Option<Shrink<'a>> {
    if scene.clips.len() < min_clips {
        return None;
    }
    Some(Shrink {
        scene,
        program: program::build(scene, ops, view, scene.clips.len() >= MIN_CLIPS)?,
        width: view.width as usize,
        height: view.height as usize,
    })
}

impl Shrink<'_> {
    /// Dibuja la página. `None` si la memoria de tramos se pasaría del tope y
    /// hay que seguir por el camino general.
    pub fn render(&self) -> Option<Image> {
        render_program(self.scene, &self.program, self.width, self.height, None)
    }

    /// Lo mismo sobre un dibujo ya hecho. Cada banda lleva su papel: el color
    /// del dibujo si es liso en ella; si no, se dibuja sobre blanco y sobre
    /// negro y se compone con la opacidad que sale de ambos.
    pub(super) fn render_over(&self, under: &Image) -> Option<Image> {
        render_program(
            self.scene,
            &self.program,
            self.width,
            self.height,
            Some(under),
        )
    }
}

/// Color liso de una banda del dibujo de debajo, si lo tiene.
fn uniform_color(rows: &[u8]) -> Option<[u8; 3]> {
    let (first, rest) = rows.as_chunks::<3>().0.split_first()?;
    rest.iter().all(|pixel| pixel == first).then_some(*first)
}

/// Dibuja una banda sobre lo que haya en `under`.
fn draw_band(
    scene: &Scene,
    program: &Program,
    top: usize,
    width: usize,
    out: &mut [u8],
    under: &[u8],
) -> bool {
    if let Some(color) = uniform_color(under) {
        return band::draw(
            scene,
            program,
            top,
            width,
            out,
            color.map(|c| f32::from(c) / 255.0),
        );
    }
    let mut black = vec![0u8; out.len()];
    if !band::draw(scene, program, top, width, out, [1.0; 3])
        || !band::draw(scene, program, top, width, &mut black, [0.0; 3])
    {
        return false;
    }
    for ((white, &own), &below) in out.iter_mut().zip(&black).zip(under) {
        let value =
            f32::from(own) + f32::from(below) * (f32::from(*white) - f32::from(own)) / 255.0;
        *white = value.round().clamp(0.0, 255.0) as u8;
    }
    true
}

fn render_program(
    scene: &Scene,
    program: &Program,
    width: usize,
    height: usize,
    under: Option<&Image>,
) -> Option<Image> {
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
            let drawn = match under {
                None => band::draw(scene, program, top, width, &mut out, [1.0; 3]),
                Some(under) => {
                    let start = top * width * 3;
                    let below = &under.rgb[start..start + out.len()];
                    draw_band(scene, program, top, width, &mut out, below)
                }
            };
            if !drawn {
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
