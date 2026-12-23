//! Cosas de un PDF válido que antes perdían la página: cada una se dibuja por
//! todos los caminos (general, bandas, subpíxeles, flujo y exacto).

use super::stream::{StreamTuning, render_streaming_tuned};
use super::{plan, render_with_band_height, subpixel};
use crate::content::build_scene;
use crate::document::Document;
use crate::image::Image;
use crate::pages::{PageInfo, PageTree};
use crate::render::{self, Mode, Options};
use crate::view::View;

/// Flujo con `/FlateDecode` sin comprimir: el dibujo en flujo lo pide así.
fn stored_stream(content: &[u8]) -> Vec<u8> {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in content {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut data = vec![0x78, 0x01];
    let blocks = content.len().div_ceil(0xffff).max(1);
    for i in 0..blocks {
        let chunk = &content[i * 0xffff..content.len().min((i + 1) * 0xffff)];
        let len = chunk.len() as u16;
        data.push(u8::from(i + 1 == blocks));
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&(!len).to_le_bytes());
        data.extend_from_slice(chunk);
    }
    data.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let head = format!(
        "<< /Length {} /Filter /FlateDecode >>\nstream\n",
        data.len()
    );
    [head.as_bytes(), &data, b"\nendstream"].concat()
}

/// PDF de una página de `width` x `height` puntos, con sus recursos y objetos
/// de más (numerados desde 5).
fn page_pdf(width: u32, height: u32, content: &str, resources: &str, extra: &[Vec<u8>]) -> Vec<u8> {
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents 4 0 R \
             /Resources << {resources} >> >>"
        )
        .into_bytes(),
        stored_stream(content.as_bytes()),
    ];
    objects.extend_from_slice(extra);
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref = pdf.len();
    let count = objects.len() + 1;
    pdf.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
    );
    pdf
}

fn open(pdf: Vec<u8>) -> (Document, PageInfo) {
    let doc = Document::from_bytes(pdf).unwrap();
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    (doc, page)
}

/// La página dibujada por cada camino rápido y, aparte, por el exacto.
struct Drawn {
    fast: Vec<(String, Image)>,
    exact: Image,
}

/// Dibujos en flujo, con el intérprete directo y sin él, con 1 y 4 hilos.
fn streamed(doc: &Document, page: &PageInfo, view: &View, out: &mut Vec<(String, Image)>) {
    let raws: Vec<&[u8]> = page
        .contents
        .iter()
        .map(|reference| {
            let obj = doc.resolve(*reference).unwrap();
            let stream = obj.as_stream().unwrap().clone();
            doc.raw_stream(&stream).unwrap()
        })
        .collect();
    for (direct, threads) in [(false, 1), (true, 1), (true, 4)] {
        let tuning = StreamTuning {
            threads,
            direct,
            block: 64,
            min_ops: 0,
            early_min_ops: 0,
            ..StreamTuning::default()
        };
        let (image, _) = render_streaming_tuned(doc, page, &raws, view, tuning);
        let image = image.unwrap_or_else(|| panic!("flujo {direct} {threads}"));
        out.push((format!("flujo, directo {direct}, {threads} hilos"), image));
    }
}

fn draw(pdf: Vec<u8>, stream: bool) -> Drawn {
    let (doc, page) = open(pdf);
    let view = View::new(
        &page,
        page.media_box.width().max(page.media_box.height()) as u32,
    );
    let scene = build_scene(&doc, &page).expect("escena");
    let options = |mode| Options { mode };
    let general = render::render(&scene, &view, &options(Mode::Fast)).expect("rápido");
    let bands = render_with_band_height(&scene, &view, 16).expect("bandas");
    let plan = plan::prepare(&scene, &view, plan::BAND_HEIGHT).expect("plan");
    let mut fast = vec![("general".into(), general), ("bandas".into(), bands)];
    if stream {
        let sub = subpixel::render(&scene, &plan, &view).expect("subpíxeles");
        fast.push(("subpíxeles".into(), sub));
        streamed(&doc, &page, &view, &mut fast);
    }
    let exact = render::render(&scene, &view, &options(Mode::exact(64))).expect("exacto");
    Drawn { fast, exact }
}

/// Cada camino contra el exacto: media ≤ 1 y p99 ≤ 8 sobre 255.
fn check(drawn: &Drawn) {
    for (label, image) in &drawn.fast {
        let mut diffs: Vec<u8> = image
            .rgb
            .iter()
            .zip(&drawn.exact.rgb)
            .map(|(a, b)| a.abs_diff(*b))
            .collect();
        diffs.sort_unstable();
        let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
        let p99 = diffs[diffs.len() * 99 / 100];
        assert!(mean <= 1.0 && p99 <= 8, "{label}: media {mean}, p99 {p99}");
    }
}

