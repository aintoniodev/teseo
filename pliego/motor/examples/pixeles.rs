//! Escribe en un directorio las etapas de píxeles de cada PPM (limpieza, tono,
//! restauración de fotografías) con el mismo nombre que `oraculo/medir.mjs
//! --pixeles`, para compararlas con `oraculo/comparar_pixeles.mjs`.
//!
//! Uso: `pixeles DIR a.ppm b.ppm ...`

use pliego_motor::{Adjustments, Override, Raster, analyze_page, register, restore, stages};
use std::path::Path;

mod ayuda;

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("directorio de salida");
    let files: Vec<String> = args.collect();
    std::fs::create_dir_all(&dir).expect("crear directorio");
    let pages: Vec<Raster> = files.iter().map(|f| ayuda::read_ppm(f)).collect();
    let analyses: Vec<_> = pages
        .iter()
        .map(|p| analyze_page(p).expect("analizar"))
        .collect();
    let sizes: Vec<(u32, u32)> = pages.iter().map(|p| (p.width, p.height)).collect();
    let layouts = register(&analyses, &sizes);
    let tone = Adjustments {
        contrast: 30.0,
        deyellow: 45.0,
        ..Adjustments::default()
    };
    for (i, file) in files.iter().enumerate() {
        let name = Path::new(file)
            .file_stem()
            .map_or(String::new(), |s| s.to_string_lossy().into_owned());
        let (page, analysis) = (&pages[i], &analyses[i]);
        if analysis.stock.is_some() && analysis.capture.is_none() {
            let cleaned = stages::clean_page(page, analysis, 1.0).expect("limpiar");
            ayuda::write_ppm(&format!("{dir}/{name}.limpio.ppm"), &cleaned);
            let toned = stages::tone_page(&cleaned, analysis, &tone).expect("tono");
            ayuda::write_ppm(&format!("{dir}/{name}.tono.ppm"), &toned);
            let by_default =
                stages::tone_page(&cleaned, analysis, &Adjustments::default()).expect("tono");
            ayuda::write_ppm(&format!("{dir}/{name}.tonoPorDefecto.ppm"), &by_default);
        }
        if analysis.capture.is_some() && analysis.corners.is_some() {
            let full = restore(
                page,
                analysis,
                &Adjustments::default(),
                &Override::default(),
                layouts.get(i),
            )
            .expect("restaurar");
            ayuda::write_ppm(&format!("{dir}/{name}.fotografia.ppm"), &full);
            let flat = Adjustments {
                sharpen: 0.0,
                show_through: false,
                clean: false,
                ..Adjustments::default()
            };
            let projected = restore(page, analysis, &flat, &Override::default(), layouts.get(i))
                .expect("restaurar");
            ayuda::write_ppm(&format!("{dir}/{name}.proyectado.ppm"), &projected);
        }
    }
}
