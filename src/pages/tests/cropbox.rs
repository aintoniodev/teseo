//! `/CropBox`: herencia, casos mal formados, vista y rutas rápidas.

use super::*;
use crate::geom::Point;
use crate::view::{View, page_size_pt};

fn page_of(page_entries: &str, extra: &[&str]) -> PageInfo {
    let mut nodes = vec![
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [10 20 310 420] >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R {page_entries} >>"),
    ];
    nodes.extend(extra.iter().map(|s| s.to_string()));
    let nodes: Vec<&str> = nodes.iter().map(String::as_str).collect();
    let (doc, tree) = hand_tree(&nodes);
    assert_all_match(&doc, &tree);
    tree.page(&doc, 1).unwrap()
}

const MEDIA: (f64, f64, f64, f64) = (10.0, 20.0, 310.0, 420.0);

fn rect(r: (f64, f64, f64, f64)) -> Rect {
    Rect::new(r.0, r.1, r.2, r.3)
}

#[test]
fn crop_box_is_clamped_and_accepts_any_corner_order() {
    for (entry, expected) in [
        ("/CropBox [40 50 140 250]", (40.0, 50.0, 140.0, 250.0)),
        ("/CropBox [140 250 40 50]", (40.0, 50.0, 140.0, 250.0)),
        ("/CropBox [-5 100.5 200 999]", (10.0, 100.5, 200.0, 420.0)),
        ("/CropBox [0 0 1000 1000]", MEDIA),
        ("", MEDIA),
        ("/CropBox null", MEDIA),
    ] {
        let page = page_of(entry, &[]);
        assert_eq!(page.crop_box, rect(expected), "{entry}");
        assert_eq!(page.media_box, rect(MEDIA), "{entry}");
    }
}

#[test]
fn unusable_crop_box_falls_back_to_media_box() {
    for entry in [
        "/CropBox [40 50 40 250]",
        "/CropBox [400 500 600 700]",
        "/CropBox [310 20 500 420]",
        "/CropBox [40 50 140]",
        "/CropBox [40 50 140 250 1]",
        "/CropBox [40 50 /x 250]",
        "/CropBox (40 50 140 250)",
        "/CropBox 40",
    ] {
        assert_eq!(page_of(entry, &[]).crop_box, rect(MEDIA), "{entry}");
    }
}

#[test]
fn indirect_crop_box_and_numbers_are_resolved() {
    let page = page_of("/CropBox 4 0 R", &["[5 0 R 50 140 250]", "40"]);
    assert_eq!(page.crop_box, rect((40.0, 50.0, 140.0, 250.0)));
    assert_eq!(page_of("/CropBox 99 0 R", &[]).crop_box, rect(MEDIA));
    // Una referencia que no se puede leer no tumba la página.
    for broken in [["4 0 R", "40"], ["[5 0 R 50 140 250]", "5 0 R"]] {
        let page = page_of("/CropBox 4 0 R", &broken);
        assert_eq!(page.crop_box, rect(MEDIA), "{broken:?}");
    }
}

#[test]
fn crop_box_is_inherited_and_the_page_can_replace_it() {
    let (doc, tree) = hand_tree(&[
        "<< /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 /MediaBox [0 0 100 100] /CropBox [1 2 30 40] >>",
        "<< >>",
        "<< /CropBox null >>",
        "<< /CropBox [5 5 9 9] >>",
        "<< /CropBox [0] >>",
    ]);
    assert_all_match(&doc, &tree);
    let boxes: Vec<Rect> = (1..=4)
        .map(|n| tree.page(&doc, n).unwrap().crop_box)
        .collect();
    let inherited = rect((1.0, 2.0, 30.0, 40.0));
    let media = rect((0.0, 0.0, 100.0, 100.0));
    assert_eq!(
        boxes,
        [inherited, inherited, rect((5.0, 5.0, 9.0, 9.0)), media]
    );
}

