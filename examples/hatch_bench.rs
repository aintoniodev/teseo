//! Banco de la aceleración `hatch` sobre la página de `guiones`.
//!
//! Uso: `cargo run --release --example hatch_bench [PDF]`
//! Repite 50 veces la apertura y montaje de la escena, el reconocimiento y el
//! dibujo, y da el mínimo y la mediana de cada fase. Con `TESEO_THREADS=1` mide
//! el mismo trabajo con un solo hilo.

use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::hatch;
use teseo::view::View;

const REPEATS: usize = 50;

fn default_pdf() -> PathBuf {
    let dir = match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    };
    dir.join("singularidad_guiones.pdf")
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

fn main() {
    let pdf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(default_pdf);
    let mut open_ms = Vec::with_capacity(REPEATS);
    let mut recognize_ms = Vec::with_capacity(REPEATS);
    let mut draw_ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let start = Instant::now();
        let doc = match Document::open(&pdf) {
            Ok(doc) => doc,
            Err(error) => {
                eprintln!("no se pudo abrir {}: {error}", pdf.display());
                std::process::exit(2);
            }
        };
        let tree = PageTree::open(&doc).expect("árbol de páginas");
        let page = tree.page(&doc, 1).expect("página 1");
        let scene = build_scene(&doc, &page).expect("escena");
        let view = View::new(&page, 1000);
        open_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        let start = Instant::now();
        let Some(hatch) = hatch::recognize(&scene, &view) else {
            eprintln!("la escena no se reconoció como trama");
            std::process::exit(1);
        };
        recognize_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        let start = Instant::now();
        let image = hatch.render();
        black_box(&image);
        draw_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let (open_min, open_median) = stats(open_ms);
    let (rec_min, rec_median) = stats(recognize_ms);
    let (draw_min, draw_median) = stats(draw_ms);
    println!("abrir+montar: min={open_min:.3} ms mediana={open_median:.3} ms");
    println!("reconocer:    min={rec_min:.3} ms mediana={rec_median:.3} ms");
    println!("dibujar:      min={draw_min:.3} ms mediana={draw_median:.3} ms");
    println!(
        "suma:         min={:.3} ms mediana={:.3} ms",
        open_min + rec_min + draw_min,
        open_median + rec_median + draw_median
    );
}
