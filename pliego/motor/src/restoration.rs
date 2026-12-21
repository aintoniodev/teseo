//! Restauración: colocación de la página en el lienzo, limpieza y retoque.

use crate::alignment::{Analysis, RADIANS};
use crate::clean::{Cleaner, clean_photo_params};
use crate::js::{clamp, round, truthy};
use crate::par;
use crate::projection::{Geometry, Projector, Scene};
use crate::registration::Registration;
use crate::resample::{Backdrop, Resample, Sampler, Warp};
use crate::tone::{Finish, Tone};
use crate::types::Img;

/// Ajustes de la restauración. Los valores por defecto son los del original.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Adjustments {
    /// Corrige la inclinación medida.
    pub straighten: bool,
    /// Centra el bloque impreso.
    pub center: bool,
    /// Iguala los márgenes con el diseño común del libro.
    pub match_margins: bool,
    /// Limpia sombras, lomo y suciedad del papel.
    pub clean: bool,
    /// Intensidad de la limpieza, de 0 a 100.
    pub strength: f32,
    /// Atenúa la tinta que se transparenta del reverso.
    pub show_through: bool,
    /// Nitidez de la tinta, de 0 a 100.
    pub sharpen: f32,
    /// Contraste, de 0 a 100.
    pub contrast: f32,
    /// Corrección del amarilleo, de 0 a 100.
    pub deyellow: f32,
}

impl Default for Adjustments {
    fn default() -> Self {
        Adjustments {
            straighten: true,
            center: true,
            match_margins: true,
            clean: true,
            strength: 100.0,
            show_through: true,
            sharpen: 20.0,
            contrast: 0.0,
            deyellow: 0.0,
        }
    }
}

/// Valores manuales que sustituyen a la medida.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Override {
    /// Ángulo en grados, positivo en sentido horario.
    pub angle: Option<f32>,
    /// Desplazamiento horizontal en porcentaje del ancho.
    pub shift: Option<f32>,
}

/// Colocación resuelta de la página.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    pub angle: f64,
    pub shift: f64,
    pub fit: f64,
}

fn finite(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

pub fn position(analysis: &Analysis, options: &Adjustments, manual: &Override) -> Position {
    let measured = finite(f64::from(analysis.angle));
    let angle = match manual.angle {
        Some(a) if a.is_finite() => f64::from(a),
        _ => {
            if options.straighten {
                measured
            } else {
                0.0
            }
        }
    };
    let frame = analysis.stock.as_ref().map(|s| s.frame);
    // El borde de la hoja se iguala con independencia del centrado de la tinta.
    let paper_center = match frame {
        Some(f) if options.match_margins && analysis.bbox.is_some() => {
            (1.0 - f.left - f.right) * 50.0
        }
        _ => 0.0,
    };
    let shift = match manual.shift {
        Some(s) if s.is_finite() => f64::from(s),
        _ => {
            if options.center {
                finite(f64::from(if truthy(angle) {
                    analysis.shift
                } else {
                    analysis.unrotated_shift
                }))
            } else {
                paper_center
            }
        }
    };
    // Si solo se recupera el giro, el contenido puede llegar al borde: las
    // cuatro esquinas deben caber en la salida.
    let turn = angle.abs() * RADIANS;
    let aspect = finite(analysis.aspect).max(1e-6);
    let fit = if analysis.bbox.is_none() && truthy(angle) {
        let f = 1.0 / (turn.cos() + turn.sin() * aspect.max(1.0 / aspect));
        if f.is_finite() && f > 0.0 { f } else { 1.0 }
    } else {
        1.0
    };
    Position { angle, shift, fit }
}

/// El diseño solo se usa si se pide igualar márgenes y, en fotografías, si
/// también se endereza.
pub fn active_layout<'a>(
    options: &Adjustments,
    layout: Option<&'a Registration>,
) -> Option<&'a Registration> {
    let layout = layout.filter(|l| l.valid)?;
    if options.match_margins && (!layout.photo || options.straighten) {
        Some(layout)
    } else {
        None
    }
}

pub fn tone_of(options: &Adjustments) -> Tone {
    Tone {
        contrast: f64::from(options.contrast),
        deyellow: f64::from(options.deyellow),
        sharpen: f64::from(options.sharpen),
        show_through: options.show_through,
    }
}

fn clean_rows(img: &mut Img, cleaner: &Cleaner<'_>, threads: usize) {
    let w = img.w;
    par::rows(&mut img.data, w * 4, 8, threads, |y0, chunk| {
        let mut buffer = cleaner.buffer();
        for (i, line) in chunk.chunks_exact_mut(w * 4).enumerate() {
            cleaner.row(y0 + i, line, &mut buffer);
        }
    });
}

