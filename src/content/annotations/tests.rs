//! Páginas de 100 × 100 puntos dibujadas a 100 píxeles: un punto es un píxel.

use super::MAX_ANNOTATIONS;
use crate::content::{
    ParallelOptions, build_scene, build_scene_with_options, render_page_streaming,
};
use crate::document::Document;
use crate::error::Error;
use crate::image::Image;
use crate::pages::{PageInfo, PageTree};
use crate::render::{Options, render};
use crate::view::View;

const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const BLACK: [u8; 3] = [0, 0, 0];

/// Objetos a partir del 4: el 1 es el catálogo, el 2 el árbol y el 3 la página.
fn document(catalog: &str, page: &str, objects: Vec<Vec<u8>>) -> Document {
    let mut all = vec![
        format!("<< /Type /Catalog /Pages 2 0 R {catalog} >>").into_bytes(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] {page} >>").into_bytes(),
    ];
    all.extend(objects);
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in all.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    let count = offsets.len() + 1;
    pdf.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let trailer = format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    pdf.extend_from_slice(trailer.as_bytes());
    Document::from_bytes(pdf).unwrap()
}

fn stream(entries: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {entries} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

fn form(entries: &str, content: &str) -> Vec<u8> {
    let entries = format!("/Type /XObject /Subtype /Form {entries}");
    stream(&entries, content.as_bytes())
}

/// Un Form que llena su caja de 10 × 10 con el color dado.
fn solid(color: &str) -> Vec<u8> {
    form(
        "/BBox [0 0 10 10] /Resources << >>",
        &format!("{color} rg 0 0 10 10 re f"),
    )
}

fn annot(rect: &str, form: u32, extra: &str) -> String {
    format!("<< /Subtype /Stamp /Rect [{rect}] /AP << /N {form} 0 R >> {extra} >>")
}

fn page_info(doc: &Document) -> PageInfo {
    PageTree::open(doc).unwrap().page(doc, 1).unwrap()
}

fn draw(doc: &Document) -> Result<Image, Error> {
    let page = page_info(doc);
    let scene = build_scene(doc, &page)?;
    render(&scene, &View::new(&page, 100), &Options::default())
}

/// Color en el punto `(x, y)` de la imagen, con `y` hacia arriba como el PDF.
fn at(image: &Image, x: u32, y: u32) -> [u8; 3] {
    let i = ((image.height - 1 - y) * image.width + x) as usize * 3;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

/// Página con esas anotaciones directas; sus Forms son los objetos 4 y ss.
fn with_annots(annots: &[String], objects: Vec<Vec<u8>>) -> Image {
    let page = format!("/Annots [{}]", annots.join(" "));
    draw(&document("", &page, objects)).unwrap()
}

#[test]
fn state_chosen_by_as() {
    let states = "<< /Subtype /Widget /Rect [10 10 40 40] /AP << /N << /On 4 0 R /Off 5 0 R >> >>";
    let objects = || vec![solid("1 0 0"), solid("0 0 1")];
    for (state, expected) in [
        ("/AS /On", RED),
        ("/AS /Off", BLUE),
        ("/AS /Otro", WHITE),
        ("", WHITE),
    ] {
        let image = with_annots(&[format!("{states} {state} >>")], objects());
        assert_eq!(at(&image, 25, 25), expected, "{state}");
    }
}

#[test]
fn rotated_matrix_and_reversed_rect() {
    // La mitad izquierda del Form queda abajo tras girar 90°.
    let half = form(
        "/BBox [0 0 10 20] /Matrix [0 1 -1 0 7 3] /Resources << >>",
        "1 0 0 rg 0 0 5 20 re f",
    );
    for rect in ["10 10 50 30", "50 30 10 10", "10 30 50 10"] {
        let image = with_annots(&[annot(rect, 4, "")], vec![half.clone()]);
        assert_eq!(at(&image, 12, 12), RED, "{rect}");
        assert_eq!(at(&image, 47, 17), RED, "{rect}");
        assert_eq!(at(&image, 30, 25), WHITE, "{rect}");
        assert_eq!(at(&image, 52, 12), WHITE, "{rect}");
    }
}

#[test]
fn what_is_not_shown() {
    let cases = [
        ("/F 2", "Stamp", WHITE),
        ("/F 32", "Stamp", WHITE),
        ("/F 1", "Propio", WHITE),
        ("/F 1", "Stamp", RED),
        ("/F 4", "Stamp", RED),
        ("", "Popup", WHITE),
        ("", "Propio", RED),
    ];
    for (flags, subtype, expected) in cases {
        let body =
            format!("<< /Subtype /{subtype} /Rect [0 0 100 100] /AP << /N 4 0 R >> {flags} >>");
        let image = with_annots(&[body], vec![solid("1 0 0")]);
        assert_eq!(at(&image, 50, 50), expected, "{subtype} {flags}");
    }
}

#[test]
fn hidden_layer_on_the_annotation_or_its_form() {
    let layered = form(
        "/BBox [0 0 10 10] /OC 5 0 R /Resources << >>",
        "1 0 0 rg 0 0 10 10 re f",
    );
    let ocg = b"<< /Type /OCG /Name (a) >>".to_vec();
    for (body, object) in [
        (annot("0 0 100 100", 4, "/OC 5 0 R"), solid("1 0 0")),
        (annot("0 0 100 100", 4, ""), layered),
    ] {
        let page = format!("/Annots [{body}]");
        for (off, expected) in [("5 0 R", WHITE), ("", RED)] {
            let layers = format!("/OCProperties << /OCGs [5 0 R] /D << /OFF [{off}] >> >>");
            let doc = document(&layers, &page, vec![object.clone(), ocg.clone()]);
            assert_eq!(at(&draw(&doc).unwrap(), 50, 50), expected, "{off}");
        }
    }
}

#[test]
fn painted_in_order_over_the_content_with_default_state() {
    // El contenido deja color, matriz y recorte; nada de eso se hereda.
    let content = stream(
        "",
        b"0 1 0 rg 0 0 100 100 re f 0.1 0 0 0.1 0 0 cm 0 0 1 1 re W n",
    );
    let black = form("/BBox [0 0 10 10]", "0 0 10 10 re f");
    let page = format!(
        "/Contents 4 0 R /Annots [{} {}]",
        annot("10 10 60 60", 5, ""),
        annot("40 40 90 90", 6, "")
    );
    let doc = document("", &page, vec![content, black, solid("1 0 0")]);
    let image = draw(&doc).unwrap();
    assert_eq!(at(&image, 20, 20), BLACK);
    assert_eq!(at(&image, 50, 50), RED);
    assert_eq!(at(&image, 80, 80), RED);
    assert_eq!(at(&image, 95, 5), GREEN);
}

#[test]
fn rotated_page_and_no_rotate() {
    let page = |flags: &str| {
        let annot = annot("10 70 50 90", 4, flags);
        let doc = document(
            "",
            &format!("/Rotate 90 /Annots [{annot}]"),
            vec![solid("1 0 0")],
        );
        draw(&doc).unwrap()
    };
    // Girada con la página: el punto (x, y) se ve en (y, 100 - x).
    let turned = page("");
    assert_eq!(at(&turned, 80, 70), RED);
    assert_eq!(at(&turned, 15, 70), WHITE);
    // NoRotate: apaisada, colgando de la esquina (10, 90), que se ve en (90, 90).
    let upright = page("/F 16");
    assert_eq!(at(&upright, 92, 80), RED);
    assert_eq!(at(&upright, 80, 70), WHITE);
}

#[test]
fn malformed_annotations_are_skipped() {
    let recursive = form(
        "/BBox [0 0 10 10] /Resources << /XObject << /S 5 0 R >> >>",
        "/S Do",
    );
    let empty = form("/BBox [0 0 0 10] /Resources << >>", "0 0 10 10 re f");
    let no_box = form("/Resources << >>", "0 0 10 10 re f");
    let items = [
        "null".to_string(),
        "99 0 R".to_string(),
        "7".to_string(),
        "(x)".to_string(),
        "<< /Subtype /Stamp >>".to_string(),
        "<< /Rect [0 0 100 100] /AP << /N 4 0 R >> >>".to_string(),
        "<< /Subtype /Stamp /AP << /N 4 0 R >> >>".to_string(),
        annot("0 0 100", 4, ""),
        annot("0 0 (a) 100", 4, ""),
        annot("20 20 20 100", 4, ""),
        annot("0 0 100 100", 99, ""),
        annot("0 0 100 100", 5, ""),
        annot("0 0 100 100", 5, ""),
        annot("0 0 100 100", 6, ""),
        annot("0 0 100 100", 7, ""),
        "<< /Subtype /Stamp /Rect [0 0 100 100] /AP 3 >>".to_string(),
        "<< /Subtype /Stamp /Rect [0 0 100 100] /AP << /N 3 >> >>".to_string(),
        annot("0 0 100 100", 4, "/F (dos)"),
        annot("10 10 30 30", 4, ""),
    ];
    let array = format!("[{}]", items.join(" ")).into_bytes();
    let objects = vec![solid("1 0 0"), recursive, empty, no_box, array];
    let doc = document("", "/Annots 8 0 R", objects);
    let image = draw(&doc).unwrap();
    assert_eq!(at(&image, 20, 20), RED);
    assert_eq!(at(&image, 60, 60), WHITE);
    for annots in [
        "/Annots 3",
        "/Annots null",
        "/Annots 99 0 R",
        "/Annots << >>",
    ] {
        let image = draw(&document("", annots, Vec::new())).unwrap();
        assert!(image.is_uniform(), "{annots}");
    }
}

/// Apariencias que Teseo no sabe dibujar; las dos primeras pintan algo antes
/// de fallar.
fn unsupported_appearances() -> Vec<(&'static str, Vec<u8>)> {
    let with_font = |font: &str, text: &str| {
        let entries = format!("/BBox [0 0 10 10] /Resources << /Font << /F {font} >> >>");
        form(
            &entries,
            &format!("1 0 0 rg 0 0 10 10 re f BT /F 8 Tf {text} Tj ET"),
        )
    };
    let dingbats = "<< /Type /Font /Subtype /Type1 /BaseFont /ZapfDingbats >>";
    let cid = "<< /Type /Font /Subtype /Type0 /BaseFont /Mincho /Encoding /Identity-H \
               /DescendantFonts [<< /Type /Font /Subtype /CIDFontType0 /BaseFont /Mincho \
               /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 0 >> >>] >>";
    let group = "/BBox [0 0 10 10] /Group << /S /Otro >>";
    let jpx = "/BBox [0 0 10 10] /Resources << /XObject << /I 6 0 R >> >>";
    vec![
        ("código sin figura", with_font(dingbats, "(A)")),
        ("CIDFont sin incrustar", with_font(cid, "<0001>")),
        ("grupo desconocido", form(group, "1 0 0 rg 0 0 10 10 re f")),
        (
            "imagen JPX",
            form(jpx, "1 0 0 rg 0 0 10 10 re f q 10 0 0 10 0 0 cm /I Do Q"),
        ),
    ]
}

#[test]
fn what_is_not_supported_is_skipped_without_a_trace() {
    let jpx = stream(
        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /Filter /JPXDecode \
         /ColorSpace /DeviceRGB /BitsPerComponent 8",
        b"jp2",
    );
    let good = annot("60 60 90 90", 5, "");
    let scene_of = |annots: &str, bad: &[u8]| {
        let page = format!("/Annots [{annots}]");
        let objects = vec![bad.to_vec(), solid("0 0 1"), jpx.clone()];
        let doc = document("", &page, objects);
        build_scene(&doc, &page_info(&doc)).unwrap()
    };
    let mut cases = unsupported_appearances();
    cases.push(("/BM desconocido", solid("1 0 0")));
    for (name, bad) in cases {
        let extra = if name == "/BM desconocido" {
            "/BM /Inventado"
        } else {
            ""
        };
        let bad_annot = annot("10 10 40 40", 4, extra);
        let both = scene_of(&format!("{bad_annot} {good}"), &bad);
        let alone = scene_of(&good, &bad);
        assert!(crate::content::same_scene(&both, &alone), "{name}");
        assert_eq!(both.images.len(), 0, "{name}");
        assert_eq!(both.paths.spans.len(), alone.paths.spans.len(), "{name}");
    }
}

#[test]
fn annotation_blend_mode() {
    let content = stream("", b"0 1 1 rg 0 0 100 100 re f");
    let grouped = form(
        "/BBox [0 0 10 10] /Group << /S /Transparency >> /Resources << >>",
        "1 1 0 rg 0 0 10 10 re f",
    );
    for object in [solid("1 1 0"), grouped] {
        let page = format!(
            "/Contents 4 0 R /Annots [{}]",
            annot("10 10 90 90", 5, "/BM /Multiply")
        );
        let doc = document("", &page, vec![content.clone(), object]);
        assert_eq!(at(&draw(&doc).unwrap(), 50, 50), GREEN);
    }
}

#[test]
fn form_check_marks_are_drawn() {
    // Cada marca, a 80 puntos: se cuenta la tinta que deja.
    let ink = |code: u8| {
        let content = format!("BT /ZaDb 80 Tf 10 10 Td <{code:02x}> Tj ET");
        let font = "<< /Type /Font /Subtype /Type1 /BaseFont /ZapfDingbats >>";
        let entries = format!("/BBox [0 0 100 100] /Resources << /Font << /ZaDb {font} >> >>");
        let widget = "<< /Subtype /Widget /Rect [0 0 100 100] /AP << /N 4 0 R >> >>";
        let image = with_annots(&[widget.to_string()], vec![form(&entries, &content)]);
        let dark = image.rgb.iter().step_by(3).filter(|&&v| v < 128).count();
        (dark, at(&image, 41, 37))
    };
    let area = |code: u8| ink(code).0;
    for code in [0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x48, 0x6c, 0x6e, 0x75] {
        assert!(area(code) > 300, "{code:#x}: {}", area(code));
    }
    for (thin, heavy) in [(0x33, 0x34), (0x35, 0x36), (0x37, 0x38)] {
        assert!(area(thin) < area(heavy), "{thin:#x}");
    }
    assert_eq!(ink(0x6c).1, BLACK);
    assert_eq!(area(b'A'), 0);
}

#[test]
fn text_annotations_never_rotate() {
    let body = "<< /Subtype /Text /Rect [10 70 50 90] /AP << /N 4 0 R >> >>";
    let page = format!("/Rotate 90 /Annots [{body}]");
    let image = draw(&document("", &page, vec![solid("1 0 0")])).unwrap();
    assert_eq!(at(&image, 92, 80), RED);
    assert_eq!(at(&image, 80, 70), WHITE);
}

#[test]
fn empty_appearance_adds_nothing() {
    let empty = form("/BBox [0 0 10 10] /Resources << >>", "/Tx BMC EMC");
    let page = format!(
        "/Group << /S /Transparency >> /Annots [{}]",
        annot("0 0 100 100", 4, "")
    );
    let doc = document("", &page, vec![empty]);
    let page = page_info(&doc);
    let scene = build_scene(&doc, &page).unwrap();
    assert_eq!((scene.nodes.len(), scene.nodes[0].ops.len()), (1, 0));
    assert!(scene.nodes[0].group.is_some());
    assert!(!super::adds_ink(&doc, &page).unwrap());
}

#[test]
fn only_so_many_entries_are_examined() {
    for (nulls, expected) in [(MAX_ANNOTATIONS - 1, RED), (MAX_ANNOTATIONS, WHITE)] {
        let mut items = vec!["null".to_string(); nulls];
        items.push(annot("0 0 100 100", 4, ""));
        let image = with_annots(&items, vec![solid("1 0 0")]);
        assert_eq!(at(&image, 50, 50), expected, "{nulls}");
    }
}

#[test]
fn outside_the_page_group() {
    // En un grupo con supresión, la anotación a medias taparía el rojo.
    let content = stream("", b"1 0 0 rg 0 0 100 100 re f");
    let half = form(
        "/BBox [0 0 10 10] /Resources << /ExtGState << /G << /ca 0.5 >> >> >>",
        "/G gs 0 0 1 rg 0 0 10 10 re f",
    );
    let page = format!(
        "/Group << /S /Transparency /K true >> /Contents 4 0 R /Annots [{}]",
        annot("0 0 100 100", 5, "")
    );
    let doc = document("", &page, vec![content, half]);
    let [r, g, b] = at(&draw(&doc).unwrap(), 50, 50);
    assert!(
        r.abs_diff(128) <= 1 && g == 0 && b.abs_diff(128) <= 1,
        "{r} {g} {b}"
    );
}

#[test]
fn parallel_scene_has_them_too() {
    let content = stream("", "0 1 0 rg 0 0 1 1 re f\n".repeat(400).as_bytes());
    let page = format!("/Contents 4 0 R /Annots [{}]", annot("10 10 90 90", 5, ""));
    let doc = document("", &page, vec![content, solid("1 0 0")]);
    let page = page_info(&doc);
    let options = ParallelOptions {
        threads: 4,
        chunk_bytes: 512,
    };
    let scene = build_scene_with_options(&doc, &page, options).unwrap();
    let image = render(&scene, &View::new(&page, 100), &Options::default()).unwrap();
    assert_eq!(at(&image, 50, 50), RED);
}

/// Flate sin comprimir, para pasar del tamaño de las rutas en flujo.
fn zlib_stored(input: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let count = input.len().div_ceil(65_535);
    for (i, block) in input.chunks(65_535).enumerate() {
        let len = block.len() as u16;
        out.push(u8::from(i + 1 == count));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in input {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

#[test]
fn streaming_paths_give_way() {
    let line = "0 1 0 rg 49 49 3 3 re f\n";
    let content = line.repeat((33 << 20) / line.len());
    let content = stream("/Filter /FlateDecode", &zlib_stored(content.as_bytes()));
    let with = format!("/Contents 4 0 R /Annots [{}]", annot("40 40 60 60", 5, ""));
    for (entries, expected) in [("/Contents 4 0 R", GREEN), (with.as_str(), RED)] {
        let doc = document("", entries, vec![content.clone(), solid("1 0 0")]);
        let page = page_info(&doc);
        let view = View::new(&page, 100);
        let streamed = render_page_streaming(&doc, &page, &view).unwrap();
        assert_eq!(streamed.is_none(), expected == RED, "{entries}");
        let image = streamed.unwrap_or_else(|| draw(&doc).unwrap());
        assert_eq!(at(&image, 50, 50), expected, "{entries}");
    }
}
