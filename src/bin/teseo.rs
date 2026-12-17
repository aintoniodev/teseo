//! Adaptador de Teseo para el protocolo de pdf-arena.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;
use teseo::content::build_scene;
use teseo::document::Document;
use teseo::image::{self, Image};
use teseo::pages::PageTree;
use teseo::render::{self, Mode, Options};
use teseo::view::{self, View};

struct Args {
    exact: bool,
    samples: u32,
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
    let mut samples = 4u32;
    let mut samples_flag = false;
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
        } else {
            return Err(format!("opción desconocida: {arg}"));
        }
    }
    if samples_flag {
        exact = true;
    }
    let resto = &raw[i..];
    if resto.len() < 4 {
        return Err("uso: teseo [--exact] [--samples N] FICHERO LADO_PX PREFIJO PAGINA...".into());
    }
    let file = PathBuf::from(&resto[0]);
    let side: u32 = resto[1]
        .parse()
        .map_err(|_| format!("lado no válido: {}", resto[1]))?;
    let prefix = resto[2].clone();
    let pages = resto[3..]
        .iter()
        .map(|p| {
            p.parse::<u32>()
                .map_err(|_| format!("página no válida: {p}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Args {
        exact,
        samples,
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

fn emit_abrir_ok(s: f64, paginas: u32) {
    emit(&format!(
        "{{\"paso\":\"abrir\",\"s\":{s:.6},\"paginas\":{paginas}}}"
    ));
}

fn emit_error(paso: &str, n: Option<u32>, mensaje: &str) {
    match n {
        Some(n) => emit(&format!(
            "{{\"paso\":\"{paso}\",\"n\":{n},\"error\":{}}}",
            json_str(mensaje)
        )),
        None => emit(&format!(
            "{{\"paso\":\"{paso}\",\"error\":{}}}",
            json_str(mensaje)
        )),
    }
}

fn emit_pagina(n: u32, s: f64, wpt: f64, hpt: f64, wpx: u32, hpx: u32) {
    emit(&format!(
        "{{\"paso\":\"pagina\",\"n\":{n},\"s\":{s:.6},\"pt\":[{wpt:.3},{hpt:.3}],\"px\":[{wpx},{hpx}]}}"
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
}

fn dibujar_pagina(
    doc: &Document,
    tree: &PageTree,
    page_number: u32,
    side: u32,
    options: &Options,
) -> Result<PageOk, teseo::Error> {
    let inicio = Instant::now();
    let page = tree.page(doc, page_number)?;
    let vista = View::new(&page, side);
    let escena = build_scene(doc, &page)?;
    let image = render::render(&escena, &vista, options)?;
    let s = inicio.elapsed().as_secs_f64();
    let (wpt, hpt) = view::page_size_pt(&page);
    Ok(PageOk {
        s,
        wpt,
        hpt,
        wpx: vista.width,
        hpx: vista.height,
        image,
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
            }
        } else {
            Mode::Fast
        },
    };

    let inicio = Instant::now();
    let doc = match Document::open(&args.file) {
        Ok(d) => d,
        Err(e) => {
            emit_error("abrir", None, &e.to_string());
            return 1;
        }
    };
    let tree = match PageTree::open(&doc) {
        Ok(t) => t,
        Err(e) => {
            emit_error("abrir", None, &e.to_string());
            return 1;
        }
    };
    emit_abrir_ok(inicio.elapsed().as_secs_f64(), tree.len());

    let mut fallos = 0u32;
    for &n in &args.pages {
        let resultado = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dibujar_pagina(&doc, &tree, n, args.side, &options)
        }));
        match resultado {
            Ok(Ok(pagina)) => {
                let ruta = format!("{}_p{n}.ppm", args.prefix);
                let guardado = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    image::write_ppm(Path::new(&ruta), &pagina.image)
                }));
                match guardado {
                    Ok(Ok(())) => {
                        emit_pagina(n, pagina.s, pagina.wpt, pagina.hpt, pagina.wpx, pagina.hpx);
                    }
                    Ok(Err(e)) => {
                        emit_error("pagina", Some(n), &e.to_string());
                        fallos += 1;
                    }
                    Err(payload) => {
                        let msg = panic_message(payload.as_ref());
                        emit_error("pagina", Some(n), &msg);
                        fallos += 1;
                    }
                }
            }
            Ok(Err(e)) => {
                emit_error("pagina", Some(n), &e.to_string());
                fallos += 1;
            }
            Err(payload) => {
                let msg = panic_message(payload.as_ref());
                emit_error("pagina", Some(n), &msg);
                fallos += 1;
            }
        }
    }
    if fallos == 0 { 0 } else { 1 }
}

fn main() {
    std::process::exit(run());
}
