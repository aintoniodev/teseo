//! Banco de medidas: página limpia conocida, degradación conocida, restaurar
//! y comparar con la verdad.
//!
//! Uso: `banco [--escribir DIR] [--oraculo o.json]... [--hilos N] [--detalle]`
//!
//! `--escribir DIR` guarda los escaneos como PPM para pasarlos por el oráculo
//! (`node oraculo/medir.mjs <checkout> DIR/*.ppm > o.json`); con `--oraculo`
//! se añade la columna del motor original real.

use pliego_motor::synthetic::{Desk, Spec, Style, generate};
use pliego_motor::{
    Adjustments, Override, Raster, Resample, Settings, analyze_page_with, restore_with,
};

mod ayuda;

const STYLES: [(&str, Style); 4] = [
    ("texto", Style::Text),
    ("reglada", Style::Ruled),
    ("grabado", Style::Illustration),
    ("mixta", Style::Mixed),
];
const ANGLES: [f64; 9] = [-4.7, -3.1, -1.6, -0.6, 0.4, 1.1, 2.3, 3.8, 4.9];

struct Case {
    name: String,
    skew: f64,
    paper: [u8; 3],
    clean: bool,
    scan: Raster,
    truth: Raster,
}

fn psnr(a: &Raster, b: &Raster) -> f64 {
    if a.width != b.width || a.height != b.height {
        return f64::NAN;
    }
    let sq: f64 = a
        .rgb
        .iter()
        .zip(&b.rgb)
        .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
        .sum();
    if sq == 0.0 {
        99.0
    } else {
        10.0 * (255.0 * 255.0 / (sq / a.rgb.len() as f64)).log10()
    }
}

fn rescale(truth: &Raster, nominal: [u8; 3], estimated: &[f64; 3]) -> Raster {
    let gain: Vec<f64> = (0..3)
        .map(|k| estimated[k] / f64::from(nominal[k]))
        .collect();
    let rgb = truth
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|p| {
            (0..3)
                .map(|k| (f64::from(p[k]) * gain[k]).round().clamp(0.0, 255.0) as u8)
                .collect::<Vec<_>>()
        })
        .collect();
    Raster {
        width: truth.width,
        height: truth.height,
        rgb,
    }
}

fn cases(clean: bool) -> Vec<Case> {
    let mut out = Vec::new();
    for (s, (label, style)) in STYLES.iter().enumerate() {
        for (a, &skew) in ANGLES.iter().enumerate() {
            let mut spec = Spec::new(720, 960, *style, 1000 + (s * 31 + a) as u64);
            spec.skew = skew;
            if !clean {
                spec.shadow = 0.45;
                spec.stain = 0.5;
                spec.noise = 2.5;
                spec.bleed = if a % 2 == 0 { 0.1 } else { 0.0 };
            }
            let page = generate(&spec);
            let tag = if clean { "g" } else { "c" };
            out.push(Case {
                name: format!("{tag}-{label}-{a}"),
                skew: page.angle,
                paper: spec.paper,
                clean,
                scan: page.scan,
                truth: page.truth,
            });
        }
    }
    out
}

fn desks() -> Vec<Case> {
    let mut out = Vec::new();
    for (i, &skew) in [-4.5f64, -2.2, 0.8, 2.9, 4.6].iter().enumerate() {
        let mut spec = Spec::new(900, 1200, Style::Text, 2000 + i as u64);
        spec.skew = skew;
        spec.shadow = 0.3;
        spec.noise = 2.0;
        spec.desk = Some(Desk {
            perspective: 0.15,
            fill: 0.84,
        });
        let page = generate(&spec);
        out.push(Case {
            name: format!("m-{i}"),
            skew: page.angle,
            paper: spec.paper,
            clean: false,
            scan: page.scan,
            truth: page.truth,
        });
    }
    out
}

fn oracle_angle(json: &str, file: &str) -> Option<f64> {
    let at = json.find(&format!("\"file\":\"{file}.ppm\""))?;
    let rest = &json[at..];
    let a = rest.find("\"angle\":")? + 8;
    let end = rest[a..].find([',', '}'])?;
    rest[a..a + end].parse().ok()
}

#[derive(Default)]
struct Stat {
    sum: f64,
    worst: f64,
    n: usize,
}

