//! Entrada comprimida por ventanas.
//!
//! Recorrer un flujo enorme a través del mapeo deja sus páginas residentes.
//! Si el flujo sale de un archivo abierto, cada hilo lee con `pread` solo el
//! tramo que va a decodificar, en un búfer propio que reutiliza.

use crate::source::Source;

/// Flujos menores que esto se leen del mapeo: no pesan en la memoria.
const WINDOWED_MIN: usize = 32 << 20;
/// Entrada que se lee por detrás del límite de un plan, para el bloque que lo
/// cruza.
const MARGIN: usize = 256 << 10;
/// Tope de una ventana. Los límites muy lejanos solo salen al recuperar en
/// serie, y allí el trozo para antes por el tope de salida.
const MAX_WINDOW: usize = 4 << 20;

/// El flujo comprimido y, si es grande y viene de disco, su archivo.
pub(super) struct Feed<'a> {
    pub(super) payload: &'a [u8],
    file: Option<(Source, usize)>,
}

impl<'a> Feed<'a> {
    pub(super) fn new(payload: &'a [u8]) -> Self {
        Self {
            payload,
            file: Self::file_of(payload),
        }
    }

    /// Archivo y posición de `bytes`, si merece la pena leerlo por ventanas.
    pub(super) fn file_of(bytes: &[u8]) -> Option<(Source, usize)> {
        if bytes.len() < WINDOWED_MIN {
            return None;
        }
        Source::backing_of(bytes)
    }
}

/// Búfer de un hilo con el último tramo leído.
#[derive(Default)]
pub(super) struct Window {
    buf: Vec<u8>,
    /// Posición en el flujo del primer byte de `buf`.
    base: usize,
}

impl Window {
    /// Bytes que cubren de `start_bit` a `limit` y la posición de bit de su
    /// principio. `None` si el flujo no se lee del archivo o la lectura falla:
    /// entonces se usa el mapeo.
    pub(super) fn load(
        &mut self,
        feed: &Feed<'_>,
        start_bit: u64,
        limit: Option<u64>,
    ) -> Option<(&[u8], u64)> {
        let (source, offset) = feed.file.as_ref()?;
        let len = feed.payload.len();
        let start = usize::try_from(start_bit >> 3).ok()?.min(len);
        let end = limit
            .and_then(|bit| usize::try_from(bit >> 3).ok())
            .map_or(len, |byte| byte.saturating_add(MARGIN))
            .min(start.saturating_add(MAX_WINDOW))
            .min(len);
        if start < self.base || end > self.base + self.buf.len() {
            self.fill(source, offset + start, end - start)?;
            self.base = start;
        }
        Some((&self.buf, self.base as u64 * 8))
    }

    fn fill(&mut self, source: &Source, offset: usize, len: usize) -> Option<()> {
        self.buf.resize(len, 0);
        let mut filled = 0;
        while filled < len {
            match source.read_at(offset + filled, &mut self.buf[filled..]) {
                Ok(n) if n > 0 => filled += n,
                _ => {
                    self.buf.clear();
                    return None;
                }
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Feed, WINDOWED_MIN, Window};
    use crate::flate::{adler32_update, inflate_chunks};
    use crate::source::Source;
    use std::sync::Mutex;

    fn zlib(mut body: Vec<u8>, data: &[u8]) -> Vec<u8> {
        body.splice(0..0, [0x78, 0x01]);
        body.extend_from_slice(&adler32_update(1, data).to_be_bytes());
        body
    }

    fn stored_blocks(data: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        let count = data.len().div_ceil(0xFFFF);
        for (i, block) in data.chunks(0xFFFF).enumerate() {
            let len = block.len() as u16;
            body.push(u8::from(i + 1 == count));
            body.extend_from_slice(&len.to_le_bytes());
            body.extend_from_slice(&(!len).to_le_bytes());
            body.extend_from_slice(block);
        }
        zlib(body, data)
    }

    /// Un solo bloque Huffman fijo, mucho mayor que una ventana. Los datos
    /// deben ser literales de 8 bits (menores de 144).
    fn single_fixed_block(data: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        // BFINAL = 1 y BTYPE = 01.
        let mut pending = 0b011u32;
        for &byte in data {
            pending |= u32::from((0x30 + byte).reverse_bits()) << 3;
            body.push(pending as u8);
            pending >>= 8;
        }
        // El fin de bloque son siete ceros.
        body.extend_from_slice(&[pending as u8, 0]);
        zlib(body, data)
    }

    #[test]
    fn inflates_large_file_streams_like_memory_ones() {
        let data: Vec<u8> = (0..WINDOWED_MIN + 100_000)
            .map(|i| (i % 131) as u8)
            .collect();
        for (name, stream) in [
            ("stored", stored_blocks(&data)),
            ("fixed", single_fixed_block(&data)),
        ] {
            let path =
                std::env::temp_dir().join(format!("teseo-inflate-{name}-{}", std::process::id()));
            std::fs::write(&path, &stream).unwrap();
            let source = Source::open(&path).unwrap();
            assert!(Feed::file_of(&source[2..]).is_some());
            let out = Mutex::new(vec![0u8; data.len()]);
            let total = inflate_chunks(&source, |at, bytes| {
                let at = at as usize;
                out.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
            })
            .unwrap();
            assert_eq!(total as usize, data.len(), "{name}");
            assert!(out.into_inner().unwrap() == data, "{name}");
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn loads_the_requested_range_from_the_file() {
        let path = std::env::temp_dir().join(format!("teseo-window-{}", std::process::id()));
        let data: Vec<u8> = (0..WINDOWED_MIN + 4096).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let source = Source::open(&path).unwrap();
        let feed = Feed::new(&source[16..]);
        let mut window = Window::default();
        for (start, limit) in [(0, Some(800)), (4_000_003, Some(64_000_000)), (9, None)] {
            let (bytes, base) = window.load(&feed, start, limit).unwrap();
            let base = (base / 8) as usize;
            assert!(base <= (start / 8) as usize);
            assert!(!bytes.is_empty());
            assert_eq!(bytes, &feed.payload[base..base + bytes.len()]);
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn memory_streams_are_not_windowed() {
        let data = vec![0u8; WINDOWED_MIN];
        assert!(Window::default().load(&Feed::new(&data), 0, None).is_none());
    }
}
