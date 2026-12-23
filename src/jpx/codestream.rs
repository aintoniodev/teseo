//! Recorre el flujo de código: cabecera principal y partes de tesela.

use super::bad;
use super::markers::{self, Markers, Size};
use super::reader::Reader;
use crate::error::Error;

/// Datos de todas las partes de una tesela, en orden.
#[derive(Debug, Default)]
pub(crate) struct TileData {
    /// Marcadores de las cabeceras de parte.
    pub markers: Markers,
    pub body: Vec<u8>,
    /// Cabeceras de paquete empaquetadas, de `PPM` o de `PPT`.
    pub headers: Option<Vec<u8>>,
}

pub(crate) struct Codestream<'a> {
    pub size: Size,
    pub main: Markers,
    /// Lo que sigue a la cabecera principal.
    parts: &'a [u8],
}

impl<'a> Codestream<'a> {
    pub(crate) fn parse(data: &'a [u8]) -> Result<Self, Error> {
        let mut r = Reader::new(data);
        if r.u16()? != markers::SOC || r.u16()? != markers::SIZ {
            return Err(bad("el flujo no empieza por SOC y SIZ"));
        }
        let length = usize::from(r.u16()?);
        let size = markers::size(r.take(length.saturating_sub(2))?)?;
        let count = size.components.len();
        let mut main = Markers::default();
        let parts = loop {
            let at = data.len() - r.remaining();
            if r.remaining() < 4 {
                break &data[data.len()..];
            }
            let code = r.u16()?;
            if code == markers::SOT {
                break &data[at..];
            }
            let length = usize::from(r.u16()?);
            main.read(code, r.take(length.saturating_sub(2))?, count)?;
        };
        Ok(Self { size, main, parts })
    }

    /// Los datos de cada tesela. Un flujo cortado da lo que haya.
    pub(crate) fn tiles(&mut self) -> Vec<TileData> {
        let count = (self.size.tiles_across() * self.size.tiles_down()) as usize;
        let mut tiles: Vec<TileData> = Vec::new();
        tiles.resize_with(count, TileData::default);
        let mut packed = self.packed_per_part();
        let mut rest = self.parts;
        while let Some((index, header, body, next)) = tile_part(rest) {
            rest = next;
            let headers = packed.next();
            let Some(tile) = tiles.get_mut(index) else {
                continue;
            };
            let mut r = Reader::new(header);
            while r.remaining() >= 4 {
                let (Ok(code), Ok(length)) = (r.u16(), r.u16()) else {
                    break;
                };
                let Ok(body) = r.take(usize::from(length).saturating_sub(2)) else {
                    break;
                };
                // Un marcador dañado se salta: queda lo de la principal.
                if let Err(_ignored) = tile.markers.read(code, body, self.size.components.len()) {}
            }
            tile.body.extend_from_slice(body);
            if let Some(headers) = headers {
                tile.headers.get_or_insert_default().extend(headers);
            } else if !tile.markers.packed.is_empty() {
                let data = tile.markers.packed_data();
                tile.markers.packed.clear();
                tile.headers.get_or_insert_default().extend(data);
            }
        }
        tiles
    }

    /// Reparte `PPM` en un trozo por parte de tesela (A.7.4).
    fn packed_per_part(&mut self) -> std::vec::IntoIter<Vec<u8>> {
        let data = self.main.packed_data();
        let mut r = Reader::new(&data);
        let mut out = Vec::new();
        while r.remaining() >= 4 {
            let Ok(length) = r.u32() else { break };
            let length = (length as usize).min(r.remaining());
            let Ok(part) = r.take(length) else { break };
            out.push(part.to_vec());
        }
        out.into_iter()
    }
}

/// Índice de tesela, cabecera, datos y resto del flujo.
type TilePart<'a> = (usize, &'a [u8], &'a [u8], &'a [u8]);

fn tile_part(data: &[u8]) -> Option<TilePart<'_>> {
    let mut r = Reader::new(data);
    if r.u16().ok()? != markers::SOT {
        return None;
    }
    r.u16().ok()?;
    let index = usize::from(r.u16().ok()?);
    let length = r.u32().ok()? as usize;
    r.take(2).ok()?;
    let mut end = if length == 0 || length > data.len() {
        data.len()
    } else {
        length
    };
    if length == 0 && data.ends_with(&markers::EOC.to_be_bytes()) {
        end -= 2;
    }
    let start = data.len() - r.remaining();
    let part = data.get(start..end.max(start))?;
    let mut h = Reader::new(part);
    loop {
        let at = part.len() - h.remaining();
        let code = h.u16().ok()?;
        if code == markers::SOD {
            return Some((index, &part[..at], h.rest(), &data[end..]));
        }
        let length = usize::from(h.u16().ok()?);
        h.take(length.checked_sub(2)?).ok()?;
    }
}
