//! Motor de restauración de escaneos de páginas.
//!
//! Es un port a Rust de papero-engine (© 2026 Josh Puckett, licencia MIT),
//! commit 1092297, con las mismas heurísticas de medida y de limpieza, y con
//! mejoras opcionales que se activan por separado en [`Settings`]. La versión
//! fiel (`Settings::faithful()`) reproduce las cifras del original; las
//! diferencias medidas están en `NOTAS.md`.
//!
//! Sin dependencias externas. Los resultados no dependen del número de hilos.

mod alignment;
mod clean;
mod distant;
mod js;
mod paper;
mod par;
mod plate;
mod projection;
mod reduce;
mod registration;
mod resample;
mod restoration;
mod rules;
mod sheet;
mod surround;
mod tone;
mod types;

use std::fmt;

pub mod synthetic;

pub use alignment::{Analysis, MeasureOptions, measure};
pub use paper::Paper;
pub use registration::{Registration, register};
pub use resample::Resample;
pub use restoration::{Adjustments, Override, Position, active_layout, position};
pub use sheet::Capture;
pub use tone::Ink;
pub use types::{Bounds, Img, Point};

/// Lado largo, en píxeles, de la copia sobre la que se mide.
pub use reduce::MEASURE_EDGE;

/// Imagen RGB de 8 bits por canal, de arriba abajo, sin alfa.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// Errores de entrada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Ancho o alto cero.
    EmptyImage,
    /// Los píxeles no corresponden a las dimensiones.
    BadLength { expected: usize, found: usize },
    /// Las dimensiones no caben en memoria.
    TooLarge,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::EmptyImage => write!(f, "la página debe tener ancho y alto distintos de cero"),
            Error::BadLength { expected, found } => {
                write!(f, "se esperaban {expected} bytes RGB y hay {found}")
            }
            Error::TooLarge => write!(f, "las dimensiones de la página son demasiado grandes"),
        }
    }
}

impl std::error::Error for Error {}

impl Raster {
    /// Comprueba que las dimensiones y los píxeles son coherentes.
    pub fn check(&self) -> Result<(), Error> {
        if self.width == 0 || self.height == 0 {
            return Err(Error::EmptyImage);
        }
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(3))
            .ok_or(Error::TooLarge)?;
        if expected != self.rgb.len() {
            return Err(Error::BadLength {
                expected,
                found: self.rgb.len(),
            });
        }
        Ok(())
    }
}

/// Ajustes de la implementación que no están en el original.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Núcleo con el que se gira y se escala la página.
    pub resample: Resample,
    /// Afina el ángulo con un ajuste parabólico (sub-paso).
    pub parabolic: bool,
    /// Lado largo de la copia de medida.
    pub measure_edge: u32,
    /// Hilos de trabajo; 0 usa `PLIEGO_THREADS` o el paralelismo disponible.
    pub threads: usize,
}

impl Settings {
    /// Lo más parecido al original. El remuestreo del lienzo de un navegador
    /// no se puede reproducir bit a bit; se usa el bilineal como suelo.
    pub fn faithful() -> Settings {
        Settings {
            resample: Resample::Bilinear,
            parabolic: false,
            measure_edge: MEASURE_EDGE,
            threads: 0,
        }
    }

    fn threads(&self) -> usize {
        if self.threads == 0 {
            par::default_threads()
        } else {
            self.threads
        }
    }
}

impl Default for Settings {
    /// El original con las mejoras que ganan en `examples/banco.rs`: núcleo de
    /// Mitchell en lugar del bilineal. El ángulo parabólico no mejora.
    fn default() -> Self {
        Settings {
            resample: Resample::Mitchell,
            ..Settings::faithful()
        }
    }
}

/// Mide una página con la copia reducida a `MEASURE_EDGE`.
pub fn analyze_page(page: &Raster) -> Result<Analysis, Error> {
    analyze_page_with(page, &Settings::default())
}

pub fn analyze_page_with(page: &Raster, settings: &Settings) -> Result<Analysis, Error> {
    page.check()?;
    let reduced = reduce::reduce(
        &page.rgb,
        page.width as usize,
        page.height as usize,
        settings.measure_edge.max(1),
        settings.threads(),
    );
    Ok(measure_with(&reduced, settings))
}

/// Mide una imagen que ya está reducida (como `measure` del original).
pub fn measure_raster(page: &Raster) -> Result<Analysis, Error> {
    page.check()?;
    let img = Img::from_rgb(page.width as usize, page.height as usize, &page.rgb);
    Ok(measure_with(&img, &Settings::default()))
}

