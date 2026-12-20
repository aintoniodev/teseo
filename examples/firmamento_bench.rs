//! Mide por fases la primera página de `singularidad_firmamento.pdf`.
//!
//! Uso: `firmamento_bench [FICHERO] [LADO] [REPETICIONES]`.
//! Imprime el mínimo y la mediana de cada fase. El número de hilos lo fija
//! `TESEO_THREADS` (por omisión, todos los disponibles).

use std::path::{Path, PathBuf};
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::image;
use teseo::pages::PageTree;
use teseo::render::fast;
use teseo::render::{Mode, Options};
use teseo::view::View;

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let n = values.len();
    if n % 2 == 1 {
        values[n / 2]
    } else {
        0.5 * (values[n / 2 - 1] + values[n / 2])
    }
}

fn report(name: &str, values: &mut [f64]) {
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let med = median(values);
    println!("{name:<10} min {min:.3} ms  mediana {med:.3} ms");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pdf = args.first().map(PathBuf::from).unwrap_or_else(|| {
        let out = std::env::var("TESEO_ARENA_OUT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(".arena").join("out"));
        out.join("singularidad_firmamento.pdf")
    });
    let side: u32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let reps: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(10);
    let out = std::env::temp_dir().join("teseo_firmamento_bench.ppm");
    let mut open_ms = Vec::with_capacity(reps);
    let mut scene_ms = Vec::with_capacity(reps);
    let mut prepare_ms = Vec::with_capacity(reps);
    let mut draw_ms = Vec::with_capacity(reps);
    let mut write_ms = Vec::with_capacity(reps);
    let options = Options { mode: Mode::Fast };
    for _ in 0..reps {
        let t = Instant::now();
        let doc = Document::open(Path::new(&pdf)).expect("abrir PDF");
        let tree = PageTree::open(&doc).expect("árbol de páginas");
        let page = tree.page(&doc, 1).expect("página 1");
        let view = View::new(&page, side);
        open_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = Instant::now();
        let scene = build_scene(&doc, &page).expect("escena");
        scene_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = Instant::now();
        let (image, phases) = fast::render_timed(&scene, &view, &options).expect("dibujo");
        let total = t.elapsed().as_secs_f64() * 1000.0;
        let prepare = phases.prepare.as_secs_f64() * 1000.0;
        prepare_ms.push(prepare);
        draw_ms.push(total - prepare);
        let t = Instant::now();
        image::write_ppm(&out, &image).expect("escribir PPM");
        write_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let threads = std::env::var("TESEO_THREADS").unwrap_or_else(|_| {
        format!(
            "{} (todos)",
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        )
    });
    println!("lado={side} repeticiones={reps} hilos={threads}");
    report("abrir", &mut open_ms);
    report("escena", &mut scene_ms);
    report("preparar", &mut prepare_ms);
    report("dibujar", &mut draw_ms);
    report("ppm", &mut write_ms);
}
