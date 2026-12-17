//! Banco de las marcas diminutas sobre la página de `abismo`.
//!
//! Uso: `cargo run --release --example tiny_bench [PDF] [REPETICIONES]`
//! Repite la apertura y el montaje de la escena, el reparto y el dibujo, y da
//! el mínimo y la mediana de cada fase. El montaje de cada repetición se hace
//! en un proceso hijo para que la memoria no se acumule entre repeticiones.
//! Con `TESEO_THREADS=1` mide lo mismo con un solo hilo.

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast;
use teseo::render::{Mode, Options};
use teseo::view::View;

fn default_pdf() -> PathBuf {
    let dir = match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    };
    dir.join("singularidad_abismo.pdf")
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

fn mount_once(pdf: &Path) {
    let started = Instant::now();
    let doc = Document::open(pdf).expect("documento");
    let tree = PageTree::open(&doc).expect("árbol de páginas");
    let page = tree.page(&doc, 1).expect("página 1");
    let scene = build_scene(&doc, &page).expect("escena");
    black_box(&scene);
    black_box(started.elapsed());
}

fn main() {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if first.as_deref() == Some("--mount-only") {
        let pdf = args.next().map(PathBuf::from).unwrap_or_else(default_pdf);
        mount_once(&pdf);
        return;
    }
    let pdf = first.map(PathBuf::from).unwrap_or_else(default_pdf);
    let repeats: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(5);
    let exe = std::env::current_exe().expect("ejecutable actual");

    let mut open_ms = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let started = Instant::now();
        let status = Command::new(&exe)
            .arg("--mount-only")
            .arg(&pdf)
            .status()
            .expect("proceso de montaje");
        assert!(status.success(), "el hijo de montaje falló");
        open_ms.push(started.elapsed().as_secs_f64() * 1000.0);
    }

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
    let options = Options { mode: Mode::Fast };
    let mut prepare_ms = Vec::with_capacity(repeats);
    let mut draw_ms = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let (image, times) = match fast::render_timed(&scene, &view, &options) {
            Ok(result) => result,
            Err(error) => {
                eprintln!("no se pudo dibujar {}: {error}", pdf.display());
                std::process::exit(1);
            }
        };
        black_box(&image);
        prepare_ms.push(times.prepare.as_secs_f64() * 1000.0);
        draw_ms.push(times.draw.as_secs_f64() * 1000.0);
    }
    let (open_min, open_median) = stats(open_ms);
    let (pre_min, pre_median) = stats(prepare_ms);
    let (draw_min, draw_median) = stats(draw_ms);
    println!("montar:   min={open_min:.3} ms mediana={open_median:.3} ms");
    println!("repartir: min={pre_min:.3} ms mediana={pre_median:.3} ms");
    println!("dibujar:  min={draw_min:.3} ms mediana={draw_median:.3} ms");
    println!(
        "dibujo:   min={:.3} ms mediana={:.3} ms",
        pre_min + draw_min,
        pre_median + draw_median
    );
}
