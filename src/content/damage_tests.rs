//! Lo que se salta de un contenido dañado no destapa, desrecorta ni aclara lo
//! que la pieza ocultaba. Se comprueba sobre los píxeles.

use crate::content::{ParallelOptions, build_scene, build_scene_with_options};
use crate::document::Document;
use crate::error::Error;
use crate::geom::Matrix;
use crate::image::Image;
use crate::pages::PageTree;
use crate::render::{self, Mode, Options};
use crate::scene::Scene;
use crate::view::View;

pub(super) const WHITE: [u8; 3] = [255, 255, 255];
pub(super) const RED: [u8; 3] = [255, 0, 0];
const RED_PAGE: &str = "1 0 0 rg 0 0 100 100 re f";
const FONT: &str = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";

pub(super) fn stream(dict: &str, data: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// Página de 100×100; los objetos de `extras` empiezan en el 5.
pub(super) fn pdf(content: &str, resources: &str, extras: &[String]) -> Vec<u8> {
    let page = format!(
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
         /Resources << {resources} >> /Contents 4 0 R >>"
    );
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        page,
        stream("", content),
    ];
    objects.extend_from_slice(extras);
    let mut out = String::from("%PDF-1.7\n");
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (i, body) in objects.iter().enumerate() {
        table.push_str(&format!("{:010} 00000 n \n", out.len()));
        out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
    }
    let start = out.len();
    out.push_str(&table);
    out.push_str(&format!(
        "trailer\n<< /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n"
    ));
    out.into_bytes()
}

pub(super) fn scene(bytes: &[u8], options: Option<ParallelOptions>) -> Result<Scene, Error> {
    let doc = Document::from_bytes(bytes.to_vec())?;
    let page = PageTree::open(&doc)?.page(&doc, 1)?;
    match options {
        None => build_scene(&doc, &page),
        Some(options) => build_scene_with_options(&doc, &page, options),
    }
}

fn paint(scene: &Scene) -> Image {
    let view = View {
        width: 100,
        height: 100,
        page_to_pixel: Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 100.0),
    };
    render::render(scene, &view, &Options { mode: Mode::Fast }).unwrap()
}

pub(super) fn draw(content: &str, resources: &str, extras: &[String]) -> Image {
    paint(&scene(&pdf(content, resources, extras), None).unwrap())
}

