//! Banco del fractal e infinito: repite por fases y da mínimo y mediana.
//!
//! Uso: `fractal5_bench [FICHERO:PAGINA:LADO ...]`.
//! Sin argumentos mide `fractal` p1 e `infinito` p1 a 1000 px.

use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::memo;
use teseo::view::View;

struct Target {
    name: String,
    path: PathBuf,
    page: u32,
    side: u32,
}

fn arena_dir() -> PathBuf {
    match std::env::var_os("TESEO_ARENA_OUT") {
        Some(v) => PathBuf::from(v),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".arena")
            .join("out"),
    }
}

fn default_targets() -> Vec<Target> {
    let dir = arena_dir();
    vec![
        Target {
            name: "fractal p1".into(),
            path: dir.join("singularidad_fractal.pdf"),
            page: 1,
            side: 1000,
        },
        Target {
            name: "infinito p1".into(),
            path: dir.join("singularidad_infinito.pdf"),
            page: 1,
            side: 1000,
        },
    ]
}

fn parse_targets() -> Result<Vec<Target>, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Ok(default_targets());
    }
    let mut out = Vec::new();
    for arg in args {
        let parts: Vec<&str> = arg.split(':').collect();
        if parts.len() != 3 {
            return Err(format!("uso: FICHERO:PAGINA:LADO, recibido {arg}"));
        }
        let page: u32 = parts[1]
            .parse()
            .map_err(|_| format!("página no válida: {}", parts[1]))?;
        let side: u32 = parts[2]
            .parse()
            .map_err(|_| format!("lado no válido: {}", parts[2]))?;
        let path = PathBuf::from(parts[0]);
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| parts[0].to_string());
        out.push(Target {
            name,
            path,
            page,
            side,
        });
    }
    Ok(out)
}

fn stats(values: &[f64]) -> (f64, f64) {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let median = if n.is_multiple_of(2) {
        0.5 * (sorted[n / 2 - 1] + sorted[n / 2])
    } else {
        sorted[n / 2]
    };
    (sorted[0], median)
}

#[derive(Default)]
struct Totals {
    page: Vec<f64>,
    scene: Vec<f64>,
    recognize: Vec<f64>,
    draw: Vec<f64>,
    total: Vec<f64>,
}

fn run_one(target: &Target, totals: &mut Totals, failed: &mut bool) {
    let all = Instant::now();
    let t = Instant::now();
    let doc = match Document::open(&target.path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}: no se pudo abrir: {e}", target.name);
            *failed = true;
            return;
        }
    };
    let tree = match PageTree::open(&doc) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}: no se pudo abrir el árbol: {e}", target.name);
            *failed = true;
            return;
        }
    };
    let page = match tree.page(&doc, target.page) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}: página {}: {e}", target.name, target.page);
            *failed = true;
            return;
        }
    };
    let open_ms = t.elapsed().as_secs_f64() * 1000.0;
    totals.page.push(open_ms);

    let t = Instant::now();
    let scene = match build_scene(&doc, &page) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{}: escena: {e}", target.name);
            *failed = true;
            return;
        }
    };
    let view = View::new(&page, target.side);
    totals.scene.push(t.elapsed().as_secs_f64() * 1000.0);

    let t = Instant::now();
    let Some(memo) = memo::recognize(&scene, &view) else {
        eprintln!("{}: la escena no se reconoció", target.name);
        *failed = true;
        return;
    };
    totals.recognize.push(t.elapsed().as_secs_f64() * 1000.0);

    match memo.render_timed() {
        Ok((image, timings)) => {
            std::hint::black_box(&image);
            totals.draw.push(timings.draw_ms);
        }
        Err(e) => {
            eprintln!("{}: dibujo: {e}", target.name);
            *failed = true;
            return;
        }
    }
    totals.total.push(all.elapsed().as_secs_f64() * 1000.0);
}

fn report(name: &str, totals: &Totals) {
    for (label, values) in [
        ("abrir", &totals.page),
        ("montar", &totals.scene),
        ("reconocer", &totals.recognize),
        ("dibujar", &totals.draw),
        ("total", &totals.total),
    ] {
        if let Some((min, median)) = (!values.is_empty()).then(|| stats(values)) {
            println!("{name} {label}: min={min:.3} ms mediana={median:.3} ms");
        }
    }
}

fn reps() -> usize {
    std::env::var("TESEO_BENCH_REPS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(3)
}

fn main() {
    let targets = match parse_targets() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let threads = std::env::var("TESEO_THREADS").unwrap_or_else(|_| "todos".into());
    println!("hilos={threads} repeticiones={}", reps());
    let mut failed = false;
    for target in &targets {
        let mut totals = Totals::default();
        for _ in 0..reps() {
            run_one(target, &mut totals, &mut failed);
        }
        report(&target.name, &totals);
    }
    if failed {
        std::process::exit(1);
    }
}
