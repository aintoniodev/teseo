//! Una pieza omitida no destapa lo que ocultaba. Se comprueba sobre los
//! píxeles: donde pisa algo pintado antes queda un gris neutro.

use crate::content::{ParallelOptions, build_scene, build_scene_with_options};
use crate::document::Document;
use crate::error::Error;
use crate::geom::Matrix;
use crate::image::Image;
use crate::pages::PageTree;
use crate::render::{self, Mode, Options};
use crate::scene::Scene;
use crate::syntax::ObjRef;
use crate::view::View;

const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [255, 0, 0];
const RED_PAGE: &str = "1 0 0 rg 0 0 100 100 re f";
const RED_LOW: &str = "1 0 0 rg 0 0 100 50 re f";

fn stream(dict: &str, data: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// Página de 100×100; los objetos de `extras` empiezan en el 5.
fn pdf(content: &str, resources: &str, extras: &[String]) -> Vec<u8> {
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

fn scene(bytes: &[u8], options: Option<ParallelOptions>) -> Result<Scene, Error> {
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

/// Dibuja en serie y comprueba que en paralelo sale lo mismo.
fn draw(content: &str, resources: &str, extras: &[String]) -> Image {
    let bytes = pdf(content, resources, extras);
    let image = paint(&scene(&bytes, None).unwrap());
    for threads in [1, 3] {
        let options = ParallelOptions {
            chunk_bytes: 16,
            threads,
        };
        let parallel = paint(&scene(&bytes, Some(options)).unwrap());
        assert!(image.rgb == parallel.rgb, "otro dibujo en paralelo");
    }
    image
}

fn at(image: &Image, x: usize, y: usize) -> [u8; 3] {
    let i = ((99 - y) * 100 + x) * 3;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

fn is_gray(color: [u8; 3]) -> bool {
    color[0] == color[1] && color[1] == color[2] && (190..=193).contains(&color[0])
}

/// Imagen de 1×1 sin datos suficientes.
fn bad_image() -> String {
    stream(
        "/Type /XObject /Subtype /Image /Width 1 /Height 4000 \
         /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode",
        "00>",
    )
}

fn form(dict: &str, content: &str) -> String {
    stream(
        &format!("/Type /XObject /Subtype /Form /BBox [0 0 100 100] {dict}"),
        content,
    )
}

/// Pinta `piece` sobre lo de abajo en rojo: gris donde lo pisa. Sola sobre un
/// fondo blanco de página, no se ve.
fn assert_marked(piece: &str, resources: &str, extras: &[String]) {
    let image = draw(&format!("{RED_LOW} {piece}"), resources, extras);
    assert!(
        is_gray(at(&image, 25, 25)),
        "{piece}: {:?}",
        at(&image, 25, 25)
    );
    assert_eq!(at(&image, 75, 25), RED, "{piece}");
    let image = draw(
        &format!("1 g 0 0 100 100 re f {piece} 0 g 90 90 5 5 re f"),
        resources,
        extras,
    );
    assert_eq!(at(&image, 25, 25), WHITE, "{piece}");
}

#[test]
fn a_omitted_piece_over_content_turns_gray() {
    const HALF: &str = "q 50 0 0 100 0 0 cm /X Do Q";
    let resources = "/XObject << /X 5 0 R >>";
    assert_marked(HALF, resources, &[bad_image()]);
    let broken = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 50 100] /Filter /FlateDecode",
        "no es flate",
    );
    assert_marked("/X Do", resources, &[broken]);
    assert_marked("q /Pattern cs /Nada scn 0 0 50 100 re f Q", "", &[]);
    assert_marked("q 0 0 50 100 re W n /Nada sh Q", "", &[]);
    assert_marked(
        "q 50 0 0 100 0 0 cm BI /W 1 /H 1 /CS /G /BPC 3 ID x EI Q",
        "",
        &[],
    );
}

#[test]
fn b_a_broken_path_clips_everything_away() {
    let image = draw(
        &format!("0 0 10 10 re 20 20 x 10 re W n {RED_PAGE} Q 0 g 90 90 5 5 re f"),
        "",
        &[],
    );
    assert_eq!(at(&image, 5, 5), WHITE);
}

#[test]
fn c_an_operator_closes_an_open_array() {
    let image = draw("1 0 0 rg [ (a) n 0 0 50 50 re f", "", &[]);
    assert_eq!(at(&image, 25, 25), RED);
}

/// `content` en hexadecimal y cortado por un byte que no vale.
fn torn_hex(content: &str) -> String {
    let hex: String = content.bytes().map(|b| format!("{b:02x}")).collect();
    hex + "zz"
}

#[test]
fn d_a_cut_stream_is_reported_and_blanks_its_mask() {
    let data = torn_hex(RED_PAGE);
    let group = form(
        "/Group << /S /Transparency /CS /DeviceGray >> /Filter /ASCIIHexDecode",
        &torn_hex("1 g 0 0 100 100 re f"),
    );
    let cut = form("/Filter /ASCIIHexDecode", &data);
    let bytes = pdf("/X Do", "/XObject << /X 5 0 R >>", &[cut]);
    assert!(!scene(&bytes, None).unwrap().warnings().is_empty());
    let image = draw(
        &format!("/G gs {RED_PAGE} /N gs 0 g 90 90 5 5 re f"),
        "/ExtGState << /G << /SMask << /S /Luminosity /G 5 0 R >> >> /N << /SMask /None >> >>",
        &[group],
    );
    assert_eq!(at(&image, 50, 50), WHITE);
}

#[test]
fn e_a_cached_torn_node_is_not_a_whole_mask() {
    let group = form(
        "/Group << /S /Transparency /CS /DeviceGray >>",
        "1 g 0 0 100 100 re f /Nada Do",
    );
    let image = draw(
        &format!("q /F Do Q 0 g 0 0 100 100 re f /G gs {RED_PAGE}"),
        "/XObject << /F 5 0 R >> /ExtGState << /G << /SMask << /S /Luminosity /G 5 0 R >> >> >>",
        &[group],
    );
    assert_eq!(at(&image, 50, 50), [0, 0, 0]);
}

#[test]
fn f_a_bad_transfer_blanks_the_mask() {
    let group = form(
        "/Group << /S /Transparency /CS /DeviceGray >>",
        "1 g 0 0 100 100 re f",
    );
    let two = "<< /FunctionType 2 /Domain [0 1] /C0 [0 0] /C1 [1 1] /N 1 >>";
    for transfer in [two, "/Nada"] {
        let states = format!(
            "/ExtGState << /G << /SMask << /S /Luminosity /G 5 0 R /TR {transfer} >> >> >>"
        );
        let image = draw(
            &format!("0 g 90 90 5 5 re f /G gs {RED_PAGE}"),
            &states,
            std::slice::from_ref(&group),
        );
        assert_eq!(at(&image, 50, 50), WHITE, "{transfer}");
    }
}

#[test]
fn g_a_broken_inline_image_ends_at_its_ei() {
    let image = draw(
        &format!("q BI 7 /W 1 /H 1 /CS /G /BPC 8 ID 0 0 1 1 re W n\nEI Q {RED_PAGE}"),
        "",
        &[],
    );
    assert_eq!(at(&image, 50, 50), RED);
}

#[test]
fn i_a_form_that_does_not_inflate_is_tried_once() {
    let broken = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 50 50] /Filter /FlateDecode",
        "no es flate",
    );
    let bytes = pdf("", "", &[broken]);
    let doc = Document::from_bytes(bytes).unwrap();
    let mut builder = crate::content::builder::Builder::new(&doc);
    let reference = ObjRef { num: 5, r#gen: 0 };
    let def = builder.get_form_def(reference).unwrap();
    let state = Default::default();
    let scope = crate::content::resources::ResourceScopeId::Page;
    for _ in 0..3 {
        let built = builder.build_form_node(&def, scope, &state, Matrix::identity(), 1);
        assert!(built.is_err());
    }
    assert_eq!(builder.failed.len(), 1);
}

#[test]
fn j_searched_stream_ends_do_not_depend_on_the_order() {
    // Cada flujo llega hasta el mismo `endstream`, al final del fichero.
    let mut text = String::from("%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n");
    let mut offsets = vec![9];
    for num in 2..40 {
        offsets.push(text.len());
        text += &format!("{num} 0 obj\n<< >>\nstream\n{}\n", "x".repeat(2000));
    }
    text += &format!("{}\nendstream\n", "y".repeat(200_000));
    let start = text.len();
    text += &format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
    for offset in &offsets {
        text += &format!("{offset:010} 00000 n \n");
    }
    text += &format!("trailer\n<< /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n");
    let doc = Document::from_bytes(text.into_bytes()).unwrap();
    for num in (2..40).rev() {
        assert!(doc.resolve(ObjRef { num, r#gen: 0 }).is_ok(), "{num}");
    }
}

#[test]
fn c_a_closed_array_with_operators_inside_stays_whole() {
    use crate::content::lexer::Lexer;
    use crate::content::operands::parse_array;
    let cases: [(&[u8], usize, &[u8]); 3] = [
        (b"(a) 0 Tc (b) ] TJ", 3, b" TJ"),
        (b"(a) n 0 0 re [(b)] TJ", 1, b"n 0 0 re [(b)] TJ"),
        (b"(a) n 0 0 re", 1, b"n 0 0 re"),
    ];
    for (content, items, rest) in cases {
        let chunks = [content.to_vec()];
        let mut lex = Lexer::new(&chunks);
        let mut arena = Vec::new();
        let (_, len, flawed) = parse_array(&mut lex, &mut arena, 0).unwrap();
        assert!(flawed);
        assert_eq!((len, lex.rest()), (items, rest));
    }
}

/// Una plantilla que pasa a trazado deja de ser imagen y corre el sitio de las
/// siguientes: la marca va en la rota, no en la sana de al lado.
#[test]
fn k_the_mark_stays_on_the_broken_image() {
    let image = |dict: &str, data: &str| {
        let dict = format!("/Type /XObject /Subtype /Image /Width 1 /Height 1 {dict}");
        stream(&dict, data)
    };
    let mask = "/ImageMask true /BitsPerComponent 1";
    let extras = [
        image(&format!("{mask} /Filter /ASCIIHexDecode"), "00>"),
        image(&format!("{mask} /Filter /FlateDecode"), "no es Flate"),
        image(
            "/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode",
            "00ff00>",
        ),
    ];
    let place = |x, y, name| format!("q 50 0 0 50 {x} {y} cm /{name} Do Q");
    let image = draw(
        &format!(
            "{RED_LOW} 0 g {} {} {}",
            place(0, 0, "A"),
            place(50, 0, "B"),
            place(0, 50, "C")
        ),
        "/XObject << /A 5 0 R /B 6 0 R /C 7 0 R >>",
        &extras,
    );
    assert_eq!(at(&image, 25, 25), [0, 0, 0]);
    assert!(is_gray(at(&image, 75, 25)), "{:?}", at(&image, 75, 25));
    assert_eq!(at(&image, 25, 75), [0, 255, 0]);
    assert_eq!(at(&image, 75, 75), WHITE);
}
