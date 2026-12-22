//! El intérprete directo con fuentes TrueType incrustadas y con un final que
//! no sabe dibujar, frente a la escena entera por el camino general.

use super::{StreamTuning, render_streaming_tuned};
use crate::document::Document;
use crate::fonts::tests::truetype;
use crate::image::Image;
use crate::pages::PageTree;
use crate::view::View;

const SIDE: u32 = 200;

/// Formato 6 desde `A`: `A`, `B` y `C` a los glifos dados.
fn cmap_abc(gids: [u16; 3]) -> Vec<u8> {
    let words = [6, 16, 0, 65, 3, gids[0], gids[1], gids[2]];
    words.iter().flat_map(|w: &u16| w.to_be_bytes()).collect()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let head = format!("<< /Length {} {dict} >>\nstream\n", data.len());
    [head.as_bytes(), data, b"\nendstream"].concat()
}

/// zlib con bloques sin comprimir.
fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let count = data.len().div_ceil(0xffff);
    for (i, block) in data.chunks(0xffff).enumerate() {
        let len = u16::try_from(block.len()).unwrap();
        out.push(u8::from(i + 1 == count));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

const OCG: &str = "/OCProperties << /OCGs [11 0 R] /D << /OFF [11 0 R] >> >>";

/// Página de 200 × 200 con dos TrueType simples distintas (`/F1`, `/F2`) y
/// una Type0 Identity-H (`/T0`).
fn pdf(content: &str, layers: bool) -> Vec<u8> {
    let program = |gids| truetype(&[(3, 1, cmap_abc(gids))]);
    let simple = |file: u32, widths: &str| {
        format!(
            "<< /Type /Font /Subtype /TrueType /BaseFont /Prueba /Encoding /WinAnsiEncoding \
             /FirstChar 65 /LastChar 67 /Widths [{widths}] /FontDescriptor << /Type \
             /FontDescriptor /FontName /Prueba /Flags 32 /FontFile2 {file} 0 R >> >>"
        )
        .into_bytes()
    };
    let objects = [
        // La capa 11 está apagada.
        format!(
            "<< /Type /Catalog /Pages 2 0 R {} >>",
            if layers { OCG } else { "" }
        )
        .into_bytes(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources \
          << /Font << /F1 5 0 R /F2 6 0 R /T0 7 0 R /H 12 0 R >> /Properties << /capa 11 0 R >> \
          /ExtGState << /Mul << /BM /Difference >> >> >> >>"
            .to_vec(),
        stream("/Filter /FlateDecode", &zlib(content.as_bytes())),
        simple(9, "400 800 900"),
        simple(10, "700 300 600"),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /Prueba /Encoding /Identity-H \
          /DescendantFonts [8 0 R] >>"
            .to_vec(),
        b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Prueba /CIDToGIDMap /Identity \
          /DW 600 /FontDescriptor << /Type /FontDescriptor /FontName /Prueba /Flags 4 \
          /FontFile2 9 0 R >> >>"
            .to_vec(),
        stream("", &program([1, 2, 3])),
        stream("", &program([2, 3, 1])),
        b"<< /Type /OCG /Name (capa) >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let size = objects.len() + 1;
    out.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    let trailer = format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF");
    out.extend_from_slice(trailer.as_bytes());
    out
}

/// El dibujo en flujo contra la escena entera, con varios cortes e hilos; el
/// intérprete del que sale debe ser el dicho.
fn assert_like_general(content: &str, layers: bool, from_direct: bool) {
    let doc = Document::from_bytes(pdf(content, layers)).unwrap();
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    let view = View::new(&page, SIDE);
    let scene = crate::content::build_scene(&doc, &page).unwrap();
    let expected = crate::render::fast::render(&scene, &view, &Default::default()).unwrap();
    assert!(!expected.is_uniform(), "la referencia salió en blanco");
    let contents = doc.resolve(page.contents[0]).unwrap();
    let raws = [doc.raw_stream(contents.as_stream().unwrap()).unwrap()];
    for block in [16, 29, 47, 90, 160, 1 << 20] {
        for threads in [1, 4] {
            let tuning = StreamTuning {
                threads,
                direct: true,
                block,
                min_ops: 0,
                early_min_ops: 0,
                tail_after: 0,
            };
            let (image, direct) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
            let label = format!("bloques de {block}, {threads} hilos");
            assert_eq!(direct, from_direct, "{label}");
            assert!(image.is_some() || !from_direct, "{label}: sin imagen");
            // Sin flujo, el dibujo lo hace la escena entera: la referencia.
            if let Some(image) = image {
                assert_close(&image, &expected, &label);
            }
        }
    }
}

fn assert_direct_like_general(content: &str) {
    assert_like_general(content, false, true);
}

fn assert_close(got: &Image, expected: &Image, label: &str) {
    let pairs = got.rgb.iter().zip(&expected.rgb);
    let worst = pairs.map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
    assert!(worst <= 4, "{label}: se aparta {worst} niveles");
}

#[test]
fn embedded_truetype_draws_like_the_general_path() {
    assert_direct_like_general(
        "0.2 g BT /F1 60 Tf 10 120 Td (ABC) Tj 3 Tc 8 Tw 0 -60 Td [(C A) -120 (B)] TJ ET",
    );
}

#[test]
fn two_embedded_fonts_keep_their_own_glyphs_and_widths() {
    assert_direct_like_general(
        "BT /F1 50 Tf 5 140 Td (AB) Tj /F2 50 Tf (AB) Tj ET \
         q 0.8 0 0 rg BT /F2 40 Tf 5 40 Td (CAB) Tj /F1 40 Tf (CAB) Tj ET Q \
         0 0 1 rg BT /F2 30 Tf 90 5 Td (BCA) Tj ET",
    );
}

#[test]
fn a_type0_and_clip_tail_is_painted_over_the_direct_part() {
    assert_direct_like_general(
        "0 0.5 0 rg 10 10 180 90 re f BT /F1 60 Tf 10 120 Td (ABC) Tj ET \
         q 1 1 1 rg 40 30 100 100 re f q 50 40 60.5 50.5 re W n 0.6 0 0.2 rg \
         BT /T0 40 Tf 45 70 Td <000100020003> Tj 0 -30 Td <000200010003> Tj ET Q \
         0 0 0 rg BT /T0 1 Tf 28 28 -28 28 100 100 Tm <0001> Tj ET Q",
    );
}

#[test]
fn hidden_layers_are_not_painted_by_the_direct_reader() {
    assert_like_general(
        "BT /F1 60 Tf 10 140 Td (AB) Tj ET /OC /capa BDC BT /F1 60 Tf 10 70 Td (CAB) Tj ET EMC",
        true,
        false,
    );
    // Con lo que obligaría a cortar un final dentro de la capa apagada.
    assert_like_general(
        "0 g 5 150 50 40 re f /OC /capa BDC q BT /T0 60 Tf 10 70 Td <00010002> Tj ET Q EMC",
        true,
        false,
    );
}

#[test]
fn a_tail_inside_marked_content_is_painted_whole() {
    assert_direct_like_general(
        "/Span BMC 0 g 5 150 50 40 re f q 40 30 100 100 re W n BT /T0 60 Tf 45 70 Td \
         <00010002> Tj ET EMC Q EMC /P BMC",
    );
}

#[test]
fn the_tail_starts_with_the_current_font() {
    assert_direct_like_general(
        "BT /F1 60 Tf 10 140 Td (AB) Tj ET /F2 50 Tf \
         q 0 0 190 190 re W n BT 10 70 Td (CAB) Tj ET Q",
    );
}

#[test]
fn a_tail_with_blending_goes_to_the_general_reader() {
    // `gs` con /BM no lo sabe el directo, y su mezcla no se pega encima.
    assert_like_general(
        "1 0 0 rg 10 10 150 150 re f q /Mul gs 0 1 1 rg 60 60 120 120 re f Q",
        false,
        false,
    );
}

/// Muy separadas, a 0,1 px por em, y repetidas para que la tinta se vea.
#[test]
fn far_apart_letters_of_a_tiny_run_leave_the_gap_white() {
    // Helvetica dibuja rótulos en los dos caminos; la incrustada, en el directo.
    for font in ["/H", "/F1"] {
        let line = format!("BT {font} 0.1 Tf 20 100 Td [(A) -1000000 (B)] TJ ET\n");
        let content = line.repeat(3000);
        let doc = Document::from_bytes(pdf(&content, false)).unwrap();
        let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
        let view = View::new(&page, SIDE);
        let contents = doc.resolve(page.contents[0]).unwrap();
        let raws = [doc.raw_stream(contents.as_stream().unwrap()).unwrap()];
        let tuning = StreamTuning {
            min_ops: 0,
            early_min_ops: 0,
            ..StreamTuning::default()
        };
        let (streamed, direct) = render_streaming_tuned(&doc, &page, &raws, &view, tuning);
        assert!(direct);
        let scene = crate::content::build_scene(&doc, &page).unwrap();
        let whole = crate::render::fast::render(&scene, &view, &Default::default()).unwrap();
        for (label, image) in [("flujo", streamed.unwrap()), ("escena", whole)] {
            let columns = |from: usize, to: usize| {
                let rows = (0..SIDE as usize).flat_map(|y| (from..to).map(move |x| (x, y)));
                rows.map(|(x, y)| image.rgb[(y * SIDE as usize + x) * 3])
                    .min()
                    .unwrap()
            };
            assert!(columns(18, 24) < 250, "{font} {label}: falta la A");
            assert_eq!(columns(30, 110), 255, "{font} {label}: tinta en el hueco");
        }
    }
}
