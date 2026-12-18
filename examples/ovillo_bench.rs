//! Banco de fases de la aceleración de ovillo.
//!
//! Uso: `ovillo_bench [PDF] [LADO] [REPETICIONES]`.

use std::time::{Duration, Instant};
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::image;
use teseo::pages::PageTree;
use teseo::render::fast::ovillo;
use teseo::view::View;

fn median(mut values: Vec<Duration>) -> Duration {
    values.sort_unstable();
    values[values.len() / 2]
}

fn report(name: &str, values: &[Duration]) {
    let minimum = values.iter().copied().min().unwrap_or_default();
    let med = median(values.to_vec());
    println!("{name:12}: min {minimum:?} mediana {med:?}");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pdf = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("/Users/antonio/Documents/teseo/.arena/out/singularidad_ovillo.pdf");
    let side: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let runs: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
    let doc = Document::open(std::path::Path::new(pdf)).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, side as u32);
    let mut read = Vec::new();
    let mut recognize = Vec::new();
    let mut accumulate = Vec::new();
    let mut combine = Vec::new();
    let mut fallback = Vec::new();
    let mut write = Vec::new();
    for _ in 0..runs {
        let t = Instant::now();
        let scene = build_scene(&doc, &page).unwrap();
        read.push(t.elapsed());
        let t = Instant::now();
        let ovillo = ovillo::recognize(&scene, &view).unwrap();
        recognize.push(t.elapsed());
        let (image, times) = ovillo.render_timed();
        accumulate.push(times.accumulate);
        combine.push(times.combine);
        fallback.push(times.fallback);
        let t = Instant::now();
        image::write_ppm("/tmp/teseo_ovillo2/bench_p1.ppm", &image).unwrap();
        write.push(t.elapsed());
    }
    report("leer", &read);
    report("reconocer", &recognize);
    report("acumular", &accumulate);
    report("combinar", &combine);
    report("barrido", &fallback);
    report("escribir", &write);
}
