//! `/CropBox`: la región de la página que se ve (ISO 32000-1, 7.7.3.3 y 14.11.2).

use crate::document::Document;
use crate::geom::Rect;
use crate::syntax::Obj;

/// Rectángulo sin área con el que se apunta una CropBox mal formada: tapa la
/// heredada y deja la MediaBox.
fn unusable() -> Rect {
    Rect::new(0.0, 0.0, 0.0, 0.0)
}

/// La `/CropBox` que define un nodo. `None` si es nula, y entonces se hereda.
/// Una referencia ilegible cuenta como mal formada: no tumba la página.
pub(super) fn parse_crop_box(doc: &Document, value: &Obj) -> Option<Rect> {
    let obj = doc.deref(value);
    let array = match &obj {
        Ok(Obj::Null) => return None,
        Ok(Obj::Array(array)) if array.len() == 4 => array,
        _ => return Some(unusable()),
    };
    let mut values = [0.0f64; 4];
    for (slot, item) in values.iter_mut().zip(array.iter()) {
        match doc.deref(item).ok().and_then(|v| v.as_f64()) {
            Some(v) if v.is_finite() => *slot = v,
            _ => return Some(unusable()),
        }
    }
    let [x0, y0, x1, y1] = values;
    Some(Rect::new(x0, y0, x1, y1))
}

/// La CropBox recortada con la MediaBox; sin área común, la MediaBox.
pub(super) fn visible_box(media: Rect, crop: Option<Rect>) -> Rect {
    crop.and_then(|crop| crop.intersect(&media))
        .filter(|r| r.width() > 0.0 && r.height() > 0.0)
        .unwrap_or(media)
}
