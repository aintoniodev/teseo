//! Casos sueltos de PDF reales: patrón con fondo, color calibrado, mosaico en
//! un grupo knockout y piezas rotas. Se comprueban sobre los píxeles.

use crate::content::damage_tests::{RED, WHITE, at, draw, pdf, scene, stream};

/// Sombreado rojo en todo el plano, con fondo azul.
const BACKED: &str = "/Pattern << /P << /PatternType 2 /Shading << /ShadingType 2 \
    /ColorSpace /DeviceRGB /Background [0 0 1] /Coords [0 0 100 0] /Extend [true true] \
    /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [1 0 0] /N 1 >> >> >> >>";

#[test]
fn a_shading_background_does_not_show_through_a_soft_edge() {
    let image = draw("/Pattern cs /P scn 10 10 50.5 50 re f", BACKED, &[]);
    assert_eq!(at(&image, 30, 30), RED);
    // Medio cubierto: rojo y papel a partes iguales, sin nada del fondo.
    let [r, g, b] = at(&image, 60, 30);
    assert_eq!(r, 255);
    assert!((120..=135).contains(&g), "{g}");
    assert!(g.abs_diff(b) <= 1, "{g} {b}");
}

fn gray_under(space: &str) -> [u8; 3] {
    let resources = format!("/ColorSpace << /C {space} >>");
    let count = if space.contains("Gray") { 1 } else { 3 };
    let color = vec!["0.5"; count].join(" ");
    let content = format!("/C cs {color} sc 0 0 100 100 re f");
    at(&draw(&content, &resources, &[]), 50, 50)
}

#[test]
fn calibrated_spaces_apply_their_gamma_and_matrix() {
    // Con gamma 1 el 0,5 es luz lineal: 188 en sRGB.
    let linear = "[/CalRGB << /WhitePoint [0.9505 1 1.089] /Matrix \
        [0.4124 0.2126 0.0193 0.3576 0.7152 0.1192 0.1805 0.0722 0.9505] >>]";
    for channel in gray_under(linear) {
        assert!(channel.abs_diff(188) <= 1, "{channel}");
    }
    let gray = gray_under("[/CalGray << /WhitePoint [0.9505 1 1.089] >>]");
    assert_eq!(gray, [188; 3]);
    let squared = gray_under("[/CalGray << /WhitePoint [0.9505 1 1.089] /Gamma 2 >>]");
    assert_eq!(squared, [137; 3]);
}

#[test]
fn calibrated_spaces_without_usable_calibration_are_device_spaces() {
    for space in [
        "[/CalRGB << >>]",
        "[/CalGray << /Gamma 3 >>]",
        "[/CalGray << /WhitePoint [1 1] >>]",
        "[/CalRGB << /WhitePoint [0.95 1 1.09] /Gamma [2 2] >>]",
        "[/CalRGB << /WhitePoint [0.95 1 1.09] /Matrix [1 0 0] >>]",
    ] {
        assert!(gray_under(space)[0].abs_diff(128) <= 1, "{space}");
    }
}

#[test]
fn a_font_encoding_of_the_wrong_type_is_ignored() {
    let font = |encoding: &str| {
        format!("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica {encoding} >>")
    };
    let text = "BT /F 60 Tf 10 30 Td (H) Tj ET";
    let resources = "/Font << /F 5 0 R >>";
    let broken = [font("/Encoding 6 0 R"), stream("", "q Q")];
    let drawn = draw(text, resources, &broken);
    assert_eq!(drawn.rgb, draw(text, resources, &[font("")]).rgb);
    assert!(drawn.rgb.iter().any(|&v| v < 128));
}

/// Mosaico de cuadros rojos de 10 cada 10 cuyas celdas se pisan.
fn tiles() -> String {
    stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 15 15] /XStep 10 /YStep 10 \
         /Resources << >>",
        "1 0 0 rg 0 0 15 15 re f",
    )
}

#[test]
fn a_tiling_fill_is_one_element_of_a_knockout_group() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
         /Group << /S /Transparency /K true >> \
         /Resources << /Pattern << /P 6 0 R >> /ExtGState << /H << /ca 0.5 >> >> >>",
        "0 0 1 rg 0 0 100 100 re f /H gs /Pattern cs /P scn 20 20 60 60 re f",
    );
    let image = draw("/X Do", "/XObject << /X 5 0 R >>", &[form, tiles()]);
    assert_eq!(at(&image, 5, 5), [0, 0, 255]);
    // El mosaico sustituye al azul y sus celdas solapadas no suman opacidad.
    for x in [32, 44, 55] {
        let [r, g, b] = at(&image, x, 44);
        assert_eq!(r, 255, "en {x}");
        assert!(
            g.abs_diff(128) <= 1 && b.abs_diff(128) <= 1,
            "en {x}: {g} {b}"
        );
    }
}

#[test]
fn a_page_of_broken_pattern_and_state_is_blank_not_an_error() {
    let pattern = stream("/PatternType 1 /BBox [0 0 10 10]", "0 0 10 10 re f");
    let content = "/Pattern cs /P scn /missing gs 0 0 100 100 re f";
    let resources = "/Pattern << /P 5 0 R >>";
    let built = scene(
        &pdf(content, resources, std::slice::from_ref(&pattern)),
        None,
    );
    assert!(built.unwrap().skipped >= 2);
    let image = draw(content, resources, &[pattern]);
    assert_eq!(at(&image, 50, 50), WHITE);
}
