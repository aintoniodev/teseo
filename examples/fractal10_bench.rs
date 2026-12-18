//! Mide por fases y por repeticiones las páginas de `fractal` e `infinito`.
//!
//! Uso: `fractal10_bench FICHERO LADO PAGINA REPETICIONES`.

use std::path::Path;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::memo;
use teseo::view::View;

fn stats(mut values: Vec<f64>) -> (f64, f64) {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    (values[0], values[values.len() / 2])
}

fn report(name: &str, values: Vec<f64>) {
    let (min, median) = stats(values);
    println!("{name}: min {min:.3} ms  mediana {median:.3} ms");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 4 {
        eprintln!("uso: fractal10_bench FICHERO LADO PAGINA REPETICIONES");
        std::process::exit(2);
    }
    let path = Path::new(&args[0]);
    let side: u32 = args[1].parse().expect("lado");
    let page_number: u32 = args[2].parse().expect("página");
    let reps: usize = args[3].parse().expect("repeticiones");
    let mut open = Vec::new();
    let mut page_time = Vec::new();
    let mut scene_time = Vec::new();
    let mut recognize = Vec::new();
    let mut draw = Vec::new();
    let mut leaf = Vec::new();
    let mut levels = Vec::new();
    let mut root = Vec::new();
    let mut page_render = Vec::new();
    let mut total = Vec::new();
    for _ in 0..reps {
        let start = Instant::now();
        let doc = Document::open(path).expect("abrir documento");
        open.push(start.elapsed().as_secs_f64() * 1000.0);
        let tree = PageTree::open(&doc).expect("árbol de páginas");
        let page_start = Instant::now();
        let page = tree.page(&doc, page_number).expect("página");
        page_time.push(page_start.elapsed().as_secs_f64() * 1000.0);
        let t_scene = Instant::now();
        let scene = build_scene(&doc, &page).expect("escena");
        scene_time.push(t_scene.elapsed().as_secs_f64() * 1000.0);
        let view = View::new(&page, side);
        let t_rec = Instant::now();
        let memo = memo::recognize(&scene, &view).expect("reconocer memo");
        recognize.push(t_rec.elapsed().as_secs_f64() * 1000.0);
        let t_draw = Instant::now();
        let (_image, timings) = memo.render_timed().expect("dibujar");
        draw.push(t_draw.elapsed().as_secs_f64() * 1000.0);
        leaf.push(timings.leaf_ms);
        levels.push(timings.levels_ms);
        root.push(timings.root_ms);
        page_render.push(timings.page_ms);
        total.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    let threads = std::env::var("TESEO_THREADS").unwrap_or_else(|_| "todos".into());
    println!("hilos={threads} repeticiones={reps}");
    report("abrir documento", open);
    report("localizar página", page_time);
    report("escena", scene_time);
    report("reconocer", recognize);
    report("hoja", leaf);
    report("niveles", levels);
    report("raíz", root);
    report("página (dibujo)", page_render);
    report("dibujar", draw);
    report("total", total);
}
