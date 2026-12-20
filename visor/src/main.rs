//! Visor de PDF de Teseo: ventana, desplazamiento continuo y zoom.

mod app;
mod bench;
mod hud;
mod layout;
mod loader;
mod search;
mod tiles;
mod viewer;

use std::path::PathBuf;
use std::time::Instant;

const USAGE: &str = "uso: teseo-visor [ARCHIVO.pdf]\n       \
    teseo-visor --first-frame ARCHIVO.pdf\n       \
    teseo-visor --bench ARCHIVO.pdf [--size ANCHOxALTO] [--sf FACTOR]\n       \
    teseo-visor --bench-search ARCHIVO.pdf --find TEXTO [--from PAGINA] [--size ANCHOxALTO] [--sf FACTOR]\n       \
    teseo-visor --shot SALIDA.ppm ARCHIVO.pdf [--page N] [--find TEXTO] [--zoom X] [--size ANCHOxALTO] [--sf FACTOR]";

fn main() {
    let start = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&args, start) {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    };
    std::process::exit(code);
}

fn flag_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1).map(String::as_str)
}

/// Argumentos que no son opciones ni valores de opción.
fn positional(args: &[String]) -> Vec<&String> {
    const WITH_VALUE: [&str; 8] = [
        "--size", "--sf", "--page", "--zoom", "--shot", "--at", "--find", "--from",
    ];
    let mut out = Vec::new();
    let mut skip = false;
    for arg in args {
        if skip {
            skip = false;
        } else if WITH_VALUE.contains(&arg.as_str()) {
            skip = true;
        } else if !arg.starts_with("--") {
            out.push(arg);
        }
    }
    out
}

fn run(args: &[String], start: Instant) -> Result<(), String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let file = positional(args).first().map(|p| PathBuf::from(p.as_str()));
    let bench_options = bench::Options::parse(args)?;
    if args.iter().any(|a| a == "--bench") {
        return bench::run_bench(&file.ok_or(USAGE)?, &bench_options);
    }
    if args.iter().any(|a| a == "--bench-search") {
        return bench::run_bench_search(&file.ok_or(USAGE)?, &bench_options);
    }
    if let Some(output) = flag_value(args, "--shot") {
        return bench::run_shot(&file.ok_or(USAGE)?, &bench_options, output.as_ref());
    }
    let options = app::Options {
        file,
        first_frame: args.iter().any(|a| a == "--first-frame"),
        timing: args.iter().any(|a| a == "--timing"),
    };
    app::run(options, start)
}
