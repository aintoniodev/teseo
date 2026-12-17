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

fn parse_num(text: &str, nombre: &str) -> Result<f64, String> {
    let valor: f64 = text
        .parse()
        .map_err(|_| format!("{nombre} no es un número: {text}"))?;
    if !valor.is_finite() || valor < 0.0 {
        return Err(format!("{nombre} no es un valor no negativo: {text}"));
    }
    Ok(valor)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Metrics {
    mean: f64,
    p99: u8,
    max: u8,
}

fn medir(a: &Image, b: &Image) -> Option<Metrics> {
    if a.width != b.width || a.height != b.height || a.rgb.len() != b.rgb.len() {
        return None;
    }
    let muestras = a.rgb.len();
    if muestras == 0 {
        return None;
    }
    let mut suma = 0u64;
    let mut histograma = [0u64; 256];
    for (pa, pb) in a
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .zip(b.rgb.as_chunks::<3>().0.iter())
    {
        let mut mayor = 0u8;
        for canal in 0..3 {
            let d = pa[canal].abs_diff(pb[canal]);
            suma += u64::from(d);
            mayor = mayor.max(d);
        }
        histograma[usize::from(mayor)] += 1;
    }
    let pixeles = (a.rgb.len() / 3) as u128;
    let rango = (pixeles * 99).div_ceil(100).max(1);
    let mut acumulado = 0u128;
    let mut p99 = 0u8;
    for (valor, &cuenta) in histograma.iter().enumerate() {
        acumulado += u128::from(cuenta);
        if acumulado >= rango {
            p99 = valor as u8;
            break;
        }
    }
    let max = histograma
        .iter()
        .rposition(|&cuenta| cuenta > 0)
        .unwrap_or(0) as u8;
    Some(Metrics {
        mean: suma as f64 / muestras as f64,
        p99,
        max,
    })
}

fn imagen_diferencia(a: &Image, b: &Image) -> Image {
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
    let Some(m) = medir(&a, &b) else {
        eprintln!("no se pueden comparar las imágenes");
        return 2;
    };
    if let Some(ruta) = &args.diff {
        let diff = imagen_diferencia(&a, &b);
        if let Err(e) = image::write_ppm(ruta, &diff) {
            eprintln!("no se pudo escribir {}: {e}", ruta.display());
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
    use super::{Metrics, medir};
    use teseo::image::Image;

    #[test]
    fn metricas_basicas() {
        let a = Image {
            width: 2,
            height: 2,
            rgb: vec![0, 0, 0, 10, 10, 10, 0, 0, 0, 0, 0, 0],
        };
        let mut b = a.clone();
        b.rgb[0] = 3;
        b.rgb[3] = 20;
        b.rgb[4] = 5;
        let m = medir(&a, &b).unwrap();
        let suma = 3.0 + 10.0 + 5.0;
        assert!((m.mean - suma / 12.0).abs() < 1e-12);
        assert_eq!(m.max, 10);
        assert_eq!(m.p99, 10);
        assert_eq!(
            medir(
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
    fn p99_por_pixel() {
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
        let m = medir(&a, &b).unwrap();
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
