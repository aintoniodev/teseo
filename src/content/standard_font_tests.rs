//! Fuentes sin incrustar: nombres, codificaciones, anchuras y estilos.

use crate::content::resources::{FontDef, parse_font};
use crate::document::Document;
use crate::error::Error;
use crate::fonts::PdfFont;
use crate::geom::Rect;
use crate::syntax::{Dict, Obj, ObjRef};
use std::sync::Arc;

const FONT: ObjRef = ObjRef { num: 2, r#gen: 0 };

fn document(font: &str) -> Result<Document, Error> {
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
    Document::from_bytes(pdf)
}

fn dictionary(doc: &Document) -> Arc<Dict> {
    match doc.deref(&Obj::Ref(FONT)).unwrap() {
        Obj::Dict(d) => d,
        other => panic!("no es un diccionario: {other:?}"),
    }
}

fn parse(font: &str) -> Result<FontDef, Error> {
    parse_font(&document(font)?, &Obj::Ref(FONT))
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
    let (width, plain) = glyph(&named("Verdana"), b'l');
    let (bold_width, bold) = glyph(&named("Verdana,Bold"), b'l');
    let italic = glyph(&named("Arial,Italic"), b'l').1;
    // La negrita sintética engorda el asta igual a los dos lados.
    assert!(bold.x1() - bold.x0() > plain.x1() - plain.x0() + 0.04);
    assert_eq!(bold_width, width);
    assert!(((bold.x0() + bold.x1()) - (plain.x0() + plain.x1())).abs() < 0.005);
    assert!(italic.x1() - italic.x0() > plain.x1() - plain.x0() + 0.1);
    // La de Arial es la de Heros Bold, con los avances de Helvetica-Bold.
    let arial = glyph(&named("Arial"), b'l').0;
    let (heavy_width, heavy) = glyph(&named("Arial,Bold"), b'l');
    assert!(heavy.x1() - heavy.x0() > plain.x1() - plain.x0() + 0.04);
    assert!(heavy_width > arial);
    let heavy = substitute(
        "/Subtype /TrueType /BaseFont /Verdana \
         /FontDescriptor << /Flags 32 /FontWeight 700 >>",
    );
    // El peso del descriptor engorda igual que el nombre.
    let heavy = glyph(&heavy, b'l').1;
    assert!(((heavy.x1() - heavy.x0()) - (bold.x1() - bold.x0())).abs() < 1e-9);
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
    // Sin saber qué carácter es, queda el hueco con su anchura.
    let code = unknown.show(b"A").glyph.unwrap();
    assert!(unknown.outline(code).unwrap().unwrap().is_empty());
    assert!(unknown.show(b"A").width > 0.0);
}

#[test]
fn symbol_fonts_never_borrow_a_latin_glyph() {
    let symbol = substitute("/Subtype /Type1 /BaseFont /Symbol");
    let arial = named("Arial");
    assert!(glyph(&symbol, b'a').1 != glyph(&arial, b'a').1);
    let dingbats = substitute("/Subtype /Type1 /BaseFont /ZapfDingbats");
    // Las marcas de formulario tienen figura propia y el ancho de su AFM.
    assert!(glyph(&dingbats, b'3').1.width() > 0.6);
    assert_eq!(dingbats.show(b"4").width, 0.846);
    // La avioneta no es de las propias: sale del sistema o queda en hueco.
    let plane = dingbats.show(b"(").glyph.unwrap();
    assert!(dingbats.outline(plane).is_ok());
    assert_eq!(dingbats.show(b"(").width, 0.791);
    // Sin fuentes del sistema, las de dibujos quedan en hueco: nunca en latín.
    for rest in [
        "/BaseFont /Wingdings",
        "/BaseFont /Wingdings#202",
        "/BaseFont /Marlett",
        "/BaseFont /Raro /FontDescriptor << /Flags 4 >>",
        "/BaseFont /CMSY10 /FontDescriptor << /Flags 4 >>",
        "/BaseFont /Otrodings /Encoding /WinAnsiEncoding",
    ] {
        let font = substitute(&format!("/Subtype /TrueType {rest}"));
        for code in *b"Aa3" {
            assert!(points(&font, code).is_empty(), "{rest} {code}");
        }
    }
}

/// Puntos del contorno de un código; vacío si no se pinta.
fn points(font: &PdfFont, code: u8) -> Vec<crate::geom::Point> {
    let path = font
        .show(&[code])
        .glyph
        .map(|g| font.outline(g).unwrap().unwrap());
    path.map_or_else(Vec::new, |p| p.points.clone())
}

#[test]
fn itc_dingbats_use_the_dingbats_table() {
    let reference = named("ZapfDingbats");
    for base in [
        "ITCZapfDingbats",
        "ZapfDingbatsITC-Medium",
        "ABCDEF+ZapfDingbatsStd",
    ] {
        let font = substitute(&format!(
            "/Subtype /Type1 /BaseFont /{base} /FontDescriptor << /Flags 4 >>"
        ));
        assert!(!points(&font, b'3').is_empty(), "{base}");
        assert_eq!(points(&font, b'3'), points(&reference, b'3'), "{base}");
    }
}

#[test]
fn serif_substitutes_resolve_names_only_the_sans_one_has() {
    let font = substitute(
        "/Subtype /Type1 /BaseFont /Times-Roman \
         /Encoding << /Differences [65 /aogonek /uni0105 /a] >>",
    );
    // Mismo contorno, salvo un estirado de milésimas por la anchura declarada.
    let same = |a: u8, b: u8| {
        let (a, b) = (points(&font, a), points(&font, b));
        a.len() == b.len() && a.iter().zip(&b).all(|(p, q)| (p.x - q.x).abs() < 0.002)
    };
    assert!(!points(&font, b'A').is_empty());
    assert!(same(b'A', b'B'));
    assert!(!same(b'A', b'C'));
}

#[test]
fn serif_fonts_are_drawn_with_serifs() {
    let l = |rest: &str| glyph(&substitute(rest), b'I').1;
    let sans = l("/Subtype /TrueType /BaseFont /Arial");
    let times = l("/Subtype /TrueType /BaseFont /TimesNewRoman");
    let flagged = l("/Subtype /TrueType /BaseFont /Libro /FontDescriptor << /Flags 34 >>");
    // La `I` con remates es bastante más ancha que el palo de la de palo seco.
    assert!(times.width() > 2.0 * sans.width(), "{times:?} {sans:?}");
    assert!(flagged.width() > 2.0 * sans.width());
}

#[test]
fn an_unknown_encoding_name_is_ignored() {
    let font = |e: &str| substitute(&format!("/Subtype /Type1 /BaseFont /Arial {e}"));
    let null = font("/Encoding /NULL");
    assert_eq!(glyph(&null, b'A').1, glyph(&font(""), b'A').1);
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

#[test]
fn standard_metrics_apply_without_widths() {
    let width = |base: &str, code: u8| named(base).show(&[code]).width;
    assert_eq!(width("Times-Roman", b'i'), 0.278);
    assert_eq!(width("Times-Roman", b' '), 0.25);
    assert_eq!(width("TimesNewRomanPSMT", b'm'), 0.778);
    assert_eq!(width("Times-Bold", b'm'), 0.833);
    assert_eq!(width("Times-Italic", b'm'), 0.722);
    assert_eq!(width("TimesNewRoman,BoldItalic", b'm'), 0.778);
    assert_eq!(width("Arial,Bold", b'b'), 0.611);
    assert_eq!(width("Symbol", b'a'), 0.631);
}

#[test]
fn unknown_symbolic_fonts_only_draw_their_differences() {
    let font = substitute(
        "/Subtype /Type1 /BaseFont /Raro /FontDescriptor << /Flags 4 >> \
         /Encoding << /Differences [65 /bullet] >>",
    );
    assert!(glyph(&font, b'A').0 > 0.0);
    let other = font.show(b"B").glyph.unwrap();
    assert!(font.outline(other).unwrap().unwrap().is_empty());
}

#[test]
fn substitutes_are_capped_and_read_only_the_widths_they_need() {
    let mut widths = "500 ".repeat(256);
    widths.push_str("/NoEsUnNumero");
    let font = format!("<< /Subtype /Type1 /BaseFont /Times-Roman /Widths [{widths}] >>");
    let doc = document(&font).unwrap();
    let load = || crate::fonts::standard::load(&doc, &dictionary(&doc));
    let cap = crate::fonts::standard::MAX_SUBSTITUTES;
    let held: Vec<_> = (0..cap).map(|_| load().unwrap()).collect();
    assert!(matches!(load(), Err(Error::Unsupported(_))));
    drop(held);
    assert!(load().is_ok());
}

#[test]
fn a_width_beyond_the_stretch_limit_leaves_the_origin_in_place() {
    let wide = substitute("/Subtype /Type1 /BaseFont /Arial /FirstChar 72 /Widths [5000]");
    let (width, bbox) = glyph(&wide, b'H');
    assert_eq!(width, 5.0);
    assert!(bbox.x0() < 0.2 && bbox.x1() < 1.0, "{bbox:?}");
}

#[test]
fn narrow_fonts_are_drawn_narrow_when_nothing_says_their_widths() {
    let normal = glyph(&named("Arial"), b'O');
    for base in ["ArialNarrow", "Impact", "HelveticaNeue-CondensedBold"] {
        let narrow = glyph(&named(base), b'O');
        assert!(narrow.0 < 0.9 * normal.0, "{base}");
    }
    let stretched = substitute(
        "/Subtype /TrueType /BaseFont /Raro \
         /FontDescriptor << /Flags 32 /FontStretch /ExtraCondensed >>",
    );
    assert!(glyph(&stretched, b'O').0 < 0.9 * normal.0);
}

#[test]
fn times_has_real_italic_and_bold() {
    // La «a» cursiva de Times es de un solo piso: no es la redonda inclinada.
    let roman = glyph(&named("Times-Roman"), b'a');
    let italic = glyph(&named("Times-Italic"), b'a');
    assert!((italic.0 - 0.5).abs() < 1e-9 && (roman.0 - 0.444).abs() < 1e-9);
    let height = |b: Rect| b.y1() - b.y0();
    assert!((height(italic.1) - height(roman.1)).abs() < 0.02);
}
