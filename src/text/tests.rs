//! Pruebas con PDFs construidos aquí: las cajas se comparan con la tinta que
//! dibuja el motor.

use super::{PageText, page_text, search};
use crate::content::build_scene;
use crate::document::Document;
use crate::pages::{PageInfo, PageTree};
use crate::render::{Options, render};
use crate::view::View;

fn classic(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    let size = objects.len() + 1;
    let tail = format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    out.extend_from_slice(tail.as_bytes());
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\nendstream");
    body
}

/// Página de 200 × 200 con la fuente `F1` como objeto 5 y los `fonts` desde él.
fn pdf(page_extra: &str, content: &str, fonts: Vec<Vec<u8>>) -> Vec<u8> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] {page_extra} \
             /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
    ];
    objects.extend(fonts);
    classic(&objects)
}

fn open(bytes: Vec<u8>) -> (Document, PageInfo) {
    let doc = Document::from_bytes(bytes).unwrap();
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    (doc, page)
}

fn extract(bytes: Vec<u8>) -> PageText {
    let (doc, page) = open(bytes);
    page_text(&doc, &page).unwrap()
}

// ------------------------------------------------------------ fuente de prueba

fn be16(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&(v as u16).to_be_bytes());
}

fn words(values: &[i32]) -> Vec<u8> {
    let mut out = Vec::new();
    values.iter().for_each(|&v| be16(&mut out, v));
    out
}

/// Glifo simple: la caja de (50, 0) a (550, 700).
fn glyph_box() -> Vec<u8> {
    let (x, y, w, h) = (50, 0, 500, 700);
    let mut g = words(&[1, x, y, x + w, y + h, 3, 0]);
    g.extend_from_slice(&[1; 4]);
    g.extend(words(&[x, w, 0, -w]));
    g.extend(words(&[y, 0, h, 0]));
    g
}

/// TrueType con `count` glifos de caja, de avance 600, y una `cmap` de Unicode
/// que lleva `A`, `B`... a los glifos 1, 2...
fn test_font(count: usize) -> Vec<u8> {
    let mut glyphs = vec![Vec::new()];
    glyphs.extend((0..count).map(|_| glyph_box()));
    let mut head = vec![0; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[51] = 1;
    let mut maxp = vec![0; 6];
    maxp[5] = glyphs.len() as u8;
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    loca.extend_from_slice(&0u32.to_be_bytes());
    for g in &glyphs {
        glyf.extend_from_slice(g);
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
    }
    let gids: Vec<i32> = (1..=count as i32).collect();
    let mut format6 = words(&[6, 10 + 2 * count as i32, 0, 0x41, count as i32]);
    format6.extend(words(&gids));
    let mut cmap = words(&[0, 1, 3, 1]);
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend(format6);
    let mut hhea = vec![0; 36];
    hhea[35] = glyphs.len() as u8;
    let hmtx: Vec<i32> = (0..glyphs.len()).flat_map(|_| [600, 0]).collect();
    let tables: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", words(&hmtx)),
        (b"loca", loca),
        (b"maxp", maxp),
    ];
    let mut out = vec![0, 1, 0, 0];
    out.extend(words(&[tables.len() as i32, 0, 0, 0]));
    let mut offset = 12 + 16 * tables.len();
    for (tag, body) in &tables {
        out.extend_from_slice(*tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        offset += body.len();
    }
    tables.iter().for_each(|t| out.extend_from_slice(&t.1));
    out
}

fn descriptor(file: usize) -> Vec<u8> {
    format!(
        "<< /Type /FontDescriptor /FontName /Test /Flags 32 /FontBBox [0 0 600 700] \
         /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 {file} 0 R >>"
    )
    .into_bytes()
}

/// Fuente TrueType simple con los objetos 5 a 7.
fn simple_font(extra: &str) -> Vec<Vec<u8>> {
    let widths = std::iter::once("300".to_string())
        .chain((33..=255).map(|_| "600".to_string()))
        .collect::<Vec<_>>()
        .join(" ");
    vec![
        format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /Test /FirstChar 32 /LastChar 255 \
             /Widths [{widths}] /FontDescriptor 6 0 R {extra} >>"
        )
        .into_bytes(),
        descriptor(7),
        stream("", &test_font(8)),
    ]
}

