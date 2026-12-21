//! `pliego`: restaura páginas escaneadas y las devuelve en un PDF.
//!
//! Dos pasadas para que un libro entero no viva en memoria: la primera mide
//! cada página y la suelta; la segunda la vuelve a decodificar, la restaura
//! con los márgenes comunes del libro y la escribe.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::process::ExitCode;
use std::time::Instant;

use pliego_es::{Input, JpegOptions, PdfWriter, ReportWriter, Subsampling, encode};
use pliego_motor::{Adjustments, Override, Raster, analyze_page, register, restore};
use teseo::image::Image;

const USAGE: &str = "\
uso: pliego [opciones] ENTRADA... -o SALIDA.pdf

ENTRADA es un PDF, un JPEG o un PPM; se admiten varias y se tratan como un
solo libro.

  -o, --salida FICHERO    PDF restaurado
      --informe FICHERO   HTML con el antes y el después de cada página
      --ppm PREFIJO       además, una imagen PREFIJO-NNNN.ppm por página
      --lado PX           lado mayor al dibujar páginas de PDF que no son escaneos
      --calidad N         calidad JPEG de 1 a 100 (90)
      --contraste N       0 a 100 (0)
      --amarillo N        cuánto amarillo quitar al papel, 0 a 100 (0)
      --nitidez N         0 a 100 (20)
      --fuerza N          fuerza de la limpieza de sombras, 0 a 100 (100)
      --angulo GRADOS     sustituye el ángulo medido; positivo gira a la derecha
      --desplazar PCT     sustituye el desplazamiento horizontal medido
      --sin-enderezar     no girar
      --sin-centrar       no centrar la mancha
      --sin-igualar       no igualar márgenes entre páginas
      --sin-limpiar       no tocar sombras ni papel
      --sin-transparencia no atenuar lo que se transparenta del reverso
";

struct Args {
    inputs: Vec<String>,
    output: Option<String>,
    report: Option<String>,
    ppm: Option<String>,
    side: Option<u32>,
    quality: u8,
    options: Adjustments,
    manual: Override,
}

fn parse(mut argv: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args {
        inputs: Vec::new(),
        output: None,
        report: None,
        ppm: None,
        side: None,
        quality: 90,
        options: Adjustments::default(),
        manual: Override::default(),
    };
    while let Some(arg) = argv.next() {
        let mut value = |name: &str| {
            argv.next()
                .ok_or_else(|| format!("falta el valor de {name}"))
        };
        fn number<T: std::str::FromStr>(name: &str, text: String) -> Result<T, String> {
            text.parse()
                .map_err(|_| format!("valor no válido para {name}: {text}"))
        }
        fn percent(name: &str, text: String) -> Result<f32, String> {
            let n: f32 = number(name, text)?;
            if (0.0..=100.0).contains(&n) {
                Ok(n)
            } else {
                Err(format!("{name} va de 0 a 100"))
            }
        }
        match arg.as_str() {
            "-h" | "--help" | "--ayuda" => return Err(String::new()),
            "-o" | "--salida" => args.output = Some(value(&arg)?),
            "--informe" => args.report = Some(value(&arg)?),
            "--ppm" => args.ppm = Some(value(&arg)?),
            "--lado" => args.side = Some(number(&arg, value(&arg)?)?),
            "--calidad" => {
                let q: u8 = number(&arg, value(&arg)?)?;
                if !(1..=100).contains(&q) {
                    return Err("--calidad va de 1 a 100".into());
                }
                args.quality = q;
            }
            "--contraste" => args.options.contrast = percent(&arg, value(&arg)?)?,
            "--amarillo" => args.options.deyellow = percent(&arg, value(&arg)?)?,
            "--nitidez" => args.options.sharpen = percent(&arg, value(&arg)?)?,
            "--fuerza" => args.options.strength = percent(&arg, value(&arg)?)?,
            "--angulo" => {
                let a: f32 = number(&arg, value(&arg)?)?;
                if !a.is_finite() {
                    return Err("--angulo no es un número finito".into());
                }
                args.manual.angle = Some(a);
            }
            "--desplazar" => {
                let s: f32 = number(&arg, value(&arg)?)?;
                if !s.is_finite() {
                    return Err("--desplazar no es un número finito".into());
                }
                args.manual.shift = Some(s);
            }
            "--sin-enderezar" => args.options.straighten = false,
            "--sin-centrar" => args.options.center = false,
            "--sin-igualar" => args.options.match_margins = false,
            "--sin-limpiar" => args.options.clean = false,
            "--sin-transparencia" => args.options.show_through = false,
            s if s.starts_with('-') && s.len() > 1 => {
                return Err(format!("opción desconocida: {s}"));
            }
            _ => args.inputs.push(arg),
        }
    }
    if args.inputs.is_empty() {
        return Err("falta la entrada".into());
    }
    if args.output.is_none() && args.report.is_none() && args.ppm.is_none() {
        return Err("falta la salida: -o, --informe o --ppm".into());
    }
    Ok(args)
}

