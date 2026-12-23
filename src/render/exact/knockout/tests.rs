//! Grupos knockout sobre PDF mínimos de 20 × 20 puntos, a un píxel por punto.

use crate::content::build_scene;
use crate::document::Document;
use crate::error::Error;
use crate::image::Image;
use crate::pages::PageTree;
use crate::render::{Mode, Options, render};
use crate::view::View;

/// Estados gráficos que usan las pruebas, escritos como `/N gs`.
const STATES: &str = "/Half << /ca 0.5 /CA 0.5 >> /None << /ca 0 >> /Full << /ca 1 >> \
    /Mul << /BM /Multiply >> /Scr << /BM /Screen /ca 0.6 >>";

/// PDF de una página; los formularios son `/F0`, `/F1`… y cada uno ve a todos.
fn pdf(page_extra: &str, content: &str, forms: &[(&str, &str)]) -> Vec<u8> {
    let names: String = (0..forms.len())
        .map(|i| format!("/F{i} {} 0 R ", 5 + i))
        .collect();
    let resources = format!("<< /ExtGState << {STATES} >> /XObject << {names}>> >>");
    let stream = |dict: String, body: &str| {
        format!(
            "<< {dict} /Length {} >>\nstream\n{body}\nendstream",
            body.len()
        )
    };
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20 20] /Resources {resources} \
             /Contents 4 0 R {page_extra} >>"
        ),
        stream(String::new(), content),
    ];
    for (group, body) in forms {
        let own = if group.contains("/Resources") {
            String::new()
        } else {
            format!("/Resources {resources}")
        };
        let dict = format!("/Type /XObject /Subtype /Form /BBox [0 0 20 20] {own} {group}");
        objects.push(stream(dict, body));
    }
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    let size = objects.len() + 1;
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let trailer = format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    out.extend_from_slice(trailer.as_bytes());
    out
}

fn draw(bytes: Vec<u8>, mode: Mode) -> Result<Image, Error> {
    let doc = Document::from_bytes(bytes)?;
    let page = PageTree::open(&doc)?.page(&doc, 1)?;
    let view = View::new(&page, 20);
    render(&build_scene(&doc, &page)?, &view, &Options { mode })
}

/// Color del píxel que contiene el punto `(x, y)` de la página.
fn at(image: &Image, x: usize, y: usize) -> [u8; 3] {
    let i = ((19 - y) * 20 + x) * 3;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

fn assert_color(image: &Image, x: usize, y: usize, want: [u8; 3]) {
    let got = at(image, x, y);
    let near = got.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 1);
    assert!(near, "({x}, {y}): sale {got:?}, se esperaba {want:?}");
}

/// Dibuja en exacto y comprueba que el rápido queda a media ≤ 1 y p99 ≤ 8.
fn both(bytes: Vec<u8>) -> Image {
    let exact = draw(bytes.clone(), Mode::exact(256)).expect("modo exacto");
    let fast = draw(bytes, Mode::Fast).expect("modo rápido");
    let mut diffs: Vec<u8> = exact
        .rgb
        .iter()
        .zip(&fast.rgb)
        .map(|(&a, &b)| a.abs_diff(b))
        .collect();
    diffs.sort_unstable();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    let p99 = diffs[diffs.len() * 99 / 100];
    assert!(mean <= 1.0 && p99 <= 8, "media {mean}, p99 {p99}");
    exact
}

const KO: &str = "/Group << /S /Transparency /I true /K true >>";
const KO_OVER: &str = "/Group << /S /Transparency /I false /K true >>";
const PLAIN: &str = "/Group << /S /Transparency /I true >>";
const OVER: &str = "/Group << /S /Transparency /I false >>";
/// Fondo de página de color (0.8, 0.6, 0.4) y el primer formulario encima.
const PAGE: &str = ".8 .6 .4 rg 0 0 20 20 re f /F0 Do";
const BACK: [u8; 3] = [204, 153, 102];

#[test]
fn a_later_element_replaces_the_earlier_one() {
    let body = "/Half gs 1 0 0 rg 2 2 12 12 re f 0 1 0 rg 6 6 12 12 re f";
    let image = both(pdf("", PAGE, &[(KO, body)]));
    assert_color(&image, 3, 3, [230, 77, 51]);
    assert_color(&image, 8, 8, [102, 204, 51]);
    assert_color(&image, 19, 1, BACK);
}