/// Píxeles de tinta (negro sobre blanco).
fn ink(image: &Image) -> f64 {
    let dark: u64 = image
        .rgb
        .iter()
        .step_by(3)
        .map(|&v| 255 - u64::from(v))
        .sum();
    dark as f64 / 255.0
}

fn pixel(image: &Image, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * image.width + x) * 3) as usize;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

/// Dibuja líneas de ancho cero y comprueba que miden 1 px de ancho: la tinta
/// es la longitud encendida, en píxeles.
fn hairline(width: u32, height: u32, content: &str, length: f64) {
    let drawn = draw(page_pdf(width, height, content, "", &[]), true);
    check(&drawn);
    let all = drawn.fast.iter().map(|(l, i)| (l.as_str(), i));
    for (label, image) in all.chain([("exacto", &drawn.exact)]) {
        let ratio = ink(image) / length;
        assert!((ratio - 1.0).abs() < 0.02, "{label}: cobertura {ratio}");
    }
}

/// La página entera sale de `color` por todos los caminos.
fn solid(drawn: &Drawn, color: [u8; 3]) {
    let all = drawn.fast.iter().map(|(l, i)| (l.as_str(), i));
    for (label, image) in all.chain([("exacto", &drawn.exact)]) {
        let wrong = image.rgb.as_chunks::<3>().0.iter().filter(|&&p| p != color);
        assert_eq!(wrong.count(), 0, "{label}");
    }
}

#[test]
fn zero_width_horizontal_vertical_and_diagonal_are_one_pixel() {
    hairline(1000, 40, "0 w 10 20.5 m 990 20.5 l S", 980.0);
    hairline(40, 1000, "0 w 20.5 10 m 20.5 990 l S", 980.0);
    hairline(1000, 300, "0 w 10 10 m 990 290 l S", 980f64.hypot(280.0));
}

#[test]
fn zero_width_dashed_measures_the_dashes_in_user_space() {
    hairline(1000, 40, "[5 5] 0 d 0 w 10 20.5 m 990 20.5 l S", 490.0);
}

#[test]
fn zero_width_under_an_anisotropic_matrix() {
    let wrap = |ops: &str| format!("q 100 0 0 1 0 0 cm 0 w {ops} S Q");
    hairline(1000, 40, &wrap("0.1 20.5 m 9.9 20.5 l"), 980.0);
    hairline(1000, 40, &wrap("5 5 m 5 35 l"), 30.0);
    hairline(1000, 40, &wrap("1 10 m 9 30 l"), 800f64.hypot(20.0));
    hairline(1000, 40, &wrap("[1 1] 0 d 0.5 20.5 m 8.5 20.5 l"), 400.0);
}

/// Líneas de ancho cero en los centros de todas las filas: la página es roja.
#[test]
fn zero_width_lines_on_every_row_paint_the_page() {
    let mut content = String::from("1 0 0 RG 0 w");
    for y in 0..64 {
        content.push_str(&format!(" 0 {y}.5 m 64 {y}.5 l"));
    }
    content.push_str(" S");
    solid(
        &draw(page_pdf(64, 64, &content, "", &[]), true),
        [255, 0, 0],
    );
}

/// Puntos de 6 px cada 12 en una recta, una esquina y una curva.
const DOTTED: &str = "6 w [0 12] 0 d 10 20 m 190 20 l S 10 50 m 100 50 l 100 130 l S \
                      10 140 m 60 195 140 195 190 140 c S";

#[test]
fn zero_length_dashes_with_round_caps_are_dots() {
    let drawn = draw(page_pdf(200, 200, &format!("1 J {DOTTED}"), "", &[]), true);
    check(&drawn);
    for (label, image) in &drawn.fast {
        // Hay punto en los arcos 0 y 12, y hueco en el 6; también en el vértice.
        assert_eq!(pixel(image, 10, 180), [0, 0, 0], "{label}");
        assert_eq!(pixel(image, 22, 180), [0, 0, 0], "{label}");
        assert_eq!(pixel(image, 16, 180), [255, 255, 255], "{label}");
    }
}

#[test]
fn zero_length_dashes_with_square_caps_follow_the_tangent() {
    let drawn = draw(page_pdf(200, 200, &format!("2 J {DOTTED}"), "", &[]), true);
    check(&drawn);
    for (label, image) in &drawn.fast {
        assert_eq!(pixel(image, 8, 178), [0, 0, 0], "{label}");
        assert_eq!(pixel(image, 16, 180), [255, 255, 255], "{label}");
    }
}

