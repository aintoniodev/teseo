//! Banco de las páginas pequeñas: dónde se va el tiempo de una página corta.
//!
//! Uso: `cargo run --release --example small_pages_bench -- PDF [PAGINA] [REPETICIONES]`
//!
//! Cada repetición corre en un proceso hijo nuevo, como el binario de la
//! arena, para que cuenten los costes de la primera vez: fallos de página del
//! lienzo, arranque de hilos y cachés frías. Fases: abrir el documento, montar
//! la escena (página y contenido), dibujar (reconocer, repartir hilos, dibujar
//! y convertir a RGB) y escribir el PPM. Después mide en procesos nuevos el
//! coste fijo por separado: reservar y tocar 3 MB, arrancar y unir los hilos
//! del pool y escribir 3 MB a disco. Con `TESEO_THREADS=1` mide con un hilo.
//!
//! `small_pages_bench --warm PDF PAGINA N` repite montar y dibujar en caliente
//! dentro de un solo proceso, para perfilar.

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::image::{self, Image};
use teseo::pages::PageTree;
use teseo::pool;
use teseo::render::{self, Mode, Options};
use teseo::view::View;

const PHASES: [&str; 5] = ["abrir", "montar", "dibujar", "escribir", "página"];
const FIXED: [&str; 4] = [
    "lienzo 3 MB",
    "hilos del pool",
    "escribir 3 MB",
    "total fijo",
];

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

fn threads() -> usize {
    std::env::var("TESEO_THREADS")
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .filter(|&n: &usize| n > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// Una pasada completa en este proceso; imprime los tiempos en una línea.
fn child_page(pdf: &Path, page_number: u32) {
    let start = Instant::now();
    let doc = Document::open(pdf).expect("documento");
    let tree = PageTree::open(&doc).expect("árbol de páginas");
    let open = ms(start);
    let mount_start = Instant::now();
    let page = tree.page(&doc, page_number).expect("página");
    let view = View::new(&page, 1000);
    let scene = build_scene(&doc, &page).expect("escena");
    let mount = ms(mount_start);
    let draw_start = Instant::now();
    let options = Options { mode: Mode::Fast };
    let image = render::render(&scene, &view, &options).expect("dibujo");
    let draw = ms(draw_start);
    let write_start = Instant::now();
    let out = std::env::temp_dir().join(format!("small_pages_bench_{}.ppm", std::process::id()));
    image::write_ppm(&out, &image).expect("PPM");
    let write = ms(write_start);
    std::fs::remove_file(&out).expect("borrar el PPM");
    println!("{open} {mount} {draw} {write} {}", mount + draw);
}

/// El coste fijo de una página de 1000 × 1000 sin dibujo.
fn child_fixed() {
    let start = Instant::now();
    let rgb = vec![255u8; 1000 * 1000 * 3];
    black_box(&rgb);
    let canvas = ms(start);
    let threads_start = Instant::now();
    pool::parallel_chunks(threads(), 1, |_worker, range| {
        black_box(range);
    });
    let threads = ms(threads_start);
    let write_start = Instant::now();
    let out = std::env::temp_dir().join(format!("small_pages_fixed_{}.ppm", std::process::id()));
    let image = Image::new(1000, 1000, rgb).expect("imagen");
    image::write_ppm(&out, &image).expect("PPM");
    let write = ms(write_start);
    std::fs::remove_file(&out).expect("borrar el PPM");
    println!("{canvas} {threads} {write} {}", canvas + threads + write);
}

/// Repite montar y dibujar en este mismo proceso, con todo ya caliente; sirve
/// para perfilar con `sample`.
fn warm(pdf: &Path, page_number: u32, repeats: usize) {
    let doc = Document::open(pdf).expect("documento");
    let tree = PageTree::open(&doc).expect("árbol de páginas");
    let options = Options { mode: Mode::Fast };
    let mut mount_ms = Vec::with_capacity(repeats);
    let mut draw_ms = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let start = Instant::now();
        let page = tree.page(&doc, page_number).expect("página");
        let view = View::new(&page, 1000);
        let scene = build_scene(&doc, &page).expect("escena");
        mount_ms.push(ms(start));
        let start = Instant::now();
        black_box(render::render(&scene, &view, &options).expect("dibujo"));
        draw_ms.push(ms(start));
    }
    for (name, values) in [("montar", mount_ms), ("dibujar", draw_ms)] {
        let (min, median) = stats(values);
        println!("{name:16} min={min:7.3} ms  mediana={median:7.3} ms  (caliente)");
    }
}

fn run_children(args: &[&str], repeats: usize, names: &[&str]) {
    let exe = std::env::current_exe().expect("ejecutable actual");
    let mut columns: Vec<Vec<f64>> = vec![Vec::with_capacity(repeats); names.len()];
    for _ in 0..repeats {
        let output = Command::new(&exe)
            .args(args)
            .output()
            .expect("proceso hijo");
        assert!(output.status.success(), "el hijo falló");
        let text = String::from_utf8(output.stdout).expect("salida en UTF-8");
        for (column, value) in columns.iter_mut().zip(text.split_whitespace()) {
            column.push(value.parse().expect("tiempo"));
        }
    }
    for (name, values) in names.iter().zip(columns) {
        let (min, median) = stats(values);
        println!("{name:16} min={min:7.3} ms  mediana={median:7.3} ms");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--page") => {
            let page = args[2].parse().expect("página");
            child_page(Path::new(&args[1]), page);
            return;
        }
        Some("--fixed") => {
            child_fixed();
            return;
        }
        Some("--warm") => {
            let page = args[2].parse().expect("página");
            let repeats = args[3].parse().expect("repeticiones");
            warm(Path::new(&args[1]), page, repeats);
            return;
        }
        _ => {}
    }
    let Some(pdf) = args.first().map(PathBuf::from) else {
        eprintln!("uso: small_pages_bench PDF [PAGINA] [REPETICIONES]");
        std::process::exit(2);
    };
    let page = args.get(1).cloned().unwrap_or_else(|| "1".into());
    let repeats: usize = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(30);
    let pdf_text = pdf.to_string_lossy().into_owned();
    println!(
        "{} p{page}, {repeats} procesos, {} hilos",
        pdf.display(),
        threads()
    );
    run_children(&["--page", &pdf_text, &page], repeats, &PHASES);
    println!("coste fijo, en procesos nuevos:");
    run_children(&["--fixed"], repeats, &FIXED);
}
