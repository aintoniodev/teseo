//! Banco del recorte que se va estrechando. Uso: `cebolla_bench PDF [solo-escena]`.

use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::shrink;
use teseo::view::View;

const REPEATS: usize = 15;

fn main() {
    let pdf = std::env::args().nth(1).expect("pdf");
    let only_scene = std::env::args().nth(2).is_some();
    let mut times: [Vec<f64>; 3] = Default::default();
    for _ in 0..if only_scene { 1 } else { REPEATS } {
        let start = Instant::now();
        let doc = Document::open(std::path::Path::new(&pdf)).expect("abrir");
        let tree = PageTree::open(&doc).expect("árbol");
        let page = tree.page(&doc, 1).expect("página");
        let scene = build_scene(&doc, &page).expect("escena");
        times[0].push(start.elapsed().as_secs_f64());
        if only_scene {
            continue;
        }
        let view = View::new(&page, 1000);
        let start = Instant::now();
        let job = shrink::recognize(&scene, &view).expect("reconocida");
        times[1].push(start.elapsed().as_secs_f64());
        let start = Instant::now();
        assert!(job.render().is_some());
        times[2].push(start.elapsed().as_secs_f64());
    }
    for (name, mut values) in ["escena", "preparar", "dibujar"].into_iter().zip(times) {
        values.sort_by(f64::total_cmp);
        if !values.is_empty() {
            let (min, median) = (values[0], values[values.len() / 2]);
            println!("{name}: mínimo {min:.3} s, mediana {median:.3} s");
        }
    }
}
