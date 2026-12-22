//! Páginas con varias imágenes Flate que juntas no caben: se leen en serie,
//! porque el inflado repartido guarda cientos de MB en vuelo, y las que pasan
//! del presupuesto se promedian por áreas mientras se descomprimen.

use super::expected_bytes;
use crate::content::image_budget::{self, AreaReducer};
use crate::error::Error;
use crate::filters::{self, Filter};
use crate::scene::{ImageData, ImageSource, Scene};
use std::sync::Arc;

/// Si hay más de una imagen Flate y decodificadas pasan de `limit` bytes.
pub(super) fn crowded(scene: &Scene, limit: u64) -> Result<bool, Error> {
    let mut total = 0u64;
    let mut count = 0usize;
    for image in &scene.images {
        if matches!(image.data, ImageData::Flate { .. }) {
            total = total.saturating_add(expected_bytes(image.width, image.height)?);
            count += 1;
        }
    }
    Ok(count > 1 && total > limit)
}

/// La imagen Flate `image` decodificada, entera o reducida según los `held`
/// bytes que ya llevan las anteriores.
pub(super) fn load(image: &ImageSource, held: u64) -> Result<ImageSource, Error> {
    let ImageData::Flate { source, range } = &image.data else {
        return Ok(image.clone());
    };
    let size = (image.width, image.height);
    // Un presupuesto entero queda para el inflado y las capas de quien dibuja.
    let held = usize::try_from(held)
        .unwrap_or(usize::MAX)
        .saturating_add(image_budget::BUDGET);
    let target = image_budget::target(held, size, 3);
    let raw = source
        .get(range.clone())
        .ok_or_else(|| Error::Invalid("rango de imagen no válido".into()))?;
    let flate = [Filter {
        name: b"FlateDecode".to_vec(),
        ..Filter::default()
    }];
    let shape = (image.width as usize * 3, image.height as usize);
    let mut reducer = target.map(|target| AreaReducer::new(size, target, 3));
    let mut whole = Vec::new();
    filters::for_each_row(&flate, raw, shape, &mut |row| {
        match &mut reducer {
            Some(reducer) => reducer.push(row),
            None => {
                if whole.is_empty() {
                    whole.reserve_exact(shape.0 * shape.1);
                }
                whole.extend_from_slice(row);
            }
        }
        Ok(())
    })?;
    let (width, height) = target.unwrap_or(size);
    let rgb = reducer.map_or(whole, AreaReducer::finish);
    Ok(ImageSource {
        width,
        height,
        interpolate: image.interpolate,
        data: ImageData::Rgb(Arc::from(rgb)),
    })
}
