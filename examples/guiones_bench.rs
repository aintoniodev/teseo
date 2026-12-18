//! Banco de la página de `guiones`: fases y suelo físico.
//!
//! Uso: `cargo run --release --example guiones_bench [PDF]`
//! Repite la lectura/escena, el reconocimiento y el dibujo, y mide el suelo de
//! escribir la imagen, rellenar píxeles y arrancar hilos.

use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::pool;
use teseo::render::fast::hatch;
use teseo::syntax::Obj;
use teseo::view::View;

const REPEATS: usize = 20;

fn default_pdf() -> PathBuf {
    let dir = match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    };
    dir.join("singularidad_guiones.pdf")
}

fn stats(values: &[f64]) -> (f64, f64) {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let count = sorted.len();
    let median = if count.is_multiple_of(2) {
        0.5 * (sorted[count / 2 - 1] + sorted[count / 2])
    } else {
        sorted[count / 2]
    };
    (sorted[0], median)
}

fn report(name: &str, values: &[f64]) {
    let (min, median) = stats(values);
    println!("{name:32} min={min:8.3} ms  mediana={median:8.3} ms");
}

fn fill_serial(rgb: &mut [u8], color: [u8; 3]) {
    for pixel in rgb.as_chunks_mut::<3>().0 {
        *pixel = color;
    }
}

fn fill_byte_serial(rgb: &mut [u8], value: u8) {
    rgb.fill(value);
}

fn fill_byte_chunks(rgb: &mut [u8], value: u8, chunk: usize) {
    for block in rgb.chunks_mut(chunk) {
        block.fill(value);
    }
}

fn fill_parallel(rgb: &mut [u8], color: [u8; 3], chunk: usize) {
    thread::scope(|scope| {
        let mut handles = Vec::new();
        for block in rgb.chunks_mut(chunk) {
            handles.push(scope.spawn(move || {
                for pixel in block.as_chunks_mut::<3>().0 {
                    *pixel = color;
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });
}

fn fill_chunks_parallel(rgb: &mut [u8], value: u8, chunk: usize) {
    thread::scope(|scope| {
        let mut handles = Vec::new();
        for block in rgb.chunks_mut(chunk) {
            handles.push(scope.spawn(move || {
                block.fill(value);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });
}

fn main() {
    let pdf = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(default_pdf);
    let threads = std::env::var("TESEO_THREADS")
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| {
            thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        });
    println!("hilos disponibles: {threads}");
    let mut page_ms = Vec::with_capacity(REPEATS);
    let mut inflate_ms = Vec::with_capacity(REPEATS);
    let mut scene_ms = Vec::with_capacity(REPEATS);
    let mut rec_ms = Vec::with_capacity(REPEATS);
    let mut render_ms = Vec::with_capacity(REPEATS);
    let mut total_ms = Vec::with_capacity(REPEATS);
    let mut image_bytes = 0usize;
    let mut content_bytes = 0usize;
    let mut page_contents = 0usize;
    for _ in 0..REPEATS {
        let start = Instant::now();
        let doc = match Document::open(&pdf) {
            Ok(doc) => doc,
            Err(error) => {
                eprintln!("no se pudo abrir {}: {error}", pdf.display());
                std::process::exit(2);
            }
        };
        let tree = PageTree::open(&doc).expect("árbol de páginas");
        let t = Instant::now();
        let page = tree.page(&doc, 1).expect("página 1");
        let view = View::new(&page, 1000);
        page_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        page_contents = page.contents.len();
        let t = Instant::now();
        let mut inflated = 0usize;
        for reference in &page.contents {
            if let Ok(Obj::Stream(stream)) = doc.resolve(*reference)
                && let Ok(data) = doc.stream_data(&stream)
            {
                inflated += data.len();
            }
        }
        content_bytes = inflated;
        inflate_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = Instant::now();
        let scene = build_scene(&doc, &page).expect("escena");
        scene_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = Instant::now();
        let Some(hatch) = hatch::recognize(&scene, &view) else {
            eprintln!("la escena no se reconoció como trama");
            std::process::exit(1);
        };
        rec_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        let t = Instant::now();
        let image = hatch.render();
        render_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        black_box(&image);
        image_bytes = image.rgb.len();
        total_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    println!(
        "contenido: {} flujos, {} bytes inflados",
        page_contents, content_bytes
    );
    report("página y vista", &page_ms);
    report("inflar contenidos (solo)", &inflate_ms);
    report("build_scene (leer+inflar+ops)", &scene_ms);
    report("reconocer", &rec_ms);
    report("dibujar", &render_ms);
    report("pagina (sin abrir) aprox", &total_ms);

    // Suelo: escribir la imagen final de 3 MB, en serie y repartido.
    let mut rgb = vec![0u8; image_bytes];
    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        fill_byte_serial(&mut rgb, 7);
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("llenar 3 MB (fill, 1 hilo)", &ms);
    black_box(&rgb);

    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        fill_byte_serial(&mut rgb, 9);
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("llenar 3 MB (segunda vez)", &ms);

    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        fill_byte_chunks(&mut rgb, 11, image_bytes / threads.max(1));
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("3 MB por trozos en el hilo", &ms);

    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        pool::parallel_chunks(
            image_bytes,
            image_bytes.div_ceil(threads.max(1) * 4),
            |_, _| {},
        );
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("reparto vacío del pool", &ms);

    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        fill_chunks_parallel(&mut rgb, 13, image_bytes.div_ceil(threads.max(1)));
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("3 MB en paralelo (scope)", &ms);

    // Suelo: rellenar 1 M de píxeles RGB con un color.
    let mut rgb_px = vec![0u8; 3_000_000];
    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        fill_serial(&mut rgb_px, [10, 20, 30]);
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("1 M px RGB con color (1 hilo)", &ms);
    black_box(&rgb_px);

    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        fill_parallel(
            &mut rgb_px,
            [40, 50, 60],
            3_000_000usize.div_ceil(threads.max(1)),
        );
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("1 M px RGB con color (scope)", &ms);

    // Coste de arrancar hilos de verdad.
    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..threads.max(1) {
                handles.push(scope.spawn(|| {
                    black_box(1u32);
                }));
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("arrancar y unir hilos (scope)", &ms);

    // Trabajo de ~1 ms repartido: 1 M de vueltas de suma.
    let spin = || {
        let mut x = 0u64;
        for i in 0..1_000_000u64 {
            x = black_box(x.wrapping_add(i));
        }
        x
    };
    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        black_box(spin());
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("bucle 1 M (1 hilo)", &ms);

    let counter = AtomicUsize::new(0);
    let mut ms = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let t = Instant::now();
        thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..threads.max(1) {
                handles.push(scope.spawn(|| {
                    let mut x = 0u64;
                    for i in 0..1_000_000u64 {
                        x = black_box(x.wrapping_add(i));
                    }
                    counter.fetch_add(x as usize & 1, Ordering::Relaxed);
                }));
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report("1 M por hilo con scope", &ms);
    black_box(Duration::from_millis(0));
}
