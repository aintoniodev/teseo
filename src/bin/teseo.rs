//! Adaptador de Teseo para el protocolo de pdf-arena.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;
use teseo::content::{build_scene, build_scene_for};
use teseo::diag::Probe;
use teseo::document::Document;
use teseo::image::{self, Image};
use teseo::pages::PageTree;
use teseo::render::{self, Mode, Options};
use teseo::view::{self, View};

struct Args {
    exact: bool,
    samples: u32,
    seed: u32,
    file: PathBuf,
    side: u32,
    prefix: String,
    pages: Vec<u32>,
}

fn parse_args() -> Result<Args, String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let env_exact = std::env::var("TESEO_MODE")
        .map(|v| v.trim().eq_ignore_ascii_case("exact"))
        .unwrap_or(false);
    let mut exact = env_exact;
    let mut samples = 256u32;
    let mut samples_flag = false;
    let mut seed = 0u32;
    let mut seed_flag = false;
    let mut i = 0usize;
    while i < raw.len() && raw[i].starts_with("--") {
        let arg = &raw[i];
        if arg == "--exact" {
            exact = true;
            i += 1;
        } else if arg == "--samples" {
            let value = raw
                .get(i + 1)
                .ok_or_else(|| "falta el número de muestras".to_string())?;
            samples = parse_samples(value)?;
            samples_flag = true;
            i += 2;
        } else if let Some(value) = arg.strip_prefix("--samples=") {
            samples = parse_samples(value)?;
            samples_flag = true;
            i += 1;
        } else if arg == "--seed" {
            let value = raw
                .get(i + 1)
                .ok_or_else(|| "falta la semilla".to_string())?;
            seed = parse_seed(value)?;
            seed_flag = true;
            i += 2;
        } else if let Some(value) = arg.strip_prefix("--seed=") {
            seed = parse_seed(value)?;
            seed_flag = true;
            i += 1;
        } else {
            return Err(format!("opción desconocida: {arg}"));
        }
    }
    if samples_flag || seed_flag {
        exact = true;
    }
    let rest = &raw[i..];
    if rest.len() < 4 {
        return Err(
            "uso: teseo [--exact] [--samples N] [--seed N] FICHERO LADO_PX PREFIJO PAGINA..."
                .into(),
        );
    }
    let file = PathBuf::from(&rest[0]);
    let side: u32 = rest[1]
        .parse()
        .map_err(|_| format!("lado no válido: {}", rest[1]))?;
    let prefix = rest[2].clone();
    let pages = rest[3..]
        .iter()
        .map(|p| {
            p.parse::<u32>()
                .map_err(|_| format!("página no válida: {p}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Args {
        exact,
        samples,
        seed,
        file,
        side,
        prefix,
        pages,
    })
}

fn parse_samples(text: &str) -> Result<u32, String> {
    let n: u32 = text
        .parse()
        .map_err(|_| format!("muestras no válidas: {text}"))?;
    if n == 0 {
        return Err("las muestras deben ser mayores que cero".into());
    }
    Ok(n)
}

fn parse_seed(text: &str) -> Result<u32, String> {
    text.parse::<u32>()
        .map_err(|_| format!("semilla no válida: {text}"))
}

fn json_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn emit(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

fn emit_motor() {
    emit(&format!(
        "{{\"paso\":\"motor\",\"nombre\":\"Teseo\",\"version\":{}}}",
        json_str(env!("CARGO_PKG_VERSION"))
    ));
}

fn emit_open_ok(s: f64, pages: u32, diag: &str) {
    emit(&format!(
        "{{\"paso\":\"abrir\",\"s\":{s:.6},\"paginas\":{pages},\"diag\":{diag}}}"
    ));
}

fn emit_error(step: &str, n: Option<u32>, message: &str) {
    match n {
        Some(n) => emit(&format!(
            "{{\"paso\":\"{step}\",\"n\":{n},\"error\":{}}}",
            json_str(message)
        )),
        None => emit(&format!(
            "{{\"paso\":\"{step}\",\"error\":{}}}",
            json_str(message)
        )),
    }
}

fn emit_page(n: u32, page: &PageOk) {
    let PageOk {
        s,
        wpt,
        hpt,
        wpx,
        hpx,
        diag,
        warnings,
        ..
    } = page;
    // Por la salida de errores: la estándar es del protocolo.
    for warning in warnings {
        eprintln!("aviso: página {n}: {warning}");
    }
    emit(&format!(
        "{{\"paso\":\"pagina\",\"n\":{n},\"s\":{s:.6},\"pt\":[{wpt:.3},{hpt:.3}],\"px\":[{wpx},{hpx}],\"diag\":{diag}}}"
    ));
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        format!("pánico: {s}")
    } else if let Some(s) = payload.downcast_ref::<String>() {
        format!("pánico: {s}")
    } else {
        "pánico desconocido".into()
    }
}

struct PageOk {
    s: f64,
    wpt: f64,
    hpt: f64,
    wpx: u32,
    hpx: u32,
    image: Image,
    /// Lo que gastó el proceso al dibujarla; ver `teseo::diag`.
    diag: String,
    /// Lo que no se pudo dibujar tal cual.
    warnings: Vec<String>,
}

fn draw_page(
    doc: &Document,
    tree: &PageTree,
    page_number: u32,
    side: u32,
    options: &Options,
) -> Result<PageOk, teseo::Error> {
    let probe = Probe::start();
    let start = Instant::now();
    teseo::rouse();
    let page = tree.page(doc, page_number)?;
    let view = View::new(&page, side);
    let mut warnings = Vec::new();
    let image = if options.mode == Mode::Fast {
        match teseo::content::render_page_streaming(doc, &page, &view)? {
            Some(image) => image,
            None => {
                let scene = build_scene_for(doc, &page, &view)?;
                let image = render::render(&scene, &view, options)?;
                warnings = scene.warnings();
                image
            }
        }
    } else {
        let scene = build_scene(doc, &page)?;
        let image = render::render(&scene, &view, options)?;
        warnings = scene.warnings();
        image
    };
    let s = start.elapsed().as_secs_f64();
    let diag = probe.finish();
    let (wpt, hpt) = view::page_size_pt(&page);
    Ok(PageOk {
        s,
        wpt,
        hpt,
        wpx: view.width,
        hpx: view.height,
        image,
        diag,
        warnings,
    })
}

fn run() -> i32 {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return 2;
        }
    };
    emit_motor();
    let options = Options {
        mode: if args.exact {
            Mode::Exact {
                samples: args.samples,
                seed: args.seed,
            }
        } else {
            Mode::Fast
        },
    };

    // Solo lo que no lee el documento va antes del reloj (ADR 0010).
    teseo::warm_up(args.side);
    let probe = Probe::start();
    let start = Instant::now();
    let doc = match Document::open(&args.file) {
        Ok(d) => d,
        Err(e) => {
            emit_error("abrir", None, &e.to_string());
            return 1;
        }
    };
    // Tras abrir un archivo grande los hilos duermen; que ya giren cuando
    // llegue la primera región.
    teseo::rouse();
    let tree = match PageTree::open(&doc) {
        Ok(t) => t,
        Err(e) => {
            emit_error("abrir", None, &e.to_string());
            return 1;
        }
    };
    // La primera página llega ya: se espera aquí, dentro de «abrir», a que
    // los hilos que se durmieron mientras se abría vuelvan a girar.
    teseo::rouse_and_wait();
    emit_open_ok(start.elapsed().as_secs_f64(), tree.len(), &probe.finish());

    let mut failures = 0u32;
    for &n in &args.pages {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            draw_page(&doc, &tree, n, args.side, &options)
        }));
        match result {
            Ok(Ok(page)) => {
                let path = format!("{}_p{n}.ppm", args.prefix);
                let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    image::write_ppm(Path::new(&path), &page.image)
                }));
                match saved {
                    Ok(Ok(())) => {
                        emit_page(n, &page);
                    }
                    Ok(Err(e)) => {
                        emit_error("pagina", Some(n), &e.to_string());
                        failures += 1;
                    }
                    Err(payload) => {
                        let msg = panic_message(payload.as_ref());
                        emit_error("pagina", Some(n), &msg);
                        failures += 1;
                    }
                }
            }
            Ok(Err(e)) => {
                emit_error("pagina", Some(n), &e.to_string());
                failures += 1;
            }
            Err(payload) => {
                let msg = panic_message(payload.as_ref());
                emit_error("pagina", Some(n), &msg);
                failures += 1;
            }
        }
    }
    if failures == 0 { 0 } else { 1 }
}

fn main() {
    std::process::exit(run());
}
