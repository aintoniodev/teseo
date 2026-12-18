//! Banco de la aceleración `nest` sobre las páginas de `babel`.
//!
//! Uso: `cargo run --release --example nest_bench -- [PAGINA] [REPETICIONES]`
//! Repite la apertura, el montaje de la escena, el reconocimiento y el dibujo,
//! y da el mínimo y la mediana de cada fase. Con `TESEO_THREADS=1` mide el
//! mismo trabajo con un solo hilo.

use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::nest;
use teseo::view::View;

const REPEATS: usize = 200;

fn default_pdf() -> PathBuf {
    let dir = match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    };
    dir.join("singularidad_babel.pdf")
}

fn stats(mut values: Vec<f64>) -> (f64, f64) {
    values.sort_by(|a, b| a.total_cmp(b));
    let count = values.len();
    let median = if count.is_multiple_of(2) {
        0.5 * (values[count / 2 - 1] + values[count / 2])
    } else {
        values[count / 2]
    };
    (values[0], median)
}

fn phase(name: &str, values: Vec<f64>) -> f64 {
    let (min, median) = stats(values);
    println!("{name:12} min={min:.3} ms mediana={median:.3} ms");
    min
}

fn main() {
    let pdf = default_pdf();
    let page_number: u32 = std::env::args()
        .nth(1)
        .and_then(|text| text.parse().ok())
        .unwrap_or(1);
    let repeats: usize = std::env::args()
        .nth(2)
        .and_then(|text| text.parse().ok())
        .unwrap_or(REPEATS);
    let mut open_ms = Vec::with_capacity(repeats);
    let mut page_ms = Vec::with_capacity(repeats);
    let mut build_ms = Vec::with_capacity(repeats);
    let mut recognize_ms = Vec::with_capacity(repeats);
    let mut draw_ms = Vec::with_capacity(repeats);
    let mut total_ms = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let start = Instant::now();
        let doc = match Document::open(&pdf) {
            Ok(doc) => doc,
            Err(error) => {
                eprintln!("no se pudo abrir {}: {error}", pdf.display());
                std::process::exit(2);
            }
        };
        let after_open = Instant::now();
        let tree = PageTree::open(&doc).expect("árbol de páginas");
        let page = tree.page(&doc, page_number).expect("página");
        let after_page = Instant::now();
        let scene = build_scene(&doc, &page).expect("escena");
        let after_build = Instant::now();
        let view = View::new(&page, 1000);
        let Some(acceleration) = nest::recognize(&scene, &view) else {
            eprintln!("la escena no se reconoció como mosaico anidado");
            std::process::exit(1);
        };
        let after_recognize = Instant::now();
        let image = acceleration.render();
        black_box(&image);
        let after_draw = Instant::now();
        open_ms.push((after_open - start).as_secs_f64() * 1000.0);
        page_ms.push((after_page - after_open).as_secs_f64() * 1000.0);
        build_ms.push((after_build - after_page).as_secs_f64() * 1000.0);
        recognize_ms.push((after_recognize - after_build).as_secs_f64() * 1000.0);
        draw_ms.push((after_draw - after_recognize).as_secs_f64() * 1000.0);
        total_ms.push((after_draw - start).as_secs_f64() * 1000.0);
    }
    println!("página {page_number}, {repeats} repeticiones");
    let open = phase("abrir", open_ms);
    let page = phase("página", page_ms);
    let build = phase("montar", build_ms);
    let recognize = phase("reconocer", recognize_ms);
    let draw = phase("dibujar", draw_ms);
    let total = phase("total", total_ms);
    println!(
        "página mínima={page:.3} ms; abrir+montar+reconocer+dibujar={:.3} ms; total={total:.3} ms",
        open + build + recognize + draw
    );
}