#[test]
fn zero_opacity_still_knocks_out() {
    let body = "1 0 0 rg 2 2 16 16 re f /None gs 10 2 8 16 re f";
    let image = both(pdf("", PAGE, &[(KO, body)]));
    assert_color(&image, 5, 5, [255, 0, 0]);
    assert_color(&image, 14, 5, BACK);
}

#[test]
fn non_isolated_elements_blend_with_the_group_backdrop() {
    let body = "/Mul gs .5 1 1 rg 2 2 12 12 re f 1 .5 1 rg 6 6 12 12 re f";
    let image = both(pdf("", PAGE, &[(KO_OVER, body)]));
    assert_color(&image, 3, 3, [102, 153, 102]);
    assert_color(&image, 8, 8, [204, 77, 102]);
    assert_color(&image, 19, 1, BACK);
}

#[test]
fn a_nested_group_is_one_element_with_its_own_shape() {
    for inner in [PLAIN, OVER] {
        let outer = "1 0 0 rg 2 2 16 16 re f /Half gs /F1 Do";
        let child = "0 1 0 rg 10 2 8 16 re f";
        let image = both(pdf("", PAGE, &[(KO, outer), (inner, child)]));
        assert_color(&image, 5, 5, [255, 0, 0]);
        assert_color(&image, 14, 5, [102, 204, 51]);
    }
}

#[test]
fn shape_crosses_two_levels_of_groups() {
    let outer = "1 0 0 rg 2 2 16 16 re f /Half gs /F1 Do";
    let image = both(pdf(
        "",
        PAGE,
        &[
            (KO, outer),
            (PLAIN, "/F2 Do"),
            (OVER, "0 1 0 rg 10 2 8 16 re f"),
        ],
    ));
    assert_color(&image, 5, 5, [255, 0, 0]);
    assert_color(&image, 14, 5, [102, 204, 51]);
}

#[test]
fn a_knockout_group_inside_a_plain_one() {
    let inner = "/Half gs 1 0 0 rg 2 2 12 12 re f 0 1 0 rg 6 6 12 12 re f";
    let image = both(pdf("", PAGE, &[(OVER, "/F1 Do"), (KO_OVER, inner)]));
    assert_color(&image, 8, 8, [102, 204, 51]);
}

#[test]
fn a_page_group_can_be_knockout() {
    let body = "1 0 0 rg 2 2 16 16 re f /Half gs 0 0 1 rg 10 2 8 16 re f";
    let image = both(pdf(&format!("/Group {}", &KO[7..]), body, &[]));
    assert_color(&image, 5, 5, [255, 0, 0]);
    assert_color(&image, 14, 5, [128, 128, 255]);
}

#[test]
fn half_covered_edges_and_curves_match_between_modes() {
    let body = "/Half gs 1 0 0 rg 2.5 2.5 m 2 19 12 19 17.3 11 c f \
        /Scr gs 0 0 1 rg 6.4 3.3 11.2 13.8 re f /Full gs 3 w 0 1 0 RG 1 1 m 19 17 l S";
    for group in [KO, KO_OVER] {
        both(pdf("", PAGE, &[(group, body)]));
    }
}

#[test]
fn non_isolated_groups_without_knockout_match_between_modes() {
    let outer = "/Half gs .2 .9 .7 rg 2 2 12 12 re f /Mul gs /F1 Do";
    let inner = "/Scr gs .9 .1 .3 rg 4.5 4.5 13 13 re f";
    let image = both(pdf("", PAGE, &[(OVER, outer), (OVER, inner)]));
    assert_color(&image, 19, 1, BACK);
}

#[test]
fn a_tiling_pattern_inside_knockout_is_unsupported() {
    // `/F1` hace de patrón: un flujo más, que el recurso del grupo nombra.
    let cell = "/PatternType 1 /PaintType 1 /TilingType 1 /XStep 4 /YStep 4";
    let user = format!("{KO} /Resources << /Pattern << /P0 6 0 R >> >>");
    let bytes = pdf(
        "",
        PAGE,
        &[
            (&user, "/Pattern cs /P0 scn 0 0 20 20 re f"),
            (cell, "1 0 0 rg 0 0 2 2 re f"),
        ],
    );
    for mode in [Mode::exact(4), Mode::Fast] {
        match draw(bytes.clone(), mode) {
            Err(Error::Unsupported(text)) => assert!(text.contains("knockout"), "{text}"),
            other => panic!("se esperaba Unsupported: {:?}", other.map(|_| ())),
        }
    }
}

