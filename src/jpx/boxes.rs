//! Cajas del formato JP2 (ISO/IEC 15444-1, anexo I). Un flujo que empieza
//! por `SOC` es el código a secas.

use super::bad;
use super::reader::Reader;
use crate::error::Error;

/// Columnas y filas de paleta como mucho (I.5.3.4).
const MAX_PALETTE_ENTRIES: usize = 1024;
const MAX_CHANNELS: usize = 64;

/// Color que declara la caja `colr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColourSpec {
    /// `EnumCS`: 12 CMYK, 16 sRGB, 17 gris, 18 sYCC.
    Enumerated(u32),
    /// `EnumCS` 14, CIELab, con sus parámetros `RL OL RA OA RB OB IL` si los
    /// trae (ISO/IEC 15444-2, M.11.7.4.1).
    Lab(Option<[u32; 7]>),
    /// Un perfil ICC, con los canales de su espacio de datos.
    Icc(u8),
}

/// Paleta de `pclr`: `values[fila * columnas + columna]`.
#[derive(Debug, Default)]
pub(crate) struct Palette {
    pub depths: Vec<(u8, bool)>,
    pub values: Vec<i64>,
}

/// Fila de `cmap`: componente de origen y, si pasa por la paleta, su columna.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mapping {
    pub component: usize,
    pub column: Option<usize>,
}

/// Fila de `cdef`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Definition {
    pub channel: usize,
    /// 0 color, 1 opacidad, 2 opacidad premultiplicada.
    pub kind: u16,
    /// 0 toda la imagen, `n` el color `n`.
    pub association: u16,
}

#[derive(Debug, Default)]
pub(crate) struct Header {
    pub colour: Option<ColourSpec>,
    pub palette: Option<Palette>,
    pub mapping: Vec<Mapping>,
    pub definitions: Vec<Definition>,
}

/// Separa las cajas y devuelve el flujo de código.
pub(crate) fn split(data: &[u8]) -> Result<(Header, &[u8]), Error> {
    let mut header = Header::default();
    if data.starts_with(&[0xFF, 0x4F]) {
        return Ok((header, data));
    }
    let mut codestream = None;
    for (kind, body) in boxes(data) {
        match &kind {
            b"jp2h" => {
                for (kind, body) in boxes(body) {
                    // Una caja dañada no impide dibujar con las demás.
                    if let Err(_ignored) = header_box(&mut header, &kind, body) {}
                }
            }
            b"jp2c" => {
                codestream = Some(body);
                break;
            }
            _ => {}
        }
    }
    let codestream = codestream.ok_or_else(|| bad("JP2 sin flujo de código"))?;
    Ok((header, codestream))
}

/// Las cajas de `data`; la última puede venir cortada.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let mut reader = Reader::new(data);
        let mut length = u64::from(reader.u32().ok()?);
        let kind: [u8; 4] = reader.take(4).ok()?.try_into().ok()?;
        let mut head = 8u64;
        if length == 1 {
            length = reader.uint(8).ok()?;
            head = 16;
        } else if length == 0 {
            length = data.len() as u64;
        }
        if length < head {
            return None;
        }
        let end = length.min(data.len() as u64) as usize;
        let body = &data[head as usize..end.max(head as usize)];
        data = &data[end..];
        Some((kind, body))
    })
}

fn header_box(header: &mut Header, kind: &[u8; 4], body: &[u8]) -> Result<(), Error> {
    let mut reader = Reader::new(body);
    match kind {
        // Con varias `colr` vale la primera (I.5.3.3).
        b"colr" if header.colour.is_none() => {
            let method = reader.u8()?;
            reader.take(2)?;
            header.colour = Some(if method == 1 {
                match reader.u32()? {
                    14 => ColourSpec::Lab(lab_parameters(&mut reader)),
                    other => ColourSpec::Enumerated(other),
                }
            } else {
                // El espacio de datos está en el byte 16 del perfil.
                ColourSpec::Icc(match reader.rest().get(16..20) {
                    Some(b"GRAY") => 1,
                    Some(b"CMYK") => 4,
                    _ => 3,
                })
            });
        }
        b"pclr" => header.palette = Some(palette(&mut reader)?),
        b"cmap" => {
            while reader.remaining() >= 4 && header.mapping.len() < MAX_CHANNELS {
                let component = usize::from(reader.u16()?);
                let direct = reader.u8()? == 0;
                let column = usize::from(reader.u8()?);
                header.mapping.push(Mapping {
                    component,
                    column: (!direct).then_some(column),
                });
            }
        }
        b"cdef" => {
            let count = usize::from(reader.u16()?).min(MAX_CHANNELS);
            for _ in 0..count {
                header.definitions.push(Definition {
                    channel: usize::from(reader.u16()?),
                    kind: reader.u16()?,
                    association: reader.u16()?,
                });
            }
        }
        _ => {}
    }
    Ok(())
}

fn lab_parameters(reader: &mut Reader<'_>) -> Option<[u32; 7]> {
    let mut values = [0; 7];
    for value in &mut values {
        *value = reader.u32().ok()?;
    }
    Some(values)
}

fn palette(reader: &mut Reader<'_>) -> Result<Palette, Error> {
    let entries = usize::from(reader.u16()?);
    let columns = usize::from(reader.u8()?);
    if entries == 0 || entries > MAX_PALETTE_ENTRIES || columns == 0 || columns > MAX_CHANNELS {
        return Err(bad("paleta no válida"));
    }
    let mut depths = Vec::with_capacity(columns);
    for _ in 0..columns {
        let byte = reader.u8()?;
        let depth = (byte & 0x7F) + 1;
        if depth > 38 {
            return Err(bad("profundidad de paleta no válida"));
        }
        depths.push((depth, byte & 0x80 != 0));
    }
    let mut values = Vec::with_capacity(entries * columns);
    for _ in 0..entries {
        for &(depth, signed) in &depths {
            let raw = reader.uint(usize::from(depth.div_ceil(8)))? as i64;
            let sign = 1i64 << (depth - 1);
            values.push(if signed && raw & sign != 0 {
                raw - (sign << 1)
            } else {
                raw
            });
        }
    }
    Ok(Palette { depths, values })
}
