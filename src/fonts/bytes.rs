//! Lecturas comprobadas sobre los programas de fuente, que son datos hostiles.

use crate::error::Error;

/// Puntos máximos de un contorno de glifo.
pub const MAX_GLYPH_POINTS: usize = 65_536;

pub fn invalid(what: &str) -> Error {
    Error::Invalid(what.into())
}

pub fn u8_at(data: &[u8], pos: usize) -> Result<u8, Error> {
    data.get(pos)
        .copied()
        .ok_or_else(|| invalid("fuente truncada"))
}

pub fn slice(data: &[u8], pos: usize, len: usize) -> Result<&[u8], Error> {
    pos.checked_add(len)
        .and_then(|end| data.get(pos..end))
        .ok_or_else(|| invalid("fuente truncada"))
}

/// Entero sin signo en orden de red, de 1 a 4 bytes.
pub fn be(data: &[u8], pos: usize, len: usize) -> Result<usize, Error> {
    Ok(slice(data, pos, len)?
        .iter()
        .fold(0, |acc, &b| acc << 8 | usize::from(b)))
}

pub fn u16_at(data: &[u8], pos: usize) -> Result<u16, Error> {
    Ok(be(data, pos, 2)? as u16)
}

pub fn i16_at(data: &[u8], pos: usize) -> Result<i16, Error> {
    Ok(u16_at(data, pos)? as i16)
}

pub fn u32_at(data: &[u8], pos: usize) -> Result<usize, Error> {
    be(data, pos, 4)
}
