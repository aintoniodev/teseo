//! La cabecera de cada segmento (7.2) y la organización del flujo (anexo D).

use super::bad;
use super::reader::Reader;
use crate::error::Error;

/// Segmentos de un flujo como mucho.
const MAX_SEGMENTS: usize = 1 << 16;
/// Longitud desconocida: solo en una región genérica inmediata.
const UNKNOWN: u32 = u32::MAX;
const FILE_ID: [u8; 8] = [0x97, 0x4a, 0x42, 0x32, 0x0d, 0x0a, 0x1a, 0x0a];

pub(super) struct Segment<'a> {
    pub number: u32,
    pub kind: u8,
    pub referred: Vec<u32>,
    pub data: &'a [u8],
    /// Las filas que declara el final de una región de longitud desconocida.
    pub rows: Option<u32>,
}

/// Cabecera todavía sin sus datos.
struct Header {
    number: u32,
    kind: u8,
    referred: Vec<u32>,
    length: u32,
}

/// Los segmentos de `data`, con o sin cabecera de fichero. Un flujo cortado
/// entrega los que haya, el último con los datos que queden.
pub(super) fn parse(data: &[u8]) -> Vec<Segment<'_>> {
    let mut reader = Reader::new(data);
    let mut sequential = true;
    if data.starts_with(&FILE_ID) {
        let flags = data.get(8).copied().unwrap_or(1);
        sequential = flags & 1 != 0;
        let skip = if flags & 2 != 0 { 9 } else { 13 };
        if reader.bytes(skip).is_err() {
            return Vec::new();
        }
    }
    if sequential {
        sequential_segments(data, reader)
    } else {
        random_access(data, reader)
    }
}

fn sequential_segments<'a>(data: &'a [u8], mut reader: Reader<'a>) -> Vec<Segment<'a>> {
    let mut out = Vec::new();
    while out.len() < MAX_SEGMENTS && !reader.rest().is_empty() {
        let Ok(header) = header(&mut reader) else {
            break;
        };
        let start = reader.position();
        let (length, rows) = match header.length {
            UNKNOWN => unknown_length(&data[start..]),
            n => (n as usize, None),
        };
        let available = reader.rest().len();
        let Ok(body) = reader.bytes(length.min(available)) else {
            break;
        };
        out.push(segment(header, body, rows));
    }
    out
}

/// Primero todas las cabeceras, hasta la de fin de fichero, y luego los datos.
fn random_access<'a>(data: &'a [u8], mut reader: Reader<'a>) -> Vec<Segment<'a>> {
    let mut headers = Vec::new();
    while headers.len() < MAX_SEGMENTS {
        let Ok(header) = header(&mut reader) else {
            break;
        };
        let end = header.kind == 51;
        headers.push(header);
        if end {
            break;
        }
    }
    let mut at = reader.position();
    headers
        .into_iter()
        .map(|header| {
            let from = at.min(data.len());
            at = from.saturating_add(header.length as usize).min(data.len());
            segment(header, &data[from..at], None)
        })
        .collect()
}

fn segment(header: Header, data: &[u8], rows: Option<u32>) -> Segment<'_> {
    Segment {
        number: header.number,
        kind: header.kind,
        referred: header.referred,
        data,
        rows,
    }
}

fn header(reader: &mut Reader<'_>) -> Result<Header, Error> {
    let number = reader.u32()?;
    let flags = reader.u8()?;
    let first = reader.u8()?;
    let count = if first >> 5 == 7 {
        let mut rest = [0u8; 4];
        rest[0] = first & 0x1f;
        rest[1..].copy_from_slice(reader.bytes(3)?);
        let count = u32::from_be_bytes(rest) as usize;
        if count > MAX_SEGMENTS {
            return Err(bad("demasiadas referencias"));
        }
        reader.bytes((count + 1).div_ceil(8))?;
        count
    } else {
        usize::from(first >> 5)
    };
    let referred = (0..count)
        .map(|_| match number {
            0..=256 => reader.u8().map(u32::from),
            257..=65536 => reader.u16().map(u32::from),
            _ => reader.u32(),
        })
        .collect::<Result<Vec<_>, _>>()?;
    // La página a la que pertenece no hace falta: en PDF solo hay una.
    reader.bytes(if flags & 0x40 != 0 { 4 } else { 1 })?;
    Ok(Header {
        number,
        kind: flags & 0x3f,
        referred,
        length: reader.u32()?,
    })
}

/// Longitud de una región genérica que no la declara (7.2.7): acaba en la
/// marca `FF AC` (o `00 00` en MMR) seguida del número de filas.
fn unknown_length(data: &[u8]) -> (usize, Option<u32>) {
    // La información de región ocupa 17 bytes y sus opciones, uno más.
    let mmr = data.get(17).is_some_and(|flags| flags & 1 != 0);
    let marker: [u8; 2] = if mmr { [0, 0] } else { [0xff, 0xac] };
    let start = 18.min(data.len());
    let Some(at) = data[start..].windows(2).position(|w| w == marker) else {
        return (data.len(), None);
    };
    let end = start + at + 2;
    let rows = data
        .get(end..end + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    (end + 4, rows)
}
