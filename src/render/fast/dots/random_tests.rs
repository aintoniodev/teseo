//! Figuras al azar, con semilla fija, contra el modo exacto: la tolerancia es
//! media ≤ 1 y p99 ≤ 8 sobre 255.

use super::tests::zlib_stored;
use super::*;
use crate::content::build_scene;
use crate::document::Document;
use crate::pages::PageTree;
use crate::render::{self, Mode, Options};

/// Píxeles de lado: el triple que la página, que es de 200 puntos. Con menos,
/// los lados casi rectos de alguna semilla agotan el presupuesto y se renuncia.
const SIDE: u32 = 600;
const PAGE: u32 = 200;

/// Generador xorshift: la misma semilla da siempre el mismo dibujo.
struct Random(u64);

impl Random {
    fn within(&mut self, lo: f64, hi: f64) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        lo + (hi - lo) * (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn pick(&mut self, count: usize) -> usize {
        self.within(0.0, count as f64) as usize
    }
}

/// Una figura alrededor de `(x, y)`: trazo, rectángulo con lados de cualquier
/// signo, triángulo, cuadrilátero o estrella que se cruza.
fn figure(r: &mut Random, x: f64, y: f64) -> String {
    let size = r.within(3.0, 7.0);
    match r.pick(5) {
        0 => format!(
            "{} J {:.2} w {x:.2} {y:.2} m {:.2} {:.2} l S\n",
            r.pick(3),
            r.within(1.0, 4.0),
            x + r.within(-size, size),
            y + r.within(-size, size),
        ),
        1 => {
            let sign = [1.0, -1.0];
            let (w, h) = (size * sign[r.pick(2)], r.within(2.0, 7.0) * sign[r.pick(2)]);
            format!("{x:.2} {y:.2} {w:.2} {h:.2} re f\n")
        }
        2 => format!(
            "{x:.2} {y:.2} m {:.2} {:.2} l {:.2} {:.2} l h f\n",
            x + size,
            y + r.within(0.0, 2.0),
            x + r.within(0.0, size / 2.0),
            y + size,
        ),
        3 => format!(
            "{x:.2} {y:.2} m {:.2} {y:.2} l {:.2} {:.2} l {x:.2} {:.2} l f\n",
            x + size,
            x + size,
            y + size,
            y + size,
        ),
        _ => {
            let mut star = String::new();
            for k in 0..5 {
                let angle = f64::from(k) * 4.0 * std::f64::consts::PI / 5.0;
                let (s, c) = angle.sin_cos();
                let op = if k == 0 { "m" } else { "l" };
                star.push_str(&format!("{:.2} {:.2} {op} ", x + size * c, y + size * s));
            }
            star + ["f\n", "f*\n"][r.pick(2)]
        }
    }
}

/// Grupos de figuras repartidas en rejilla, cada uno con su matriz (girada y,
/// para los rellenos, con cizalla), a veces recortado y con su color.
fn content(seed: u64) -> String {
    let mut r = Random(seed);
    let mut text = String::new();
    for cell in 0..36 {
        let (x, y) = (f64::from(cell % 6) * 33.0, f64::from(cell / 6) * 33.0);
        let color = format!(
            "{:.2} {:.2} {:.2}",
            r.within(0.0, 1.0),
            r.within(0.0, 1.0),
            r.within(0.0, 1.0)
        );
        let (s, c) = r.within(0.0, 6.3).sin_cos();
        let (cx, cy) = (x + 16.0, y + 16.0);
        text.push_str("q ");
        if cell % 3 == 0 {
            text.push_str(&format!("{cx:.2} {:.2} 14 9 re W n ", cy - 4.0));
        }
        text.push_str(&format!("{color} RG {color} rg "));
        let shear = cell % 4 == 1;
        let k = if shear { 0.4 } else { 0.0 };
        text.push_str(&format!(
            "{c:.5} {s:.5} {:.5} {:.5} {cx:.2} {cy:.2} cm\n",
            -s + k,
            c
        ));
        for _ in 0..3 {
            let (fx, fy) = (r.within(-8.0, 4.0), r.within(-8.0, 4.0));
            let mut one = figure(&mut r, fx, fy);
            // Con cizalla el extremo redondo sería una elipse.
            while shear && one.ends_with("S\n") {
                one = figure(&mut r, fx, fy);
            }
            text.push_str(&one);
        }
        text.push_str("Q\n");
    }
    text
}

fn exact(content: &str) -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE} {PAGE}] /Contents 4 0 R >>"),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
    ];
    let mut pdf = "%PDF-1.7\n".to_string();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
    }
    let xref = pdf.len();
    pdf.push_str("xref\n0 5\n0000000000 65535 f \n");
    for offset in offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    ));
    let doc = Document::from_bytes(pdf.into_bytes()).unwrap();
    let page = PageTree::open(&doc).unwrap().page(&doc, 1).unwrap();
    let scene = build_scene(&doc, &page).unwrap();
    let options = Options {
        mode: Mode::exact(64),
    };
    render::render(&scene, &View::new(&page, SIDE), &options)
        .unwrap()
        .rgb
}

#[test]
fn random_figures_stay_close_to_the_exact_drawing() {
    let view = View {
        width: SIDE,
        height: SIDE,
        page_to_pixel: Matrix {
            a: 3.0,
            b: 0.0,
            c: 0.0,
            d: -3.0,
            e: 0.0,
            f: f64::from(SIDE),
        },
    };
    // Relleno fuera de la página: la ruta pide contenido abundante.
    let padding = "900 900 1 1 re f\n".repeat(PREFIX / 16);
    for seed in [1, 2, 3, 4, 5, 6, 7, 8] {
        let text = content(seed);
        let raw = zlib_stored(format!("{padding}{text}").as_bytes());
        let drawn = render(&[&raw], &view).unwrap_or_else(|| panic!("renuncia {seed}"));
        let reference = exact(&text);
        let mut diffs: Vec<u8> = drawn
            .rgb
            .chunks(3)
            .zip(reference.chunks(3))
            .map(|(a, b)| (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0))
            .collect();
        diffs.sort_unstable();
        let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
        let p99 = diffs[diffs.len() * 99 / 100];
        eprintln!("semilla {seed}: media {mean:.3} p99 {p99}");
        assert!(mean <= 1.0 && p99 <= 8, "semilla {seed}: {mean} {p99}");
    }
}