/// Color en el punto `(x, y)` de la página.
pub(super) fn at(image: &Image, x: usize, y: usize) -> [u8; 3] {
    let i = ((99 - y) * 100 + x) * 3;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

#[test]
fn pending_clip_survives_a_failed_paint() {
    for paint_op in ["f", "f*", "S", "B"] {
        let content = format!("/Pattern cs /Pattern CS 0 0 10 10 re W {paint_op} {RED_PAGE}");
        let image = draw(&content, "", &[]);
        assert_eq!(at(&image, 5, 5), RED, "{paint_op}");
        assert_eq!(at(&image, 50, 50), WHITE, "{paint_op}");
    }
}

#[test]
fn a_bad_key_does_not_drop_the_other_keys() {
    let states = "/ExtGState << /G << /ca 0 /D 5 /LC /x >> >>";
    let image = draw(&format!("/G gs {RED_PAGE}"), states, &[]);
    assert_eq!(at(&image, 50, 50), WHITE);
}

#[test]
fn an_unbuildable_soft_mask_paints_nothing() {
    let group = |resources: &str, content: &str| {
        stream(
            &format!(
                "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
                 /Group << /S /Transparency /CS /DeviceGray >> /Resources << {resources} >>"
            ),
            content,
        )
    };
    let states = "/ExtGState << /G << /SMask << /S /Luminosity /G 5 0 R >> >> \
                  /N << /SMask /None >> >>";
    let circular = group(
        "/ExtGState << /G << /SMask << /S /Luminosity /G 5 0 R >> >> >>",
        "1 g /G gs 0 0 100 100 re f",
    );
    // Falta `/G`, está roto, es circular o le falta un trozo.
    let torn = group("", "1 g 0 0 100 100 re f /Nada Do");
    for extras in [vec![], vec!["5".to_string()], vec![circular], vec![torn]] {
        let content = format!("/G gs {RED_PAGE} 0 g 0 0 50 50 re B");
        let image = draw(&content, states, &extras);
        assert_eq!(at(&image, 75, 75), WHITE);
        assert_eq!(at(&image, 25, 25), WHITE);
        // Otro `gs` sin máscara vuelve a pintar.
        let image = draw(&format!("/G gs /N gs {RED_PAGE}"), states, &extras);
        assert_eq!(at(&image, 75, 75), RED);
    }
}

#[test]
fn a_failed_text_clip_is_empty() {
    let fonts = format!("/Font << /F {FONT} >>");
    for text in [
        "BT /F 40 Tf 7 Tr 10 40 Td <zz> Tj ET",
        "BT /Nada 40 Tf 7 Tr 10 40 Td (A) Tj ET",
        "BT /F 40 Tf 7 Tr 10 40 Td 5 Tj ET",
        "BT /F 40 Tf 4 Tr 10 40 Td [/x (A)] TJ ET",
    ] {
        let image = draw(&format!("{text} {RED_PAGE}"), &fonts, &[]);
        assert_eq!(at(&image, 80, 80), WHITE, "{text}");
    }
}

#[test]
fn a_failed_tf_leaves_no_font() {
    let fonts = format!("/Font << /F {FONT} >>");
    let one = "BT /F 40 Tf 10 40 Td (A) Tj ET";
    let expected = draw(one, &fonts, &[]);
    assert_ne!(expected.rgb, draw("", &fonts, &[]).rgb);
    let image = draw(
        &format!("{one} BT /Nada 40 Tf 50 40 Td (B) Tj ET"),
        &fonts,
        &[],
    );
    assert_eq!(image.rgb, expected.rgb);
}

#[test]
fn a_layer_that_cannot_be_read_stays_hidden() {
    let image = draw(
        "/OC /Nada BDC 0 0 100 100 re f EMC 0 0 10 10 re f",
        "/Properties 7",
        &[],
    );
    assert_eq!(at(&image, 50, 50), WHITE);
    assert_eq!(at(&image, 5, 5), [0, 0, 0]);
}

#[test]
fn negative_line_width_in_an_extgstate() {
    let states = "/ExtGState << /G << /LW -40 >> >>";
    let image = draw("/G gs 0 50 m 100 50 l S", states, &[]);
    assert_eq!(at(&image, 50, 65), [0, 0, 0]);
    assert_eq!(at(&image, 50, 75), WHITE);
}

/// Contenido largo con un fallo cada pocas órdenes.
fn damaged_content() -> String {
    const DAMAGE: [&str; 14] = [
        "] ",
        ">> ",
        ") ",
        "<zz> Tj ",
        "/Nada Do ",
        "Q ",
        "1 2 ] 3 ",
        "[ ",
        "<< /A ",
        "/Nada gs ",
        "xx ",
        "re ",
        "5 [ 1 ) ] ",
        "/Pattern cs 0 0 1 1 re W n q Q ",
    ];
    let mut out = String::new();
    for i in 0..600usize {
        out.push_str(&format!(
            "q {} {} {} rg {} {} 9 9 re f Q ",
            i % 2,
            i % 3 / 2,
            i % 5 / 4,
            i % 91,
            i * 7 % 91,
        ));
        if i % 7 == 3 {
            out.push_str(DAMAGE[i / 7 % 13]);
        }
        if i == 500 {
            out.push_str(DAMAGE[13]);
        }
    }
    out
}

/// El camino en serie y el paralelo dan el mismo dibujo o el mismo error.
fn assert_same(content: &str) {
    let bytes = pdf(content, "", &[]);
    let serial = scene(&bytes, None).map(|s| paint(&s).rgb);
    for threads in [1, 2, 3, 10] {
        for chunk_bytes in [64, 997, 8192] {
            let options = ParallelOptions {
                chunk_bytes,
                threads,
            };
            let parallel = scene(&bytes, Some(options)).map(|s| paint(&s).rgb);
            match (&serial, &parallel) {
                (Ok(a), Ok(b)) => assert!(a == b, "{threads} {chunk_bytes}: otro dibujo"),
                (Err(a), Err(b)) => assert_eq!(a.to_string(), b.to_string()),
                _ => panic!(
                    "{threads} {chunk_bytes}: serie {:?}, paralelo {:?}",
                    serial.as_ref().err(),
                    parallel.err()
                ),
            }
        }
    }
}

#[test]
fn parallel_content_with_errors_matches_serial() {
    assert_same(&damaged_content());
    // Nada que dibujar: el primer error.
    assert_same(&"] <zz> Tj ".repeat(3000));
    assert_same("] ) ");
    // El tope es de la página entera, no de cada trozo.
    let many = "0 0 9 9 re f ".to_string() + &"] ".repeat(100_001);
    assert!(scene(&pdf(&many, "", &[]), None).is_err());
    assert_same(&many);
}

/// Imagen de 1×1 de gris `level`; con `bad`, sin datos suficientes.
fn image(level: u8, bad: bool) -> String {
    let height = if bad { 4000 } else { 1 };
    stream(
        &format!(
            "/Type /XObject /Subtype /Image /Width 1 /Height {height} \
             /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode"
        ),
        &format!("{level:02x}>"),
    )
}

const HALF: &str = "q 100 0 0 50 0 0 cm /Bad Do Q";

#[test]
fn a_damaged_image_is_the_only_thing_left_out() {
    let resources = "/XObject << /Bad 5 0 R >>";
    let bad = [image(0, true)];
    let shown = draw(
        &format!("1 0 0 rg 0 50 100 50 re f {HALF}"),
        resources,
        &bad,
    );
    assert_eq!(at(&shown, 50, 75), RED);
    assert_eq!(at(&shown, 50, 25), WHITE);
    // Sola, la página sale en blanco, como en los demás lectores.
    assert_eq!(at(&draw(HALF, resources, &bad), 50, 25), WHITE);
}

#[test]
fn a_damaged_image_uncovers_nothing() {
    // La que tapaba no deja ver la de debajo: donde estaban queda en gris.
    let resources = "/XObject << /Under 6 0 R /Bad 5 0 R >>";
    let extras = [image(0, true), image(0, false)];
    let shown = draw(
        "q 100 0 0 50 0 0 cm /Under Do /Bad Do Q 0 90 10 10 re f",
        resources,
        &extras,
    );
    assert_eq!(at(&shown, 50, 25), [191; 3]);
    // En una máscara suave, la máscara entera queda en blanco.
    let group = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] \
         /Group << /S /Transparency /CS /DeviceGray >> \
         /Resources << /XObject << /Bad 5 0 R >> >>",
        &format!("1 g 0 0 100 100 re f {HALF}"),
    );
    let states = "/ExtGState << /G << /SMask << /S /Luminosity /G 6 0 R >> >> \
                  /N << /SMask /None >> >>";
    let extras = [image(0, true), group];
    let shown = draw(
        &format!("/G gs {RED_PAGE} /N gs 0 90 10 10 re f"),
        states,
        &extras,
    );
    assert_eq!(at(&shown, 50, 75), WHITE);
    assert_eq!(at(&shown, 50, 25), WHITE);
}

#[test]
fn skipped_pieces_are_reported() {
    let warnings = |content: &str| {
        let bytes = pdf(content, "", &[]);
        let serial = scene(&bytes, None).unwrap().warnings();
        let options = ParallelOptions {
            chunk_bytes: 8,
            threads: 3,
        };
        assert_eq!(scene(&bytes, Some(options)).unwrap().warnings(), serial);
        serial
    };
    assert!(warnings(RED_PAGE).is_empty());
    let text = warnings(&format!("] /Nada Do {RED_PAGE}"));
    assert_eq!(text, ["contenido dañado: 2 piezas sin dibujar"]);
}

#[test]
fn a_cut_after_a_stray_close_keeps_the_operands() {
    // Los operandos de `rg` quedan separados de él por un `]` suelto.
    let content = "1 0 0 ] rg 0 0 100 100 re f 0 g q Q ".repeat(40);
    assert_same(&content);
    assert_eq!(at(&draw(&content, "", &[]), 50, 50), RED);
}

#[test]
fn negative_line_width_in_parallel() {
    let content = "q Q ".repeat(50) + "-40 w 0 50 m 100 50 l S";
    assert_same(&content);
    assert_eq!(at(&draw(&content, "", &[]), 50, 65), [0, 0, 0]);
}
