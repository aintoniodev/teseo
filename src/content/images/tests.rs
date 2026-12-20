use crate::content::{build_scene, inline};
use crate::document::Document;
use crate::error::Error;
use crate::pages::PageTree;
use crate::scene::{ImageData, Op, Scene};

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut body = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(b"\nendstream");
    body
}

/// Página con `content`, los recursos dados y los objetos `extras` desde el 5.
fn page(content: &[u8], resources: &str, extras: &[Vec<u8>]) -> Result<Scene, Error> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
             /Resources {resources} /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream("", content),
    ];
    objects.extend_from_slice(extras);
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    let size = objects.len() + 1;
    pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let trailer = format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    pdf.extend_from_slice(trailer.as_bytes());
    let doc = Document::from_bytes(pdf)?;
    let first = PageTree::open(&doc)?.page(&doc, 1)?;
    build_scene(&doc, &first)
}

fn rgb(scene: &Scene, index: usize) -> &[u8] {
    match &scene.images[index].data {
        ImageData::Rgb(bytes) => bytes,
        _ => panic!("imagen sin descomprimir"),
    }
}

/// Puntos de cada relleno, en el cuadrado unidad.
fn fills(scene: &Scene) -> Vec<Vec<(f64, f64)>> {
    scene
        .nodes
        .iter()
        .flat_map(|node| &node.ops)
        .filter_map(|op| match *op {
            Op::Fill { path, .. } => Some(path),
            _ => None,
        })
        .map(|path| {
            scene
                .paths
                .get(path)
                .expect("trazado")
                .points
                .iter()
                .map(|p| (p.x, p.y))
                .collect()
        })
        .collect()
}

fn count_ops(scene: &Scene) -> usize {
    scene.nodes.iter().map(|node| node.ops.len()).sum()
}

fn with_inline(dict: &str, data: &[u8]) -> Result<Scene, Error> {
    let mut content = format!("q 2 0 0 2 0 0 cm BI {dict} ID ").into_bytes();
    content.extend_from_slice(data);
    content.extend_from_slice(b"\nEI Q 0 0 1 1 re f");
    page(&content, "<< >>", &[])
}

#[test]
fn inline_image_with_short_and_long_keys() {
    let short = with_inline("/W 2 /H 1 /CS /RGB /BPC 8", b"abcdef").unwrap();
    assert_eq!(rgb(&short, 0), b"abcdef");
    assert_eq!(count_ops(&short), 2);
    let long = with_inline(
        "/Width 2 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8",
        b"ab",
    )
    .unwrap();
    assert_eq!(rgb(&long, 0), b"aaabbb");
}

#[test]
fn inline_data_may_contain_the_end_operator() {
    let data = b"x\nEI Q \nEI\x01y";
    let dict = format!("/W {} /H 1 /CS /G /BPC 8", data.len());
    let scene = with_inline(&dict, data).unwrap();
    assert_eq!(rgb(&scene, 0).len(), 3 * data.len());
    assert_eq!(count_ops(&scene), 2);
}

#[test]
fn inline_filters_and_declared_length() {
    let hex = with_inline("/W 2 /H 1 /CS /G /BPC 8 /F /AHx", b"4142>").unwrap();
    assert_eq!(rgb(&hex, 0), b"AAABBB");
    let chain = with_inline("/W 2 /H 1 /CS /G /BPC 8 /F [/AHx /RL]", b"FF4180>").unwrap();
    assert_eq!(rgb(&chain, 0), b"AAAAAA");
    // zlib sin comprimir cuyo contenido parece el final de la imagen.
    let payload = b" EI Q ";
    let mut zlib = vec![0x78, 0x01, 1, 6, 0, 0xf9, 0xff];
    zlib.extend_from_slice(payload);
    zlib.extend_from_slice(&0x0465_0140_u32.to_be_bytes());
    for dict in [
        "/W 6 /H 1 /CS /G /BPC 8 /F /Fl".to_string(),
        format!("/W 6 /H 1 /CS /G /BPC 8 /F /Fl /L {}", zlib.len()),
    ] {
        let scene = with_inline(&dict, &zlib).unwrap();
        assert_eq!(rgb(&scene, 0).len(), 18, "{dict}");
        assert_eq!(count_ops(&scene), 2);
    }
}