#[test]
fn a_dot_falls_on_the_end_of_the_path() {
    for cap in [1, 2] {
        // Longitud 50 y fase 10: puntos en 2, 14, 26, 38 y 50.
        let content = format!("{cap} J 6 w [0 12] 10 d 10 20 m 60 20 l S");
        let drawn = draw(page_pdf(100, 40, &content, "", &[]), true);
        check(&drawn);
        for (label, image) in &drawn.fast {
            assert_eq!(pixel(image, 60, 20), [0, 0, 0], "{label}, extremo {cap}");
        }
    }
}

/// Cuadrados de 10 cada 10 forman una banda que llena la página.
#[test]
fn square_dots_tile_a_solid_page() {
    let content = "1 0 0 RG 10 w 2 J [0 10] 0 d 5 5 m 35 5 l 5 15 m 35 15 l \
                   5 25 m 35 25 l 5 35 m 35 35 l S";
    solid(&draw(page_pdf(40, 40, content, "", &[]), true), [255, 0, 0]);
}

#[test]
fn unknown_operators_are_skipped_inside_and_outside_bx() {
    let content = "0 0 1 rg BX 1 2 foo /N (x) [1] barbaz EX 3 4 zzz 0 0 40 40 re f";
    solid(
        &draw(page_pdf(40, 40, content, "", &[]), false),
        [0, 0, 255],
    );
    let bx = "0 0 1 rg BX 1 2 foo EX 0 0 40 40 re f";
    solid(&draw(page_pdf(40, 40, bx, "", &[]), true), [0, 0, 255]);
}

#[test]
fn postscript_and_unknown_xobjects_are_ignored() {
    let xobject = |subtype: &str| {
        format!("<< /Type /XObject /Subtype /{subtype} /Length 3 >>\nstream\nabc\nendstream")
            .into_bytes()
    };
    let extra = [xobject("PS"), xobject("Rareza")];
    let resources = "/XObject << /P 5 0 R /Q 6 0 R >>";
    let content = "0 1 0 rg /P Do /Q Do 0 0 40 40 re f";
    let pdf = page_pdf(40, 40, content, resources, &extra);
    solid(&draw(pdf, false), [0, 255, 0]);
}

/// Una imagen de 2x2 de un solo color con `/Interpolate`, muy ampliada.
#[test]
fn interpolated_images_are_drawn() {
    let image = b"<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB \
        /BitsPerComponent 8 /Interpolate true /Filter /ASCIIHexDecode /Length 25 >>\n\
        stream\nff0000ff0000ff0000ff0000>\nendstream"
        .to_vec();
    let resources = "/XObject << /I 5 0 R >>";
    for side in [40, 1000] {
        let content = format!("q {side} 0 0 {side} 0 0 cm /I Do Q");
        let pdf = page_pdf(
            side,
            side,
            &content,
            resources,
            std::slice::from_ref(&image),
        );
        solid(&draw(pdf, false), [255, 0, 0]);
    }
}

/// Muchos guiones en una fila, con sus bordes en columnas enteras: el último
/// borde cae justo tras la última columna de la fila.
#[test]
fn many_pixel_aligned_dashes_in_one_row_are_not_lost() {
    hairline(1000, 40, "[5 5] 0 d 1 w 10 20.5 m 990 20.5 l S", 490.0);
    hairline(400, 40, "[2 2] 0 d 1 w 0 20.5 m 300 20.5 l S", 150.0);
}

/// Una rejilla de rectángulos trazados bajo un giro, un reflejo o un sesgo
/// sale por el flujo como en el exacto, y la rejilla lejos del origen también.
/// Con las filas de fuera de la página pasa de los puntos que admite el
/// trazador general en flujo: solo puede salir por la rejilla girada.
#[test]
fn tilted_rect_grids_match_exact() {
    for matrix in [
        "0.9848 0.1736 -0.1736 0.9848 40 0",
        "0 1 1 0 10 10",
        "1 0.08 0.3 0.9 10 10",
    ] {
        for far in [0.0, 500_000.0] {
            let mut content = format!(
                "1 1 1 rg 0 0 300 300 re f q {matrix} cm 1 0 0 1 {0} {0} cm 4 w 0 0 0 RG\n",
                -far
            );
            for row in 0..700 {
                // Las seis primeras filas se ven; el resto, muy lejos.
                let away = if row < 6 { 0.0 } else { 3000.0 };
                for col in 0..6 {
                    let (x, y) = (f64::from(col) * 30.0, f64::from(row) * 30.0 + away);
                    content.push_str(&format!("{} {} 22 22 re\n", far + x, far + y));
                }
            }
            content.push_str("S Q");
            check(&draw(page_pdf(300, 300, &content, "", &[]), true));
        }
    }
}
