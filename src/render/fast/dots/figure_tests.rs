//! Figuras sueltas: rellenos, extremos de los segmentos y colores mezclados.

use super::tests::{draw_chunked, pixel, view, zlib_stored};
use super::*;

/// Más contenido que el principio que se mira, sin pintar nada a la vista.
fn padding() -> String {
    "100 100 1 1 re f\n".repeat(PREFIX / 16)
}

fn draw(body: &str) -> Option<Vec<u8>> {
    let raw = zlib_stored(format!("{}{body}", padding()).as_bytes());
    render(&[&raw], &view()).map(|image| image.rgb)
}

#[test]
fn rectangles_and_polygons_take_the_fill_colour_in_painting_order() {
    let rgb = draw(
        "1 0 0 RG 0 0 1 rg 2 2 8 8 re f\n\
         /DeviceRGB cs 0 1 0 sc 12 2 m 20 2 l 20 10 l 12 10 l h f\n\
         0 g 30 2 m 38 2 l 34 10 l f*\n\
         6 w 1 J 6 6 m 6 6 l S\n",
    )
    .expect("la ruta lo sabe dibujar");
    assert_eq!(pixel(&rgb, 9, 40 - 9), [0, 0, 255], "relleno azul");
    assert_eq!(pixel(&rgb, 6, 40 - 6), [255, 0, 0], "el punto tapa");
    assert_eq!(pixel(&rgb, 15, 40 - 5), [0, 255, 0], "polígono recto");
    assert_eq!(pixel(&rgb, 34, 40 - 4), [0, 0, 0], "triángulo");
    assert_eq!(pixel(&rgb, 30, 40 - 9), [255; 3], "fuera del triángulo");
}

#[test]
fn flat_and_square_caps_shape_the_segment() {
    let rgb = draw("4 w 0 J 5 10 m 15 10 l S\n2 J 25 10 m 30 10 l S\n").expect("rectas");
    assert_eq!(pixel(&rgb, 14, 40 - 10), [0; 3]);
    assert_eq!(pixel(&rgb, 16, 40 - 10), [255; 3], "plano: no sobresale");
    assert_eq!(pixel(&rgb, 31, 40 - 10), [0; 3], "cuadrado: sobresale 2");
    assert_eq!(pixel(&rgb, 33, 40 - 10), [255; 3]);
}

#[test]
fn figures_finer_than_a_sample_still_show() {
    let rgb = draw(
        "10.001 10.001 0.01 0.01 re f\n\
         20.001 10.001 m 20.011 10.001 l 20.006 10.011 l h f\n\
         0.01 w 1 J 30.001 10.001 m 30.006 10.001 l S\n\
         0 J 35.001 10.001 m 35.006 10.001 l S\n",
    )
    .expect("finísimos");
    for x in [10, 20, 30, 35] {
        assert_eq!(pixel(&rgb, x, 29), [251; 3], "una muestra en {x}");
    }
}

#[test]
fn a_fill_built_by_operators_matches_the_loose_one() {
    let loose = draw("3 3 m 30 3 l 18 30 l h f\n").unwrap();
    let ops = draw("3 3 m 30 3 l 18 30 l h 0 j f\n").unwrap();
    assert_eq!(loose, ops);
}

#[test]
fn mixed_figures_do_not_depend_on_the_chunks() {
    let mut text = String::from("1 J 1.5 w 1 0 0 RG 1 0 0 rg\n");
    for i in 0..300 {
        // A mitad, el azul tapa: el orden entre colores también cuenta.
        if i == 150 {
            text.push_str("0 0 1 RG 0 0 1 rg\n");
        }
        let (x, y) = (i % 37, i % 31);
        text.push_str(&match i % 3 {
            0 => format!("{x} {y} m {x} {y} l S\n"),
            1 => format!("{x} {y} 1.2 1.2 re f\n"),
            _ => format!("{x} {y} m {x} {y}.9 l {x}.9 {y} l f\n"),
        });
    }
    let whole = draw_chunked(&text, text.len(), false).unwrap();
    for size in [13, 97, 2000] {
        assert_eq!(draw_chunked(&text, size, true).as_ref(), Some(&whole));
    }
}

#[test]
fn what_is_not_a_small_loose_figure_falls_back() {
    for odd in [
        "0 0 100 100 re f",
        "1 1 4 4 re 2 2 2 2 re f",
        "1 1 4 4 re 2 2 m 3 2 l 3 3 l f",
        "1 1 30 0.05 re f",
        "1 1 4 4 re B",
        "1 1 m 2 2 l h f",
        "/Pattern cs /P0 scn",
    ] {
        assert!(draw(&format!("{odd}\n")).is_none(), "{odd}");
    }
}
