//! Escribe páginas sintéticas (escaneo degradado y verdad) como PPM.
//!
//! Uso: `sintetico DIR` genera un conjunto fijo; `sintetico DIR --oro` las páginas de
//! referencia de las pruebas; `sintetico DIR --uno
//! ANCHO ALTO ESTILO GIRO SEMILLA [mesa]` genera una sola página.

use pliego_motor::synthetic::{Desk, Spec, Style, generate};

mod ayuda;

fn style(name: &str) -> Style {
    match name {
        "reglada" => Style::Ruled,
        "grabado" => Style::Illustration,
        "mixta" => Style::Mixed,
        _ => Style::Text,
    }
}

/// El conjunto que usan las pruebas diferenciales contra el oráculo.
pub fn conjunto() -> Vec<(String, Spec)> {
    let mut v = Vec::new();
    let styles = [
        ("texto", Style::Text),
        ("reglada", Style::Ruled),
        ("grabado", Style::Illustration),
        ("mixta", Style::Mixed),
    ];
    for (i, (name, st)) in styles.iter().enumerate() {
        for (j, skew) in [-3.2f64, 0.0, 1.7, 4.4].iter().enumerate() {
            let mut s = Spec::new(900, 1200, *st, 100 + (i * 10 + j) as u64);
            s.skew = *skew;
            s.shadow = 0.5;
            s.stain = 0.6;
            s.noise = 3.0;
            s.bleed = if j % 2 == 0 { 0.12 } else { 0.0 };
            v.push((format!("{name}-{j}"), s));
        }
    }
    for (j, skew) in [-4.0f64, 2.5].iter().enumerate() {
        let mut s = Spec::new(1000, 1300, Style::Text, 300 + j as u64);
        s.skew = *skew;
        s.shadow = 0.3;
        s.noise = 2.0;
        s.desk = Some(Desk {
            perspective: 0.5,
            fill: 0.84,
        });
        v.push((format!("mesa-{j}"), s));
    }
    v
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = args.first().expect("directorio de salida").clone();
    std::fs::create_dir_all(&dir).expect("crear directorio");
    let specs = if args.get(1).map(String::as_str) == Some("--oro") {
        pliego_motor::synthetic::golden()
            .into_iter()
            .map(|(n, s)| (n.to_string(), s))
            .collect()
    } else if args.get(1).map(String::as_str) == Some("--uno") {
        let n = |i: usize| args[i].parse::<f64>().expect("número");
        let mut s = Spec::new(n(2) as u32, n(3) as u32, style(&args[4]), n(6) as u64);
        s.skew = n(5);
        s.shadow = 0.5;
        s.stain = 0.6;
        s.noise = 3.0;
        if args.get(7).map(String::as_str) == Some("mesa") {
            s.desk = Some(Desk {
                perspective: 0.5,
                fill: 0.84,
            });
        }
        vec![("uno".to_string(), s)]
    } else {
        conjunto()
    };
    for (name, spec) in specs {
        let page = generate(&spec);
        ayuda::write_ppm(&format!("{dir}/{name}.ppm"), &page.scan);
        ayuda::write_ppm(&format!("{dir}/{name}.verdad.ppm"), &page.truth);
        println!("{name}: {}x{} giro {}", spec.width, spec.height, spec.skew);
    }
}
