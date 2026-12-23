//! Camino general rápido y aceleraciones.
//!
//! Dos etapas: el reparto expande los pasos y los apunta en bandas
//! horizontales, y cada banda los recorre en orden sobre su región.

mod accum;
mod adaptive;
pub mod coverage;
mod coverage_cache;
pub mod density;
mod dots;
pub mod flatten;
pub mod hatch;
pub mod memo;
pub mod nest;
pub mod shrink;
pub mod stroke;
mod subpixel;

pub(crate) mod stream_image;

mod band;
mod bbox;
mod canvas;
mod clip;
mod draw;
pub(crate) mod font_glyphs;
mod glyphs;
mod image;
mod image_masked;
mod knockout;
mod layers;
mod mandelbrot;
mod mask;
mod mesh;
mod pair;
pub use mesh::{MeshTimings, render_timed as render_mesh_timed};
mod plan;
#[cfg(test)]
mod ramp_tests;
mod rect_stroke;
mod shade;
mod shade_smooth;
#[cfg(test)]
mod shade_tests;
mod stream;
pub(crate) use stream::Measured;
mod tables;
mod tiling;
mod tiny;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod validos_tests;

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

/// Prepara las tablas de la fuente incluida.
pub(crate) fn warm_up() {
    glyphs::warm_up();
}

/// Intenta dibujar una página en flujo sin construir la escena entera.
pub(crate) fn render_streaming(
    doc: &crate::document::Document,
    page: &crate::pages::PageInfo,
    raws: &[&[u8]],
    view: &View,
) -> Result<Option<Image>, Error> {
    // Un grupo de página compone de otro modo: esa sigue por el flujo.
    if page.group.is_none()
        && let Some(image) = dots::render(raws, view)
    {
        return Ok(Some(image));
    }
    stream::render_streaming(doc, page, raws, view)
}

/// Dibuja las páginas que reconoce un camino propio (densidad, tramas).
fn render_recognized(scene: &Scene, view: &View) -> Option<(Image, PhaseTimes)> {
    let start = Instant::now();
    if let Some(density) = density::recognize(scene, view) {
        let prepare = start.elapsed();
        let start = Instant::now();
        let image = density.render();
        return Some((
            image,
            PhaseTimes {
                prepare,
                draw: start.elapsed(),
            },
        ));
    }
    let start = Instant::now();
    if let Some(shrink) = shrink::recognize(scene, view) {
        let prepare = start.elapsed();
        let start = Instant::now();
        if let Some(image) = shrink.render() {
            return Some((
                image,
                PhaseTimes {
                    prepare,
                    draw: start.elapsed(),
                },
            ));
        }
    }
    if let Some(hatch) = hatch::recognize(scene, view) {
        let start = Instant::now();
        let image = hatch.render();
        return Some((
            image,
            PhaseTimes {
                prepare: Duration::ZERO,
                draw: start.elapsed(),
            },
        ));
    }
    None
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
    if knockout::needed(scene) {
        return knockout::render_timed(scene, view);
    }
    if let Some(found) = render_recognized(scene, view) {
        return Ok(found);
    }
    let start = Instant::now();
    if let Some(result) = mandelbrot::try_render(scene, view) {
        let image = result?;
        return Ok((
            image,
            PhaseTimes {
                prepare: Duration::ZERO,
                draw: start.elapsed(),
            },
        ));
    }
    let start = Instant::now();
    if let Some(simple) = subpixel::try_prepare(scene, view)? {
        let prepare = start.elapsed();
        let start = Instant::now();
        let image = subpixel::render_simple(scene, &simple, view)?;
        return Ok((
            image,
            PhaseTimes {
                prepare,
                draw: start.elapsed(),
            },
        ));
    }
    let start = Instant::now();
    let mut plan = plan::prepare(scene, view, plan::BAND_HEIGHT)?;
    let prepare = start.elapsed();
    let start = Instant::now();
    let image = if subpixel::eligible(scene, &plan) {
        subpixel::render(scene, &plan, view)?
    } else {
        tune_small_page(scene, &mut plan);
        band::render_bands(scene, &plan, view, None)?
    };
    Ok((
        image,
        PhaseTimes {
            prepare,
            draw: start.elapsed(),
        },
    ))
}

/// Filas por banda de una página pequeña. Con 128 salían 8 bandas desiguales
/// para 10 hilos; con 32 (31 bandas a 992 px) el reparto se equilibra y en un
/// solo hilo cuesta un 4 % más de instrucciones. Vale también en serie: el
/// dibujo no puede depender de quién lo haga.
const SMALL_PAGE_BAND_HEIGHT: usize = 32;

/// Marca las páginas pequeñas, las que eligen entre uno o varios hilos, y les
/// pone su alto de banda.
fn tune_small_page(scene: &Scene, plan: &mut plan::Plan) {
    if band::is_small_page(scene, plan) {
        plan.small = true;
        plan::relayout(plan, SMALL_PAGE_BAND_HEIGHT);
    }
}

