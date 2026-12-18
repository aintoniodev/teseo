//! Mide apertura y salto a páginas de `infinito` por fases.
//!
//! Uso: `page_jump_bench FICHERO REPETICIONES PAGINA...`

use std::path::Path;
use std::time::{Duration, Instant};
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::{self, Mode, Options};
use teseo::view::View;

fn median(values: &mut [Duration]) -> Duration {
    values.sort_unstable();
    values[values.len() / 2]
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
    let report = |name: &str, values: &mut Vec<Duration>| {
        let min = values.iter().copied().min().unwrap();
        let med = median(values);
        println!(
            "{name}: min {:.3} ms  mediana {:.3} ms",
            min.as_secs_f64() * 1000.0,
            med.as_secs_f64() * 1000.0
        );
    };
    report("abrir documento", &mut open_times);
    report("abrir árbol", &mut tree_times);
    for (i, &number) in pages.iter().enumerate() {
        report(&format!("pagina p{number}"), &mut page_times[i]);
        report(&format!("salto p{number}"), &mut jump_times[i]);
        report(&format!("escena p{number}"), &mut scene_times[i]);
        report(&format!("dibujo p{number}"), &mut draw_times[i]);
        report(&format!("linea pagina p{number}"), &mut total_times[i]);
    }
}
