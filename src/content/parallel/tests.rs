use super::*;
use crate::content::{ParallelOptions, build_scene, build_scene_with_options_stats, same_scene};
use crate::document::Document;
use crate::pages::PageTree;
use crate::scene::Scene;
use std::path::PathBuf;

fn build_with_options(
    doc: &Document,
    page: &crate::pages::PageInfo,
    options: ParallelOptions,
) -> Result<(Scene, ParallelStats), Error> {
    build_scene_with_options_stats(doc, page, options)
}

fn arena_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("TESEO_ARENA_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".arena/out"));
    if dir.is_dir() { Some(dir) } else { None }
}

#[test]
fn parallel_equals_serial_on_real_pages() {
    let Some(dir) = arena_dir() else {
        eprintln!("sin directorio de la arena; se omite la prueba de páginas reales");
        return;
    };
    let pages = ["abismo", "ovillo", "guiones", "oraculo"];
    let thread_counts = [1usize, 3, 10];
    let chunk_sizes = [64 * 1024usize, 1024 * 1024, DEFAULT_CHUNK_BYTES];
    for name in pages {
        let path = dir.join(format!("singularidad_{name}.pdf"));
        let Ok(doc) = Document::open(&path) else {
            eprintln!("no se pudo abrir {path:?}; se omite");
            continue;
        };
        let tree = PageTree::open(&doc).unwrap();
        let page = tree.page(&doc, 1).unwrap();
        let serial = build_scene(&doc, &page).unwrap();
        for threads in thread_counts {
            for chunk_bytes in chunk_sizes {
                let options = ParallelOptions {
                    chunk_bytes,
                    threads,
                };
                let (parallel, stats) = build_with_options(&doc, &page, options).unwrap();
                assert!(
                    same_scene(&serial, &parallel),
                    "{name} con {threads} hilos y trozos de {chunk_bytes} difiere del camino en serie"
                );
                if name == "abismo" {
                    eprintln!(
                        "{name} hilos={threads} trozo={chunk_bytes} trozos={} aceptados_a_la_primera={} rehechos={}",
                        stats.chunks, stats.accepted_first, stats.redone
                    );
                }
            }
        }
    }
}

fn classic_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_off
        )
        .as_bytes(),
    );
    out
}

fn stream_body(dict: &str, data: &str) -> Vec<u8> {
    format!(
        "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
    .into_bytes()
}

fn make_page_pdf(resources: &str, content: &str, extras: &[Vec<u8>]) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources {resources} /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream_body("", content),
    ];
    objects.extend_from_slice(extras);
    classic_pdf(&objects)
}

fn check_redone(pdf: Vec<u8>, label: &str) {
    let doc = Document::from_bytes(pdf).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let serial = build_scene(&doc, &page).unwrap();
    let (parallel, stats) = build_scene_with_options_stats(
        &doc,
        &page,
        ParallelOptions {
            chunk_bytes: 1 << 20,
            threads: 2,
        },
    )
    .unwrap();
    assert!(
        stats.redone >= 1,
        "{label}: se esperaba al menos un trozo rehecho, hubo {} aceptados y {} rehechos",
        stats.accepted_first,
        stats.redone
    );
    assert!(
        same_scene(&serial, &parallel),
        "{label}: la escena rehecha difiere de la serie"
    );
}

#[test]
fn redo_when_q_pops_more_than_chunk_pushed() {
    check_redone(
        make_page_pdf("<< >>", "Q Q 0.2 0.3 0.4 rg 0 0 10 10 re f", &[]),
        "Q bajo el trozo",
    );
}

#[test]
fn redo_on_do_form() {
    let form = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << >>",
        "0 0 5 5 re 0 1 0 rg f",
    );
    let pdf = make_page_pdf(
        "<< /XObject << /F 5 0 R >> >>",
        "q 1 0 0 1 2 3 cm /F Do Q",
        &[form],
    );
    check_redone(pdf, "Do de formulario");
}

#[test]
fn redo_on_sh() {
    let shading =
        b"<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] /Function 6 0 R >>".to_vec();
    let func = stream_body(
        "/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1]",
        "{ pop pop 1 0 0 }",
    );
    let pdf = make_page_pdf(
        "<< /Shading << /S 5 0 R >> >>",
        "0.5 0.5 0.2 rg /S sh 0 0 10 10 re f",
        &[shading, func],
    );
    check_redone(pdf, "sh de sombreado");
}

#[test]
fn redo_on_gs() {
    let gs = b"<< /Type /ExtGState /ca 0.5 /BM /Multiply >>".to_vec();
    let pdf = make_page_pdf(
        "<< /ExtGState << /G0 5 0 R >> >>",
        "0.9 0.1 0.2 rg /G0 gs 0 0 1 1 re f",
        &[gs],
    );
    check_redone(pdf, "gs de estado gráfico");
}

#[test]
fn redo_on_gs_soft_mask_that_creates_node() {
    let gs = b"<< /Type /ExtGState /SMask << /S /Luminosity /G 6 0 R >> >>".to_vec();
    let mask = stream_body(
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << >>",
        "0 0 5 5 re 1 g f",
    );
    let pdf = make_page_pdf(
        "<< /ExtGState << /G0 5 0 R >> >>",
        "q /G0 gs 0.2 0.3 0.4 rg 0 0 1 1 re f Q",
        &[gs, mask],
    );
    check_redone(pdf, "gs con máscara suave");
}

