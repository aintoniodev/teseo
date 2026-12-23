//! `JBIG2Decode` (ITU-T T.88; ISO 32000-1, 7.4.7).
//!
//! El flujo de un PDF es una sola página: los segmentos globales seguidos de
//! los suyos. La salida va empaquetada con el blanco a 1, al revés que en
//! JBIG2. Un flujo dañado entrega lo que se haya podido componer.

mod bitmap;
mod generic;
mod halftone;
mod huffman;
mod mq;
mod page;
mod reader;
mod refine;
mod segments;
mod symbols;
mod text;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod vector_tests;

use crate::error::Error;

fn bad(what: &str) -> Error {
    Error::Invalid(format!("JBIG2Decode: {what}"))
}

/// Decodifica la página de `data` con los segmentos de `globals`, sin pasar de
/// una fila más allá de `limit` bytes.
pub fn decode(data: &[u8], globals: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let mut page = page::Page::new(limit);
    let mut failure = None;
    for segment in segments::parse(globals)
        .iter()
        .chain(&segments::parse(data))
    {
        if page.full() {
            break;
        }
        match page.apply(segment) {
            Ok(true) => break,
            Ok(false) => {}
            // Un segmento que no se entiende se salta; los que dependan de él
            // fallarán a su vez.
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }
    page.finish(failure)
}
