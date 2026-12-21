//! Restaura un PPM con los ajustes por defecto.
//!
//! Uso: `restaurar entrada.ppm salida.ppm [--nucleo bilineal|mitchell|catmull|lanczos]
//! [--parabolico] [--comparar referencia.ppm]`. Con `--comparar` imprime el
//! PSNR del resultado frente a la referencia.

use pliego_motor::{Adjustments, Override, Resample, Settings, restore_page_with};

mod ayuda;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let page = ayuda::read_ppm(&args[0]);
    let mut settings = Settings::default();
    if let Some(k) = value("--nucleo") {
        settings.resample = match k.as_str() {
            "bilineal" => Resample::Bilinear,
            "catmull" => Resample::CatmullRom,
            "lanczos" => Resample::Lanczos3,
            _ => Resample::Mitchell,
        };
    }
    settings.parabolic = args.iter().any(|a| a == "--parabolico");
    let out = restore_page_with(
        &page,
        &Adjustments::default(),
        &Override::default(),
        &settings,
    )
    .expect("restaurar");
    ayuda::write_ppm(&args[1], &out);
    if let Some(reference) = value("--comparar") {
        let r = ayuda::read_ppm(&reference);
        if (r.width, r.height) != (out.width, out.height) {
            println!(
                "tamaños distintos: {}x{} contra {}x{}",
                out.width, out.height, r.width, r.height
            );
            return;
        }
        let sq: f64 = out
            .rgb
            .iter()
            .zip(&r.rgb)
            .map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2))
            .sum();
        println!(
            "PSNR frente a la referencia: {:.2} dB",
            10.0 * (255.0 * 255.0 / (sq / out.rgb.len() as f64)).log10()
        );
        // Mejor alineación con desplazamientos de hasta 4 píxeles: si sube
        // mucho, la diferencia es de colocación y no de tono.
        let (w, h) = (out.width as i64, out.height as i64);
        let mut best = (f64::MAX, 0, 0);
        for dy in -4i64..=4 {
            for dx in -4i64..=4 {
                let (mut sum, mut n) = (0.0, 0usize);
                for y in 8..h - 8 {
                    for x in 8..w - 8 {
                        let (a, b) = (
                            ((y * w + x) * 3) as usize,
                            (((y + dy) * w + x + dx) * 3) as usize,
                        );
                        for k in 0..3 {
                            sum += (f64::from(out.rgb[a + k]) - f64::from(r.rgb[b + k])).powi(2);
                        }
                        n += 3;
                    }
                }
                if sum / (n as f64) < best.0 {
                    best = (sum / n as f64, dy, dx);
                }
            }
        }
        println!(
            "mejor alineación: dy {} dx {} -> {:.2} dB",
            best.1,
            best.2,
            10.0 * (255.0 * 255.0 / best.0).log10()
        );
    }
}
