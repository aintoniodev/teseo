//! Lectura de los campos de tamaño fijo de los segmentos.

use super::bad;
use crate::error::Error;

pub(super) struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    pub(super) fn position(&self) -> usize {
        self.at
    }

    pub(super) fn bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.at.checked_add(n);
        let bytes = end
            .and_then(|end| self.data.get(self.at..end))
            .ok_or_else(|| bad("segmento cortado"))?;
        self.at += n;
        Ok(bytes)
    }

    pub(super) fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.bytes(1)?[0])
    }

    pub(super) fn u16(&mut self) -> Result<u16, Error> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub(super) fn u32(&mut self) -> Result<u32, Error> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Un píxel adaptativo: dos desplazamientos con signo.
    pub(super) fn point(&mut self) -> Result<(i16, i16), Error> {
        let b = self.bytes(2)?;
        Ok((i16::from(b[0] as i8), i16::from(b[1] as i8)))
    }

    pub(super) fn rest(&self) -> &'a [u8] {
        &self.data[self.at.min(self.data.len())..]
    }
}
