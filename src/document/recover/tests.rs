use crate::content::build_scene;
use crate::document::Document;
use crate::geom::Matrix;
use crate::pages::PageTree;
use crate::render::{self, Mode, Options};
use crate::syntax::{Obj, ObjRef};
use crate::view::View;

const CATALOG: &str = "<< /Type /Catalog /Pages 2 0 R >>";
const PAGES: &str = "<< /Type /Pages /Kids [3 0 R] /Count 1 >>";
const PAGE: &str = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>";

/// Los objetos seguidos, sin xref, y dónde empieza cada uno.
fn bodies(objects: &[&str]) -> (String, Vec<usize>) {
    let mut out = "%PDF-1.7\n".to_string();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    (out, offsets)
}

fn classic(objects: &[&str], free_generation: u32, shift: usize) -> Vec<u8> {
    let (mut out, offsets) = bodies(objects);
    let xref = out.len();
    out += &format!("xref\n0 {}\n", objects.len() + 1);
    out += &format!("0000000000 {free_generation} f \n");
    for offset in offsets {
        out += &format!("{:010} 00000 n \n", offset + shift);
    }
    out += &format!("trailer\n<< /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    out.into_bytes()
}

fn stream(length: &str, data: &str, end: &str) -> String {
    format!("<< {length} >>\nstream\n{data}\n{end}")
}

fn open(bytes: Vec<u8>) -> Document {
    Document::from_bytes(bytes).expect("el documento se abre")
}

fn data_of(doc: &Document, num: u32) -> Vec<u8> {
    let Obj::Stream(s) = doc.resolve(ObjRef { num, r#gen: 0 }).unwrap() else {
        panic!("el objeto {num} no es un flujo");
    };
    doc.stream_data_vec(&s).unwrap()
}

/// Operaciones que pinta la primera página.
fn painted(bytes: Vec<u8>) -> usize {
    let doc = open(bytes);
    let tree = PageTree::open(&doc).unwrap();
    assert_eq!(tree.len(), 1);
    let page = tree.page(&doc, 1).unwrap();
    let scene = build_scene(&doc, &page).unwrap();
    scene.nodes.iter().map(|node| node.ops.len()).sum()
}

fn one_page(content: &str) -> Vec<u8> {
    let body = stream(&format!("/Length {}", content.len()), content, "endstream");
    classic(&[CATALOG, PAGES, PAGE, &body], 65535, 0)
}

const SQUARE: &str = "10 10 50 50 re f";

#[test]
fn huge_free_generation_is_not_an_error() {
    let body = stream("/Length 16", SQUARE, "endstream");
    let doc = open(classic(&[CATALOG, PAGES, PAGE, &body], 65536, 0));
    assert!(!doc.lenient);
}

#[test]
fn missing_or_wrong_startxref_rebuilds_the_index() {
    let body = stream("/Length 16", SQUARE, "endstream");
    let (mut text, _) = bodies(&[CATALOG, PAGES, PAGE, &body]);
    text += "trailer << /Root 1 0 R >>\n";
    assert_eq!(painted(text.clone().into_bytes()), 1);
    text += "startxref\n999999\n%%EOF";
    assert_eq!(painted(text.into_bytes()), 1);
}

#[test]
fn shifted_offsets_are_repaired_when_an_object_is_read() {
    let body = stream("/Length 16", SQUARE, "endstream");
    assert_eq!(
        painted(classic(&[CATALOG, PAGES, PAGE, &body], 65535, 3)),
        1
    );
}

#[test]
fn catalog_is_found_without_trailer_and_last_definition_wins() {
    let (mut text, _) = bodies(&[CATALOG, PAGES, PAGE, "(vieja)"]);
    text += "4 0 obj\n(nueva)\nendobj\n";
    let doc = open(text.into_bytes());
    let obj = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
    assert_eq!(obj.as_str(), Some(&b"nueva"[..]));
}

#[test]
fn headers_inside_stream_data_are_ignored() {
    let body = stream("/Length 30", "1 0 obj (otro) endobj ........", "endstream");
    let (text, _) = bodies(&[CATALOG, PAGES, PAGE, &body]);
    assert!(PageTree::open(&open(text.into_bytes())).is_ok());
}

#[test]
fn packed_objects_are_recovered() {
    let packed = format!("1 0 2 {} {CATALOG}\n{PAGES}", CATALOG.len() + 1);
    let first = packed.find("<<").unwrap();
    let text = format!(
        "%PDF-1.7\n9 0 obj\n<< /Type /ObjStm /N 2 /First {first} /Length {} >>\nstream\n{packed}\nendstream\nendobj\n",
        packed.len()
    );
    let doc = open(text.into_bytes());
    assert!(PageTree::open(&doc).is_ok());
}

#[test]
fn bad_length_reads_up_to_endstream() {
    for length in ["/Length 0", "/Length 9999", "/Nada 1", "/Length 77 0 R"] {
        let body = stream(length, SQUARE, "endstream");
        let doc = open(classic(&[CATALOG, PAGES, PAGE, &body], 65535, 0));
        assert_eq!(data_of(&doc, 4), SQUARE.as_bytes(), "{length}");
    }
}

#[test]
fn stream_without_endstream_ends_at_endobj() {
    let body = stream("/Length 4", SQUARE, "");
    let doc = open(classic(&[CATALOG, PAGES, PAGE, &body], 65535, 0));
    assert!(data_of(&doc, 4).starts_with(SQUARE.as_bytes()));
}

#[test]
fn number_glued_to_endobj() {
    let (mut text, _) = bodies(&[CATALOG, PAGES, PAGE]);
    text += "4 0 obj\n59endobj\n";
    let doc = open(text.into_bytes());
    let obj = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
    assert_eq!(obj.as_i64(), Some(59));
}

#[test]
fn bad_operators_do_nothing_and_the_page_goes_on() {
    for bad in [
        "/F1 Tf",
        "SCN",
        "1 2 cm",
        "/No Do",
        "] >> )",
        "BDC EMC",
        "[(a) x 3] TJ",
        "<zz>",
    ] {
        assert_eq!(painted(one_page(&format!("{bad}\n{SQUARE}"))), 1, "{bad}");
    }
}

#[test]
fn missing_count_and_media_box() {
    let body = stream("/Length 16", SQUARE, "endstream");
    let pages = "<< /Type /Pages /Kids [3 0 R] >>";
    let page = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 0 0] /Contents 4 0 R >>";
    let bytes = classic(&[CATALOG, pages, page, &body], 65535, 0);
    let doc = open(bytes);
    let tree = PageTree::open(&doc).unwrap();
    assert_eq!(tree.len(), 1);
    let media = tree.page(&doc, 1).unwrap().media_box;
    assert_eq!((media.width(), media.height()), (612.0, 792.0));
}

#[test]
fn table_numbered_from_one() {
    let body = stream("/Length 16", SQUARE, "endstream");
    let bytes = classic(&[CATALOG, PAGES, PAGE, &body], 65535, 0);
    let text = String::from_utf8(bytes).unwrap();
    let doc = open(text.replace("xref\n0 5", "xref\n1 5").into_bytes());
    assert_eq!(data_of(&doc, 4), SQUARE.as_bytes());
    assert!(!doc.lenient);
}

#[test]
fn huge_generation_in_a_used_entry_rebuilds_the_index() {
    let body = stream("/Length 16", SQUARE, "endstream");
    let bytes = classic(&[CATALOG, PAGES, PAGE, &body], 65535, 0);
    let text = String::from_utf8(bytes).unwrap();
    let text = text.replacen("00000 n", "65536 n", 1);
    assert_eq!(painted(text.into_bytes()), 1);
}

/// Color del centro de la primera página, de 100×100.
fn center(doc: &Document) -> [u8; 3] {
    let tree = PageTree::open(doc).unwrap();
    let page = tree.page(doc, 1).unwrap();
    let scene = build_scene(doc, &page).unwrap();
    let view = View {
        width: 100,
        height: 100,
        page_to_pixel: Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 100.0),
    };
    let options = Options { mode: Mode::Fast };
    let image = render::render(&scene, &view, &options).unwrap();
    let i = (50 * 100 + 50) * 3;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

const RED_PAGE: &str = "1 0 0 rg 0 0 100 100 re f";
const RED: [u8; 3] = [255, 0, 0];

#[test]
fn a_searched_stream_end_is_remembered() {
    // Sin memoria, el presupuesto de búsqueda se acaba a la quinta lectura.
    let data = format!("{RED_PAGE}{}", " q Q".repeat(100_000));
    let body = stream("/Nada 1", &data, "endstream");
    let doc = open(classic(&[CATALOG, PAGES, PAGE, &body], 65535, 0));
    for _ in 0..30 {
        assert_eq!(center(&doc), RED);
    }
}

#[test]
fn an_attached_pdf_does_not_replace_objects() {
    let inner = "5 0 obj\n<< >>\nstream\nabc\nendstream\nendobj\n\
                 4 0 obj\n<< /Length 20 >>\nstream\n0 g 0 0 100 100 re f\nendstream\nendobj\n";
    let body = stream(
        &format!("/Length {}", RED_PAGE.len()),
        RED_PAGE,
        "endstream",
    );
    let attached = stream(&format!("/Length {}", inner.len()), inner, "endstream");
    let (text, _) = bodies(&[CATALOG, PAGES, PAGE, &body, &attached]);
    assert_eq!(center(&open(text.into_bytes())), RED);
}

#[test]
fn a_stream_without_endstream_does_not_swallow_the_next_objects() {
    let (mut text, _) = bodies(&[CATALOG, PAGES, PAGE]);
    text += "9 0 obj\n<< >>\nstream\nxx\nendobj\n";
    text += &format!("4 0 obj\n<< /Length 25 >>\nstream\n{RED_PAGE}\nendstream\nendobj\n");
    assert_eq!(center(&open(text.into_bytes())), RED);
}

#[test]
fn headers_in_strings_and_comments_are_not_objects() {
    let body = stream(
        &format!("/Length {}", RED_PAGE.len()),
        RED_PAGE,
        "endstream",
    );
    let string = "(4 0 obj << >> endobj \\) 3 0 obj null)";
    let (mut text, _) = bodies(&[CATALOG, PAGES, PAGE, &body, string]);
    text += "% 3 0 obj null endobj\n";
    assert_eq!(center(&open(text.into_bytes())), RED);
}

#[test]
fn an_object_freed_by_the_xref_stays_free() {
    let body = stream("/Length 16", SQUARE, "endstream");
    let (mut out, offsets) = bodies(&[CATALOG, PAGES, PAGE, &body, "(borrado)"]);
    let xref = out.len();
    out += "xref\n0 6\n0000000000 65535 f \n";
    for (i, offset) in offsets.iter().enumerate() {
        match i {
            4 => out += "0000000000 00001 f \n",
            // El contenido mal apuntado obliga a reconstruir.
            3 => out += &format!("{:010} 00000 n \n", offset + 3),
            _ => out += &format!("{offset:010} 00000 n \n"),
        }
    }
    out += &format!("trailer\n<< /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    let doc = open(out.into_bytes());
    assert_eq!(data_of(&doc, 4), SQUARE.as_bytes());
    let repaired = doc.repaired().expect("índice reconstruido");
    let obj = repaired.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    assert!(matches!(obj, Obj::Null));
}

#[test]
fn an_end_of_stream_is_not_searched_far_away() {
    let ends = |data: &str| super::ends_stream(data.as_bytes(), 0);
    assert!(ends("endstream") && ends("\r\n endstream\n"));
    assert!(!ends(&format!("{}endstream", " ".repeat(200))));
    assert!(!ends("% nota\nendstream"));
}

/// Un adjunto sin `/Length` que valga, al final de una página roja.
fn with_attached(inner: &str) -> Vec<u8> {
    let length = format!("/Length {}", RED_PAGE.len());
    let body = stream(&length, RED_PAGE, "endstream");
    let attached = stream("/Length 9 0 R", inner, "endstream");
    let (text, _) = bodies(&[CATALOG, PAGES, PAGE, &body, &attached]);
    text.into_bytes()
}

#[test]
fn an_attached_pdf_of_indirect_length_does_not_replace_objects() {
    let black = "0 g 0 0 100 100 re f";
    let content = stream("/Length 20", black, "endstream");
    let inner = format!("%PDF-1.4\n1 0 obj\n<< >>\nendobj\n4 0 obj\n{content}\nendobj\n%%EOF");
    assert_eq!(center(&open(with_attached(&inner))), RED);
    // Sin ser un PDF entero: la cabecera está dentro de un flujo que se cierra.
    let inner = "x\n4 0 obj\nnull\nendobj";
    assert_eq!(center(&open(with_attached(inner))), RED);
}

#[test]
fn an_attached_pdf_without_end_does_not_reach_the_next_one() {
    let black = "0 g 0 0 100 100 re f";
    let length = format!("/Length {}", RED_PAGE.len());
    let first = stream("/Length 9 0 R", "%PDF-1.4\ncortado", "endstream");
    let body = stream(&length, RED_PAGE, "endstream");
    let second = stream("/Length 9 0 R", "%PDF-1.4\n%%EOF", "endstream");
    let (text, _) = bodies(&[CATALOG, PAGES, PAGE, black, &first, &second]);
    // La página, entre los dos adjuntos.
    let at = text.find("6 0 obj").unwrap();
    let text = format!("{}4 0 obj\n{body}\nendobj\n{}", &text[..at], &text[at..]);
    assert_eq!(center(&open(text.into_bytes())), RED);
}

#[test]
fn an_update_that_frees_object_one_is_not_renumbered() {
    let (mut out, offsets) = bodies(&["(uno)", "(dos)", "<< /Type /Catalog >>"]);
    let base = out.len();
    out += "xref\n0 4\n0000000000 65535 f \n";
    for offset in offsets {
        out += &format!("{offset:010} 00000 n \n");
    }
    out += &format!("trailer\n<< /Root 3 0 R >>\nstartxref\n{base}\n%%EOF\n");
    let new = out.len();
    out += "2 0 obj\n(nuevo)\nendobj\n";
    let update = out.len();
    out += &format!("xref\n1 2\n0000000000 65535 f \n{new:010} 00000 n \n");
    out += &format!("trailer\n<< /Root 3 0 R /Prev {base} >>\nstartxref\n{update}\n%%EOF\n");
    let doc = open(out.into_bytes());
    let get = |num| doc.resolve(ObjRef { num, r#gen: 0 }).unwrap();
    assert_eq!(get(1), Obj::Null);
    assert!(matches!(get(2), Obj::Str(s) if s.as_ref() == b"nuevo"));
}
