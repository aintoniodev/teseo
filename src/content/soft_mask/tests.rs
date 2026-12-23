//! Máscaras suaves con `/BC`, `/TR` y `/Alpha`, en los dos modos.

use crate::content::build_scene;
use crate::document::Document;
use crate::error::Error;
use crate::geom::Matrix;
use crate::image::Image;
use crate::pages::PageTree;
use crate::render::{self, Mode, Options};
use crate::view::View;

fn stream(dict: &str, data: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// Formulario con grupo de transparencia sobre la caja `bbox`.
fn group(bbox: &str, attrs: &str, resources: &str, content: &str) -> String {
    stream(
        &format!(
            "/Type /XObject /Subtype /Form /BBox [{bbox}] \
             /Group << /S /Transparency {attrs} >> /Resources << {resources} >>"
        ),
        content,
    )
}

/// Página de 100×100 que pinta `content` con `/G` dado por `mask`; los objetos
/// de `extras` empiezan en el 5.
fn pdf(content: &str, mask: &str, extras: &[String]) -> Vec<u8> {
    let page = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources \
         << /ExtGState << /G << /SMask << {mask} >> >> >> >> /Contents 4 0 R >>"
    );
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        page,
        stream("", content),
    ];
    objects.extend_from_slice(extras);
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

fn draw(bytes: &[u8], mode: Mode) -> Result<Image, Error> {
    let doc = Document::from_bytes(bytes.to_vec())?;
    let page = PageTree::open(&doc)?.page(&doc, 1)?;
    let scene = build_scene(&doc, &page)?;
    let view = View {
        width: 100,
        height: 100,
        page_to_pixel: Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: -1.0,
            e: 0.0,
            f: 100.0,
        },
    };
    render::render(&scene, &view, &Options { mode })
}

/// Gris del píxel en el punto `(x, y)` de la página.
fn gray(image: &Image, x: usize, y: usize) -> u8 {
    image.rgb[((99 - y) * 100 + x) * 3]
}

/// Dibuja en los dos modos, comprueba que coinciden y que cada punto sale con
/// la máscara esperada: negro sobre blanco, así que el gris es `1 − máscara`.
fn check(bytes: &[u8], points: &[(usize, usize, f64)]) {
    let exact = draw(
        bytes,
        Mode::Exact {
            samples: 4,
            seed: 0,
        },
    )
    .unwrap();
    let fast = draw(bytes, Mode::Fast).unwrap();
    let mut diffs: Vec<u8> = exact
        .rgb
        .iter()
        .zip(fast.rgb.iter())
        .map(|(a, b)| a.abs_diff(*b))
        .collect();
    diffs.sort_unstable();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    assert!(mean <= 1.0, "media {mean}");
    assert!(diffs[diffs.len() * 99 / 100] <= 8, "p99");
    for &(x, y, mask) in points {
        let expected = 255.0 * (1.0 - mask);
        for (name, image) in [("exacto", &exact), ("rápido", &fast)] {
            let got = gray(image, x, y);
            assert!(
                (f64::from(got) - expected).abs() <= 1.6,
                "{name} en ({x}, {y}): {got}, esperado {expected:.1}"
            );
        }
    }
}

/// Fondo blanco y un cuadrado negro que cubre la página bajo la máscara.
const PAGE: &str = "1 g 0 0 100 100 re f /G gs 0 g 0 0 100 100 re f";

/// Luminosidad sobre un grupo cuya caja es el cuarto inferior izquierdo y que
/// solo pinta de blanco `[0 0 30 30]`.
fn corner(extra: &str, space: &str) -> Vec<u8> {
    let form = group(
        "0 0 50 50",
        &format!("/CS /{space}"),
        "",
        "1 g 0 0 30 30 re f",
    );
    pdf(PAGE, &format!("/S /Luminosity /G 5 0 R {extra}"), &[form])
}

#[test]
fn rgb_backdrop_fills_inside_and_outside_the_group_box() {
    let lum = 0.30 * 0.2 + 0.59 * 0.6 + 0.11 * 0.4;
    check(
        &corner("/BC [0.2 0.6 0.4]", "DeviceRGB"),
        &[(15, 15, 1.0), (40, 40, lum), (80, 80, lum), (80, 10, lum)],
    );
}

#[test]
fn cmyk_backdrop_of_zeros_is_white_not_black() {
    check(
        &corner("/BC [0 0 0 0]", "DeviceCMYK"),
        &[(40, 40, 1.0), (80, 80, 1.0)],
    );
    check(
        &corner("/BC [0 0 0 1]", "DeviceCMYK"),
        &[(15, 15, 1.0), (40, 40, 0.0), (80, 80, 0.0)],
    );
}

#[test]
fn transfer_applies_inside_and_outside_the_group() {
    let invert = "/TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>";
    check(
        &corner(invert, "DeviceGray"),
        &[(15, 15, 0.0), (40, 40, 1.0), (80, 80, 1.0)],
    );
    let form = group("0 0 50 50", "/CS /DeviceGray", "", "0.6 g 0 0 30 30 re f");
    let square = stream("/FunctionType 4 /Domain [0 1] /Range [0 1]", "{ dup mul }");
    check(
        &pdf(PAGE, "/S /Luminosity /G 5 0 R /TR 6 0 R", &[form, square]),
        &[(15, 15, 0.36), (80, 80, 0.0)],
    );
}