/// Grupo knockout con un patrón de sombreado rojo liso `/P0` y lo que añada `extra`.
fn with_shading(extra: &str) -> String {
    format!(
        "{KO} /Resources << /ExtGState << {STATES} >> /Pattern << /P0 << /PatternType 2 \
         /Shading << /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 20 0] \
         /Extend [true true] {extra} /Function << /FunctionType 2 /Domain [0 1] \
         /C0 [1 0 0] /C1 [1 0 0] /N 1 >> >> >> >> >>"
    )
}

#[test]
fn hairlines_inside_knockout_keep_their_width_under_scale() {
    let body = "0 w 0 2 m 4 2 l 2 0 m 2.5 4 l S";
    let page = "q 5 0 0 5 0 0 cm /F0 Do Q";
    for mode in [Mode::exact(16), Mode::Fast] {
        let knockout = draw(pdf("", page, &[(KO, body)]), mode).unwrap();
        let plain = draw(pdf("", page, &[(PLAIN, body)]), mode).unwrap();
        // El modo rápido muestrea los grupos knockout y calcula el resto por
        // áreas: ahí solo se pide la tolerancia de siempre, píxel a píxel.
        let limit = if matches!(mode, Mode::Fast) { 8 } else { 0 };
        let pairs = knockout.rgb.iter().zip(&plain.rgb);
        let worst = pairs.map(|(a, b)| a.abs_diff(*b)).max();
        assert!(worst <= Some(limit), "{worst:?}");
    }
}

#[test]
fn a_shading_pattern_stroke_only_knocks_out_the_stroke() {
    let group = with_shading("");
    for (state, stroked) in [("/Full gs", [255, 0, 0]), ("/Half gs", [230, 77, 51])] {
        let body = format!("0 g 0 0 20 20 re f {state} /Pattern CS /P0 SCN 4 w 4 4 m 16 16 l S");
        let image = both(pdf("", PAGE, &[(&group, &body)]));
        assert_color(&image, 2, 16, [0, 0, 0]);
        assert_color(&image, 10, 10, stroked);
    }
}

#[test]
fn a_translucent_pattern_background_is_unsupported_in_knockout() {
    let group = with_shading("/Background [0 1 0]");
    let body = "/Half gs /Pattern cs /P0 scn 0 0 20 20 re f";
    for mode in [Mode::exact(4), Mode::Fast] {
        match draw(pdf("", PAGE, &[(&group, body)]), mode) {
            Err(Error::Unsupported(text)) => assert!(text.contains("Background"), "{text}"),
            other => panic!("se esperaba Unsupported: {:?}", other.map(|_| ())),
        }
    }
    let opaque = "/Pattern cs /P0 scn 0 0 20 20 re f";
    assert_color(&both(pdf("", PAGE, &[(&group, opaque)])), 8, 8, [255, 0, 0]);
}

#[test]
fn translucent_fill_and_stroke_by_bands_match_the_exact_renderer() {
    let back = ".8 .6 .4 rg 0 0 20 20 re f";
    let square = format!("{back} /Half gs 1 0 0 rg 0 0 1 RG 4 w 4 4 12 12 re B");
    let image = both(pdf("", &square, &[]));
    assert_color(&image, 10, 10, [230, 77, 51]);
    // Dentro del relleno y del trazo: el trazo sustituye al relleno.
    assert_color(&image, 5, 10, [102, 77, 179]);
    assert_color(&image, 0, 0, BACK);
    let shapes = format!(
        "{back} /Half gs 1 0 0 rg 0 1 0 RG 1.5 w 2.5 2.5 m 2 19 12 19 17.3 11 c b \
         q 3 3 11 13 re W n 0 0 1 rg 6.4 1.3 11.2 13.8 re B Q /Scr gs 6 6 8 8 re B"
    );
    both(pdf("", &shapes, &[]));
}