/// La CropBox de 100x200 llena la imagen en los cuatro giros, con `/UserUnit`.
#[test]
fn view_frames_the_crop_box_with_rotation_and_user_unit() {
    for (rotate, size, origin_corner) in [
        (0, (200.0, 400.0), Point::new(40.0, 250.0)),
        (90, (400.0, 200.0), Point::new(40.0, 50.0)),
        (180, (200.0, 400.0), Point::new(140.0, 50.0)),
        (270, (400.0, 200.0), Point::new(140.0, 250.0)),
        (-90, (400.0, 200.0), Point::new(140.0, 250.0)),
    ] {
        let entries = format!("/CropBox [40 50 140 250] /UserUnit 2 /Rotate {rotate}");
        let page = page_of(&entries, &[]);
        assert_eq!(page_size_pt(&page), size, "Rotate {rotate}");
        let view = View::new(&page, 400);
        let corner = view.page_to_pixel.apply(origin_corner);
        assert_eq!(corner, Point::new(0.0, 0.0), "Rotate {rotate}");
        let opposite = Point::new(180.0 - origin_corner.x, 300.0 - origin_corner.y);
        let far = view.page_to_pixel.apply(opposite);
        let limit = Point::new(f64::from(view.width), f64::from(view.height));
        assert_eq!(far, limit, "Rotate {rotate}");
    }
}

/// Cadena en object streams con CropBox en nodos lejanos y en hojas.
#[test]
fn chain_index_inherits_the_crop_box() {
    let count = 300usize;
    let (nodes, pages, resources) = shuffled_chain_numbers(count);
    let specs = chain_specs(count, &nodes, &pages, resources, |specs| {
        let mut add = |num: u32, entry: &str| {
            let spec = specs.iter_mut().find(|s| s.num == num).unwrap();
            spec.body = spec.body.replacen("<<", &format!("<< {entry}"), 1);
        };
        add(nodes[20], "/CropBox [0 0 50 70]");
        add(nodes[180], "/CropBox[0 0 80 90]");
        add(pages[30], "/CropBox [1 1 2 2]");
        add(pages[31], "/CropBox [1 1]");
    });
    let (doc, mut tree) = chain_document(specs);
    assert!(force_chain(&doc, &mut tree), "la ruta de cadena se usa");
    assert_chain_matches_plain(&doc, &tree, count);
    let crop = |n| tree.page(&doc, n).unwrap().crop_box;
    assert_eq!(crop(1), rect((0.0, 0.0, 500.0, 600.0)));
    assert_eq!(crop(21), rect((0.0, 0.0, 50.0, 70.0)));
    assert_eq!(crop(31), rect((1.0, 1.0, 2.0, 2.0)));
    assert_eq!(crop(32), tree.page(&doc, 32).unwrap().media_box);
    assert_eq!(crop(300), rect((0.0, 0.0, 80.0, 90.0)));
}

/// El índice de object streams guarda la CropBox directa de un nodo y cede
/// el nodo al camino general si no lo es.
#[test]
fn stream_index_keeps_or_defers_the_crop_box() {
    for (crop, stored) in [("[1 2 30 40]", true), ("6 0 R", false), ("[1 2]", false)] {
        let node = format!("<< /Type /Pages /Kids [4 0 R] /Count 1 /CropBox {crop} >>");
        let built = build_stream_pdf(&[
            spec(1, "<< /Type /Catalog /Pages 2 0 R >>", Place::Direct),
            spec(
                2,
                "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 60 70] >>",
                Place::Direct,
            ),
            spec(3, &node, Place::Stream(0)),
            spec(4, "<< /Type /Page /Parent 3 0 R >>", Place::Stream(0)),
            spec(6, "[1 2 30 40]", Place::Direct),
        ]);
        let doc = Document::from_bytes(built.bytes).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        let index = PageIndex::build(&doc).expect("índice");
        let kept = match index.lookup(3) {
            Some(Indexed::Node(node)) => node.attrs.and_then(|a| a.crop).is_some(),
            _ => false,
        };
        assert_eq!(kept, stored, "{crop}");
        check_both_paths(&doc, &tree, 1).unwrap();
    }
}
