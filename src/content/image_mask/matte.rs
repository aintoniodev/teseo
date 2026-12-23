//! `/Matte` de una `/SMask` (ISO 32000-1, 11.6.5.3): los colores de la imagen
//! vienen ya mezclados con un color de fondo y hay que deshacer la mezcla.

use crate::color::Space;
use crate::content::image_budget::{AreaReducer, Shrink};
use crate::content::image_mask::Weights;
use crate::content::resources::{get_optional, image_size, parse_number_array};
use crate::document::Document;
use crate::error::Error;
use crate::scene::{ImageAlpha, ImageData, ImageSource};
use crate::syntax::Dict;
use std::sync::Arc;

/// Deshace la mezcla de `rgb`, de `size` píxeles. La cuenta se hace en RGB:
/// es la de la norma en gris y RGB, y aproximada en los demás espacios.
pub(crate) fn undo(
    doc: &Document,
    dict: &Dict,
    (width, height): (u32, u32),
    rgb: &mut Arc<[u8]>,
    alpha: &ImageAlpha,
) -> Result<(), Error> {
    // La norma exige las mismas medidas que la imagen.
    if (alpha.width, alpha.height) != (width, height) {
        return Ok(());
    }
    let Some(matte) = matte_color(doc, dict)? else {
        return Ok(());
    };
    // Sin copia si nadie más tiene los píxeles: pueden ser gigas.
    let (pixels, _) = Arc::make_mut(rgb).as_chunks_mut::<3>();
    for (pixel, &a) in pixels.iter_mut().zip(alpha.data.iter()) {
        unblend(pixel, matte, a);
    }
    Ok(())
}

/// Si hay que deshacer un `/Matte`: la `/SMask` lo trae y mide lo que la
/// imagen, de `size` píxeles, como exige la norma.
pub(crate) fn applies(doc: &Document, dict: &Dict, size: (u32, u32)) -> Result<bool, Error> {
    let Some(soft) = get_optional(doc, dict, b"SMask")? else {
        return Ok(false);
    };
    let Some(stream) = soft.as_stream() else {
        return Ok(false);
    };
    Ok(get_optional(doc, &stream.dict, b"Matte")?.is_some()
        && image_size(doc, &stream.dict).is_ok_and(|mask| mask == size))
}

/// Deshace la mezcla de una imagen ya leída entera (las JPX) y la reduce.
pub(crate) fn finish(
    doc: &Document,
    dict: &Dict,
    mut image: ImageSource,
    wanted: Option<Shrink>,
) -> Result<ImageSource, Error> {
    let size = (image.width, image.height);
    if let ImageData::Masked { rgb, alpha } = &mut image.data {
        undo(doc, dict, size, rgb, alpha)?;
    }
    Ok(shrunk(image, wanted))
}

/// La imagen, ya sin la mezcla, reducida con su alfa a lo que pide `wanted`.
pub(crate) fn shrunk(image: ImageSource, wanted: Option<Shrink>) -> ImageSource {
    let size = (image.width, image.height);
    let Some(target) = wanted.and_then(|shrink| shrink.target(size)) else {
        return image;
    };
    let ImageData::Masked { rgb, alpha } = &image.data else {
        return image;
    };
    if (alpha.width, alpha.height) != size {
        return image;
    }
    // Lo escondido guarda el color del fondo: sin peso, para que no tiña.
    let weights = Weights::of(size, &alpha.data).ok();
    let shrink = |plane: &[u8], channels: usize, weights: Option<Weights>| {
        let mut reducer = AreaReducer::new(size, target, channels).weighted(weights);
        for row in plane.chunks_exact(size.0 as usize * channels) {
            reducer.push(row);
        }
        reducer.finish()
    };
    let data = ImageData::Masked {
        rgb: shrink(rgb, 3, weights),
        alpha: ImageAlpha {
            width: target.0,
            height: target.1,
            data: shrink(&alpha.data, 1, None),
            // Los de la grande no valen.
            levels: Default::default(),
            ..alpha.clone()
        },
    };
    ImageSource {
        width: target.0,
        height: target.1,
        data,
        ..image
    }
}

