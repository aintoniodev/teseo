//! Entrada y salida de Pliego: lee PDF, JPEG y PPM, escribe JPEG y PDF.
//!
//! Solo depende de Teseo (lector de PDF y decodificador JPEG) y de `std`. El
//! mapa de bits de una página es siempre `teseo::image::Image` (RGB de 8 bits).
//!
//! - [`input`]: [`Input::open`] / [`Input::from_bytes`] detectan el formato por
//!   el contenido; [`Input::page`] decodifica la página `i` (desde 0) al
//!   pedirla y devuelve un [`Page`] con el mapa de bits y su tamaño en puntos.
//! - [`jpeg_out`]: [`encode`] pasa un `Image` a JPEG base según [`JpegOptions`]
//!   (calidad 1 a 100, 4:2:0 o 4:4:4).
//! - [`pdf_out`]: [`PdfWriter`] añade una página por llamada a cualquier
//!   `Write`; cada página es una imagen JPEG a pantalla completa.
//! - [`report`]: [`write_report`] genera un HTML autocontenido con un
//!   deslizador de antes y después por página.
//!
//! Todas las operaciones sobre datos de fuera devuelven [`Result`] con un
//! mensaje en español y no entran en pánico con entradas corruptas.

pub mod input;
pub mod jpeg_out;
pub mod pdf_out;
pub mod report;

use std::fmt;

pub use input::{Format, Input, MAX_PIXELS, Page};
pub use jpeg_out::{JpegOptions, Subsampling, encode};
pub use pdf_out::PdfWriter;
pub use report::{ReportWriter, write_report};

/// Error de lectura, codificación o escritura, con el mensaje en español.
#[derive(Debug)]
pub struct Error(String);

impl Error {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// Mensaje del error.
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<teseo::Error> for Error {
    fn from(e: teseo::Error) -> Self {
        Self(e.to_string())
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self(format!("error de entrada/salida: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, Error>;
