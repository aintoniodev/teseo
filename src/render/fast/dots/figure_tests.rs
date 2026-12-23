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
    for figure in [
        "3 3 m 30 3 l 18 30 l h",
        "3.3 3.3 2.4 1.3 re",
        "3.3 3.3 m 5.7 3.3 l 5.7 4.6 l 3.3 4.6 l",
    ] {
        let loose = draw(&format!("{figure} f\n")).unwrap();
        let ops = draw(&format!("{figure} 0 j f\n")).unwrap();
        assert_eq!(loose, ops, "{figure}");
    }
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
            1 => format!("{x} {y} .4 .4 re f\n"),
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
        "1 1 30 0.6 re f",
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

#[test]
fn a_big_background_and_a_big_polygon_are_filled() {
    let rgb = draw(
        "0 1 0 rg -50 -50 500 500 re f\n\
         1 0 0 rg 0 0 m 39 0 l 20 39 l h f\n",
    )
    .expect("fondo y polígono grandes");
    assert_eq!(pixel(&rgb, 1, 2), [0, 255, 0]);
    assert_eq!(pixel(&rgb, 20, 30), [255, 0, 0]);
}

#[test]
fn large_fills_have_an_area_budget() {
    let background = "0 0 40 40 re f\n";
    assert!(draw(&background.repeat(60)).is_some());
    assert!(draw(&background.repeat(70)).is_none());
}

#[test]
fn a_short_wide_stroke_is_a_sliver_not_a_reason_to_give_up() {
    let rgb = draw("8 w 0 J 5 5 m 5.01 5 l S\n2 J 0.4 w 20 20 m 20.01 20 l S\n");
    assert!(rgb.is_some());
}

#[test]
fn alternating_colours_give_up_before_reading_everything() {
    let body = "1 0 0 RG 1 1 m 2 2 l S 0 0 1 rg 3 3 1 1 re f\n".repeat(2000);
    let raw = zlib_stored(format!("1 w {body}").as_bytes());
    let canvas = Canvas::new(40, 40);
    assert!(!prefix_fits(&[&raw], &canvas, view().page_to_pixel));
}

#[test]
fn a_matrix_that_overflows_paints_nothing_here() {
    let huge = "1000000000000000 0 0 1000000000000000 0 0 cm\n".repeat(25);
    for figure in ["1 1 4 4 re f", "0 0 m 1 0 l 0 1 l f", "1 1 m 2 2 l S"] {
        assert!(draw(&format!("{huge}{figure}\n")).is_none(), "{figure}");
    }
}

#[test]
fn many_straight_edges_off_the_pixel_grid_go_to_the_general_path() {
    assert!(draw("1.3 5.3 36 2 re f\n").is_none(), "relleno");
    assert!(draw("1.3 w 0 J 1 5.3 m 30 5.3 l S\n").is_none(), "trazo");
    assert!(draw("1 5 36 2 re f\n").is_some(), "en la rejilla");
    assert!(
        draw(&"1.3 5.3 .4 .4 re f\n".repeat(400)).is_some(),
        "puntos"
    );
}

#[test]
fn small_squares_off_the_grid_are_charged_too() {
    let grid: String = (0..100)
        .map(|i| format!("{}.3 {}.3 1.5 1.5 re f\n", 2 + i % 10 * 3, 2 + i / 10 * 3))
        .collect();
    assert!(draw(&grid).is_none());
}

#[test]
fn a_slightly_slanted_side_is_still_a_straight_one() {
    assert!(draw("1 5.3 m 37 5.5 l 37 7.5 l 1 7.3 l h f\n").is_none());
    // Con un extremo en la rejilla tampoco se libra.
    assert!(draw("1 5 m 37 5.4 l 37 7.4 l 1 7 l h f\n").is_none());
}

#[test]
fn clip_sides_are_charged_only_where_something_is_painted() {
    assert!(draw("q 1.3 5.3 36 2 re W n 0 0 40 40 re f Q\n").is_none());
    let empty = "q 1.3 1.3 37.4 37.4 re W n 10 10 8 8 re f Q\n".repeat(20);
    assert!(draw(&empty).is_some(), "lados sin nada junto a ellos");
}

#[test]
fn polygons_beside_the_canvas_cost_no_rows() {
    use std::time::Instant;
    let canvas = Canvas::new(8, MAX_SIDE);
    let layer = canvas.layer([0.0; 3]);
    let tall = |x: f64| [[x, -800.0], [x + 80.0, 800_000.0], [x + 160.0, -800.0]];
    let start = Instant::now();
    for _ in 0..20_000 {
        for x in [-800.0, 800.0] {
            assert!(super::fill::polygon(
                &canvas,
                &layer,
                canvas.bounds(),
                &tall(x),
                false
            ));
        }
    }
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}