#[test]
fn backdrop_and_transfer_together() {
    let extra = "/BC [0.8] /TR << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [0.5] /N 1 >>";
    check(
        &corner(extra, "DeviceGray"),
        &[(15, 15, 0.5), (40, 40, 0.4), (80, 80, 0.4)],
    );
}

#[test]
fn identity_transfer_and_black_backdrop_stay_as_before() {
    check(
        &corner("/BC [0] /TR /Identity", "DeviceGray"),
        &[(15, 15, 1.0), (40, 40, 0.0), (80, 80, 0.0)],
    );
}

#[test]
fn alpha_mask_uses_group_opacity_and_its_transfer() {
    let form = group(
        "0 0 50 50",
        "",
        "/ExtGState << /H << /ca 0.4 >> >>",
        "0 g 0 0 30 30 re f /H gs 30 0 20 30 re f",
    );
    check(
        &pdf(PAGE, "/S /Alpha /G 5 0 R", std::slice::from_ref(&form)),
        &[(15, 15, 1.0), (40, 15, 0.4), (80, 80, 0.0)],
    );
    let extra = "/S /Alpha /G 5 0 R /BC [1] \
                 /TR << /FunctionType 2 /Domain [0 1] /C0 [0.25] /C1 [0.75] /N 1 >>";
    check(
        &pdf(PAGE, extra, &[form]),
        &[(15, 15, 0.75), (40, 15, 0.45), (80, 80, 0.25)],
    );
}

#[test]
fn nested_masks_keep_their_own_backdrop() {
    // El grupo exterior pinta blanco a través de otra máscara con fondo 0,6.
    let outer = group(
        "0 0 50 50",
        "/CS /DeviceGray",
        "/ExtGState << /I << /SMask << /S /Luminosity /G 6 0 R /BC [0.6] >> >> >>",
        "/I gs 1 g 0 0 50 50 re f",
    );
    let inner = group("0 0 20 20", "/CS /DeviceGray", "", "1 g 0 0 20 20 re f");
    check(
        &pdf(PAGE, "/S /Luminosity /G 5 0 R /BC [0.2]", &[outer, inner]),
        &[(10, 10, 1.0), (40, 40, 0.6 + 0.4 * 0.2), (80, 80, 0.2)],
    );
}

#[test]
fn non_isolated_group_blends_with_the_backdrop_color() {
    let form = group(
        "0 0 50 50",
        "/CS /DeviceGray",
        "/ExtGState << /M << /BM /Multiply >> >>",
        "/M gs 0.5 g 0 0 30 30 re f",
    );
    check(
        &pdf(PAGE, "/S /Luminosity /G 5 0 R /BC [0.8]", &[form]),
        &[(15, 15, 0.4), (40, 40, 0.8), (80, 80, 0.8)],
    );
}

#[test]
fn transfer_that_is_not_one_to_one_is_identity() {
    let form = group("0 0 50 50", "/CS /DeviceGray", "", "1 g 0 0 30 30 re f");
    let two = "<< /FunctionType 2 /Domain [0 1] /C0 [0 0] /C1 [1 1] /N 1 >>";
    let mask = format!("/S /Luminosity /G 5 0 R /TR {two}");
    let bytes = pdf(
        "1 g 0 0 100 100 re f /G gs 0 g 0 0 100 100 re f",
        &mask,
        &[form],
    );
    check(&bytes, &[(15, 15, 1.0), (40, 40, 0.0), (75, 75, 0.0)]);
}

#[test]
fn two_states_differing_only_in_parameters_stay_apart() {
    let form = group("0 0 100 100", "/CS /DeviceGray", "", "1 g 0 0 100 100 re f");
    let mask = "/S /Luminosity /G 5 0 R >> >> /H << /SMask << /S /Luminosity /G 5 0 R \
                /TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>";
    let content = "1 g 0 0 100 100 re f /G gs 0 g 0 0 50 100 re f /H gs 50 0 50 100 re f";
    check(
        &pdf(content, mask, &[form]),
        &[(25, 50, 1.0), (75, 50, 0.0)],
    );
}

#[test]
fn transfer_tables_are_shared_by_reference_and_bounded() {
    let function = "<< /FunctionType 2 /Domain [0 1] /N 1 >>";
    let bytes = pdf("", "/S /Alpha /G 5 0 R", &[function.to_string()]);
    let doc = Document::from_bytes(bytes).unwrap();
    let shared = crate::syntax::Obj::Ref(crate::syntax::ObjRef { num: 5, r#gen: 0 });
    let mut tables = super::TransferTables {
        limit: 2 * 4 * crate::soft_mask::TRANSFER_SAMPLES,
        ..Default::default()
    };
    let first = tables.get(&doc, &shared).unwrap().unwrap();
    for _ in 0..10 {
        let again = tables.get(&doc, &shared).unwrap().unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &again));
    }
    let inline = doc.deref(&shared).unwrap();
    tables.get(&doc, &inline).unwrap();
    assert!(matches!(
        tables.get(&doc, &inline),
        Err(Error::Unsupported(_))
    ));
}
