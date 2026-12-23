//! Reducción de emergencia directa a los píxeles de la página.
//!
//! Una imagen demasiado grande para decodificarla entera, alineada con los
//! ejes, se promedia una sola vez: el resultado es una imagen que casa píxel a
//! píxel con su recuadro en la página, con la cobertura de los bordes como
//! máscara. El camino general la compone en su sitio, con el orden de pintado,
//! el recorte y la mezcla de la operación.

use super::{AxisMap, FALLBACK_PIXELS, Front, expected_bytes, run_reduction};
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::scene::{ImageAlpha, ImageData, ImageSource, Op, Scene};
use crate::view::View;
use std::sync::Arc;

/// Sustituye la imagen `index` de `target` si su único uso está en la raíz,
/// alineado con los ejes, y su recuadro cabe en el presupuesto. Devuelve
/// `false`, sin tocar nada, en cualquier otro caso.
pub(super) fn place(target: &mut Scene, index: usize, view: &View) -> Result<bool, Error> {
    let Some((op_index, to_node)) = single_root_use(target, index) else {
        return Ok(false);
    };
    let op_to_device = target.matrices[to_node].then(view.page_to_pixel);
    let Some(area) = device_area(&op_to_device, view) else {
        return Ok(false);
    };
    let (Some(map), Some(to_page)) = (
        AxisMap::new(&op_to_device, area.x0, area.y0),
        view.page_to_pixel.invert(),
    ) else {
        return Ok(false);
    };
    let replacement = reduce(&target.images[index], &map, &area)?;
    let Some(replacement) = replacement else {
        return Ok(false);
    };
    target.images[index] = replacement;
    let unit_to_device = Matrix::new(
        area.width as f64,
        0.0,
        0.0,
        -(area.height as f64),
        area.x0 as f64,
        (area.y0 + area.height) as f64,
    );
    let matrix = target.add_matrix(unit_to_device.then(to_page));
    let root = target.root.index();
    if let Op::Image { to_node, .. } = &mut target.nodes[root].ops[op_index] {
        *to_node = matrix;
    }
    Ok(true)
}

/// La operación de la raíz que dibuja la imagen y su matriz, si es la única
/// de toda la escena: en un formulario la matriz hasta la página no se sabe
/// aquí.
fn single_root_use(scene: &Scene, index: usize) -> Option<(usize, usize)> {
    let mut found = None;
    for (node_index, node) in scene.nodes.iter().enumerate() {
        for (op_index, op) in node.ops.iter().enumerate() {
            let Op::Image { image, to_node, .. } = op else {
                continue;
            };
            if image.index() != index {
                continue;
            }
            if found.is_some() || node_index != scene.root.index() {
                return None;
            }
            found = Some((op_index, to_node.index()));
        }
    }
    found
}

/// Píxeles enteros de la página que toca la imagen.
struct Area {
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
}

fn device_area(op_to_device: &Matrix, view: &View) -> Option<Area> {
    let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
        .map(|(x, y)| op_to_device.apply(Point::new(x, y)));
    let span = |values: [f64; 4], limit: u32| {
        let low = values.into_iter().fold(f64::INFINITY, f64::min);
        let high = values.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let start = low.floor().clamp(0.0, f64::from(limit)) as usize;
        let end = high.ceil().clamp(0.0, f64::from(limit)) as usize;
        (start, end.saturating_sub(start))
    };
    let (x0, width) = span(corners.map(|p| p.x), view.width);
    let (y0, height) = span(corners.map(|p| p.y), view.height);
    let pixels = (width as u64).saturating_mul(height as u64);
    (pixels > 0 && pixels <= FALLBACK_PIXELS).then_some(Area {
        x0,
        y0,
        width,
        height,
    })
}

/// La imagen reducida a `area`; `None` si no es un flujo Flate.
fn reduce(image: &ImageSource, map: &AxisMap, area: &Area) -> Result<Option<ImageSource>, Error> {
    let ImageData::Flate {
        source,
        range,
        predictor,
        cut,
    } = &image.data
    else {
        return Ok(None);
    };
    let reducer = run_reduction(
        image.width as usize,
        image.height as usize,
        area.width,
        area.height,
        map.transposed,
        map.ax,
        map.cx,
        map.ay,
        map.cy,
        map.pixel_area,
        source,
        range.clone(),
        *predictor,
        expected_bytes(image.width, image.height)?,
        cut,
    )?;
    let (rgb, alpha) = reducer.finish(Front::Placed).into_placed()?;
    let data = if alpha.iter().all(|&a| a == 255) {
        ImageData::Rgb(Arc::from(rgb))
    } else {
        ImageData::Masked {
            rgb: Arc::from(rgb),
            alpha: ImageAlpha {
                width: area.width as u32,
                height: area.height as u32,
                interpolate: false,
                replaces_soft_mask: false,
                data: Arc::from(alpha),
                levels: Default::default(),
            },
        }
    };
    Ok(Some(ImageSource {
        width: area.width as u32,
        height: area.height as u32,
        interpolate: false,
        data,
    }))
}

#[cfg(test)]
#[path = "placed_tests.rs"]
mod tests;
