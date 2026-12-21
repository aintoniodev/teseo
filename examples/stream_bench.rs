//! Mide el dibujo en flujo de la primera página de un PDF, repitiendo y
//! dando mínimo y mediana de la pared y de la CPU de cada fase, sumada entre
//! hilos. Con `escena` mide en su lugar el camino con escena completa,
//! separando construir, preparar y dibujar.
//!
//! Uso: `stream_bench PDF LADO REPETICIONES [flujo|escena]`.

use std::time::{Duration, Instant};
use teseo::content::{build_scene, last_stream_phases, render_page_streaming};
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::{Mode, Options};
use teseo::view::View;

fn summary(name: &str, mut values: Vec<Duration>) {
    values.sort();
    let min = values.first().copied().unwrap_or_default();
    let median = values.get(values.len() / 2).copied().unwrap_or_default();
    println!(
        "{name:>11}: mínimo {:8.1} ms  mediana {:8.1} ms",
        min.as_secs_f64() * 1e3,
        median.as_secs_f64() * 1e3
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("uso: stream_bench PDF LADO REPETICIONES [flujo|escena]");
        std::process::exit(2);
    }
    let side: u32 = args[2].parse().expect("lado no válido");
    let reps: usize = args[3].parse().expect("repeticiones no válidas");
    let mode = args.get(4).map(String::as_str).unwrap_or("flujo");
    let doc = Document::open(std::path::Path::new(&args[1])).expect("no se pudo abrir");
    let tree = PageTree::open(&doc).expect("árbol de páginas");
    let page = tree.page(&doc, 1).expect("página 1");
    let view = View::new(&page, side);
    let mut totals = Vec::new();
    let mut builds = Vec::new();
    let mut prepares = Vec::new();
    let mut draws = Vec::new();
    let mut phases = Vec::new();
    let trace_path = std::env::var("TESEO_TRACE_OUT").ok();
    for _ in 0..reps {
        let origin = teseo::trace::mark();
        let start = Instant::now();
        if mode == "escena" {
            let scene = build_scene(&doc, &page).expect("escena");
            builds.push(start.elapsed());
            let options = Options { mode: Mode::Fast };
            let (_, times) =
                teseo::render::fast::render_timed(&scene, &view, &options).expect("dibujo");
            prepares.push(times.prepare);
            draws.push(times.draw);
        } else {
            let image = render_page_streaming(&doc, &page, &view).expect("flujo");
            assert!(image.is_some(), "la página no va por el camino en flujo");
            phases.push(last_stream_phases());
        }
        totals.push(start.elapsed());
        let events = teseo::trace::take(origin);
        if let Some(path) = &trace_path {
            std::fs::write(format!("{path}.{}", totals.len()), events).expect("trace");
        }
    }
    summary("total", totals);
    if mode == "escena" {
        summary("construir", builds);
        summary("preparar", prepares);
        summary("dibujar", draws);
        return;
    }
    let pick = |f: fn(&teseo::content::StreamPhases) -> Duration| phases.iter().map(f).collect();
    summary("inflar", pick(|p| p.inflate));
    summary("interpretar", pick(|p| p.interpret));
    summary("preparar", pick(|p| p.prepare));
    summary("dibujar", pick(|p| p.draw));
    summary("terminar", pick(|p| p.finish));
    summary("repetir", pick(|p| p.redo));
    if let Some(p) = phases.first() {
        println!("bloques: {}  repetidos: {}", p.blocks, p.redone);
    }
}
