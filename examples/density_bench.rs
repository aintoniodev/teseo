//! Banco de fases de la cobertura por densidad.
//!
//! Uso: `density_bench [PDF] [LADO] [REPETICIONES]`.

use std::time::{Duration, Instant};
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::density;
use teseo::view::View;

fn report(name: &str, mut values: Vec<Duration>) {
    values.sort_unstable();
    let (min, median) = (values[0], values[values.len() / 2]);
    println!("{name:12}: min {min:?} mediana {median:?}");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pdf = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("/Users/antonio/Documents/teseo/.arena/out/singularidad_ovillo.pdf");
    let side: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let runs: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(9);
    let doc = Document::open(std::path::Path::new(pdf)).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, side);
    let (mut read, mut accumulate, mut paint) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..runs.max(1) {
        let start = Instant::now();
        let scene = build_scene(&doc, &page).unwrap();
        read.push(start.elapsed());
        let start = Instant::now();
        let density = density::recognize(&scene, &view).unwrap();
        accumulate.push(start.elapsed());
        let start = Instant::now();
        std::hint::black_box(density.render());
        paint.push(start.elapsed());
    }
    report("leer", read);
    report("acumular", accumulate);
    report("pintar", paint);
}
