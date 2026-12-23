//! Brotli (RFC 7932), para `BrotliDecode`.
//!
//! La ventana es la propia salida, que se guarda entera. Un flujo cortado o
//! dañado entrega lo que se haya decodificado; solo si no sale nada es error.

mod block;
mod prefix;
mod transforms;

#[cfg(test)]
mod tests;

use crate::error::Error;

/// El diccionario estático del apéndice A (CRC-32 `0x5136cb04`), tomado de
/// `libbrotlicommon` 1.2.1 (licencia MIT, The Brotli Authors).
static DICTIONARY: &[u8; 122_784] = include_bytes!("dictionary.bin");

/// Por qué se deja de decodificar antes del final.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Truncated,
    Corrupt,
    /// La salida ya llegó al tope.
    Full,
}

/// Descomprime sin pasar de `limit + 1` bytes.
pub fn decode(input: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let mut decoder = block::Decoder::new(input, limit);
    let result = decoder.run();
    let out = decoder.into_output();
    match result {
        Ok(()) | Err(Stop::Full) => Ok(out),
        Err(_) if !out.is_empty() => Ok(out),
        Err(Stop::Truncated) => Err(Error::Invalid("BrotliDecode: datos cortados".into())),
        Err(Stop::Corrupt) => Err(Error::Invalid("BrotliDecode: datos no válidos".into())),
    }
}