/// Fuente Type 0 con `Identity-H` y el `ToUnicode` dado: objetos 5 a 9.
fn composite_font(to_unicode: &str) -> Vec<Vec<u8>> {
    vec![
        b"<< /Type /Font /Subtype /Type0 /BaseFont /Test /Encoding /Identity-H \
          /DescendantFonts [6 0 R] /ToUnicode 8 0 R >>"
            .to_vec(),
        b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Test /FontDescriptor 7 0 R \
          /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
          /DW 600 /CIDToGIDMap /Identity >>"
            .to_vec(),
        descriptor(9),
        stream("", to_unicode.as_bytes()),
        stream("", &test_font(8)),
    ]
}

/// Comprueba que cada caja envuelve la tinta de su glifo: toda la tinta está
/// dentro de alguna caja y cada carácter con glifo tiene tinta dentro.
fn assert_boxes_cover_ink(bytes: Vec<u8>, text: &PageText, skip: &[char]) {
    let (doc, page) = open(bytes);
    let side = 400u32;
    let scene = build_scene(&doc, &page).unwrap();
    let view = View::new(&page, side);
    let image = render(&scene, &view, &Options::default()).unwrap();
    let k = f64::from(side) / text.width.max(text.height);
    let margin = 1.5;
    let inside = |x: f64, y: f64, r: &crate::geom::Rect| {
        x >= r.x0() * k - margin
            && x <= r.x1() * k + margin
            && y >= r.y0() * k - margin
            && y <= r.y1() * k + margin
    };
    let boxes: Vec<_> = text.chars.iter().filter(|c| !c.synthetic).collect();
    let mut ink_per_box = vec![0usize; boxes.len()];
    let mut total = 0;
    for y in 0..image.height {
        for x in 0..image.width {
            let at = (y * image.width + x) as usize * 3;
            if image.rgb[at] > 128 {
                continue;
            }
            total += 1;
            let (px, py) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let mut covered = false;
            for (i, c) in boxes.iter().enumerate() {
                if inside(px, py, &c.rect) {
                    ink_per_box[i] += 1;
                    covered = true;
                }
            }
            assert!(covered, "tinta fuera de toda caja en ({x}, {y})");
        }
    }
    assert!(total > 50, "no hay tinta: {total}");
    for (c, ink) in boxes.iter().zip(&ink_per_box) {
        if !skip.contains(&c.ch) {
            assert!(*ink > 10, "la caja de {:?} no cubre tinta ({ink})", c.ch);
        }
    }
}

// ------------------------------------------------------------------- pruebas

#[test]
fn simple_font_with_winansi_and_differences() {
    // El código 200 es `È` en WinAnsi y `A` por `Differences`; 201 pasa a `B`.
    let encoding = "/Encoding << /Type /Encoding /BaseEncoding /WinAnsiEncoding \
                    /Differences [200 /A /B] >>";
    let content = "BT /F1 20 Tf 20 100 Td (\\310\\311C) Tj ET";
    let bytes = pdf("", content, simple_font(encoding));
    let text = extract(bytes.clone());
    assert_eq!(text.text(), "ABC");
    assert_boxes_cover_ink(bytes, &text, &[]);
    let first = &text.chars[0].rect;
    assert!((first.x0() - 20.0).abs() < 0.5, "{first:?}");
    assert!((first.x1() - 32.0).abs() < 0.5, "{first:?}");
}

