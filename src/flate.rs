//! Descompresión Flate (formato zlib).
//!
//! Solo firmas. La implementación llegará en otra tarea. El flate con
//! predictor v1 no se admite.

use crate::error::Error;
use std::io::Read;

/// Descomprime un flujo zlib completo. `size_hint` reserva capacidad inicial.
pub fn inflate(_input: &[u8], _size_hint: Option<usize>) -> Result<Vec<u8>, Error> {
    Err(Error::Unsupported("flate sin implementar".into()))
}

/// Descompresor por trozos para flujos grandes.
pub struct Decoder<'a> {
    _input: &'a [u8],
}

impl<'a> Decoder<'a> {
    /// Prepara la descompresión de un flujo zlib.
    pub fn new(_input: &'a [u8]) -> Result<Self, Error> {
        Err(Error::Unsupported("flate sin implementar".into()))
    }
}

impl Read for Decoder<'_> {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "flate sin implementar",
        ))
    }
}