const MAX_PT: f64 = 14_400.0;

/// Salida a medio escribir: vive con otro nombre hasta `commit` y se borra si
/// la ejecución falla antes.
struct Pending {
    target: String,
    temp: String,
    done: bool,
}

impl Pending {
    fn create(target: &str) -> Result<Pending, String> {
        let temp = format!("{target}.pliego-{}", std::process::id());
        File::create(&temp).map_err(|e| format!("{target}: {e}"))?;
        Ok(Pending {
            target: target.to_string(),
            temp,
            done: false,
        })
    }

    fn writer(&self) -> Result<BufWriter<File>, String> {
        File::create(&self.temp)
            .map(BufWriter::new)
            .map_err(|e| format!("{}: {e}", self.target))
    }

    fn commit(mut self) -> Result<(), String> {
        std::fs::rename(&self.temp, &self.target).map_err(|e| format!("{}: {e}", self.target))?;
        self.done = true;
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.temp);
        }
    }
}

fn to_raster(image: Image) -> Raster {
    Raster {
        width: image.width,
        height: image.height,
        rgb: image.rgb,
    }
}

fn to_image(raster: Raster) -> Image {
    Image {
        width: raster.width,
        height: raster.height,
        rgb: raster.rgb,
    }
}

fn run(args: Args) -> Result<(), String> {
    let start = Instant::now();
    let mut inputs = Vec::new();
    for path in &args.inputs {
        let mut input = Input::open(path).map_err(|e| format!("{path}: {e}"))?;
        input.set_side(args.side);
        inputs.push((path.as_str(), input));
    }
    // Índice plano de páginas: (entrada, página dentro de ella).
    let pages: Vec<(usize, usize)> = inputs
        .iter()
        .enumerate()
        .flat_map(|(i, (_, input))| (0..input.len()).map(move |p| (i, p)))
        .collect();
    if pages.is_empty() {
        return Err("la entrada no tiene páginas".into());
    }
    let load = |n: usize| {
        let (i, p) = pages[n];
        let (path, input) = &inputs[i];
        input
            .page(p)
            .map_err(|e| format!("{path}, página {}: {e}", p + 1))
    };

    let encodes = args.output.is_some() || args.report.is_some();
    let mut analyses = Vec::with_capacity(pages.len());
    let mut sizes = Vec::with_capacity(pages.len());
    for n in 0..pages.len() {
        let page = load(n)?;
        let raster = to_raster(page.image);
        // JPEG no pasa de 65535 por lado: mejor decirlo antes de restaurar.
        if encodes && raster.width.max(raster.height) > 65_535 {
            return Err(format!(
                "página {}: {}×{} px no cabe en un JPEG (65535 por lado); usa --lado o --ppm",
                n + 1,
                raster.width,
                raster.height
            ));
        }
        sizes.push((raster.width, raster.height));
        analyses.push(analyze_page(&raster).map_err(|e| format!("página {}: {e}", n + 1))?);
    }
    let layouts = register(&analyses, &sizes);
    let measured = start.elapsed();

    // Se escribe en un temporal y se renombra al acabar: la salida puede ser
    // la propia entrada, que Teseo tiene mapeada en memoria, y un fallo a
    // medias no debe dejar un PDF truncado con el nombre pedido.
    let output = args.output.as_deref().map(Pending::create).transpose()?;
    let report_file = args.report.as_deref().map(Pending::create).transpose()?;
    let mut pdf = match &output {
        Some(pending) => Some(PdfWriter::new(pending.writer()?).map_err(|e| e.to_string())?),
        None => None,
    };
    let mut report = match &report_file {
        Some(pending) => Some(ReportWriter::new(pending.writer()?).map_err(|e| e.to_string())?),
        None => None,
    };
    let jpeg = JpegOptions {
        quality: args.quality,
        subsampling: Subsampling::Full444,
        threads: 0,
    };
    let mut review = Vec::new();
    for (n, analysis) in analyses.iter().enumerate() {
        let page = load(n)?;
        let (width_pt, height_pt) = (page.width_pt, page.height_pt);
        let before = if report.is_some() {
            Some(encode(&page.image, &jpeg).map_err(|e| e.to_string())?)
        } else {
            None
        };
        let original = to_raster(page.image);
        let restored = restore(
            &original,
            analysis,
            &args.options,
            &args.manual,
            layouts.get(n),
        )
        .map_err(|e| format!("página {}: {e}", n + 1))?;
        // El tamaño en puntos sigue a los píxeles: si la restauración recorta
        // o amplía el lienzo, la escala física del papel no cambia.
        let out_width_pt = width_pt * f64::from(restored.width) / f64::from(original.width);
        let out_height_pt = height_pt * f64::from(restored.height) / f64::from(original.height);
        // El escritor de PDF no admite más de 14400 pt por lado.
        let fit = (MAX_PT / out_width_pt.max(out_height_pt)).min(1.0);
        let (out_width_pt, out_height_pt) = (out_width_pt * fit, out_height_pt * fit);
        drop(original);
        let image = to_image(restored);
        if let Some(prefix) = &args.ppm {
            let path = format!("{prefix}-{:04}.ppm", n + 1);
            teseo::image::write_ppm(std::path::Path::new(&path), &image)
                .map_err(|e| format!("{path}: {e}"))?;
        }
        if pdf.is_some() || report.is_some() {
            let after = encode(&image, &jpeg).map_err(|e| e.to_string())?;
            if let Some(pdf) = &mut pdf {
                pdf.add_jpeg_page(&after, out_width_pt, out_height_pt)
                    .map_err(|e| e.to_string())?;
            }
            if let (Some(report), Some(before)) = (&mut report, &before) {
                let title = format!("Página {}", n + 1);
                report
                    .add(&title, before, &after)
                    .map_err(|e| e.to_string())?;
            }
        }
        if analysis.review {
            review.push(n + 1);
        }
    }
    if let Some(pdf) = pdf {
        let mut out = pdf.finish().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }
    if let Some(report) = report {
        let mut out = report.finish().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }
    if let Some(pending) = output {
        pending.commit()?;
    }
    if let Some(pending) = report_file {
        pending.commit()?;
    }
    eprintln!(
        "{} páginas: medir {:.0} ms, restaurar y escribir {:.0} ms",
        pages.len(),
        measured.as_secs_f64() * 1e3,
        (start.elapsed() - measured).as_secs_f64() * 1e3
    );
    if !review.is_empty() {
        let list: Vec<String> = review.iter().map(|n| n.to_string()).collect();
        eprintln!(
            "conviene revisar a mano (pocas pistas para medir): {}",
            list.join(", ")
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    match parse(std::env::args().skip(1)).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) if message.is_empty() => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("pliego: {message}");
            ExitCode::from(2)
        }
    }
}
