use super::Space;
use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Obj, ObjRef};

/// Documento mínimo con los objetos dados a partir del número 3.
fn document(objects: &[&str]) -> Document {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    let base = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [] /Count 0 >>",
    ];
    for (i, body) in base.iter().chain(objects).enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = pdf.len();
    let count = offsets.len() + 1;
    pdf.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    Document::from_bytes(pdf).unwrap()
}

fn parse(objects: &[&str]) -> Result<Space, Error> {
    let doc = document(objects);
    Space::parse(&doc, &Obj::Ref(ObjRef { num: 3, r#gen: 0 }))
}

fn bytes(rgb: Option<[f32; 3]>) -> [u8; 3] {
    rgb.unwrap().map(|v| (v * 255.0).round() as u8)
}

fn color(space: &Space, components: &[f64]) -> [u8; 3] {
    bytes(space.to_rgb(components).unwrap())
}

#[test]
fn indexed_with_string_and_stream_tables() {
    let space = parse(&["[/Indexed /DeviceRGB 2 <000000 FF8000 0000FF>]"]).unwrap();
    assert_eq!(color(&space, &[1.0]), [255, 128, 0]);
    assert_eq!(color(&space, &[9.0]), [0, 0, 255]);
    assert_eq!(color(&space, &[1.6]), [0, 0, 255]);
    let space = parse(&[
        "[/Indexed [/ICCBased 4 0 R] 1 5 0 R]",
        "<< /N 4 /Length 0 >>\nstream\n\nendstream",
        "<< /Length 8 >>\nstream\n\0\0\0\0\0\0\0\u{7f}\nendstream",
    ])
    .unwrap();
    assert_eq!(color(&space, &[0.0]), [255, 255, 255]);
    assert_eq!(color(&space, &[1.0]), [145, 143, 144]);
}

#[test]
fn indexed_rejects_bad_tables() {
    assert!(parse(&["[/Indexed /DeviceRGB 2 <000000>]"]).is_err());
    assert!(parse(&["[/Indexed /DeviceRGB 256 <00>]"]).is_err());
    assert!(parse(&["[/Indexed [/Indexed /DeviceGray 0 <00>] 0 <00>]"]).is_err());
    assert!(parse(&["[/Indexed 3 0 R 0 <00>]"]).is_err());
}

#[test]
fn separation_and_device_n_use_their_function() {
    let space = parse(&[
        "[/Separation /Spot /DeviceCMYK 4 0 R]",
        "<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [0 1 1 0] /N 1 >>",
    ])
    .unwrap();
    assert_eq!(space.initial(), [1.0]);
    assert_eq!(color(&space, &[1.0]), [237, 29, 36]);
    assert_eq!(color(&space, &[0.0]), [255, 255, 255]);
    // Tipo 3 de tipo 0 y tipo 2.
    let space = parse(&[
        "[/Separation /Spot /DeviceGray 4 0 R]",
        "<< /FunctionType 3 /Domain [0 1] /Functions [5 0 R 6 0 R] /Bounds [0.5] /Encode [0 1 0 1] >>",
        "<< /FunctionType 0 /Domain [0 1] /Range [0 1] /Size [2] /BitsPerSample 8 /Length 2 >>\nstream\n\0\u{33}\nendstream",
        "<< /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0.8] /N 1 >>",
    ])
    .unwrap();
    assert_eq!(color(&space, &[0.25]), [26, 26, 26]);
    assert_eq!(color(&space, &[1.0]), [204, 204, 204]);
    let space = parse(&[
        "[/DeviceN [/A /B /C] /DeviceRGB 4 0 R]",
        "<< /FunctionType 4 /Domain [0 1 0 1 0 1] /Range [0 1 0 1 0 1] /Length 10 >>\nstream\n{3 1 roll}\nendstream",
    ])
    .unwrap();
    assert_eq!(space.components(), 3);
    assert_eq!(color(&space, &[1.0, 0.0, 0.0]), [0, 255, 0]);
}

#[test]
fn special_tint_names() {
    let all = parse(&["[/Separation /All /DeviceGray 3 0 R]"]).unwrap();
    assert_eq!(color(&all, &[1.0]), [0, 0, 0]);
    assert_eq!(color(&all, &[0.0]), [255, 255, 255]);
    let none = parse(&["[/Separation /None /DeviceGray 3 0 R]"]).unwrap();
    assert!(none.to_rgb(&[1.0]).unwrap().is_none());
    let none = parse(&["[/DeviceN [/None /None] /DeviceGray 3 0 R]"]).unwrap();
    assert!(none.to_rgb(&[1.0, 1.0]).unwrap().is_none());
}

#[test]
fn lab_neutrals_and_primaries() {
    let d65 = parse(&["[/Lab << /WhitePoint [0.95047 1 1.08883] /Range [-128 127 -128 127] >>]"])
        .unwrap();
    assert_eq!(color(&d65, &[60.0, 0.0, 0.0]), [145, 145, 145]);
    assert_eq!(color(&d65, &[100.0, 0.0, 0.0]), [255, 255, 255]);
    assert_eq!(color(&d65, &[53.24, 80.09, 67.2]), [255, 0, 0]);
    // Con otro blanco, el neutro sigue neutro tras la adaptación.
    let d50 = parse(&["[/Lab << /WhitePoint [0.9642 1 0.8249] >>]"]).unwrap();
    assert_eq!(color(&d50, &[60.0, 0.0, 0.0]), [145, 145, 145]);
    assert!(parse(&["[/Lab << /WhitePoint [0 1 1] >>]"]).is_err());
}

#[test]
fn icc_uses_alternate_or_components() {
    let icc = |dict: &str| {
        let stream = format!("<< {dict} /Length 0 >>\nstream\n\nendstream");
        parse(&["[/ICCBased 4 0 R]", &stream])
    };
    assert!(matches!(icc("/N 1").unwrap(), Space::Gray));
    assert!(matches!(
        icc("/N 3 /Alternate /DeviceRGB").unwrap(),
        Space::Rgb
    ));
    assert!(matches!(
        icc("/N 4 /Alternate /DeviceRGB").unwrap(),
        Space::Cmyk
    ));
    assert!(icc("/N 2").is_err());
    assert!(matches!(parse(&["[/CalRGB << >>]"]).unwrap(), Space::Rgb));
    assert!(matches!(parse(&["[/CalGray << >>]"]).unwrap(), Space::Gray));
}
