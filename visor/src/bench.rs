//! Modos sin ventana: medida de tiempos con eventos simulados y capturas del
//! búfer de píxeles. Usan el mismo `Viewer` que la ventana.

use crate::loader;
use crate::viewer::Viewer;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Options {
    pub size: (u32, u32),
    pub sf: f64,
    pub page: u32,
    /// Zoom como múltiplo del ajuste al ancho.
    pub zoom: f64,
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let value = |name: &str| {
            let at = args.iter().position(|a| a == name)?;
            args.get(at + 1)
        };
        let size = match value("--size") {
            Some(text) => parse_size(text)?,
            None => (1600, 1000),
        };
        let number = |name: &str, default: f64| match value(name) {
            Some(text) => text.parse::<f64>().map_err(|_| format!("{name} no válido")),
            None => Ok(default),
        };
        Ok(Self {
            size,
            sf: number("--sf", 2.0)?,
            page: number("--page", 1.0)? as u32,
            zoom: number("--zoom", 1.0)?,
        })
    }
}

fn parse_size(text: &str) -> Result<(u32, u32), String> {
    let (w, h) = text.split_once('x').ok_or("tamaño: ANCHOxALTO")?;
    let parse = |t: &str| t.parse::<u32>().map_err(|_| "tamaño no válido".to_string());
    Ok((parse(w)?, parse(h)?))
}

/// Visor con el documento abierto y la primera página dibujada.
struct Session {
    viewer: Viewer,
    pixels: Vec<u32>,
    open_ms: f64,
    first_ms: f64,
    sharp_ms: f64,
}

fn start(file: &Path, options: &Options) -> Result<Session, String> {
    let t0 = Instant::now();
    let warm = std::thread::spawn(|| teseo::warm_up(1000));
    let loaded = loader::open(file)?;
    let open_ms = t0.elapsed().as_secs_f64() * 1e3;
    warm.join().map_err(|_| "falló el calentamiento")?;
    let (w, h) = options.size;
    let mut viewer = Viewer::new(Arc::new(|| {}), (w, h), options.sf);
    viewer.open(loaded.doc, loaded.first_size, loaded.preview);
    let mut pixels = vec![0u32; (w * h) as usize];
    let first_ms = wait_first_content(&mut viewer, &mut pixels, t0)?;
    wait_complete(&mut viewer, &mut pixels)?;
    let sharp_ms = t0.elapsed().as_secs_f64() * 1e3;
    Ok(Session {
        viewer,
        pixels,
        open_ms,
        first_ms,
        sharp_ms,
    })
}

/// Compone hasta que se ve algo de la página; devuelve los milisegundos desde `t0`.
fn wait_first_content(viewer: &mut Viewer, pixels: &mut [u32], t0: Instant) -> Result<f64, String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    while viewer.compose(pixels).drawn == 0 {
        if Instant::now() > deadline {
            return Err("el dibujo tarda más de 120 s".into());
        }
        std::thread::sleep(Duration::from_micros(100));
    }
    Ok(t0.elapsed().as_secs_f64() * 1e3)
}

/// Compone hasta que todo lo visible está dibujado.
fn wait_complete(viewer: &mut Viewer, pixels: &mut [u32]) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    while viewer.compose(pixels).missing > 0 {
        if Instant::now() > deadline {
            return Err("el dibujo tarda más de 120 s".into());
        }
        std::thread::sleep(Duration::from_micros(200));
    }
    Ok(())
}

/// Mide `frames` fotogramas; `input` simula el evento anterior a cada uno.
fn measure(
    session: &mut Session,
    frames: usize,
    mut input: impl FnMut(&mut Viewer, usize),
) -> Vec<f64> {
    let mut times = Vec::with_capacity(frames);
    for i in 0..frames {
        let t = Instant::now();
        input(&mut session.viewer, i);
        session.viewer.compose(&mut session.pixels);
        times.push(t.elapsed().as_secs_f64() * 1e3);
        // Un fotograma real llega cada 16 ms: los hilos de dibujo trabajan entre medias.
        std::thread::sleep(Duration::from_millis(8));
    }
    times
}

fn report(name: &str, mut times: Vec<f64>) {
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize];
    println!(
        "  {name}: {} fotogramas, mínimo {:.2} ms, mediana {:.2} ms, p99 {:.2} ms, máximo {:.2} ms",
        times.len(),
        times[0],
        at(0.5),
        at(0.99),
        times[times.len() - 1]
    );
}

pub fn run_bench(file: &Path, options: &Options) -> Result<(), String> {
    let mut session = start(file, options)?;
    println!("{}", file.display());
    println!(
        "  abrir (documento y árbol): {:.1} ms; primera página visible: {:.1} ms; nítida: {:.1} ms (sin ventana)",
        session.open_ms, session.first_ms, session.sharp_ms
    );
    let sf = options.sf;
    let t = Instant::now();
    let doc = session.viewer.document().ok_or("sin documento")?;
    if let Some(layout) = loader::exact_layout(&doc, (1.0, 1.0)) {
        session.viewer.set_layout(layout);
        println!(
            "  tamaños de todas las páginas (segundo plano en la ventana): {:.1} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
    }
    let step = 30.0 * sf;
    report(
        "desplazamiento",
        measure(&mut session, 240, |v, _| v.scroll(0.0, -step)),
    );
    let pages = session.viewer.page_count();
    if pages > 1000 {
        session.viewer.goto_page(pages / 2);
        report(
            "desplazamiento a mitad del documento",
            measure(&mut session, 240, |v, _| v.scroll(0.0, -step)),
        );
    }
    session.viewer.goto_page(1);
    let (cx, cy) = (options.size.0 as f64 / 2.0, options.size.1 as f64 / 2.0);
    session.viewer.set_cursor(cx, cy);
    report(
        "zoom",
        measure(&mut session, 180, |v, i| {
            v.zoom_by(if i < 120 { 1.03 } else { 1.0 / 1.03 });
        }),
    );
    println!("  caché: {} MiB", session.viewer.cache_bytes() >> 20);
    Ok(())
}

pub fn run_shot(file: &Path, options: &Options, output: &Path) -> Result<(), String> {
    let mut session = start(file, options)?;
    let (w, h) = options.size;
    session.viewer.set_cursor(w as f64 / 2.0, h as f64 / 2.0);
    session.viewer.goto_page(options.page);
    if options.zoom != 1.0 {
        session
            .viewer
            .zoom_by(options.zoom / session.viewer.zoom_multiple());
    }
    wait_complete(&mut session.viewer, &mut session.pixels)?;
    let rgb = session
        .pixels
        .iter()
        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
        .collect();
    let image = teseo::Image::new(w, h, rgb).map_err(|e| e.to_string())?;
    teseo::image::write_ppm(output, &image).map_err(|e| e.to_string())?;
    println!("captura: {}", output.display());
    Ok(())
}
