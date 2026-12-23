//! Piezas que se omiten o se recortan, comprobadas en los píxeles.

use crate::content::build_scene;
use crate::content::image_budget::Shrink;
use crate::content::images::tests::{file, page, stream};
use crate::content::resources::{ImageInput, parse_image_source};
use crate::document::Document;
use crate::error::Error;
use crate::image::Image;
use crate::pages::PageTree;
use crate::render::{Mode, Options, render};
use crate::syntax::ObjRef;
use crate::view::View;

const WHITE: [u8; 3] = [255, 255, 255];
const BLACK: [u8; 3] = [0, 0, 0];
const RED: [u8; 3] = [255, 0, 0];

/// Página de 100 × 100 a un píxel por punto; los objetos extra desde el 5.
fn draw(content: &str, resources: &str, extras: &[Vec<u8>]) -> Result<Image, Error> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] \
             /Resources {resources} /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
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
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    let doc = Document::from_bytes(pdf)?;
    let page = PageTree::open(&doc)?.page(&doc, 1)?;
    let scene = build_scene(&doc, &page)?;
    render(
        &scene,
        &View::new(&page, 100),
        &Options { mode: Mode::Fast },
    )
}

/// Color del píxel que contiene el punto `(x, y)` de la página.
fn at(image: &Image, x: usize, y: usize) -> [u8; 3] {
    let i = ((99 - y) * 100 + x) * 3;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

#[test]
fn a_hairline_in_a_scaled_form_keeps_its_shading() {
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100000 100000] /Matrix [0.001 0 0 0.001 0 0] \
         /Resources << /ExtGState << /H << /CA 0.5 >> >> /Pattern << /P 6 0 R >> >>",
        b"/Pattern CS /P SCN 0 w 10000 50500 m 90000 50500 l S \
          /H gs 1 0 0 rg 0 1 0 RG 0 w 10000 20000 30000 10000 re B",
    );
    let pattern = b"<< /Type /Pattern /PatternType 2 /Shading << /ShadingType 2 \
                    /ColorSpace /DeviceRGB /Coords [0 0 100000 0] /Function << /FunctionType 2 \
                    /Domain [0 1] /C0 [1 0 0] /C1 [1 0 0] /N 1 >> >> >>"
        .to_vec();
    let resources = "<< /XObject << /F 5 0 R >> >>";
    let image = draw("/F Do", resources, &[form, pattern]).unwrap();
    let [r, g, b] = at(&image, 50, 50);
    assert!(r == 255 && g < 160 && b < 160, "{:?}", [r, g, b]);
    assert_eq!(at(&image, 25, 25), RED);
    assert_eq!(at(&image, 50, 60), WHITE);
}

#[test]
fn a_broken_image_drawn_twice_leaves_the_rest() {
    let image = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceRGB /Width 2 /Height 2 \
         /BitsPerComponent 8 /Filter /DCTDecode",
        b"1234",
    );
    let content = "q 50 0 0 50 0 0 cm /I Do /I Do Q 0 g 60 60 20 20 re f";
    let page = draw(content, "<< /XObject << /I 5 0 R >> >>", &[image]).unwrap();
    assert_eq!(at(&page, 25, 25), WHITE);
    assert_eq!(at(&page, 70, 70), BLACK);
}

/// Imagen negra de 2 × 1 con `/Mask`, sobre fondo rojo.
fn masked(mask_dict: &str, mask: &[u8]) -> Image {
    let image = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /Width 2 /Height 1 \
         /BitsPerComponent 8 /Mask 6 0 R",
        &[0, 0],
    );
    let dict = format!("/Type /XObject /Subtype /Image /Width 2 /Height 1 {mask_dict}");
    let content = "1 0 0 rg 0 0 100 100 re f q 100 0 0 100 0 0 cm /I Do Q";
    let resources = "<< /XObject << /I 5 0 R >> >>";
    draw(content, resources, &[image, stream(&dict, mask)]).unwrap()
}

