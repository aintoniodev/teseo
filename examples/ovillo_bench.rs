//! Banco de la aceleración `ovillo` sobre el monstruo `singularidad_ovillo.pdf`.
//!
//! Uso: `cargo run --release --example ovillo_bench [PDF] [REPETICIONES]`
//! Repite la apertura y montaje de la escena, el reconocimiento, la
//! acumulación, la combinación y la escritura, y da mínimo y mediana. Con
//! `TESEO_THREADS=1` mide el mismo trabajo con un solo hilo.

use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::image;
use teseo::pages::PageTree;
use teseo::render::fast::ovillo;
use teseo::view::View;

const DEFAULT_REPEATS: usize = 10;

fn default_pdf() -> PathBuf {
    let dir = match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    };
    dir.join("singularidad_ovillo.pdf")
}

fn stats(values: &[f64]) -> (f64, f64) {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let count = sorted.len();
    let median = if count.is_multiple_of(2) {
        0.5 * (sorted[count / 2 - 1] + sorted[count / 2])
    } else {
        sorted[count / 2]
    };
    (sorted[0], median)
}

fn phase(name: &str, values: &[f64]) -> f64 {
    let (min, median) = stats(values);
    println!("{name:12} min={min:.3} ms mediana={median:.3} ms");
    min
}

fn main() {
    let mut args = std::env::args().skip(1);
    let pdf = args.next().map(PathBuf::from).unwrap_or_else(default_pdf);
    let repeats: usize = args
        .next()
        .and_then(|text| text.parse().ok())
        .unwrap_or(DEFAULT_REPEATS);
    let out = std::env::temp_dir().join(format!("teseo_ovillo_bench_{}.ppm", std::process::id()));
    let mut read_ms = Vec::with_capacity(repeats);
    let mut recognize_ms = Vec::with_capacity(repeats);
    let mut accumulate_ms = Vec::with_capacity(repeats);
    let mut combine_ms = Vec::with_capacity(repeats);
    let mut write_ms = Vec::with_capacity(repeats);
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
        let tree = PageTree::open(&doc).expect("árbol de páginas");
        let page = tree.page(&doc, 1).expect("página 1");
        let scene = build_scene(&doc, &page).expect("escena");
        let view = View::new(&page, 1000);
        read_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        let start = Instant::now();
        let Some(acceleration) = ovillo::recognize(&scene, &view) else {
            eprintln!("la escena no se reconoció como ovillo");
            std::process::exit(1);
        };
        recognize_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        let (image, times) = acceleration.render_timed();
        black_box(&image);
        accumulate_ms.push(times.accumulate.as_secs_f64() * 1000.0);
        combine_ms.push(times.combine.as_secs_f64() * 1000.0);

        let start = Instant::now();
        image::write_ppm(&out, &image).expect("escribir PPM");
        write_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        total_ms.push(0.0);
        let total: f64 = read_ms.last().unwrap()
            + recognize_ms.last().unwrap()
            + accumulate_ms.last().unwrap()
            + combine_ms.last().unwrap()
            + write_ms.last().unwrap();
        *total_ms.last_mut().unwrap() = total;
    }
    let _ = std::fs::remove_file(&out);
    let threads = std::env::var("TESEO_THREADS").unwrap_or_else(|_| "todos".into());
    println!("página 1 a 1000 px, {repeats} repeticiones, hilos={threads}");
    let read = phase("leer", &read_ms);
    let recognize = phase("reconocer", &recognize_ms);
    let accumulate = phase("acumular", &accumulate_ms);
    let combine = phase("combinar", &combine_ms);
    let write = phase("escribir", &write_ms);
    let total = phase("suma", &total_ms);
    println!(
        "leer+reconocer+acumular+combinar (mínimos)={:.3} ms; total con escritura={total:.3} ms",
        read + recognize + accumulate + combine
    );
    let _ = write;
}
