//! Banco del pergamino: tiempo por fase de una página normal de un documento
//! largo, como las pide el scroll de la arena (varias páginas seguidas en un
//! mismo proceso).
//!
//! Uso: `cargo run --release --example pergamino_bench -- PDF LADO PAGINAS [PRIMERA]`
//!
//! Dibuja `PAGINAS` páginas seguidas a partir de `PRIMERA` (por defecto 2) y da
//! el mínimo y la mediana de montar la escena y de dibujarla. Con
//! `TESEO_THREADS=1` mide con un hilo.

use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::{self, Mode, Options};
use teseo::view::View;

fn stats(mut values: Vec<f64>) -> (f64, f64) {
    values.sort_by(|a, b| a.total_cmp(b));
    (values[0], values[values.len() / 2])
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pdf = PathBuf::from(args.get(1).expect("PDF"));
    let side: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let count: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(100);
    let first: u32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(2);
    let doc = Document::open(&pdf).expect("documento");
    let tree = PageTree::open(&doc).expect("árbol de páginas");
    let options = Options { mode: Mode::Fast };
    let (mut mount, mut draw) = (Vec::new(), Vec::new());
    for number in first..first + count {
        let start = Instant::now();
        let page = tree.page(&doc, number).expect("página");
        let view = View::new(&page, side);
        let scene = build_scene(&doc, &page).expect("escena");
        mount.push(start.elapsed().as_secs_f64() * 1000.0);
        let start = Instant::now();
        let image = render::render(&scene, &view, &options).expect("dibujo");
        draw.push(start.elapsed().as_secs_f64() * 1000.0);
        std::hint::black_box(image);
    }
    let (mount_min, mount_med) = stats(mount);
    let (draw_min, draw_med) = stats(draw);
    println!("montar  min {mount_min:.3} ms  mediana {mount_med:.3} ms");
    println!("dibujar min {draw_min:.3} ms  mediana {draw_med:.3} ms");
}