/// Dibuja la escena una sola vez sobre `base`, la página ya pintada. `None`
/// si eso no da lo mismo que dibujarlo todo junto (mezclas distintas de la
/// normal, que dependen de si debajo hay algo; grupos knockout) o si falla.
pub(crate) fn render_over(scene: &Scene, view: &View, base: &Image) -> Option<Image> {
    let plain = |s: &crate::scene::State| s.blend == crate::scene::Blend::Normal;
    if !scene.states.iter().all(plain) || knockout::needed(scene) {
        return None;
    }
    scene.validate().ok()?;
    let materialized = stream_image::materialize(scene, view).ok()?;
    let scene = materialized.as_ref().unwrap_or(scene);
    let under = backdrop(&base.rgb);
    let plan = plan::prepare(scene, view, plan::BAND_HEIGHT).ok()?;
    let image = band::render_bands(scene, &plan, view, Some(&under)).ok()?;
    // Con una imagen cortada dibuja la escena entera, que lo avisa.
    stream_image::whole(scene).then_some(image)
}

/// Píxeles que convierte cada tarea de `backdrop`.
const BACKDROP_TASK: usize = 1 << 15;

/// El fondo RGB en `f32` con alfa 1, como lo leen las bandas. Se reparte: es
/// la página entera y va después de todo lo demás, sin nada que la solape.
fn backdrop(rgb: &[u8]) -> Vec<f32> {
    let mut under = vec![0.0f32; rgb.len() / 3 * 4];
    let parts: Vec<_> = under
        .chunks_mut(BACKDROP_TASK * 4)
        .zip(rgb.chunks(BACKDROP_TASK * 3))
        .map(std::sync::Mutex::new)
        .collect();
    crate::pool::parallel_chunks(parts.len(), 1, |_, range| {
        for index in range {
            let mut part = parts[index]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (out, bytes) = &mut *part;
            for (to, from) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(bytes.as_chunks::<3>().0)
            {
                let [r, g, b] = from.map(|c| f32::from(c) / 255.0);
                *to = [r, g, b, 1.0];
            }
        }
    });
    drop(parts);
    under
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
    if knockout::needed(scene) {
        return knockout::render(scene, view);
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
    if let Some(density) = density::recognize(scene, view) {
        return Ok(density.render());
    }
    if let Some(image) = shrink::recognize(scene, view).and_then(|s| s.render()) {
        return Ok(image);
    }
    if let Some(image) = hatch::recognize_and_render(scene, view) {
        return Ok(image);
    }
    if let Some(result) = mandelbrot::try_render(scene, view) {
        return result;
    }
    let nested = nest::Model::build_at(scene, &view.page_to_pixel);
    if !nested.is_empty() {
        let plan = plan::prepare_with(scene, view, plan::BAND_HEIGHT, nested)?;
        return band::render_bands(scene, &plan, view, None);
    }
    if let Some(memo) = memo::recognize(scene, view) {
        return memo.render();
    }
    if let Some(image) = mesh::try_render(scene, view)? {
        return Ok(image);
    }
    if let Some(image) = layers::render(scene, view)? {
        return Ok(image);
    }
    if let Some(simple) = subpixel::try_prepare(scene, view)? {
        return subpixel::render_simple(scene, &simple, view);
    }
    let mut plan = plan::prepare(scene, view, plan::BAND_HEIGHT)?;
    if subpixel::eligible(scene, &plan) {
        return subpixel::render(scene, &plan, view);
    }
    tune_small_page(scene, &mut plan);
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

/// Dibuja en flujo una página de recortes y rellenos lisos sin materializar la
/// escena completa.
pub(crate) fn render_shrink_streaming(
    doc: &crate::document::Document,
    page: &crate::pages::PageInfo,
    raws: &[&[u8]],
    view: &View,
) -> Option<Image> {
    shrink::stream::render_streaming(doc, page, raws, view)
}

/// Mide la suma de una racha de píxeles RGB, para el banco de rendimiento.
#[doc(hidden)]
pub fn bench_row_sum(bytes: &[u8]) -> [u64; 3] {
    stream_image::sum_row_bench(bytes)
}

#[cfg(test)]
mod backdrop_tests {
    use super::{BACKDROP_TASK, backdrop};

    #[test]
    fn every_pixel_of_every_task_gets_its_color_and_an_opaque_alpha() {
        let pixels = BACKDROP_TASK * 2 + 7;
        let rgb: Vec<u8> = (0..pixels * 3).map(|i| (i % 251) as u8).collect();
        let under = backdrop(&rgb);
        assert_eq!(under.len(), pixels * 4);
        for (to, from) in under.as_chunks::<4>().0.iter().zip(rgb.as_chunks::<3>().0) {
            let [r, g, b] = from.map(|c| f32::from(c) / 255.0);
            assert_eq!(*to, [r, g, b, 1.0]);
        }
    }
}
