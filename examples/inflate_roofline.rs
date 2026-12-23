//! Techo de inflate: GB/s de pared y por segundo de CPU.
//!
//! Uso:
//! - `inflate_roofline imagen PDF REPETICIONES`: el flujo Flate de la primera
//!   imagen de la página 1 (gigapixel), con `inflate_chunks` y `callback` vacío.
//! - `inflate_roofline objstm PDF REPETICIONES`: todos los object streams del
//!   archivo, uno tras otro con `inflate_reusing` en un hilo; con
//!   `TESEO_THREADS` > 1, repartidos entre ese número de hilos.
//!
//! Un cuarto argumento opcional recorta el flujo de `imagen` a ese número de
//! bytes comprimidos: el final truncado da error y se cuentan los bytes
//! entregados hasta él.
//!
//! Los hilos los fija `TESEO_THREADS`. Da el mínimo y la mediana de pared, la
//! CPU mínima de una vuelta y los GB/s de salida.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::flate::{inflate_chunks, inflate_reusing};
use teseo::pages::PageTree;
use teseo::scene::{ImageData, Op};
use teseo::sys::process_cpu_time;

fn image_stream(path: &Path) -> Vec<u8> {
    let doc = Document::open(path).expect("abrir");
    let tree = PageTree::open(&doc).expect("árbol");
    let page = tree.page(&doc, 1).expect("página 1");
    let scene = build_scene(&doc, &page).expect("escena");
    for node in &scene.nodes {
        for op in &node.ops {
            if let Op::Image { image, .. } = op
                && let ImageData::Flate { source, range, .. } = &scene.images[image.index()].data
            {
                return source[range.clone()].to_vec();
            }
        }
    }
    panic!("la página 1 no tiene imagen Flate");
}

/// Busca `needle` en `hay` desde `from`.
fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// Flujos `/ObjStm` del archivo, leídos del texto sin pasar por el índice:
/// del final de la palabra `stream` hasta `endstream`.
fn object_streams(path: &Path) -> Vec<Vec<u8>> {
    let bytes = std::fs::read(path).expect("leer");
    let mut streams = Vec::new();
    let mut pos = 0;
    while let Some(hit) = find(&bytes, b"/ObjStm", pos) {
        let Some(kw) = find(&bytes, b"stream", hit) else {
            break;
        };
        let mut start = kw + b"stream".len();
        if bytes.get(start) == Some(&b'\r') {
            start += 1;
        }
        if bytes.get(start) == Some(&b'\n') {
            start += 1;
        }
        let Some(end) = find(&bytes, b"endstream", start) else {
            break;
        };
        streams.push(bytes[start..end].to_vec());
        pos = end;
    }
    streams
}

fn threads() -> usize {
    std::env::var("TESEO_THREADS")
        .ok()
        .and_then(|t| t.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// Infla los flujos repartidos entre `workers` hilos; devuelve los bytes.
fn inflate_all(streams: &[Vec<u8>], workers: usize) -> usize {
    let next = AtomicUsize::new(0);
    let total = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut buf = Vec::new();
                let mut sum = 0;
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(raw) = streams.get(i) else { break };
                    sum += inflate_reusing(raw, &mut buf).expect("inflar");
                }
                total.fetch_add(sum, Ordering::Relaxed);
            });
        }
    });
    total.into_inner()
}

fn report(label: &str, mut walls: Vec<Duration>, min_cpu: Duration, bytes: usize) {
    walls.sort();
    let min = walls[0].as_secs_f64();
    let median = walls[walls.len() / 2].as_secs_f64();
    let cpu = min_cpu.as_secs_f64();
    let gb = bytes as f64 / 1e9;
    println!(
        "{label}: hilos={} salida={:.1} MB  pared min={:.1} ms mediana={:.1} ms  CPU={:.1} ms  {:.2} GB/s  {:.2} GB/s por s de CPU",
        threads(),
        bytes as f64 / 1e6,
        min * 1e3,
        median * 1e3,
        cpu * 1e3,
        gb / min,
        gb / cpu
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 3 && args.len() != 4 {
        eprintln!("uso: inflate_roofline (imagen|objstm) PDF REPETICIONES [PREFIJO]");
        std::process::exit(2);
    }
    let path = Path::new(&args[1]);
    let reps: usize = args[2].parse().expect("repeticiones");
    let mut walls = Vec::with_capacity(reps);
    let mut best = (Duration::MAX, Duration::MAX);
    let mut bytes = 0;
    let run: Box<dyn Fn() -> usize> = match args[0].as_str() {
        "imagen" => {
            let mut stream = image_stream(path);
            let prefix = args.get(3).map(|p| p.parse::<usize>().expect("prefijo"));
            if let Some(prefix) = prefix {
                stream.truncate(prefix);
            }
            Box::new(move || {
                let delivered = AtomicUsize::new(0);
                let result = inflate_chunks(&stream, |_, chunk| {
                    delivered.fetch_add(chunk.len(), Ordering::Relaxed);
                    std::hint::black_box(chunk);
                });
                match (result, prefix) {
                    (Ok(total), _) => total as usize,
                    (Err(_), Some(_)) => delivered.into_inner(),
                    (Err(error), None) => panic!("inflar: {error}"),
                }
            })
        }
        "objstm" => {
            let streams = object_streams(path);
            let input: usize = streams.iter().map(Vec::len).sum();
            println!(
                "{} object streams, {:.1} MB comprimidos",
                streams.len(),
                input as f64 / 1e6
            );
            Box::new(move || inflate_all(&streams, threads()))
        }
        other => panic!("modo desconocido: {other}"),
    };
    for _ in 0..reps {
        let cpu = process_cpu_time();
        let start = Instant::now();
        bytes = run();
        let wall = start.elapsed();
        let used = process_cpu_time().saturating_sub(cpu);
        best = (best.0.min(wall), best.1.min(used));
        walls.push(wall);
    }
    report(&args[0], walls, best.1, bytes);
}
