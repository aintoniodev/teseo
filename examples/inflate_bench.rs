//! Banco de la descompresión Flate de la imagen de `gigapixel`.
//!
//! Uso: `inflate_bench [PDF] [REPETICIONES]`
//! Descomprime el primer flujo Flate de imagen de la página 1 con un
//! `callback` vacío y da el mínimo y la mediana de la pared y los GB/s de
//! salida. El número de hilos lo fija `TESEO_THREADS`.

use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::flate::inflate_chunks;
use teseo::pages::PageTree;
use teseo::scene::{ImageData, Op};

fn default_pdf() -> PathBuf {
    let dir = match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    };
    dir.join("singularidad_gigapixel.pdf")
}

fn flate_range(scene: &teseo::Scene) -> (teseo::source::Source, std::ops::Range<usize>) {
    for node in &scene.nodes {
        for op in &node.ops {
            if let Op::Image { image, .. } = op {
                let image = &scene.images[image.index()];
                if let ImageData::Flate { source, range, .. } = &image.data {
                    return (source.clone(), range.clone());
                }
            }
        }
    }
    panic!("la escena no tiene ninguna imagen Flate");
}

fn main() {
    let pdf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(default_pdf);
    let repeats: usize = std::env::args()
        .nth(2)
        .map(|s| s.parse().expect("repeticiones"))
        .unwrap_or(3);
    let doc = Document::open(&pdf).expect("documento");
    let tree = PageTree::open(&doc).expect("árbol de páginas");
    let page = tree.page(&doc, 1).expect("página 1");
    let scene = build_scene(&doc, &page).expect("escena");
    let (source, range) = flate_range(&scene);
    let input = &source[range];
    let mut times = Vec::with_capacity(repeats);
    let mut total = 0u64;
    for _ in 0..repeats {
        let start = Instant::now();
        total = inflate_chunks(input, |_, _| {}).expect("inflar");
        times.push(start.elapsed().as_secs_f64());
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let min = times[0];
    let median = times[times.len() / 2];
    println!(
        "entrada={} salida={} min={:.1} ms mediana={:.1} ms salida/s={:.2} GB/s",
        input.len(),
        total,
        min * 1e3,
        median * 1e3,
        total as f64 / min / 1e9
    );
}
