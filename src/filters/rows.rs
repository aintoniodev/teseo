//! Las filas de un flujo Flate, con o sin predictor, sin guardarlo entero.

use std::io::Read;

use super::{Filter, predictor::Predictor};
use crate::error::Error;

/// Entrega a `row` las `height` filas de `row_bytes` bytes de `raw`. Devuelve
/// `false`, sin entregar ninguna, si la cadena no es un Flate solo o las filas
/// del predictor no miden lo mismo: entonces hay que decodificar entero.
pub(crate) fn for_each_row(
    filters: &[Filter],
    raw: &[u8],
    (row_bytes, height): (usize, usize),
    row: &mut dyn FnMut(&[u8]) -> Result<(), Error>,
) -> Result<bool, Error> {
    let [filter] = filters else {
        return Ok(false);
    };
    if filter.name != b"FlateDecode" {
        return Ok(false);
    }
    let predictor = Predictor::parse(&filter.parms)?;
    if row_bytes == 0 || predictor.is_some_and(|p| p.row_bytes() != row_bytes) {
        return Ok(false);
    }
    let tagged = predictor.is_some_and(|p| p.is_png());
    let mut decoder = crate::flate::Decoder::new(raw)?;
    let mut current = vec![0u8; row_bytes];
    let mut above = vec![0u8; row_bytes];
    for y in 0..height {
        let mut tag = [0u8];
        if tagged {
            fill(&mut decoder, &mut tag)?;
        }
        fill(&mut decoder, &mut current)?;
        if let Some(predictor) = predictor {
            predictor.undo_row(tag[0], &mut current, (y > 0).then_some(&above))?;
        }
        row(&current)?;
        std::mem::swap(&mut current, &mut above);
    }
    Ok(true)
}

fn fill(source: &mut impl Read, out: &mut [u8]) -> Result<(), Error> {
    source
        .read_exact(out)
        .map_err(|error| Error::Invalid(format!("imagen truncada: {error}")))
}
