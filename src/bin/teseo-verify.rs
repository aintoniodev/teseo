//! Compara dos PPM y calcula la media, el p99 y el máximo de la diferencia.

use std::path::PathBuf;
use teseo::image::{self, Image};

struct Args {
    a: PathBuf,
    b: PathBuf,
    mean_limit: f64,
    p99_limit: f64,
    diff: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut positional = Vec::new();
    let mut mean_limit = 1.0f64;
    let mut p99_limit = 8.0f64;
    let mut diff = None;
    let mut i = 0usize;
    while i < raw.len() {
        let arg = &raw[i];
        if let Some(value) = arg.strip_prefix("--mean=") {
            mean_limit = parse_num(value, "--mean")?;
            i += 1;
        } else if arg == "--mean" {
            let value = raw.get(i + 1).ok_or("falta el valor de --mean")?;
            mean_limit = parse_num(value, "--mean")?;
            i += 2;
        } else if let Some(value) = arg.strip_prefix("--p99=") {
            p99_limit = parse_num(value, "--p99")?;
            i += 1;
        } else if arg == "--p99" {
            let value = raw.get(i + 1).ok_or("falta el valor de --p99")?;
            p99_limit = parse_num(value, "--p99")?;
            i += 2;
        } else if let Some(value) = arg.strip_prefix("--diff=") {
            diff = Some(PathBuf::from(value));
            i += 1;
        } else if arg == "--diff" {
            let value = raw.get(i + 1).ok_or("falta la ruta de --diff")?;
            diff = Some(PathBuf::from(value));
            i += 2;
        } else if arg.starts_with("--") {
            return Err(format!("opción desconocida: {arg}"));
        } else {
            positional.push(PathBuf::from(arg));
            i += 1;
        }
    }
    if positional.len() != 2 {
        return Err("uso: teseo-verify A.ppm B.ppm [--mean 1] [--p99 8] [--diff OUT.ppm]".into());
    }
    Ok(Args {
        a: positional[0].clone(),
        b: positional[1].clone(),
        mean_limit,
        p99_limit,
        diff,
    })
}

fn parse_num(text: &str, name: &str) -> Result<f64, String> {
    let value: f64 = text
        .parse()
        .map_err(|_| format!("{name} no es un número: {text}"))?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("{name} no es un valor no negativo: {text}"));
    }
    Ok(value)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Metrics {
    mean: f64,
    p99: u8,
    max: u8,
}

fn measure(a: &Image, b: &Image) -> Option<Metrics> {
    if a.width != b.width || a.height != b.height || a.rgb.len() != b.rgb.len() {
        return None;
    }
    let samples = a.rgb.len();
    if samples == 0 {
        return None;
    }
    let mut sum = 0u64;
    let mut histogram = [0u64; 256];
    for (pa, pb) in a
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .zip(b.rgb.as_chunks::<3>().0.iter())
    {
        let mut largest = 0u8;
        for channel in 0..3 {
            let d = pa[channel].abs_diff(pb[channel]);
            sum += u64::from(d);
            largest = largest.max(d);
        }
        histogram[usize::from(largest)] += 1;
    }
    let pixels = (a.rgb.len() / 3) as u128;
    let cutoff = (pixels * 99).div_ceil(100).max(1);
    let mut accumulated = 0u128;
    let mut p99 = 0u8;
    for (value, &count) in histogram.iter().enumerate() {
        accumulated += u128::from(count);
        if accumulated >= cutoff {
            p99 = value as u8;
            break;
        }
    }
    let max = histogram.iter().rposition(|&count| count > 0).unwrap_or(0) as u8;
    Some(Metrics {
        mean: sum as f64 / samples as f64,
        p99,
        max,
    })
}

fn difference_image(a: &Image, b: &Image) -> Image {
    let mut rgb = Vec::with_capacity(a.rgb.len());
    for (&x, &y) in a.rgb.iter().zip(&b.rgb) {
        let d = x.abs_diff(y).saturating_mul(8);
        rgb.push(d);
    }
    Image {
        width: a.width,
        height: a.height,
        rgb,
    }
}

fn run() -> i32 {
    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("{msg}");
            return 2;
        }
    };
    let a = match image::read_ppm(&args.a) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("no se pudo leer {}: {e}", args.a.display());
            return 2;
        }
    };
    let b = match image::read_ppm(&args.b) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("no se pudo leer {}: {e}", args.b.display());
            return 2;
        }
    };
    if a.width != b.width || a.height != b.height {
        eprintln!(
            "tamaños distintos: {}x{} y {}x{}",
            a.width, a.height, b.width, b.height
        );
        return 2;
    }
    let Some(m) = measure(&a, &b) else {
        eprintln!("no se pueden comparar las imágenes");
        return 2;
    };
    if let Some(path) = &args.diff {
        let diff = difference_image(&a, &b);
        if let Err(e) = image::write_ppm(path, &diff) {
            eprintln!("no se pudo escribir {}: {e}", path.display());
            return 2;
        }
    }
    let ok = m.mean <= args.mean_limit && f64::from(m.p99) <= args.p99_limit;
    println!(
        "{{\"mean\":{:.6},\"p99\":{},\"max\":{},\"ok\":{}}}",
        m.mean, m.p99, m.max, ok
    );
    if ok { 0 } else { 1 }
}

fn main() {
    std::process::exit(run());
}

#[cfg(test)]
mod tests {
    use super::{Metrics, measure};
    use teseo::image::Image;

    #[test]
    fn basic_metrics() {
        let a = Image {
            width: 2,
            height: 2,
            rgb: vec![0, 0, 0, 10, 10, 10, 0, 0, 0, 0, 0, 0],
        };
        let mut b = a.clone();
        b.rgb[0] = 3;
        b.rgb[3] = 20;
        b.rgb[4] = 5;
        let m = measure(&a, &b).unwrap();
        let sum = 3.0 + 10.0 + 5.0;
        assert!((m.mean - sum / 12.0).abs() < 1e-12);
        assert_eq!(m.max, 10);
        assert_eq!(m.p99, 10);
        assert_eq!(
            measure(
                &a,
                &Image {
                    width: 1,
                    height: 1,
                    rgb: vec![0, 0, 0]
                }
            ),
            None
        );
    }

    #[test]
    fn p99_per_pixel() {
        let mut rgb_a = Vec::new();
        let mut rgb_b = Vec::new();
        for i in 0..100u8 {
            rgb_a.extend_from_slice(&[10, 10, 10]);
            let d = if i == 99 { 40 } else { 0 };
            rgb_b.extend_from_slice(&[10 + d, 10, 10]);
        }
        let a = Image {
            width: 100,
            height: 1,
            rgb: rgb_a,
        };
        let b = Image {
            width: 100,
            height: 1,
            rgb: rgb_b,
        };
        let m = measure(&a, &b).unwrap();
        assert_eq!(m.p99, 0);
        assert_eq!(m.max, 40);
        assert_eq!(
            m,
            Metrics {
                mean: 40.0 / 300.0,
                p99: 0,
                max: 40
            }
        );
    }
}
