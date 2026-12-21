//! Tiempos (mediana de N ejecuciones, en ms) de medir y restaurar.
//!
//! Uso: `tiempos [--runs N] [a.ppm ...]`. Sin archivos usa dos páginas
//! sintéticas de 960 x 1440 y 2400 x 3200. La máquina de medida puede estar
//! compartida: conviene repetir y fijarse en la mediana.

use pliego_motor::synthetic::{Spec, Style, generate};
use pliego_motor::{
    Adjustments, Override, Raster, Settings, analyze_page_with, register, restore_with,
};
use std::time::Instant;

mod ayuda;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

fn time<T>(runs: usize, mut f: impl FnMut() -> T) -> f64 {
    median(
        (0..runs)
            .map(|_| {
                let t = Instant::now();
                std::hint::black_box(f());
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect(),
    )
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let runs = args
        .iter()
        .position(|a| a == "--runs")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(7);
    let files: Vec<&String> = args.iter().filter(|a| a.ends_with(".ppm")).collect();
    let mut pages: Vec<(String, Raster)> = files
        .iter()
        .map(|f| ((*f).clone(), ayuda::read_ppm(f)))
        .collect();
    if pages.is_empty() {
        for (w, h) in [(960u32, 1440u32), (2400, 3200)] {
            let mut spec = Spec::new(w, h, Style::Mixed, 7);
            spec.skew = 2.1;
            spec.shadow = 0.4;
            spec.noise = 2.0;
            pages.push((format!("sintética {w}x{h}"), generate(&spec).scan));
        }
    }
    println!(
        "hilos por defecto: {}; N = {runs}",
        pliego_motor::stages::threads()
    );
    println!(
        "{:<44} {:>10} {:>12} {:>12} {:>12}",
        "página", "medir 1h", "medir auto", "restaurar 1h", "restaurar auto"
    );
    for (name, page) in &pages {
        let name = std::path::Path::new(name)
            .file_name()
            .map_or(name.clone(), |s| s.to_string_lossy().into_owned());
        let one = Settings {
            threads: 1,
            ..Settings::default()
        };
        let auto = Settings::default();
        let a = analyze_page_with(page, &one).expect("medir");
        let layout = register(std::slice::from_ref(&a), &[]);
        let options = Adjustments::default();
        let m1 = time(runs, || analyze_page_with(page, &one));
        let ma = time(runs, || analyze_page_with(page, &auto));
        let r1 = time(runs, || {
            restore_with(
                page,
                &a,
                &options,
                &Override::default(),
                layout.first(),
                &one,
            )
        });
        let ra = time(runs, || {
            restore_with(
                page,
                &a,
                &options,
                &Override::default(),
                layout.first(),
                &auto,
            )
        });
        println!(
            "{:<44} {m1:>10.1} {ma:>12.1} {r1:>12.1} {ra:>12.1}",
            format!("{name} ({}x{})", page.width, page.height)
        );
    }
}
