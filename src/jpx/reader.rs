//! Lectura de enteros de cabecera, sin salirse nunca.

use super::bad;
use crate::error::Error;

/// Cursor sobre el cuerpo de una caja o de un marcador.
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub(crate) fn rest(&mut self) -> &'a [u8] {
        let out = &self.data[self.pos..];
        self.pos = self.data.len();
        out
    }

    pub(crate) fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        if count > self.remaining() {
            return Err(bad("cabecera cortada"));
        }
        let out = &self.data[self.pos..self.pos + count];
        self.pos += count;
        Ok(out)
    }

    /// Entero sin signo de `count` bytes, como mucho ocho.
    pub(crate) fn uint(&mut self, count: usize) -> Result<u64, Error> {
        let bytes = self.take(count.min(8))?;
        Ok(bytes.iter().fold(0, |acc, &b| (acc << 8) | u64::from(b)))
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, Error> {
        Ok(self.uint(2)? as u16)
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Error> {
        Ok(self.uint(4)? as u32)
    }

    /// Un índice de componente: un byte hasta 256 componentes, dos después.
    pub(crate) fn component(&mut self, count: usize) -> Result<usize, Error> {
        Ok(self.uint(if count < 257 { 1 } else { 2 })? as usize)
    }
}