#[test]
fn gray_images_with_few_bits() {
    let one = with_inline("/W 10 /H 2 /CS /G /BPC 1", &[0b1000_0000, 0x40, 0, 0xc0]).unwrap();
    let levels: Vec<u8> = rgb(&one, 0).iter().step_by(3).copied().collect();
    assert_eq!(&levels[..10], [255, 0, 0, 0, 0, 0, 0, 0, 0, 255]);
    assert_eq!(&levels[18..], [255, 255]);
    let four = with_inline("/W 3 /H 1 /CS /G /BPC 4", &[0x0f, 0x80]).unwrap();
    assert_eq!(rgb(&four, 0), [0, 0, 0, 255, 255, 255, 136, 136, 136]);
}

#[test]
fn inline_stencil_paints_zeros_by_default() {
    // 8 × 2: la fila de arriba pinta la mitad izquierda; la de abajo, nada.
    let scene = with_inline("/W 8 /H 2 /IM true", &[0x0f, 0xff]).unwrap();
    let paths = fills(&scene);
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0], [(0.0, 0.5), (0.5, 0.5), (0.5, 1.0), (0.0, 1.0)]);
}

#[test]
fn stencil_xobject_with_inverted_decode_merges_equal_rows() {
    let mask = stream(
        "/Subtype /Image /Width 8 /Height 4 /ImageMask true /Decode [1 0]",
        &[0x81; 4],
    );
    let resources = "<< /XObject << /M 5 0 R >> >>";
    let scene = page(b"1 0 0 rg /M Do 0 0 1 1 re f", resources, &[mask]).unwrap();
    let paths = fills(&scene);
    assert_eq!(paths.len(), 2);
    assert_eq!(paths[0].len(), 8);
    assert_eq!(paths[0][0], (0.0, 0.0));
    assert_eq!(paths[0][4], (0.875, 0.0));
}

#[test]
fn inline_image_inside_a_form() {
    let form = stream(
        "/Subtype /Form /BBox [0 0 1 1]",
        b"BI /W 1 /H 1 /CS /RGB /BPC 8 ID abc EI",
    );
    let resources = "<< /XObject << /F 5 0 R >> >>";
    let scene = page(b"/F Do", resources, &[form]).unwrap();
    assert_eq!(rgb(&scene, 0), b"abc");
}

#[test]
fn inline_color_space_named_in_resources() {
    let content = b"BI /W 1 /H 1 /CS /Mine /BPC 8 ID abc EI";
    let resources = "<< /ColorSpace << /Mine /DeviceRGB >> >>";
    let scene = page(content, resources, &[]).unwrap();
    assert_eq!(rgb(&scene, 0), b"abc");
}

#[test]
fn broken_inline_images_are_errors() {
    for content in [
        "BI",
        "BI /W 1",
        "BI /W 1 /H 1 /CS /G /BPC 8 ID a",
        "BI /W 4000000000 /H 4000000000 /CS /RGB /BPC 8 ID abc EI",
        "BI /W 4000000000 /H 4000000000 /IM true ID abc EI",
        "BI /W 9 /H 9 /CS /RGB /BPC 8 ID abc\nEI Q",
        "BI /W 1 /H 1 /CS /G /BPC 8 /L 9999999999 ID a",
    ] {
        assert!(page(content.as_bytes(), "<< >>", &[]).is_err(), "{content}");
    }
}

#[test]
fn inline_images_are_noticed_before_cutting() {
    let has = |text: &[u8]| inline::may_contain(&[vec![b'q'; 200], text.to_vec()]);
    assert!(has(b"BI /W 1"));
    assert!(has(b"q\nBI\n"));
    assert!(has(b"I I BI"));
    assert!(!has(b"BIT (ABI) /BIg EMBI"));
}

#[test]
fn image_longer_than_its_size_is_cut() {
    let image = stream(
        "/Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray \
         /BitsPerComponent 8 /Filter /RunLengthDecode",
        &[129, 7].repeat(1000),
    );
    let resources = "<< /XObject << /I 5 0 R >> >>";
    let scene = page(b"/I Do", resources, &[image]).unwrap();
    assert_eq!(rgb(&scene, 0), [7, 7, 7]);
}