#[test]
fn glyph_names_cover_ligatures_and_extra_names() {
    let encoding = "/Encoding << /BaseEncoding /WinAnsiEncoding \
                    /Differences [65 /Euro /fi /Omega /afii10017 /f_f_l /a.alt] >>";
    let font = vec![
        format!("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica {encoding} >>").into_bytes(),
    ];
    let content = "BT /F1 12 Tf 10 100 Td (ABCDEF) Tj ET";
    let text = extract(pdf("", content, font));
    assert_eq!(text.text(), "€fiΩАffla");
    // La ligadura reparte la caja del glifo entre sus letras.
    let (f, i) = (&text.chars[1].rect, &text.chars[2].rect);
    assert!((f.x1() - i.x0()).abs() < 1e-6 && f.x0() < i.x0());
}

#[test]
fn type0_identity_with_tounicode_bfrange() {
    let cmap = "begincmap 1 begincodespacerange <0000> <FFFF> endcodespacerange \
                1 beginbfrange <0001> <0003> <0061> endbfrange \
                1 beginbfchar <0004> <0064> endbfchar \
                1 beginbfrange <0005> <0006> [<0065> <00660069>] endbfrange endcmap";
    let content = "BT /F1 16 Tf 10 50 Td <000100020003000400050006> Tj ET";
    let bytes = pdf("", content, composite_font(cmap));
    let text = extract(bytes.clone());
    assert_eq!(text.text(), "abcdefi");
    assert_boxes_cover_ink(bytes, &text, &[]);
    // 16 pt con avance de 0,6 em: 9,6 pt por código.
    let third = &text.chars[2].rect;
    assert!((third.x0() - (10.0 + 2.0 * 9.6)).abs() < 0.5, "{third:?}");
}

#[test]
fn type0_without_tounicode_uses_the_embedded_cmap() {
    let content = "BT /F1 16 Tf 10 50 Td <00010002> Tj ET";
    let text = extract(pdf("", content, composite_font("")));
    assert_eq!(text.text(), "AB");
}

#[test]
fn rotated_text_with_tz_tc_tw_and_tj() {
    let content = "BT /F1 20 Tf 0.866 0.5 -0.5 0.866 60 40 Tm 150 Tz 2 Tc 10 Tw \
                   [(AB) -500 (C D)] TJ ET";
    let bytes = pdf("", content, simple_font("/Encoding /WinAnsiEncoding"));
    let text = extract(bytes.clone());
    assert_eq!(text.text(), "AB C D");
    assert!(text.chars[2].synthetic);
    assert_boxes_cover_ink(bytes.clone(), &text, &[' ']);
    // La segunda letra empieza una anchura de glifo (0,6 em × 20 × 1,5 más `Tc`
    // escalado) más allá de la primera, sobre la línea inclinada 30°.
    let (a, b) = (&text.chars[0].rect, &text.chars[1].rect);
    let step = (b.x0() - a.x0()) / 0.866;
    assert!((step - (0.6 * 20.0 + 2.0) * 1.5).abs() < 0.8, "{step}");
}

#[test]
fn page_rotation_is_applied() {
    let content = "BT /F1 20 Tf 20 100 Td (AB) Tj ET";
    let font = simple_font("/Encoding /WinAnsiEncoding");
    let plain = extract(pdf("", content, font.clone()));
    let rotated = extract(pdf("/Rotate 90", content, font));
    // Con 90° la `y` del PDF pasa a `x` y la `x` a `y`.
    let (a, b) = (&plain.chars[0].rect, &rotated.chars[0].rect);
    assert!((a.x0() - 20.0).abs() < 0.5);
    // La base (y = 100) pasa a x = 100; la caja baja 0,2 em por debajo de ella.
    assert!(
        (b.x0() - 96.0).abs() < 0.5 && (b.x1() - 116.0).abs() < 0.5,
        "{b:?}"
    );
    assert!((b.y0() - 20.0).abs() < 0.5, "{b:?}");
}