#[test]
fn a_mask_without_image_mask_never_uncovers() {
    // Bits 0 y 1: transparente y opaco, como en MuPDF, PDFium y Poppler.
    let one_bit = masked("/ColorSpace /DeviceGray /BitsPerComponent 1", &[0x40]);
    assert_eq!(at(&one_bit, 25, 50), RED);
    assert_eq!(at(&one_bit, 75, 50), BLACK);
    let eight_bit = masked("/ColorSpace /DeviceGray /BitsPerComponent 8", &[0, 255]);
    assert_eq!(at(&eight_bit, 25, 50), RED);
    assert_eq!(at(&eight_bit, 75, 50), BLACK);
    let colour = masked("/ColorSpace /DeviceRGB /BitsPerComponent 8", &[0; 6]);
    assert_eq!(at(&colour, 25, 50), RED);
    assert_eq!(at(&colour, 75, 50), RED);
}

/// La máscara incompleta queda en blanco: nada de lo que tapa se ve.
fn assert_hidden(drawn: Result<Image, Error>) {
    assert!(drawn.unwrap().rgb.iter().all(|&v| v == 255));
}

#[test]
fn a_broken_image_in_a_mask_is_not_drawn_around() {
    let group = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency \
         /CS /DeviceGray >> /Resources << /XObject << /I 6 0 R >> >>",
        b"q 100 0 0 100 0 0 cm /I Do Q",
    );
    let image = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /Width 2 /Height 2 \
         /BitsPerComponent 8 /Filter /DCTDecode",
        b"1234",
    );
    let resources = "<< /ExtGState << /M << /SMask << /S /Luminosity /G 5 0 R /BC [1] >> >> >> >>";
    let drawn = draw(
        "/M gs 1 0 0 rg 0 0 100 100 re f",
        resources,
        &[group, image],
    );
    assert_hidden(drawn);
}

#[test]
fn a_broken_piece_in_a_mask_is_not_drawn_around() {
    // La máscara tendría que ser negra; sin el `sh`, el `/BC` claro destaparía.
    let group = |content: &[u8]| {
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency \
             /CS /DeviceGray >> /Resources << /Shading << /S << /ShadingType 4 >> >> >>",
            content,
        )
    };
    let resources = "<< /ExtGState << /M << /SMask << /S /Luminosity /G 5 0 R /BC [1] >> >> >> >>";
    let content = "/M gs 1 0 0 rg 0 0 100 100 re f";
    let whole = draw(content, resources, &[group(b"0 g 0 0 100 100 re f")]).unwrap();
    assert_eq!(at(&whole, 50, 50), WHITE);
    let broken = draw(content, resources, &[group(b"/S sh")]);
    assert_hidden(broken);
}

/// Grupo de una máscara de luminosidad en CMYK.
fn cmyk_group(resources: &str, content: &str) -> Vec<u8> {
    let dict = format!(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency \
         /CS /DeviceCMYK >> /Resources << {resources} >>"
    );
    stream(&dict, content.as_bytes())
}

#[test]
fn cmyk_black_in_a_luminosity_mask_hides_everything() {
    let image = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceCMYK /Width 1 /Height 1 \
         /BitsPerComponent 8",
        &[0, 0, 0, 255],
    );
    let shading = b"<< /ShadingType 2 /ColorSpace /DeviceCMYK /Coords [0 0 100 0] \
                    /Extend [true true] /Function << /FunctionType 2 /Domain [0 1] \
                    /C0 [0 0 0 1] /C1 [0 0 0 1] /N 1 >> >>"
        .to_vec();
    let resources = "<< /ExtGState << /M << /SMask << /S /Luminosity /G 5 0 R >> >> >> \
                     /XObject << /I 6 0 R >> /Shading << /S 7 0 R >> >>";
    let used = "/XObject << /I 6 0 R >> /Shading << /S 7 0 R >>";
    for paint in [
        "0 0 0 1 k 0 0 100 100 re f",
        "100 0 0 100 0 0 cm /I Do",
        "/S sh",
    ] {
        let extras = [cmyk_group(used, paint), image.clone(), shading.clone()];
        // Lo mismo, antes en la página: allí el negro sigue siendo el medido.
        let content = format!("q {paint} Q /M gs 1 0 0 rg 0 0 100 100 re f");
        let page = draw(&content, resources, &extras).unwrap();
        assert_eq!(at(&page, 50, 50), [35, 31, 32], "{paint}");
    }
}

