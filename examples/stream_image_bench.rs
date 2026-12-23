//! Banco de la reducción de imágenes Flate en streaming.
//!
//! Uso: `stream_image_bench [PDF] [LADO_PX] [REPETICIONES]`
//! Da el mínimo y la mediana de cada fase. El número de hilos lo fija
//! `TESEO_THREADS` (o todos los disponibles).

use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::flate::inflate_chunks;
use teseo::pages::PageTree;
use teseo::render::fast;
use teseo::scene::{ImageData, Op};
use teseo::view::View;

fn default_pdf() -> PathBuf {
    let dir = match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    };
    dir.join("singularidad_gigapixel.pdf")
}

fn stats(mut values: Vec<f64>) -> (f64, f64) {
    values.sort_by(|a, b| a.total_cmp(b));
    let count = values.len();
    let median = if count.is_multiple_of(2) {
        0.5 * (values[count / 2 - 1] + values[count / 2])
    } else {
        values[count / 2]
    };
    (values[0], median)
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

fn bench_row_sum() {
    // Racha de 46 píxeles RGB: 138 bytes, como la de la imagen de gigapixel.
    const RUN: usize = 46 * 3;
    let buffer: Vec<u8> = (0..(32 << 20)).map(|i| (i * 7 % 251) as u8).collect();
    let mut best_ns = f64::INFINITY;
    for _ in 0..5 {
        let start = Instant::now();
        let mut offset = 0usize;
        let mut acc = 0u64;
        while offset + RUN <= buffer.len() {
            let sums = fast::bench_row_sum(&buffer[offset..offset + RUN]);
            acc = acc.wrapping_add(sums[0] ^ sums[1] ^ sums[2]);
            offset += RUN;
        }
        let elapsed = start.elapsed().as_secs_f64();
        std::hint::black_box(acc);
        best_ns = best_ns.min(elapsed);
    }
    let bytes = (buffer.len() / RUN * RUN) as f64;
    let gb_s = bytes / best_ns / 1e9;
    let runs = (buffer.len() / RUN) as f64;
    println!(
        "suma de racha de 46 px (un hilo): {:.2} GB/s, {:.1} ns/racha, {:.2} ms por 32 MiB",
        gb_s,
        best_ns * 1e9 / runs,
        best_ns * 1e3
    );
}

fn main() {
    let pdf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(default_pdf);
    let side: u32 = std::env::args()
        .nth(2)
        .map(|s| s.parse().expect("lado"))
        .unwrap_or(1000);
    let repeats: usize = std::env::args()
        .nth(3)
        .map(|s| s.parse().expect("repeticiones"))
        .unwrap_or(3);
    bench_row_sum();
    let mut open_ms = Vec::with_capacity(repeats);
    let mut mount_ms = Vec::with_capacity(repeats);
    let mut empty_ms = Vec::with_capacity(repeats);
    let mut reduce_ms = Vec::with_capacity(repeats);
    let mut finish_ms = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let start = Instant::now();
        let doc = match Document::open(&pdf) {
            Ok(doc) => doc,
            Err(error) => {
                eprintln!("no se pudo abrir {}: {error}", pdf.display());
                std::process::exit(2);
            }
        };
        let tree = PageTree::open(&doc).expect("árbol de páginas");
        let page = tree.page(&doc, 1).expect("página 1");
        let view = View::new(&page, side);
        open_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        let start = Instant::now();
        let scene = build_scene(&doc, &page).expect("escena");
        mount_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        let (source, range) = flate_range(&scene);
        let start = Instant::now();
        let total = inflate_chunks(&source[range.clone()], |_, _| {}).expect("inflar vacío");
        std::hint::black_box(total);
        empty_ms.push(start.elapsed().as_secs_f64() * 1000.0);

        let phases = fast::bench_stream_phases(&scene, &view)
            .expect("fases")
            .expect("imagen streaming");
        reduce_ms.push(phases.1 * 1000.0);
        finish_ms.push(phases.2 * 1000.0);
        std::hint::black_box(&phases.0);
    }
    let (open_min, open_med) = stats(open_ms);
    let (mount_min, mount_med) = stats(mount_ms);
    let (empty_min, empty_med) = stats(empty_ms);
    let (reduce_min, reduce_med) = stats(reduce_ms);
    let (finish_min, finish_med) = stats(finish_ms);
    let total_min = reduce_min + finish_min;
    let total_med = reduce_med + finish_med;
    println!("abrir:                         min={open_min:.3} ms  mediana={open_med:.3} ms");
    println!("montar:                        min={mount_min:.3} ms  mediana={mount_med:.3} ms");
    println!("descomprimir (callback vacío): min={empty_min:.3} ms  mediana={empty_med:.3} ms");
    println!("descomprimir y reducir:        min={reduce_min:.3} ms  mediana={reduce_med:.3} ms");
    println!("terminar:                      min={finish_min:.3} ms  mediana={finish_med:.3} ms");
    println!("dibujar (reducir + terminar):  min={total_min:.3} ms  mediana={total_med:.3} ms");
    println!(
        "sobrecoste sobre vacío:        min={:.3} ms  mediana={:.3} ms",
        total_min - empty_min,
        total_med - empty_med
    );
}