#[test]
fn ligature_from_tounicode_splits_into_letters() {
    let to_unicode = stream("", b"1 beginbfchar <41> <FB01> endbfchar");
    let mut font = simple_font("/Encoding /WinAnsiEncoding /ToUnicode 8 0 R");
    font.push(to_unicode);
    let content = "BT /F1 20 Td 20 100 Td /F1 20 Tf (AB) Tj ET";
    let text = extract(pdf("", content, font));
    assert_eq!(text.text(), "fiB");
    let (f, i) = (&text.chars[0].rect, &text.chars[1].rect);
    assert!((f.x1() - i.x0()).abs() < 1e-6);
}

#[test]
fn deduces_spaces_and_lines_from_positions() {
    let font = vec![b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec()];
    let content = "BT /F1 12 Tf 10 100 Td (Hello) Tj 35 0 Td (world) Tj -35 -14 Td (next) Tj ET";
    let text = extract(pdf("", content, font));
    assert_eq!(text.text(), "Hello world\nnext");
    assert!(text.chars[5].synthetic && text.chars[11].synthetic);
}

#[test]
fn search_ignores_case_and_accents_and_joins_hyphenated_words() {
    let font = vec![
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    let content = "BT /F1 12 Tf 10 100 Td (Ca\\361\\363n inter-) Tj 0 -14 Td (nacional) Tj ET";
    let text = extract(pdf("", content, font));
    assert_eq!(text.text(), "Cañón inter-\nnacional");
    let found = search(&text, "CANON");
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].start, found[0].end), (0, 5));
    assert_eq!(found[0].rects.len(), 1);
    assert_eq!(search(&text, "añón").len(), 1);
    let split = search(&text, "Internacional");
    assert_eq!(split.len(), 1);
    assert_eq!(split[0].rects.len(), 2);
    assert!(split[0].rects[0].y0() < split[0].rects[1].y0());
    assert!(search(&text, "inter nacional").is_empty());
    assert!(search(&text, "").is_empty());
    assert_eq!(search(&text, "n").len(), 5);
}

#[test]
fn form_xobjects_and_inline_images_are_walked() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Matrix [1 0 0 1 0 30]",
        b"BT /F1 12 Tf 10 100 Td (in form) Tj ET",
    );
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 5 0 R >> /XObject << /X 6 0 R >> >> /Contents 4 0 R >>".to_vec(),
    ];
    let mut content =
        b"q 1 0 0 1 0 0 cm BI /W 2 /H 2 /CS /G /BPC 8 ID \x00 EI \x01 EI\nEI Q\n".to_vec();
    content.extend_from_slice(b"/X Do BT /F1 12 Tf 10 20 Td (after) Tj ET");
    objects.push(stream("", &content));
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    objects.push(form);
    let text = extract(classic(&objects));
    assert_eq!(text.text(), "in form\nafter");
    // La matriz del formulario sube el texto 30 puntos.
    assert!(text.chars[0].rect.y1() < 200.0 - 100.0 + 1.0);
}

#[test]
fn unreadable_fonts_and_broken_content_do_not_fail() {
    let font = vec![b"<< /Type /Font /Subtype /Type0 /Encoding /Identity-H >>".to_vec()];
    let content = "BT /F1 12 Tf 10 100 Td <0041> Tj /Nope 3 Tf (x) Tj ) ET ( unfinished";
    let text = extract(pdf("", content, font));
    assert_eq!(text.chars.len(), 1);
}

#[test]
fn boxes_cover_helvetica_ink_with_accents_and_descenders() {
    let font = vec![
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    ];
    let content = r"BT /F1 24 Tf 10 120 Td (\301\311gjpqy Wm) Tj 0 -40 Td (Quick fox) Tj ET";
    let bytes = pdf("", content, font);
    let text = extract(bytes.clone());
    assert_eq!(text.text(), "ÁÉgjpqy Wm\nQuick fox");
    assert_boxes_cover_ink(bytes, &text, &[' ', '\n']);
}
