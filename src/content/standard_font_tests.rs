//! Fuentes sin incrustar: nombres, codificaciones, anchuras y estilos.

use crate::content::resources::{FontDef, parse_font};
use crate::document::Document;
use crate::error::Error;
use crate::fonts::PdfFont;
use crate::geom::Rect;
use crate::syntax::{Obj, ObjRef};
use std::sync::Arc;

fn parse(font: &str) -> Result<FontDef, Error> {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let objects = ["<< /Type /Catalog >>", font];
    let mut xref = String::from("xref\n0 3\n0000000000 65535 f \n");
    for (i, body) in objects.iter().enumerate() {
        xref.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let at = pdf.len();
    pdf.extend_from_slice(xref.as_bytes());
    let trailer = format!("trailer\n<< /Size 3 /Root 1 0 R >>\nstartxref\n{at}\n%%EOF\n");
    pdf.extend_from_slice(trailer.as_bytes());
    let doc = Document::from_bytes(pdf)?;
    parse_font(&doc, &Obj::Ref(ObjRef { num: 2, r#gen: 0 }))
}

fn substitute(rest: &str) -> Arc<PdfFont> {
    let def = parse(&format!("<< /Type /Font {rest} >>")).unwrap();
    def.embedded.expect("se esperaba una fuente sustituida")
}

/// Avance y caja del glifo de un código.
fn glyph(font: &PdfFont, code: u8) -> (f64, Rect) {
    let shown = font.show(&[code]);
    let path = font.outline(shown.glyph.unwrap()).unwrap().unwrap();
    (shown.width, path.bbox().unwrap())
}

fn named(base: &str) -> Arc<PdfFont> {
    substitute(&format!("/Subtype /TrueType /BaseFont /{base}"))
}

#[test]
fn standard_names_and_aliases_are_drawn() {
    for base in [
        "Times-Roman",
        "Courier-Oblique",
        "Helvetica-BoldOblique",
        "ArialMT",
        "Arial,Bold",
        "TimesNewRomanPS-BoldItalicMT",
        "CourierNew",
        "QWERTY+Arial-BoldMT",
        "Calibri",
    ] {
        let (width, bbox) = glyph(&named(base), b'H');
        assert!(width > 0.0 && bbox.x1() > bbox.x0(), "{base}");
    }
}

#[test]
fn bold_thickens_evenly_and_italic_leans() {
    let plain = glyph(&named("Arial"), b'l').1;
    let bold = glyph(&named("Arial,Bold"), b'l').1;
    let italic = glyph(&named("Arial,Italic"), b'l').1;
    // El asta crece a los dos lados y sigue centrada.
    assert!(bold.x1() - bold.x0() > plain.x1() - plain.x0() + 0.04);
    assert!(((bold.x0() + bold.x1()) - (plain.x0() + plain.x1())).abs() < 0.005);
    assert!(italic.x1() - italic.x0() > plain.x1() - plain.x0() + 0.1);
    let heavy = substitute(
        "/Subtype /TrueType /BaseFont /Verdana \
         /FontDescriptor << /Flags 32 /FontWeight 700 >>",
    );
    assert_eq!(glyph(&heavy, b'l').1, bold);
}

#[test]
fn widths_and_courier_fit_the_glyph() {
    let courier = named("Courier");
    let (narrow, wide) = (glyph(&courier, b'i'), glyph(&courier, b'W'));
    assert_eq!((narrow.0, wide.0), (0.6, 0.6));
    assert!(wide.1.x0() > -0.01 && wide.1.x1() < 0.61, "{:?}", wide.1);
    let declared = substitute("/Subtype /Type1 /BaseFont /Times-Roman /FirstChar 87 /Widths [500]");
    let (width, bbox) = glyph(&declared, b'W');
    assert_eq!(width, 0.5);
    assert!(bbox.x1() < 0.51, "{bbox:?}");
}

#[test]
fn encodings_and_differences_choose_the_glyph() {
    let text = |rest: &str| substitute(&format!("/Subtype /Type1 /BaseFont /Times-Roman {rest}"));
    let standard = text("");
    let mac = text("/Encoding /MacRomanEncoding");
    let win = text("/Encoding << /BaseEncoding /WinAnsiEncoding /Differences [65 /eacute] >>");
    // 0x27 es la comilla curva en Standard y la recta en las otras.
    assert!(glyph(&standard, 0x27).1 != glyph(&mac, 0x27).1);
    assert_eq!(glyph(&mac, 0x8e).1, glyph(&win, 0xe9).1);
    assert_eq!(glyph(&win, b'A').1, glyph(&win, 0xe9).1);
    assert_eq!(standard.show(&[0x80]).glyph, None);
    let unknown = text("/Encoding << /Differences [65 /g123] >>");
    let code = unknown.show(b"A").glyph.unwrap();
    assert!(matches!(unknown.outline(code), Err(Error::Unsupported(_))));
}

#[test]
fn symbol_fonts_never_borrow_a_latin_glyph() {
    let symbol = substitute("/Subtype /Type1 /BaseFont /Symbol");
    let arial = named("Arial");
    assert!(glyph(&symbol, b'a').1 != glyph(&arial, b'a').1);
    let dingbats = substitute("/Subtype /Type1 /BaseFont /ZapfDingbats");
    let check = dingbats.show(b"3").glyph.unwrap();
    assert!(matches!(
        dingbats.outline(check),
        Err(Error::Unsupported(_))
    ));
    for font in [
        "<< /Subtype /TrueType /BaseFont /Wingdings >>",
        "<< /Subtype /TrueType /BaseFont /Raro /FontDescriptor << /Flags 4 >> >>",
    ] {
        assert!(matches!(parse(font), Err(Error::Unsupported(_))), "{font}");
    }
}

#[test]
fn helvetica_without_encoding_uses_the_standard_one() {
    let helvetica = "<< /Subtype /Type1 /BaseFont /Helvetica >>";
    let def = parse(helvetica).unwrap();
    assert!(def.embedded.is_none() && def.standard_encoding);
    let standard = crate::content::text::code_tables(true);
    let win_ansi = crate::content::text::code_tables(false);
    assert_eq!(standard.glyphs[0x27], win_ansi.glyphs[0x92]);
    assert_eq!(standard.glyphs[usize::from(b'A')], win_ansi.glyphs[65]);
}