#[test]
fn a_broken_image_in_text_painted_in_a_mask_is_not_drawn_around() {
    let group = cmyk_group(
        "/Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> \
         /Pattern << /P 6 0 R >>",
        "/Pattern cs /P scn BT /F 80 Tf 10 10 Td (M) Tj ET",
    );
    let cell = stream(
        "/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 10 10] /XStep 10 /YStep 10 \
         /Resources << /XObject << /I 7 0 R >> >>",
        b"q 10 0 0 10 0 0 cm /I Do Q",
    );
    let image = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /Width 2 /Height 2 \
         /BitsPerComponent 8 /Filter /DCTDecode",
        b"1234",
    );
    let resources = "<< /ExtGState << /M << /SMask << /S /Luminosity /G 5 0 R >> >> >> >>";
    let content = "/M gs 1 0 0 rg 0 0 100 100 re f";
    let drawn = draw(content, resources, &[group, cell, image]);
    assert_hidden(drawn);
}

#[test]
fn a_matte_of_another_size_does_not_stop_the_reduction() {
    let image = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /Width 64 /Height 64 \
         /BitsPerComponent 8 /SMask 6 0 R",
        &[9; 64 * 64],
    );
    let mask = stream(
        "/Type /XObject /Subtype /Image /ColorSpace /DeviceGray /Width 2 /Height 2 \
         /BitsPerComponent 8 /Matte [0]",
        &[255; 4],
    );
    let resources = "<< /XObject << /I 5 0 R >> >>";
    let pdf = file("", b"", resources, &[image, mask]);
    let doc = Document::from_bytes(pdf).unwrap();
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let data = object.as_stream().unwrap();
    let shrink = Shrink::new((4.0, 4.0), 1.0);
    let input = ImageInput::Stream(data);
    let read = parse_image_source(&doc, &data.dict, input, Some(shrink)).unwrap();
    assert!(read.width < 64, "{}", read.width);
}

#[test]
fn many_blended_fill_and_strokes_in_a_form_do_not_walk_the_page() {
    let mut content = String::from("/G gs 1 0 0 rg 0 0 1 RG 1 w ");
    for i in 0..12000 {
        content.push_str(&format!("{} {} 1 1 re B ", i % 63, i / 63 % 63));
    }
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /ExtGState << \
         /G << /BM /Multiply >> >> >>",
        content.as_bytes(),
    );
    let start = std::time::Instant::now();
    let page = draw("/F Do", "<< /XObject << /F 5 0 R >> >>", &[form]).unwrap();
    assert_eq!(at(&page, 90, 90), WHITE);
    let spent = start.elapsed();
    assert!(spent.as_secs() < 25, "{spent:?}");
}

/// Cuántas veces se leen un sombreado y una imagen en `space` que pintan la
/// página y el grupo de una máscara de luminosidad.
fn reads_when_shared(space: &str, components: usize) -> (usize, usize) {
    let inks = vec!["0"; components].join(" ");
    let shading = format!(
        "<< /ShadingType 2 /ColorSpace /{space} /Coords [0 0 100 0] /Function \
         << /FunctionType 2 /Domain [0 1] /C0 [{inks}] /C1 [{inks}] /N 1 >> >>"
    );
    let dict = format!(
        "/Type /XObject /Subtype /Image /ColorSpace /{space} /Width 1 /Height 1 \
         /BitsPerComponent 8"
    );
    let used = "/XObject << /I 6 0 R >> /Shading << /S 7 0 R >>";
    let group = format!(
        "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency \
         /CS /DeviceRGB >> /Resources << {used} >>"
    );
    let extras = [
        stream(&group, b"/S sh /I Do"),
        stream(&dict, &vec![0; components]),
        shading.into_bytes(),
    ];
    let resources =
        format!("<< /ExtGState << /M << /SMask << /S /Luminosity /G 5 0 R >> >> >> {used} >>");
    // La máscara primero y la página después, y al revés.
    let content = b"/S sh /I Do /M gs /S sh /I Do";
    let scene = page(content, &resources, &extras).unwrap();
    (scene.shadings.len(), scene.images.len())
}

#[test]
fn only_cmyk_is_read_again_inside_a_luminosity_mask() {
    assert_eq!(reads_when_shared("DeviceRGB", 3), (1, 1));
    assert_eq!(reads_when_shared("DeviceGray", 1), (1, 1));
    assert_eq!(reads_when_shared("DeviceCMYK", 4), (2, 2));
}
