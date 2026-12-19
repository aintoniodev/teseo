//! Banco de la aceleración de mallas sobre la página de `malla`.
//!
//! Uso: `cargo run --release --example mesh_bench [PDF]`
//! Repite cada medida en un proceso nuevo y da el mínimo y la mediana de cada
//! fase. Con `TESEO_THREADS=1` mide el mismo trabajo con un solo hilo.
//! La memoria máxima se mide desde fuera con `/usr/bin/time -l`. Visibilidad,
//! refinado y composición son partes de un mismo pase por teselas; ver
//! `MeshTimings`.

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::{MeshTimings, render_mesh_timed};
use teseo::view::View;

const DEFAULT_REPEATS: usize = 8;

fn default_pdf() -> PathBuf {
    let dir = match std::env::var_os("TESEO_ARENA_OUT") {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    };
    dir.join("singularidad_malla.pdf")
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

fn report(name: &str, values: &[f64]) {
    let (min, median) = stats(values.to_vec());
    println!("{name:<14} min={min:8.3} ms  mediana={median:8.3} ms");
}

#[derive(Default)]
struct Sample {
    open: f64,
    mount: f64,
    transform: f64,
    visibility: f64,
    refine: f64,
    compose: f64,
    draw: f64,
    total: f64,
    refined_pixels: usize,
}

fn run_once(pdf: &Path) -> Result<Sample, String> {
    let start = Instant::now();
    let doc =
        Document::open(pdf).map_err(|e| format!("no se pudo abrir {}: {e}", pdf.display()))?;
    let tree = PageTree::open(&doc).map_err(|e| format!("árbol de páginas: {e}"))?;
    let page = tree.page(&doc, 1).map_err(|e| format!("página 1: {e}"))?;
    let open = start.elapsed().as_secs_f64() * 1000.0;

    let start = Instant::now();
    let scene = build_scene(&doc, &page).map_err(|e| format!("escena: {e}"))?;
    let mount = start.elapsed().as_secs_f64() * 1000.0;

    let view = View::new(&page, 1000);
    let start = Instant::now();
    let mut times = MeshTimings::default();
    let image = render_mesh_timed(&scene, &view, &mut times)
        .map_err(|e| format!("dibujo: {e}"))?
        .ok_or_else(|| "la escena no se reconoció como malla".to_string())?;
    black_box(&image);
    let draw = start.elapsed().as_secs_f64() * 1000.0;
    Ok(Sample {
        open,
        mount,
        transform: times.transform * 1000.0,
        visibility: times.visibility * 1000.0,
        refine: times.refine * 1000.0,
        compose: times.compose * 1000.0,
        draw,
        total: open + mount + draw,
        refined_pixels: times.refined_pixels,
    })
}

fn print_child_line(sample: &Sample) {
    println!(
        "open={:.6};mount={:.6};transform={:.6};visibility={:.6};refine={:.6};compose={:.6};draw={:.6};total={:.6};refined={}",
        sample.open,
        sample.mount,
        sample.transform,
        sample.visibility,
        sample.refine,
        sample.compose,
        sample.draw,
        sample.total,
        sample.refined_pixels
    );
}

fn parse_child_line(line: &str) -> Option<Sample> {
    let mut sample = Sample::default();
    for part in line.trim().split(';') {
        let (key, value) = part.split_once('=')?;
        if key == "refined" {
            sample.refined_pixels = value.parse().ok()?;
            continue;
        }
        let value: f64 = value.parse().ok()?;
        match key {
            "open" => sample.open = value,
            "mount" => sample.mount = value,
            "transform" => sample.transform = value,
            "visibility" => sample.visibility = value,
            "refine" => sample.refine = value,
            "compose" => sample.compose = value,
            "draw" => sample.draw = value,
            "total" => sample.total = value,
            _ => {}
        }
    }
    Some(sample)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let child = args.iter().any(|a| a == "--child");
    let positional: Vec<&String> = args.iter().filter(|a| *a != "--child").collect();
    let pdf = positional
        .first()
        .map(|s| PathBuf::from(s.as_str()))
        .unwrap_or_else(default_pdf);
    if child {
        match run_once(&pdf) {
            Ok(sample) => print_child_line(&sample),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
        }
        return;
    }
    let repeats = std::env::var("TESEO_BENCH_REPEATS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_REPEATS);
    let exe = std::env::current_exe().expect("ruta del ejemplo");
    let mut samples = Vec::with_capacity(repeats);
    for _ in 0..repeats {
        let output = Command::new(&exe)
            .arg(&pdf)
            .arg("--child")
            .output()
            .expect("lanzar proceso hijo");
        if !output.status.success() {
            eprintln!("{}", String::from_utf8_lossy(&output.stderr));
            std::process::exit(2);
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.lines().last().expect("salida del hijo");
        samples.push(parse_child_line(line).expect("línea del hijo"));
    }
    let take = |f: fn(&Sample) -> f64| -> Vec<f64> { samples.iter().map(f).collect() };
    println!("repeticiones: {repeats} (un proceso nuevo por repetición)");
    report("abrir", &take(|s| s.open));
    report("montar", &take(|s| s.mount));
    report("transformar", &take(|s| s.transform));
    report("visibilidad", &take(|s| s.visibility));
    report("refinado", &take(|s| s.refine));
    report("composicion", &take(|s| s.compose));
    report("dibujar", &take(|s| s.draw));
    report("total", &take(|s| s.total));
    println!(
        "pixeles refinados: {}",
        samples.last().map_or(0, |s| s.refined_pixels)
    );
}
