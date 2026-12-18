//! Banco de fases de abismo: construcción de escena, dibujo y escritura.
//!
//! Uso: `abismo_bench [PDF] [LADO] [REPETICIONES]`.
//! Con más de un hilo muestra también las fases del camino en flujo: inflar,
//! copiar, cortar/encolar, interpretar (suma de hilos), unir y bloques.

use std::time::{Duration, Instant};
use teseo::content::{build_scene, last_stream_phases};
use teseo::document::Document;
use teseo::image;
use teseo::pages::PageTree;
use teseo::render::{self, Mode, Options};
use teseo::view::View;

fn median(mut values: Vec<Duration>) -> Duration {
    values.sort_unstable();
    values[values.len() / 2]
}

fn report(name: &str, values: &[Duration]) {
    let minimum = values.iter().copied().min().unwrap_or_default();
    let med = median(values.to_vec());
    println!("{name:14}: min {minimum:>12?}  mediana {med:>12?}");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let pdf = args
        .get(1)
        .map(String::as_str)
        .unwrap_or("/Users/antonio/Documents/teseo/.arena/out/singularidad_abismo.pdf");
    let side: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let runs: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
    let doc = Document::open(std::path::Path::new(pdf)).unwrap();
    let tree = PageTree::open(&doc).unwrap();
    let page = tree.page(&doc, 1).unwrap();
    let view = View::new(&page, side as u32);
    let options = Options { mode: Mode::Fast };
    let mut build = Vec::new();
    let mut draw = Vec::new();
    let mut prepare = Vec::new();
    let mut finish = Vec::new();
    let mut write = Vec::new();
    let mut phases = Vec::new();
    for _ in 0..runs {
        let t = Instant::now();
        let scene = build_scene(&doc, &page).unwrap();
        build.push(t.elapsed());
        phases.push(last_stream_phases());
        let t = Instant::now();
        let (image, times) = render::fast::render_timed(&scene, &view, &options).unwrap();
        prepare.push(times.prepare);
        finish.push(times.draw);
        draw.push(t.elapsed());
        let t = Instant::now();
        image::write_ppm("/tmp/teseo_abismo_bench.ppm", &image).unwrap();
        write.push(t.elapsed());
    }
    report("construir", &build);
    if phases.iter().any(Option::is_some) {
        let pick = |f: fn(&teseo::content::StreamPhases) -> Duration| {
            phases.iter().flatten().map(f).collect::<Vec<Duration>>()
        };
        report("inflar", &pick(|p| p.inflate));
        report("copiar", &pick(|p| p.copy));
        report("cortar+cola", &pick(|p| p.cut));
        report("interpretar", &pick(|p| p.interpret));
        report("unir", &pick(|p| p.merge));
        if let Some(last) = phases.iter().flatten().next() {
            println!("bloques={} bytes_inflados={}", last.blocks, last.bytes);
        }
    }
    report("preparar", &prepare);
    report("trazar/componer", &finish);
    report("dibujar", &draw);
    report("escribir", &write);
}