impl Stat {
    fn add(&mut self, x: f64) {
        self.sum += x;
        self.worst = self.worst.max(x);
        self.n += 1;
    }
    fn mean(&self) -> f64 {
        self.sum / self.n.max(1) as f64
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let threads = value("--hilos").and_then(|v| v.parse().ok()).unwrap_or(0);
    let oracle: Option<String> = {
        let files: Vec<&String> = args
            .iter()
            .enumerate()
            .filter(|(_, a)| *a == "--oraculo")
            .filter_map(|(i, _)| args.get(i + 1))
            .collect();
        (!files.is_empty()).then(|| {
            files
                .iter()
                .map(|p| std::fs::read_to_string(p).expect("leer oráculo"))
                .collect::<Vec<_>>()
                .join("\n")
        })
    };
    let mut all = cases(true);
    all.extend(cases(false));
    let desks = desks();
    if let Some(dir) = value("--escribir") {
        std::fs::create_dir_all(&dir).expect("crear directorio");
        for c in all.iter().chain(&desks) {
            ayuda::write_ppm(&format!("{dir}/{}.ppm", c.name), &c.scan);
        }
        println!("escritos {} escaneos en {dir}", all.len() + desks.len());
        return;
    }

    if args.iter().any(|a| a == "--detalle") {
        let s = Settings {
            resample: Resample::Lanczos3,
            threads,
            ..Settings::faithful()
        };
        let geometry = Adjustments {
            center: false,
            match_margins: false,
            clean: false,
            show_through: false,
            sharpen: 0.0,
            ..Adjustments::default()
        };
        let full = Adjustments {
            center: false,
            match_margins: false,
            ..Adjustments::default()
        };
        for c in &all {
            let a = analyze_page_with(&c.scan, &s).expect("medir");
            let o = if c.clean { &geometry } else { &full };
            let out =
                restore_with(&c.scan, &a, o, &Override::default(), None, &s).expect("restaurar");
            println!(
                "{:<14} giro {:>5.1} medido {:>6.2} corners {} PSNR {:.2} (sin corregir {:.2})",
                c.name,
                c.skew,
                a.angle,
                a.corners.is_some(),
                psnr(&out, &c.truth),
                psnr(&c.scan, &c.truth)
            );
        }
        return;
    }
    let faithful = Settings {
        threads,
        ..Settings::faithful()
    };
    let parabolic = Settings {
        parabolic: true,
        ..faithful
    };

    // Error de ángulo: la página está girada `skew` y debe medirse `-skew`.
    println!(
        "## Error de ángulo (grados, |medido - esperado|), {} páginas planas + {} fotografías",
        all.len(),
        desks.len()
    );
    println!(
        "{:<20} {:>19} {:>19} {:>19}",
        "", "original (oráculo)", "Pliego fiel", "Pliego parabólico"
    );
    println!(
        "{:<20} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9}",
        "grupo", "media", "peor", "media", "peor", "media", "peor"
    );
    let groups: Vec<(&str, Vec<&Case>)> = vec![
        ("planas limpias", all.iter().filter(|c| c.clean).collect()),
        (
            "planas degradadas",
            all.iter().filter(|c| !c.clean).collect(),
        ),
        ("fotografías", desks.iter().collect()),
    ];
    for (label, group) in &groups {
        let (mut orig, mut para, mut real) = (Stat::default(), Stat::default(), Stat::default());
        for c in group {
            let a = analyze_page_with(&c.scan, &faithful).expect("medir");
            orig.add((f64::from(a.angle) + c.skew).abs());
            let b = analyze_page_with(&c.scan, &parabolic).expect("medir");
            para.add((f64::from(b.angle) + c.skew).abs());
            if let Some(o) = oracle.as_deref().and_then(|j| oracle_angle(j, &c.name)) {
                real.add((o + c.skew).abs());
            }
        }
        let real_mean = if real.n > 0 {
            format!("{:.4}", real.mean())
        } else {
            "-".into()
        };
        let real_worst = if real.n > 0 {
            format!("{:.4}", real.worst)
        } else {
            "-".into()
        };
        println!(
            "{label:<20} {real_mean:>9} {real_worst:>9} {:>9.4} {:>9.4} {:>9.4} {:>9.4}   (n = {})",
            orig.mean(),
            orig.worst,
            para.mean(),
            para.worst,
            group.len()
        );
    }
    println!("(el original se mide con el oráculo de Node sobre los mismos PPM)");

    // PSNR contra la verdad, solo planas.
    println!();
    println!("## PSNR frente a la verdad (dB, media de páginas planas)");
    let kernels = [
        Resample::Bilinear,
        Resample::Mitchell,
        Resample::CatmullRom,
        Resample::Lanczos3,
    ];
    let geometry = Adjustments {
        center: false,
        match_margins: false,
        clean: false,
        show_through: false,
        sharpen: 0.0,
        ..Adjustments::default()
    };
    let full = Adjustments {
        center: false,
        match_margins: false,
        ..Adjustments::default()
    };
    println!(
        "{:<34} {:>10} {:>10}",
        "configuración", "solo giro", "completo"
    );
    let rows: Vec<(String, Option<Settings>)> = std::iter::once(("sin corregir".to_string(), None))
        .chain(kernels.iter().map(|&k| {
            (
                format!("{k:?}"),
                Some(Settings {
                    resample: k,
                    ..faithful
                }),
            )
        }))
        .chain(kernels.iter().map(|&k| {
            (
                format!("{k:?} + ángulo parabólico"),
                Some(Settings {
                    resample: k,
                    parabolic: true,
                    ..faithful
                }),
            )
        }))
        .collect();
    for (label, settings) in rows {
        let (mut g, mut f) = (Stat::default(), Stat::default());
        for c in &all {
            let (opts, stat) = if c.clean {
                (&geometry, &mut g)
            } else {
                (&full, &mut f)
            };
            let out = match &settings {
                None => c.scan.clone(),
                Some(s) => {
                    let a = analyze_page_with(&c.scan, s).expect("medir");
                    restore_with(&c.scan, &a, opts, &Override::default(), None, s)
                        .expect("restaurar")
                }
            };
            // El motor lleva el papel al color que mide en la página, no al
            // nominal; la verdad se reescala igual para no medir ese sesgo.
            let truth = if c.clean {
                c.truth.clone()
            } else {
                rescale(
                    &c.truth,
                    c.paper,
                    &analyze_page_with(&c.scan, &faithful).expect("medir").paper,
                )
            };
            stat.add(psnr(&out, &truth));
        }
        println!("{label:<34} {:>10.2} {:>10.2}", g.mean(), f.mean());
    }
}