#[test]
fn redo_on_pattern_that_creates_nodes() {
    let pattern = stream_body(
        "/Type /Pattern /PatternType 1 /PaintType 1 /TilingType 2 /BBox [0 0 10 10] /XStep 10 /YStep 10 /Matrix [2 0 0 1 3 4] /Resources << >>",
        "0 0 5 5 re f",
    );
    let pdf = make_page_pdf(
        "<< /Pattern << /P 5 0 R >> >>",
        "/Pattern cs /P scn 0 0 10 10 re f",
        &[pattern],
    );
    check_redone(pdf, "patrón de mosaico");
}

fn assert_parallel_equals_serial(pdf: Vec<u8>, chunk_bytes: usize) {
    let doc = Document::from_bytes(pdf).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let serial = build_scene(&doc, &page).unwrap();
    for threads in [1usize, 2] {
        let (parallel, _) = build_scene_with_options_stats(
            &doc,
            &page,
            ParallelOptions {
                chunk_bytes,
                threads,
            },
        )
        .unwrap();
        assert!(
            same_scene(&serial, &parallel),
            "con {threads} hilos y trozos de {chunk_bytes} difiere de la serie"
        );
    }
}

#[test]
fn inherited_stroke_color_groups_like_serial() {
    let resources = "<< /ExtGState << /F << /ca 0.5 >> /H << /CA 0.5 >> >> \
                     /Pattern << /P 5 0 R >> /ColorSpace << /N [/Separation /None \
                     /DeviceGray << /FunctionType 2 /Domain [0 1] /N 1 >>] >> >>";
    let pattern = b"<< /Type /Pattern /PatternType 2 /Shading << /ShadingType 2 \
                    /ColorSpace /DeviceRGB /Coords [0 0 100 0] /Function << /FunctionType 2 \
                    /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >> >>"
        .to_vec();
    let filler = "1 1 2 2 re f ".repeat(30);
    for stroke in ["/Pattern CS /P SCN", "/N CS 1 SCN", "0 0 1 RG"] {
        for alpha in ["/F gs", "/H gs"] {
            let content =
                format!("{stroke} {filler} {alpha} 10 10 50 50 re B {filler} 5 5 m 9 9 l b");
            let pdf = make_page_pdf(resources, &content, std::slice::from_ref(&pattern));
            for chunk_bytes in [32, 100, 1 << 20] {
                assert_parallel_equals_serial(pdf.clone(), chunk_bytes);
            }
        }
    }
}

fn font_object() -> Vec<u8> {
    b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec()
}

#[test]
fn clip_before_path_then_fill_and_another_paint() {
    let pdf = make_page_pdf("<< >>", "W 38 83 m\nf\n19 72 m b* ", &[]);
    assert_parallel_equals_serial(pdf, 13);
}

#[test]
fn clip_before_rectangle_then_two_fills() {
    let pdf = make_page_pdf("<< >>", "W 76 77 18 7 re\nF\n74 26 23 4 re F\n", &[]);
    assert_parallel_equals_serial(pdf, 65);
}

#[test]
fn clip_before_path_then_stroke_and_fill() {
    let pdf = make_page_pdf("<< >>", "W 64 40 m S 0.2 0.3 m\nF\n", &[]);
    assert_parallel_equals_serial(pdf, 5);
}

#[test]
fn clip_before_path_then_text_and_next_run() {
    let pdf = make_page_pdf(
        "<< /Font << /F1 5 0 R >> >>",
        "/F1 26 Tf\nW* 24 29 9 26 re b 1 2 (m) \"\n[(x) (y z)] ",
        &[font_object()],
    );
    assert_parallel_equals_serial(pdf, 5);
}

#[test]
fn random_streams_match_serial_with_strings_arrays_comments_and_state_cuts() {
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }
    let mut rng = Rng(0x1234_5678);
    for case in 0..6usize {
        let mut content = String::from("/F1 20 Tf ");
        let mut depth = 0usize;
        for _ in 0..30 {
            match rng.below(11) {
                0 => {
                    content.push_str("q ");
                    depth += 1;
                }
                1 if depth > 0 => {
                    content.push_str("Q ");
                    depth -= 1;
                }
                2 => content.push_str("1 0 0 1 2 3 cm "),
                3 => content.push_str("0.2 0.3 0.4 rg "),
                4 => content.push_str("0 0 10 10 re "),
                5 => content.push_str("f "),
                6 => content.push_str("[(a b) -20 (c\\)d)] TJ "),
                7 => content.push_str("(hola \\(mundo\\) 1 2 re) Tj "),
                8 => content.push_str("% comentario con re Q f\n"),
                9 => content.push_str("/Tag <</K [(x)] /V 1>> BDC "),
                _ => content.push_str("EMC "),
            }
        }
        while depth > 0 {
            content.push_str("Q ");
            depth -= 1;
        }
        let pdf = make_page_pdf("<< /Font << /F1 5 0 R >> >>", &content, &[font_object()]);
        let doc = Document::from_bytes(pdf).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        let page = tree.page(&doc, 1).unwrap();
        let serial = build_scene(&doc, &page).unwrap();
        let (parallel, stats) = build_scene_with_options_stats(
            &doc,
            &page,
            ParallelOptions {
                chunk_bytes: 1 + rng.below(30),
                threads: 2,
            },
        )
        .unwrap();
        assert!(
            same_scene(&serial, &parallel),
            "caso {case}: el índice estructural difiere de la serie ({stats:?})"
        );
    }
}
