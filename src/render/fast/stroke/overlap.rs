//! ¿Se solapan las cajas de varios subtrazados? El tono de los guiones finos
//! supone que cada trozo de tinta lo pinta un solo guion: con subtrazados
//! encima unos de otros (desfasados, cubren casi todo) daría de menos.

/// Caja `[x0, y0, x1, y1]`.
pub(super) type Bounds = [f64; 4];

/// Comparaciones por caja antes de dar el solape por posible.
const COMPARISONS_PER_BOX: usize = 64;

/// Barrido por el eje en el que las cajas empiezan más repartidas. Si cuesta
/// demasiado, responde que sí.
pub(super) fn any_overlap(boxes: &mut [Bounds]) -> bool {
    let spread = |axis: usize| {
        let starts = boxes.iter().map(|b| b[axis]);
        let low = starts.clone().fold(f64::INFINITY, f64::min);
        starts.fold(f64::NEG_INFINITY, f64::max) - low
    };
    let axis = usize::from(spread(1) > spread(0));
    let other = 1 - axis;
    boxes.sort_by(|a, b| a[axis].total_cmp(&b[axis]));
    let mut left = boxes.len().saturating_mul(COMPARISONS_PER_BOX);
    for (i, a) in boxes.iter().enumerate() {
        for b in boxes[i + 1..].iter().take_while(|b| b[axis] < a[axis + 2]) {
            if left == 0 || (b[other] < a[other + 2] && a[other] < b[other + 2]) {
                return true;
            }
            left -= 1;
        }
    }
    false
}
