//! Ventana de píxeles y matriz de la página a los píxeles.

use crate::geom::Matrix;
use crate::pages::{PageInfo, Rotate};

/// Tamaño de la página en puntos una vez aplicados `/CropBox`, `/Rotate` y `/UserUnit`.
pub fn page_size_pt(page: &PageInfo) -> (f64, f64) {
    let w = page.crop_box.width() * page.user_unit;
    let h = page.crop_box.height() * page.user_unit;
    match page.rotate {
        Rotate::Deg0 | Rotate::Deg180 => (w, h),
        Rotate::Deg90 | Rotate::Deg270 => (h, w),
    }
}

fn fit(w: f64, h: f64, side: u32) -> (u32, u32) {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return (1, 1);
    }
    let side_f = side as f64;
    let (wpx, hpx) = if w >= h {
        (side, (side_f * h / w + 0.5) as u32)
    } else {
        ((side_f * w / h + 0.5) as u32, side)
    };
    (wpx.max(1), hpx.max(1))
}

/// Ventana de dibujo: tamaño en píxeles y transformación de la página a píxeles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub width: u32,
    pub height: u32,
    pub page_to_pixel: Matrix,
}

impl View {
    /// Construye la vista con el lado mayor en `side` píxeles.
    ///
    /// El tamaño en píxeles usa la misma fórmula que `encajar` de `comun.h`.
    /// La matriz lleva de coordenadas de usuario del PDF a píxeles con el
    /// origen en la esquina superior izquierda y la `y` hacia abajo.
    pub fn new(page: &PageInfo, side: u32) -> Self {
        let r = page.crop_box;
        let u = page.user_unit;
        let (wpt, hpt) = page_size_pt(page);
        let (width, height) = fit(wpt, hpt, side);
        let max_pt = wpt.max(hpt);
        let k = if max_pt > 0.0 {
            (side as f64 / max_pt) * u
        } else {
            0.0
        };
        let (x0, y0, x1, y1) = (r.x0(), r.y0(), r.x1(), r.y1());
        let page_to_pixel = match page.rotate {
            Rotate::Deg0 => Matrix::new(k, 0.0, 0.0, -k, -k * x0, k * y1),
            Rotate::Deg90 => Matrix::new(0.0, k, k, 0.0, -k * y0, -k * x0),
            Rotate::Deg180 => Matrix::new(-k, 0.0, 0.0, k, k * x1, -k * y0),
            Rotate::Deg270 => Matrix::new(0.0, -k, -k, 0.0, k * y1, k * x1),
        };
        Self {
            width,
            height,
            page_to_pixel,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{View, page_size_pt};
    use crate::geom::{Point, Rect};
    use crate::pages::{PageInfo, Rotate};
    use crate::syntax::Dict;
    use std::sync::Arc;

    fn page(media_box: Rect, rotate: Rotate, user_unit: f64) -> PageInfo {
        PageInfo {
            media_box,
            crop_box: media_box,
            rotate,
            user_unit,
            resources: Arc::new(Dict::new()),
            contents: Vec::new(),
            group: None,
            annots: None,
        }
    }

    fn near(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} != {b}");
    }

    #[test]
    fn fits_like_comun_h() {
        let p = page(Rect::new(0.0, 0.0, 612.0, 792.0), Rotate::Deg0, 1.0);
        let v = View::new(&p, 1000);
        assert_eq!((v.width, v.height), (773, 1000));
        assert_eq!(page_size_pt(&p), (612.0, 792.0));
        let q = page(Rect::new(0.0, 0.0, 792.0, 612.0), Rotate::Deg0, 1.0);
        let v = View::new(&q, 1000);
        assert_eq!((v.width, v.height), (1000, 773));
        let r = page(Rect::new(0.0, 0.0, 1.0, 1000.0), Rotate::Deg0, 1.0);
        let v = View::new(&r, 3);
        assert_eq!((v.width, v.height), (1, 3));
    }

    #[test]
    fn rotation_changes_size_and_matrix() {
        let p0 = page(Rect::new(0.0, 0.0, 100.0, 200.0), Rotate::Deg0, 1.0);
        let p90 = page(Rect::new(0.0, 0.0, 100.0, 200.0), Rotate::Deg90, 1.0);
        let p180 = page(Rect::new(0.0, 0.0, 100.0, 200.0), Rotate::Deg180, 1.0);
        let p270 = page(Rect::new(0.0, 0.0, 100.0, 200.0), Rotate::Deg270, 1.0);
        assert_eq!(page_size_pt(&p90), (200.0, 100.0));
        assert_eq!(page_size_pt(&p180), (100.0, 200.0));
        assert_eq!(page_size_pt(&p270), (200.0, 100.0));
        let v0 = View::new(&p0, 400);
        assert_eq!((v0.width, v0.height), (200, 400));
        assert_eq!(
            v0.page_to_pixel.apply(Point::new(0.0, 200.0)),
            Point::new(0.0, 0.0)
        );
        assert_eq!(
            v0.page_to_pixel.apply(Point::new(100.0, 0.0)),
            Point::new(200.0, 400.0)
        );

        let v90 = View::new(&p90, 400);
        assert_eq!((v90.width, v90.height), (400, 200));
        let corner = |v: &View, x, y| {
            let p = v.page_to_pixel.apply(Point::new(x, y));
            (p.x, p.y)
        };
        assert_eq!(corner(&v90, 0.0, 200.0), (400.0, 0.0));
        assert_eq!(corner(&v90, 0.0, 0.0), (0.0, 0.0));
        let v180 = View::new(&p180, 400);
        assert_eq!(corner(&v180, 0.0, 200.0), (200.0, 400.0));
        assert_eq!(corner(&v180, 100.0, 0.0), (0.0, 0.0));
        let v270 = View::new(&p270, 400);
        assert_eq!(corner(&v270, 0.0, 200.0), (0.0, 200.0));
        assert_eq!(corner(&v270, 100.0, 0.0), (400.0, 0.0));
    }

    #[test]
    fn origin_not_zero_and_user_unit() {
        let p = page(Rect::new(10.0, 20.0, 110.0, 220.0), Rotate::Deg0, 1.0);
        let v = View::new(&p, 400);
        assert_eq!((v.width, v.height), (200, 400));
        assert_eq!(
            v.page_to_pixel.apply(Point::new(10.0, 220.0)),
            Point::new(0.0, 0.0)
        );
        assert_eq!(
            v.page_to_pixel.apply(Point::new(110.0, 20.0)),
            Point::new(200.0, 400.0)
        );

        let p2 = page(Rect::new(10.0, 20.0, 110.0, 220.0), Rotate::Deg0, 2.0);
        assert_eq!(page_size_pt(&p2), (200.0, 400.0));
        let v2 = View::new(&p2, 400);
        assert_eq!((v2.width, v2.height), (200, 400));
        let p3 = page(Rect::new(0.0, 0.0, 100.0, 200.0), Rotate::Deg90, 2.0);
        assert_eq!(page_size_pt(&p3), (400.0, 200.0));
        let v3 = View::new(&p3, 400);
        assert_eq!((v3.width, v3.height), (400, 200));
        let p = v3.page_to_pixel.apply(Point::new(50.0, 100.0));
        near(p.x, 200.0);
        near(p.y, 100.0);
    }

    #[test]
    fn uniform_scale_with_rounding() {
        let p = page(Rect::new(0.0, 0.0, 612.0, 792.0), Rotate::Deg0, 1.0);
        let v = View::new(&p, 1000);
        let k = 1000.0 / 792.0;
        let corner = v.page_to_pixel.apply(Point::new(612.0, 0.0));
        near(corner.x, 612.0 * k);
        near(corner.y, 1000.0);
        assert!(v.page_to_pixel.invert().is_some());
    }
}
