//! Mide apertura y salto a páginas de `infinito` por fases.
//!
//! Uso: `page_jump_bench FICHERO REPETICIONES PAGINA...`
//!
//! `TESEO_BENCH_SIN_DIBUJO=1` quita el dibujo. `TESEO_BENCH_REPARTO=N` añade
//! N construcciones medidas del índice de cadena: inflado, pares, búsqueda y
//! análisis de nodos, reserva, validación y espera del hilo más lento.

use std::path::Path;
use std::time::{Duration, Instant};
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::{ChainProfile, PageTree};
use teseo::render::{self, Mode, Options};
use teseo::sys::process_cpu_time;
use teseo::view::View;

fn median(values: &mut [Duration]) -> Duration {
    values.sort_unstable();
    values[values.len() / 2]
}

fn ms(value: Duration) -> f64 {
    value.as_secs_f64() * 1000.0
}

fn report(name: &str, values: &mut [Duration]) {
    let min = values.iter().copied().min().unwrap();
    let med = median(values);
    println!("{name}: min {:.3} ms  mediana {:.3} ms", ms(min), ms(med));
}

/// Espera del hilo más lento: del primer hilo que acaba al último.
fn slowest_wait(profile: &ChainProfile) -> Duration {
    let finished = profile.worker_finish.iter().filter(|d| !d.is_zero());
    let first = finished.clone().min().copied().unwrap_or_default();
    let last = finished.max().copied().unwrap_or_default();
    last - first
}

fn chain_breakdown(doc: &Document, tree: &PageTree, repetitions: usize) {
    let mut fields: Vec<(&str, Vec<Duration>)> = [
        "reparto: construir (pared)",
        "reparto: CPU del proceso",
        "reparto: reservar (serie)",
        "reparto: inflar+extraer (pared)",
        "reparto: validar cadena",
        "reparto: espera del hilo más lento",
        "reparto: CPU inflar",
        "reparto: CPU pares",
        "reparto: CPU buscar y analizar nodos",
    ]
    .into_iter()
    .map(|name| (name, Vec::new()))
    .collect();
    let mut last = None;
    for _ in 0..repetitions {
        let cpu = process_cpu_time();
        let t = Instant::now();
        let Some(profile) = tree.chain_profile(doc) else {
            println!("reparto: el árbol no es una cadena");
            return;
        };
        let values = [
            t.elapsed(),
            process_cpu_time() - cpu,
            profile.alloc,
            profile.extract,
            profile.validate,
            slowest_wait(&profile),
            profile.inflate_cpu,
            profile.pairs_cpu,
            profile.scan_cpu,
        ];
        for ((_, list), value) in fields.iter_mut().zip(values) {
            list.push(value);
        }
        last = Some(profile);
    }
    for (name, list) in &mut fields {
        report(name, list);
    }
    if let Some(p) = last {
        let nodes = p.nodes.max(1) as f64;
        println!(
            "reparto: {} object streams lentos, {:.1} MB inflados, {} objetos, {} nodos",
            p.slow_streams,
            p.inflated_bytes as f64 / 1e6,
            p.objects,
            p.nodes
        );
        println!(
            "reparto: {:.1} ns de buscar y analizar por nodo, {:.0} bytes inflados por nodo",
            p.scan_cpu.as_nanos() as f64 / nodes,
            p.inflated_bytes as f64 / nodes
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("uso: page_jump_bench FICHERO REPETICIONES PAGINA...");
        std::process::exit(2);
    }
    let path = Path::new(&args[0]);
    let repetitions: usize = args[1].parse().expect("repeticiones");
    let pages: Vec<u32> = args[2..]
        .iter()
        .map(|s| s.parse().expect("página"))
        .collect();
    let mut open_times = Vec::new();
    let mut tree_times = Vec::new();
    let mut page_times: Vec<Vec<Duration>> = vec![Vec::new(); pages.len()];
    let mut jump_times: Vec<Vec<Duration>> = vec![Vec::new(); pages.len()];
    let mut scene_times: Vec<Vec<Duration>> = vec![Vec::new(); pages.len()];
    let mut draw_times: Vec<Vec<Duration>> = vec![Vec::new(); pages.len()];
    let mut total_times: Vec<Vec<Duration>> = vec![Vec::new(); pages.len()];
    for _ in 0..repetitions {
        let t = Instant::now();
        let doc = Document::open(path).unwrap();
        open_times.push(t.elapsed());
        let t = Instant::now();
        let tree = PageTree::open(&doc).unwrap();
        tree_times.push(t.elapsed());
        for (i, &number) in pages.iter().enumerate() {
            let page_start = Instant::now();
            let t = Instant::now();
            let page = tree.page(&doc, number).unwrap();
            page_times[i].push(t.elapsed());
            let t = Instant::now();
            let scene = build_scene(&doc, &page).unwrap();
            scene_times[i].push(t.elapsed());
            let t = Instant::now();
            if std::env::var_os("TESEO_BENCH_SIN_DIBUJO").is_none() {
                let view = View::new(&page, 1000);
                let _image = render::render(&scene, &view, &Options { mode: Mode::Fast }).unwrap();
            }
            draw_times[i].push(t.elapsed());
            total_times[i].push(page_start.elapsed());
            // Segunda búsqueda de la misma página, fuera de la línea: con el
            // índice ya hecho mide solo el salto; la diferencia es el índice.
            let t = Instant::now();
            let again = tree.page(&doc, number).unwrap();
            jump_times[i].push(t.elapsed());
            assert_eq!(again.contents, page.contents);
        }
    }
    report("abrir documento", &mut open_times);
    report("abrir árbol", &mut tree_times);
    for (i, &number) in pages.iter().enumerate() {
        report(&format!("pagina p{number}"), &mut page_times[i]);
        report(&format!("salto p{number}"), &mut jump_times[i]);
        report(&format!("escena p{number}"), &mut scene_times[i]);
        report(&format!("dibujo p{number}"), &mut draw_times[i]);
        report(&format!("linea pagina p{number}"), &mut total_times[i]);
    }
    let breakdown: usize = std::env::var("TESEO_BENCH_REPARTO")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if breakdown > 0 {
        let doc = Document::open(path).unwrap();
        let tree = PageTree::open(&doc).unwrap();
        chain_breakdown(&doc, &tree, breakdown);
    }
}
