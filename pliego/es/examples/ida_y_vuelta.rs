//! Lee todas las páginas de un PDF o imagen y las reescribe en `salida.pdf`,
//! mostrando lo que tarda cada decodificación y cada codificación.
//!
//! Uso: `ida_y_vuelta ENTRADA [SALIDA] [--calidad N] [--lado N] [--444]`
//! o `ida_y_vuelta --sintetico RUTA [PÁGINAS]` para crear un PDF de prueba
//! que imita un escaneo.

use pliego_es::{Input, JpegOptions, PdfWriter, Subsampling, encode};
use std::fs::File;
use std::io::BufWriter;
use std::process::ExitCode;
use std::time::Instant;
use teseo::image::Image;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut paths = Vec::new();
    let mut options = JpegOptions::default();
    let mut side = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sintetico" => {
                let path = args.next().ok_or("falta la ruta del PDF a crear")?;
                let pages = args.next().and_then(|n| n.parse().ok()).unwrap_or(3);
                return synthesize(&path, pages).map_err(|e| e.to_string());
            }
            "--calidad" => {
                let n = args.next().and_then(|n| n.parse().ok());
                options.quality = n.ok_or("--calidad necesita un número de 1 a 100")?;
            }
            "--lado" => {
                side = Some(
                    args.next()
                        .and_then(|n| n.parse().ok())
                        .ok_or("--lado necesita un número de píxeles")?,
                );
            }
            "--444" => options.subsampling = Subsampling::Full444,
            _ => paths.push(arg),
        }
    }
    let input_path = paths.first().ok_or("falta la ruta de entrada")?;
    let output_path = paths.get(1).map_or("salida.pdf", String::as_str);

    let mut input = Input::open(input_path).map_err(|e| e.to_string())?;
    input.set_side(side);
    let file = File::create(output_path).map_err(|e| e.to_string())?;
    let mut writer = PdfWriter::new(BufWriter::new(file)).map_err(|e| e.to_string())?;

    let (mut decode_total, mut encode_total, mut pixels) = (0.0, 0.0, 0.0);
    println!("{:?}, {} páginas", input.format(), input.len());
    for index in 0..input.len() {
        let start = Instant::now();
        let page = match input.page(index) {
            Ok(page) => page,
            Err(e) => {
                println!("página {:>4}: no se pudo leer: {e}", index + 1);
                continue;
            }
        };
        let decode_ms = start.elapsed().as_secs_f64() * 1e3;
        let start = Instant::now();
        let jpeg = encode(&page.image, &options).map_err(|e| e.to_string())?;
        let encode_ms = start.elapsed().as_secs_f64() * 1e3;
        writer
            .add_jpeg_page(&jpeg, page.width_pt, page.height_pt)
            .map_err(|e| e.to_string())?;
        let megapixels = f64::from(page.image.width) * f64::from(page.image.height) / 1e6;
        println!(
            "página {:>4}: {}x{} ({:.1} MP)  decodificar {:>7.1} ms  codificar {:>6.1} ms ({:.0} MP/s)  {} KB",
            index + 1,
            page.image.width,
            page.image.height,
            megapixels,
            decode_ms,
            encode_ms,
            megapixels / (encode_ms / 1e3),
            jpeg.len() / 1024
        );
        decode_total += decode_ms;
        encode_total += encode_ms;
        pixels += megapixels;
    }
    if writer.is_empty() {
        return Err("no se pudo leer ninguna página".into());
    }
    let count = writer.len();
    writer.finish().map_err(|e| e.to_string())?;
    println!(
        "{count} páginas en {output_path}: decodificar {decode_total:.0} ms, codificar {encode_total:.0} ms ({:.0} MP/s)",
        pixels / (encode_total / 1e3)
    );
    Ok(())
}

/// Crea un PDF de `pages` páginas A4 a 200 ppp que imita un escaneo: papel
/// ligeramente sucio con renglones de "texto" y un poco de ruido.
fn synthesize(path: &str, pages: usize) -> pliego_es::Result<()> {
    let (width, height) = (1654u32, 2339u32);
    let mut writer = PdfWriter::new(BufWriter::new(File::create(path)?))?;
    for page in 0..pages {
        let mut state = 0x9E37_79B9u32.wrapping_add(page as u32);
        let mut noise = move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as i32
        };
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            let line = (y / 44) % 2 == 0 && (200..2200).contains(&y) && y % 44 < 26;
            for x in 0..width {
                let shade = 236 - (x as i32 * 14 / width as i32) - (y as i32 * 10 / height as i32);
                let ink = line
                    && (150..1500).contains(&x)
                    && !(x / 17 + y / 44 + page as u32).is_multiple_of(7);
                let base = if ink { 40 } else { shade };
                let v = (base + noise() % 9 - 4).clamp(0, 255) as u8;
                rgb.extend([v, v.saturating_sub(4), v.saturating_sub(12)]);
            }
        }
        let image = Image::new(width, height, rgb)?;
        let jpeg = encode(&image, &JpegOptions::default())?;
        writer.add_jpeg_page(&jpeg, 595.276, 841.89)?;
    }
    writer.finish()?;
    println!("{pages} páginas sintéticas en {path}");
    Ok(())
}
