use super::{Group, PendingImage, file, image, pdf, pixels, scene_at, waiting};
use crate::content::build_scene_for;
use crate::content::image_budget::Shrink;
use crate::document::Document;
use crate::pages::PageTree;
use crate::syntax::ObjRef;
use crate::view::View;
use std::sync::atomic::Ordering;

/// Un tablero de cuadros de `period` píxeles de lado.
fn checkerboard(side: usize, period: usize) -> Vec<u8> {
    let mut data = vec![0u8; side.div_ceil(8) * side];
    for y in 0..side {
        for x in 0..side {
            if (x / period + y / period) % 2 == 1 {
                data[y * side.div_ceil(8) + x / 8] |= 0x80 >> (x % 8);
            }
        }
    }
    image(side, side, "/ImageMask true", &data)
}

/// La página de 100 puntos a 1000 px, en gris, una fila tras otra.
fn render(doc: &Document) -> Vec<u8> {
    let page = PageTree::open(doc).unwrap().page(doc, 1).unwrap();
    let view = View::new(&page, 1000);
    let scene = build_scene_for(doc, &page, &view).unwrap();
    pixels(&scene, &view).iter().step_by(3).copied().collect()
}

/// Cuánto se aparta del gris medio el píxel que más, en el cuadrado de `side`
/// píxeles con esquina inferior izquierda en `(x, y)` puntos, sin sus bordes.
fn off_gray(gray: &[u8], (x, y): (f64, f64), side: usize) -> u8 {
    let (left, top) = ((x * 10.0) as usize, 1000 - (y * 10.0) as usize - side);
    let inside = 3..side - 3;
    inside
        .clone()
        .flat_map(|row| inside.clone().map(move |col| (row, col)))
        .map(|(row, col)| gray[(top + row) * 1000 + left + col].abs_diff(128))
        .max()
        .unwrap()
}

#[test]
fn a_distant_checkerboard_is_gray() {
    for period in 1..=4 {
        let board = [checkerboard(4096, period)];
        // Alineada, desplazada y girada 30 grados.
        let places = [
            "6.4 0 0 6.4 10 10",
            "6.4 0 0 6.4 10.037 10.061",
            "5.5426 3.2 -3.2 5.5426 14 8",
        ];
        for (place, inner) in places
            .iter()
            .zip([(10.0, 10.0), (10.0, 10.0), (13.4, 10.6)])
        {
            let doc = pdf(&format!("q {place} cm /I0 Do Q"), 1, &board);
            let side = if inner.0 == 13.4 { 36 } else { 64 };
            let off = off_gray(&render(&doc), inner, side);
            assert!(off <= 20, "periodo {period}, {place}: {off}");
        }
    }
}

#[test]
fn a_small_use_of_a_large_stencil_is_gray() {
    let content = "q 1.6 0 0 1.6 10 10 cm /I0 Do Q q 60 0 0 60 30 30 cm /I0 Do Q";
    let doc = pdf(content, 1, &[checkerboard(1024, 1)]);
    let off = off_gray(&render(&doc), (10.0, 10.0), 16);
    assert!(off <= 8, "{off}");
}

#[test]
fn a_distant_stencil_is_read_small() {
    let doc = pdf(
        "q 1.6 0 0 1.6 10 10 cm /I0 Do Q",
        1,
        &[checkerboard(1024, 1)],
    );
    let scene = scene_at(&doc, 1000);
    let (_, alpha) = scene.images[0].decoded().unwrap();
    assert_eq!(alpha.unwrap().width, 32);
}

/// Cada máscara que comparten varias se pesa una sola vez, y no una por imagen.
#[test]
fn shared_masks_are_weighed_once_each() {
    const MASKS: usize = 8;
    const USES: usize = 3;
    let gray = |width, mask: String| {
        let rest = format!("/BitsPerComponent 8 /ColorSpace /DeviceGray {mask}");
        image(width, width, &rest, &vec![90; width * width])
    };
    // Las imágenes en los objetos 5…, sus máscaras detrás.
    let first_mask = 5 + MASKS * USES;
    let mut extras: Vec<_> = (0..MASKS * USES)
        .map(|i| gray(16, format!("/SMask {} 0 R", first_mask + i / USES)))
        .collect();
    extras.extend((0..MASKS).map(|_| gray(64, String::new())));
    let doc = Document::from_bytes(file("", b"", "<< >>", &extras)).unwrap();
    let groups: Vec<(Group, Option<Shrink>)> = (0..MASKS * USES)
        .map(|i| {
            let pending: std::sync::Arc<PendingImage> = waiting(&doc, 5 + i as u32);
            let mask = ObjRef {
                num: (first_mask + i / USES) as u32,
                r#gen: 0,
            };
            let group = Group {
                pending,
                ids: vec![i],
                drawn: (4.0, 4.0),
                mask: Some((mask, true)),
                shared: Some((4.0, 4.0)),
            };
            (group, Some(Shrink::new((4.0, 4.0), 1.0)))
        })
        .collect();
    let images = super::super::reading::read(&doc, &groups, true);
    assert_eq!(images.len(), MASKS * USES);
    assert!(images.iter().flatten().all(Result::is_ok));
    assert_eq!(doc.image_masks.1.load(Ordering::Relaxed), MASKS);
}
