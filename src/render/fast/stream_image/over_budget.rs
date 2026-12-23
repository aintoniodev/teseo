//! Páginas con varias imágenes Flate que juntas no caben: se leen en serie,
//! porque el inflado repartido guarda cientos de MB en vuelo, y se promedian
//! por áreas mientras se descomprimen, sin bajar del doble de lo dibujado.

use super::expected_bytes;
use crate::content::deferred::drawn_sizes;
use crate::content::image_budget::{self, AreaReducer, Shrink};
use crate::error::Error;
use crate::filters::{self, Filter};
use crate::scene::{ImageData, ImageSource, Scene};
use crate::view::View;
use std::sync::Arc;

/// A qué se dibuja cada imagen y cuánto reducir.
pub(super) struct Plan {
    drawn: Vec<(f64, f64)>,
    factor: f64,
}

impl Plan {
    pub(super) fn shrink(&self, index: usize) -> Shrink {
        let drawn = self.drawn.get(index).copied().unwrap_or_default();
        Shrink::new(drawn, self.factor)
    }
}

/// Una imagen Flate sin predictor. Las que lo llevan son las que no caben
/// enteras, y se deshacen repartidas al dibujar.
pub(super) fn plain(image: &ImageSource) -> bool {
    matches!(
        image.data,
        ImageData::Flate {
            predictor: None,
            ..
        }
    )
}

/// El plan si hay más de una imagen Flate y decodificadas pasan de `limit`
/// bytes.
pub(super) fn crowded(scene: &Scene, view: &View, limit: u64) -> Result<Option<Plan>, Error> {
    let lazy = |index: usize| plain(&scene.images[index]);
    let mut total = 0u64;
    let mut count = 0usize;
    for image in &scene.images {
        if plain(image) {
            total = total.saturating_add(expected_bytes(image.width, image.height)?);
            count += 1;
        }
    }
    if count < 2 || total <= limit {
        return Ok(None);
    }
    let drawn = drawn_sizes(scene, view, &lazy);
    let mut plan = Plan { drawn, factor: 1.0 };
    let mut least = 0usize;
    for (index, image) in scene.images.iter().enumerate() {
        if lazy(index) {
            let (w, h) = plan.shrink(index).least((image.width, image.height));
            let bytes = (w as usize).saturating_mul(h as usize).saturating_mul(3);
            least = least.saturating_add(bytes);
        }
    }
    plan.factor = image_budget::factor(least);
    Ok(Some(plan))
}

/// La imagen Flate `image` decodificada, entera o reducida según `shrink`.
pub(super) fn load(image: &ImageSource, shrink: Shrink) -> Result<ImageSource, Error> {
    let ImageData::Flate {
        source,
        range,
        predictor: None,
        ..
    } = &image.data
    else {
        return Ok(image.clone());
    };
    let size = (image.width, image.height);
    let target = shrink.target(size);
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
    let rgb = reducer.map_or_else(|| Arc::from(whole), AreaReducer::finish);
    Ok(ImageSource {
        width,
        height,
        interpolate: image.interpolate,
        data: ImageData::Rgb(rgb),
    })
}