/// Como [`measure_raster`] con opciones de medida explícitas.
pub fn measure_raster_with(page: &Raster, options: &MeasureOptions) -> Result<Analysis, Error> {
    page.check()?;
    let img = Img::from_rgb(page.width as usize, page.height as usize, &page.rgb);
    Ok(measure(&img, options))
}

fn measure_with(img: &Img, settings: &Settings) -> Analysis {
    measure(
        img,
        &MeasureOptions {
            parabolic: settings.parabolic,
        },
    )
}

/// Restaura una página con el análisis y el diseño ya calculados.
pub fn restore(
    page: &Raster,
    analysis: &Analysis,
    options: &Adjustments,
    manual: &Override,
    layout: Option<&Registration>,
) -> Result<Raster, Error> {
    restore_with(
        page,
        analysis,
        options,
        manual,
        layout,
        &Settings::default(),
    )
}

pub fn restore_with(
    page: &Raster,
    analysis: &Analysis,
    options: &Adjustments,
    manual: &Override,
    layout: Option<&Registration>,
    settings: &Settings,
) -> Result<Raster, Error> {
    page.check()?;
    let src = Img::from_rgb(page.width as usize, page.height as usize, &page.rgb);
    let render = restoration::RenderOptions {
        resample: settings.resample,
        threads: settings.threads(),
    };
    let out = restoration::compose(&src, analysis, options, manual, layout, &render);
    Ok(Raster {
        width: out.w as u32,
        height: out.h as u32,
        rgb: out.to_rgb(),
    })
}

/// Mide y restaura una página suelta.
pub fn restore_page(
    page: &Raster,
    options: &Adjustments,
    manual: &Override,
) -> Result<Raster, Error> {
    restore_page_with(page, options, manual, &Settings::default())
}

pub fn restore_page_with(
    page: &Raster,
    options: &Adjustments,
    manual: &Override,
    settings: &Settings,
) -> Result<Raster, Error> {
    let analysis = analyze_page_with(page, settings)?;
    let layout = register(std::slice::from_ref(&analysis), &[]);
    restore_with(page, &analysis, options, manual, layout.first(), settings)
}

/// Etapas sueltas del procesado, para compararlas una a una con el original.
#[doc(hidden)]
pub mod stages {
    use super::{Adjustments, Analysis, Error, Img, Raster, clean, par, restoration, tone};

    fn to_img(page: &Raster) -> Result<Img, Error> {
        page.check()?;
        Ok(Img::from_rgb(
            page.width as usize,
            page.height as usize,
            &page.rgb,
        ))
    }

    fn to_raster(img: &Img) -> Raster {
        Raster {
            width: img.w as u32,
            height: img.h as u32,
            rgb: img.to_rgb(),
        }
    }

    /// `cleanScan` sobre toda la página, con la intensidad dada (0 a 1).
    pub fn clean_page(page: &Raster, analysis: &Analysis, strength: f64) -> Result<Raster, Error> {
        let mut img = to_img(page)?;
        clean::clean_scan(&mut img, analysis, None, strength);
        Ok(to_raster(&img))
    }

    /// `finishScan` con el contraste, el amarilleo, la nitidez y la
    /// transparencia de `options`.
    pub fn tone_page(
        page: &Raster,
        analysis: &Analysis,
        options: &Adjustments,
    ) -> Result<Raster, Error> {
        let mut img = to_img(page)?;
        restoration::finish_tone(&mut img, analysis, options, par::default_threads());
        Ok(to_raster(&img))
    }

    /// Número de hilos que se usaría por defecto.
    pub fn threads() -> usize {
        par::default_threads()
    }

    /// Reduce una página al lado largo `edge` por promedio de área.
    pub fn reduce_page(page: &Raster, edge: u32) -> Result<Raster, Error> {
        page.check()?;
        let img = super::reduce::reduce(
            &page.rgb,
            page.width as usize,
            page.height as usize,
            edge.max(1),
            par::default_threads(),
        );
        Ok(to_raster(&img))
    }

    /// Rasteriza sin `Cleaner` de tono, para depurar.
    pub fn finish_scan_whole(
        page: &Raster,
        analysis: &Analysis,
        options: &Adjustments,
    ) -> Result<Raster, Error> {
        let mut img = to_img(page)?;
        tone::finish_scan(
            &mut img,
            analysis.paper,
            analysis.ink.as_ref(),
            &restoration::tone_of(options),
        );
        Ok(to_raster(&img))
    }
}
