//! Banco del camino memorizado: repite por fases y da mínimo y mediana.
//!
//! Uso: `memo_bench [FICHERO:PAGINA:LADO ...]`.
//! Sin argumentos mide `fractal` página 1 e `infinito` página 1 a 1000 px.
//! Con `TESEO_THREADS=1` mide el mismo trabajo con un solo hilo.

use std::path::PathBuf;
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::pages::PageTree;
use teseo::render::fast::memo;
use teseo::view::View;

const REPS: usize = 3;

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
    open: Vec<f64>,
    scene: Vec<f64>,
    recognize: Vec<f64>,
    draw: Vec<f64>,
    total: Vec<f64>,
    leaf: Vec<f64>,
    levels: Vec<Vec<f64>>,
    top: Vec<f64>,
    after: Vec<f64>,
}

fn run_one(target: &Target, totals: &mut Totals, failed: &mut bool) {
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
    totals.open.push(open_ms);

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
    let scene_ms = t.elapsed().as_secs_f64() * 1000.0;
    totals.scene.push(scene_ms);

    let t = Instant::now();
    let Some(memo) = memo::recognize(&scene, &view) else {
        eprintln!("{}: la escena no se reconoció", target.name);
        *failed = true;
        return;
    };
    let recognize_ms = t.elapsed().as_secs_f64() * 1000.0;
    totals.recognize.push(recognize_ms);

    let t = Instant::now();
    match memo.render_timed() {
        Ok((image, timings)) => {
            std::hint::black_box(&image);
            totals.leaf.push(timings.leaf_ms);
            if totals.levels.len() < timings.levels_ms.len() {
                totals.levels.resize(timings.levels_ms.len(), Vec::new());
            }
            for (slot, value) in timings.levels_ms.iter().enumerate() {
                totals.levels[slot].push(*value);
            }
            totals.top.push(timings.top_reduce_ms);
            totals.after.push(timings.after_ms);
        }
        Err(e) => {
            eprintln!("{}: dibujo: {e}", target.name);
            *failed = true;
            return;
        }
    }
    let draw_ms = t.elapsed().as_secs_f64() * 1000.0;
    totals.draw.push(draw_ms);
    totals
        .total
        .push(open_ms + scene_ms + recognize_ms + draw_ms);
}

fn report(name: &str, totals: &Totals) {
    for (label, values) in [
        ("abrir", &totals.open),
        ("montar", &totals.scene),
        ("reconocer", &totals.recognize),
        ("dibujar", &totals.draw),
        ("total", &totals.total),
        ("fase hoja", &totals.leaf),
        ("fase cima+reduccion", &totals.top),
        ("fase resto", &totals.after),
    ] {
        if let Some((min, median)) = (!values.is_empty()).then(|| stats(values)) {
            println!("{name} {label}: min={min:.3} ms mediana={median:.3} ms");
        }
    }
    for (idx, values) in totals.levels.iter().enumerate() {
        if let Some((min, median)) = (!values.is_empty()).then(|| stats(values)) {
            println!("{name} fase nivel {idx}: min={min:.3} ms mediana={median:.3} ms");
        }
    }
}

fn reps() -> usize {
    std::env::var("TESEO_MEMO_REPS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(REPS)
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
    let reps = reps();
    println!("hilos={threads} repeticiones={reps}");
    let mut failed = false;
    for target in &targets {
        let mut totals = Totals::default();
        for _ in 0..reps {
            run_one(target, &mut totals, &mut failed);
        }
        report(&target.name, &totals);
    }
    if failed {
        std::process::exit(1);
    }
}