/// `c = m + (c' - m) / α`. Donde no hay alfa el color no se ve.
fn unblend(pixel: &mut [u8], matte: [f32; 3], alpha: u8) {
    if alpha == 0 {
        return;
    }
    let alpha = f32::from(alpha) / 255.0;
    for (channel, m) in pixel.iter_mut().zip(matte) {
        let matte = m * 255.0;
        let value = matte + (f32::from(*channel) - matte) / alpha;
        *channel = value.round().clamp(0.0, 255.0) as u8;
    }
}

/// El color de fondo, en RGB. `None` si no lo hay o no encaja con la imagen.
fn matte_color(doc: &Document, dict: &Dict) -> Result<Option<[f32; 3]>, Error> {
    let Some(soft) = get_optional(doc, dict, b"SMask")? else {
        return Ok(None);
    };
    let Some(stream) = soft.as_stream() else {
        return Ok(None);
    };
    let Some(matte) = get_optional(doc, &stream.dict, b"Matte")? else {
        return Ok(None);
    };
    let values = parse_number_array(doc, &matte, "Matte")?;
    // Solo una JPX puede no traer `/ColorSpace`: el espacio sale del número de
    // componentes, como al leerla.
    let Some(space) = get_optional(doc, dict, b"ColorSpace")? else {
        let space = match values.len() {
            1 => Space::Gray,
            3 => Space::Rgb,
            4 => Space::Cmyk,
            _ => return Ok(None),
        };
        return space.to_rgb(&values);
    };
    let space = match Space::parse(doc, &space)? {
        Space::Indexed(indexed) => indexed.base,
        space => space,
    };
    if values.len() != space.components() {
        return Ok(None);
    }
    space.to_rgb(&values)
}

#[cfg(test)]
mod tests {
    use super::{shrunk, unblend};
    use crate::content::image_budget::Shrink;
    use crate::scene::{ImageAlpha, ImageData, ImageSource};
    use std::sync::Arc;

    #[test]
    fn lo_escondido_no_tiñe_al_reducir() {
        // La mitad izquierda no se ve y guarda el blanco del fondo.
        let rgb: Vec<u8> = (0..64).flat_map(|x| [255, edge(x), edge(x)]).collect();
        let alpha: Vec<u8> = (0..64).map(|x| if x < 33 { 0 } else { 255 }).collect();
        let image = ImageSource {
            width: 64,
            height: 1,
            interpolate: false,
            data: ImageData::Masked {
                rgb: Arc::from(rgb),
                alpha: ImageAlpha {
                    width: 64,
                    height: 1,
                    interpolate: false,
                    replaces_soft_mask: true,
                    levels: Default::default(),
                    data: Arc::from(alpha),
                },
            },
        };
        let small = shrunk(image, Some(Shrink::new((2.0, 1.0), 1.0)));
        let ImageData::Masked { rgb, alpha } = small.data else {
            panic!("sin máscara");
        };
        assert!(small.width < 64);
        for (pixel, &a) in rgb.chunks(3).zip(alpha.data.iter()) {
            assert!(a == 0 || pixel == [255, 0, 0], "{pixel:?} {a}");
        }
    }

    fn edge(x: usize) -> u8 {
        if x < 33 { 255 } else { 0 }
    }

    #[test]
    fn deshace_la_mezcla_con_el_fondo() {
        // Rojo 200 al 50 % sobre fondo blanco quedó guardado como 227.
        let mut pixel = [227, 127, 127];
        unblend(&mut pixel, [1.0; 3], 128);
        assert_eq!(pixel, [199, 0, 0]);
    }

    #[test]
    fn sin_alfa_no_divide() {
        let mut pixel = [10, 20, 30];
        unblend(&mut pixel, [0.0; 3], 0);
        assert_eq!(pixel, [10, 20, 30]);
    }
}