pub fn finish_tone(img: &mut Img, analysis: &Analysis, options: &Adjustments, threads: usize) {
    let finish = Finish::new(
        analysis.paper,
        analysis.ink.as_ref(),
        &tone_of(options),
        img.w.max(img.h),
    );
    if !finish.active {
        return;
    }
    let luma = finish.luma_plane(img);
    let (w, h) = (img.w, img.h);
    par::rows(&mut img.data, w * 4, 8, threads, |y0, chunk| {
        finish.rows(chunk, y0, w, h, luma.as_deref());
    });
}

/// Ajustes de la implementación que no existen en el original.
#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    pub resample: Resample,
    pub threads: usize,
}

/// Compone la página restaurada sobre `src` (RGBA, tamaño original).
pub fn compose(
    src: &Img,
    analysis: &Analysis,
    options: &Adjustments,
    manual: &Override,
    layout: Option<&Registration>,
    render: &RenderOptions,
) -> Img {
    let (w, h) = (src.w, src.h);
    let threads = render.threads.max(1);
    let Position { angle, shift, fit } = position(analysis, options, manual);
    let layout = active_layout(options, layout);
    let factor = layout
        .and_then(|l| l.size)
        .map(|(a, b)| a / b)
        .filter(|f| f.is_finite() && *f > 0.0)
        .unwrap_or(w as f64 / h as f64);
    let edge = w.max(h) as f64;
    let width = round(edge * factor.min(1.0)).max(1.0) as usize;
    let height = round(edge * (1.0 / factor).min(1.0)).max(1.0) as usize;
    let rectify = analysis.bbox.is_some() && analysis.corners.is_some() && options.straighten;
    let strength = if options.clean && analysis.stock.is_some() {
        clamp(f64::from(options.strength) / 100.0)
    } else {
        0.0
    };
    let strength = if strength.is_finite() { strength } else { 0.0 };
    let capture = analysis.capture.is_some();
    let amount = if capture { 0.0 } else { strength };
    let cleanup = if capture && rectify { strength } else { 0.0 };

    // Mezclar la copia limpia con el original con opacidad `amount` equivale
    // a limpiar con esa intensidad.
    let cleaned;
    let base: &Img = if amount > 0.0 {
        let mut copy = src.clone();
        if let Some(cleaner) = Cleaner::new(analysis, w, h, None, amount) {
            clean_rows(&mut copy, &cleaner, threads);
        }
        cleaned = copy;
        &cleaned
    } else {
        src
    };

    let (sx, sy) = layout.map_or((fit, fit), |l| (l.width, l.height));
    let dx = (shift / 100.0) * width as f64 * if capture { 1.0 } else { sx };
    let dy = layout.map_or(0.0, |l| l.offset) * height as f64 * sy;

    let mut out = if let (true, Some(bounds), Some(corners)) =
        (rectify, analysis.bbox.as_ref(), analysis.corners.as_ref())
    {
        let geometry = Geometry {
            width,
            height,
            sx,
            sy,
            dx,
            dy,
            angle: angle * RADIANS,
        };
        let scene = Scene {
            bounds,
            angle_deg: f64::from(analysis.angle),
            corners,
            paper: analysis.paper,
            grain: analysis.stock.as_ref().map(|s| s.grain),
            capture,
        };
        let projector = Projector::new(base, scene, geometry, None);
        let mut image = Img::new(width, height);
        par::rows(&mut image.data, width * 4, 8, threads, |y0, chunk| {
            for (i, line) in chunk.chunks_exact_mut(width * 4).enumerate() {
                projector.row(y0 + i, line);
            }
        });
        if truthy(cleanup) {
            let region = clean_photo_params(&geometry);
            if let Some(cleaner) = Cleaner::new(analysis, width, height, Some(region), cleanup) {
                clean_rows(&mut image, &cleaner, threads);
            }
        }
        image
    } else {
        let extend = truthy(angle) || truthy(dx) || truthy(dy) || sx < 1.0 || sy < 1.0;
        let grain = if extend {
            analysis.stock.as_ref().map(|s| s.grain)
        } else {
            None
        };
        let backdrop = Backdrop::new(analysis.paper, grain);
        let warp = Warp {
            width,
            height,
            dx,
            dy,
            sx,
            sy,
            angle: angle * RADIANS,
        };
        let sampler = Sampler::new(base, warp, render.resample, &backdrop);
        let mut image = Img::new(width, height);
        par::rows(&mut image.data, width * 4, 8, threads, |y0, chunk| {
            for (i, line) in chunk.chunks_exact_mut(width * 4).enumerate() {
                sampler.row(y0 + i, line);
            }
        });
        image
    };
    finish_tone(&mut out, analysis, options, threads);
    out
}
