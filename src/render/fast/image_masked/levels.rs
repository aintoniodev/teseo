//! La máscara promediada a la mitad, a la cuarta parte…, para el píxel que
//! cubre demasiadas celdas. Se calcula la primera vez que hace falta.

use crate::content::image_budget::AreaReducer;
use crate::scene::ImageAlpha;

/// Celdas que un píxel cruza como mucho en el nivel elegido, bordes incluidos.
const MOST_CELLS: usize = 256;

/// El nivel más fino de `mask` en el que un píxel que mide `(du, dv)` del
/// cuadrado unidad cruza pocas celdas.
pub(super) fn level(mask: &ImageAlpha, (du, dv): (f64, f64)) -> &ImageAlpha {
    let cells = |level: &ImageAlpha| {
        let along = |length: f64, count: u32| (length.min(1.0) * f64::from(count)) as usize + 2;
        // Más la celda del color, que es una.
        (along(du, level.width) + 1) * (along(dv, level.height) + 1)
    };
    let levels = mask.levels.get_or_init(|| chain(mask));
    std::iter::once(mask)
        .chain(levels)
        .find(|level| cells(level) <= MOST_CELLS)
        .or(levels.last())
        .unwrap_or(mask)
}

fn chain(mask: &ImageAlpha) -> Vec<ImageAlpha> {
    let mut levels: Vec<ImageAlpha> = Vec::new();
    loop {
        let last = levels.last().unwrap_or(mask);
        let size = (last.width, last.height);
        let half = (size.0.div_ceil(2), size.1.div_ceil(2));
        if half == size {
            return levels;
        }
        let mut reducer = AreaReducer::new(size, half, 1);
        for row in last.data.chunks_exact((size.0 as usize).max(1)) {
            reducer.push(row);
        }
        levels.push(ImageAlpha {
            width: half.0,
            height: half.1,
            data: reducer.finish(),
            levels: Default::default(),
            ..*mask
        });
    }
}
