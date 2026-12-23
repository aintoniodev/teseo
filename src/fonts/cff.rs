//! Lector de CFF (Adobe TN 5176): INDEX, DICT, charset, codificación,
//! diccionarios privados y la variante con CID.

use super::bytes::{be, invalid, slice, u8_at, u16_at, u32_at};
use super::encoding::{standard_encoding, standard_string};
use crate::error::Error;
use crate::geom::Matrix;
use std::collections::HashMap;
use std::ops::Range;

const MAX_DICT_OPERANDS: usize = 48;
const MAX_FONT_DICTS: usize = 256;

/// Rangos de los objetos de un INDEX dentro del programa.
#[derive(Debug, Default)]
pub struct Index {
    items: Vec<Range<usize>>,
}

impl Index {
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    /// Lee un INDEX y devuelve también la posición que le sigue.
    fn parse(data: &[u8], pos: usize) -> Result<(Self, usize), Error> {
        let count = usize::from(u16_at(data, pos)?);
        if count == 0 {
            return Ok((Self::default(), pos + 2));
        }
        let off_size = usize::from(u8_at(data, pos + 2)?);
        if !(1..=4).contains(&off_size) {
            return Err(invalid("offSize de CFF no válido"));
        }
        let offsets = pos + 3;
        // Los desplazamientos cuentan desde el byte anterior a los datos.
        let base = offsets + (count + 1) * off_size - 1;
        let mut items = Vec::with_capacity(count);
        let mut previous = be(data, offsets, off_size)?;
        for i in 1..=count {
            let next = be(data, offsets + i * off_size, off_size)?;
            let (start, end) = (base.checked_add(previous), base.checked_add(next));
            match (start, end) {
                (Some(s), Some(e)) if s <= e && e <= data.len() => items.push(s..e),
                _ => return Err(invalid("INDEX de CFF fuera del programa")),
            }
            previous = next;
        }
        let end = items.last().map_or(offsets, |r| r.end);
        Ok((Self { items }, end))
    }
}

type Dict = HashMap<u16, Vec<f64>>;

/// Número real de un DICT, codificado en BCD.
fn real_operand(data: &[u8], mut pos: usize) -> Result<(f64, usize), Error> {
    let mut text = String::new();
    loop {
        let byte = u8_at(data, pos)?;
        pos += 1;
        for nibble in [byte >> 4, byte & 15] {
            match nibble {
                0..=9 => text.push(char::from(b'0' + nibble)),
                10 => text.push('.'),
                11 => text.push('E'),
                12 => text.push_str("E-"),
                14 => text.push('-'),
                15 => return Ok((text.parse().unwrap_or(0.0), pos)),
                _ => {}
            }
        }
        if text.len() > 64 {
            return Err(invalid("real de CFF demasiado largo"));
        }
    }
}

fn parse_dict(data: &[u8]) -> Result<Dict, Error> {
    let mut dict = Dict::new();
    let mut operands: Vec<f64> = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let b0 = data[pos];
        pos += 1;
        let value = match b0 {
            0..=21 => {
                let key = if b0 == 12 {
                    pos += 1;
                    0x0c00 | u16::from(u8_at(data, pos - 1)?)
                } else {
                    u16::from(b0)
                };
                dict.insert(key, std::mem::take(&mut operands));
                continue;
            }
            28 => {
                pos += 2;
                f64::from(u16_at(data, pos - 2)? as i16)
            }
            29 => {
                pos += 4;
                f64::from(u32_at(data, pos - 4)? as u32 as i32)
            }
            30 => {
                let (value, next) = real_operand(data, pos)?;
                pos = next;
                value
            }
            32..=246 => f64::from(b0) - 139.0,
            247..=254 => {
                let b1 = i32::from(u8_at(data, pos)?);
                pos += 1;
                let b0 = i32::from(b0);
                f64::from(if b0 < 251 {
                    (b0 - 247) * 256 + b1 + 108
                } else {
                    -(b0 - 251) * 256 - b1 - 108
                })
            }
            // Los bytes reservados se saltan.
            _ => continue,
        };
        if operands.len() >= MAX_DICT_OPERANDS {
            return Err(invalid("DICT de CFF con demasiados operandos"));
        }
        operands.push(value);
    }
    Ok(dict)
}

fn offset_of(dict: &Dict, key: u16) -> Option<usize> {
    let v = *dict.get(&key)?.first()?;
    (v >= 0.0 && v <= f64::from(u32::MAX)).then_some(v as usize)
}

fn matrix_of(dict: &Dict) -> Option<Matrix> {
    let v = dict.get(&0x0c07)?;
    let [a, b, c, d, e, f] = *v.first_chunk::<6>()?;
    Some(Matrix::new(a, b, c, d, e, f))
}

/// Parámetros de un diccionario privado.
#[derive(Debug, Default)]
struct Private {
    subrs: Option<Index>,
    default_width: f64,
    nominal_width: f64,
}

fn parse_private(data: &[u8], dict: &Dict) -> Result<Private, Error> {
    let Some([size, offset]) = dict.get(&18).and_then(|v| v.first_chunk::<2>()) else {
        return Ok(Private::default());
    };
    let (size, offset) = (*size as usize, *offset as usize);
    let private = parse_dict(slice(data, offset, size)?)?;
    let subrs = match offset_of(&private, 19) {
        Some(rel) => Some(Index::parse(data, offset.saturating_add(rel))?.0),
        None => None,
    };
    let number = |key| private.get(&key).and_then(|v| v.first()).copied();
    Ok(Private {
        subrs,
        default_width: number(20).unwrap_or(0.0),
        nominal_width: number(21).unwrap_or(0.0),
    })
}

/// SID (o CID) de cada glifo.
fn parse_charset(data: &[u8], offset: usize, count: usize) -> Result<Vec<u16>, Error> {
    let mut charset = vec![0u16];
    match offset {
        // ISOAdobe: cada glifo es su propio SID.
        0 => charset.extend((1..count.min(229)).map(|i| i as u16)),
        1 | 2 => return Err(Error::Unsupported("charset experto de CFF".into())),
        _ => {
            let format = u8_at(data, offset)?;
            let mut pos = offset + 1;
            while charset.len() < count {
                let first = u16_at(data, pos)?;
                let left = match format {
                    0 => 0,
                    1 => usize::from(u8_at(data, pos + 2)?),
                    2 => usize::from(u16_at(data, pos + 2)?),
                    _ => return Err(invalid("formato de charset desconocido")),
                };
                pos += 2 + usize::from(format);
                let take = (left + 1).min(count - charset.len());
                charset.extend((0..take).map(|i| first.wrapping_add(i as u16)));
            }
        }
    }
    charset.resize(count, 0);
    Ok(charset)
}

/// Codificación propia del programa: glifo de cada código.
fn parse_encoding(data: &[u8], offset: usize, font: &CffFont) -> Result<[u16; 256], Error> {
    let mut map = [0u16; 256];
    if offset == 0 {
        for (code, slot) in map.iter_mut().enumerate() {
            let gid = font.gid_for_standard_code(code as f64);
            *slot = gid.and_then(|g| u16::try_from(g).ok()).unwrap_or(0);
        }
        return Ok(map);
    }
    if offset == 1 {
        return Err(Error::Unsupported("codificación experta de CFF".into()));
    }
    let format = u8_at(data, offset)?;
    let count = usize::from(u8_at(data, offset + 1)?);
    let mut pos = offset + 2;
    let mut gid = 1u16;
    for _ in 0..count {
        let first = usize::from(u8_at(data, pos)?);
        let left = if format & 0x7f == 1 {
            usize::from(u8_at(data, pos + 1)?)
        } else {
            0
        };
        pos += 1 + usize::from(format & 0x7f == 1);
        for slot in map.iter_mut().skip(first).take(left + 1) {
            *slot = gid;
            gid = gid.saturating_add(1);
        }
    }
    if format & 0x80 != 0 {
        for i in 0..usize::from(u8_at(data, pos)?) {
            let code = usize::from(u8_at(data, pos + 1 + i * 3)?);
            let sid = u16_at(data, pos + 2 + i * 3)?;
            let gid = font.charset.iter().position(|&s| s == sid);
            map[code] = gid.and_then(|g| u16::try_from(g).ok()).unwrap_or(0);
        }
    }
    Ok(map)
}

#[derive(Debug)]
pub struct CffFont {
    data: Vec<u8>,
    strings: Index,
    pub global_subrs: Index,
    charstrings: Index,
    charset: Vec<u16>,
    encoding: Option<Box<[u16; 256]>>,
    privates: Vec<Private>,
    matrices: Vec<Matrix>,
    /// Diccionario de fuente de cada glifo, en fuentes con CID.
    fd_select: Vec<u8>,
    cid_to_gid: Option<HashMap<u16, u16>>,
    name_to_gid: HashMap<Vec<u8>, u16>,
}

impl CffFont {
    pub fn parse(data: Vec<u8>) -> Result<Self, Error> {
        let header = usize::from(u8_at(&data, 2)?);
        if u8_at(&data, 0)? != 1 {
            return Err(Error::Unsupported("CFF de versión distinta de 1".into()));
        }
        let (_, pos) = Index::parse(&data, header)?;
        let (tops, pos) = Index::parse(&data, pos)?;
        let (strings, pos) = Index::parse(&data, pos)?;
        let (global_subrs, _) = Index::parse(&data, pos)?;
        let top = tops.items.first().cloned();
        let top = parse_dict(&data[top.ok_or_else(|| invalid("CFF sin fuente"))?])?;
        if top.get(&0x0c06).and_then(|v| v.first()) == Some(&1.0) {
            return Err(Error::Unsupported("CharstringType 1 en CFF".into()));
        }
        let offset = offset_of(&top, 17).ok_or_else(|| invalid("CFF sin CharStrings"))?;
        let (charstrings, _) = Index::parse(&data, offset)?;
        let charset = parse_charset(&data, offset_of(&top, 15).unwrap_or(0), charstrings.len())?;
        let mut font = Self {
            data,
            strings,
            global_subrs,
            charstrings,
            charset,
            encoding: None,
            privates: Vec::new(),
            matrices: Vec::new(),
            fd_select: Vec::new(),
            cid_to_gid: None,
            name_to_gid: HashMap::new(),
        };
        if top.contains_key(&0x0c1e) {
            font.load_cid(&top)?;
        } else {
            font.load_names(&top)?;
        }
        Ok(font)
    }

    fn load_names(&mut self, top: &Dict) -> Result<(), Error> {
        self.privates.push(parse_private(&self.data, top)?);
        let default = Matrix::new(0.001, 0.0, 0.0, 0.001, 0.0, 0.0);
        self.matrices.push(matrix_of(top).unwrap_or(default));
        for gid in 0..self.charstrings.len() {
            let sid = usize::from(self.charset[gid]);
            // Un nombre PostScript no pasa de 127 bytes.
            if let Some(name) = self.string(sid).filter(|n| n.len() <= 127) {
                let name = name.to_vec();
                self.name_to_gid.entry(name).or_insert(gid as u16);
            }
        }
        let offset = offset_of(top, 16).unwrap_or(0);
        self.encoding = Some(Box::new(parse_encoding(&self.data, offset, self)?));
        Ok(())
    }

    fn load_cid(&mut self, top: &Dict) -> Result<(), Error> {
        let array = offset_of(top, 0x0c24).ok_or_else(|| invalid("CFF CID sin FDArray"))?;
        let (dicts, _) = Index::parse(&self.data, array)?;
        if dicts.len() > MAX_FONT_DICTS {
            return Err(invalid("demasiados diccionarios en FDArray"));
        }
        let top_matrix = matrix_of(top);
        for range in &dicts.items {
            let dict = parse_dict(&self.data[range.clone()])?;
            self.privates.push(parse_private(&self.data, &dict)?);
            let matrix = match (matrix_of(&dict), top_matrix) {
                (Some(fd), Some(top)) => fd.then(top),
                (Some(m), None) | (None, Some(m)) => m,
                (None, None) => Matrix::new(0.001, 0.0, 0.0, 0.001, 0.0, 0.0),
            };
            self.matrices.push(matrix);
        }
        let select = offset_of(top, 0x0c25).ok_or_else(|| invalid("CFF CID sin FDSelect"))?;
        self.fd_select = self.parse_fd_select(select)?;
        let mut map = HashMap::new();
        for (gid, &cid) in self.charset.iter().enumerate() {
            map.entry(cid).or_insert(gid as u16);
        }
        self.cid_to_gid = Some(map);
        Ok(())
    }

    fn parse_fd_select(&self, offset: usize) -> Result<Vec<u8>, Error> {
        let count = self.charstrings.len();
        match u8_at(&self.data, offset)? {
            0 => Ok(slice(&self.data, offset + 1, count)?.to_vec()),
            3 => {
                let mut select = vec![0; count];
                for i in 0..usize::from(u16_at(&self.data, offset + 1)?) {
                    let range = offset + 3 + i * 3;
                    let first = usize::from(u16_at(&self.data, range)?);
                    let fd = u8_at(&self.data, range + 2)?;
                    let next = usize::from(u16_at(&self.data, range + 3)?);
                    for slot in select.iter_mut().take(next).skip(first) {
                        *slot = fd;
                    }
                }
                Ok(select)
            }
            _ => Err(invalid("formato de FDSelect desconocido")),
        }
    }

    fn string(&self, sid: usize) -> Option<&[u8]> {
        if sid < 391 {
            return standard_string(sid).map(str::as_bytes);
        }
        let range = self.strings.items.get(sid - 391)?;
        self.data.get(range.clone())
    }

    pub fn glyph_count(&self) -> usize {
        self.charstrings.len()
    }

    pub fn charstring(&self, gid: usize) -> Result<&[u8], Error> {
        let range = self.charstrings.items.get(gid);
        let range = range.ok_or_else(|| invalid("glifo fuera de rango"))?;
        Ok(&self.data[range.clone()])
    }

    pub fn subr<'a>(&'a self, subrs: &Index, index: usize) -> Result<&'a [u8], Error> {
        let range = subrs.items.get(index);
        let range = range.ok_or_else(|| invalid("subrutina inexistente"))?;
        Ok(&self.data[range.clone()])
    }

    fn dict_of(&self, gid: usize) -> usize {
        self.fd_select.get(gid).map_or(0, |&fd| usize::from(fd))
    }

    pub fn local_subrs(&self, gid: usize) -> Option<&Index> {
        self.privates.get(self.dict_of(gid))?.subrs.as_ref()
    }

    /// Matriz del espacio de glifo al de texto.
    pub fn font_matrix(&self, gid: usize) -> Matrix {
        let default = Matrix::new(0.001, 0.0, 0.0, 0.001, 0.0, 0.0);
        self.matrices
            .get(self.dict_of(gid))
            .copied()
            .unwrap_or(default)
    }

    /// Anchura en unidades de glifo a partir de la que dice el charstring.
    pub fn width(&self, gid: usize, explicit: Option<f64>) -> f64 {
        let private = self.privates.get(self.dict_of(gid));
        private.map_or(0.0, |p| match explicit {
            Some(w) => p.nominal_width + w,
            None => p.default_width,
        })
    }

    pub fn gid_for_name(&self, name: &[u8]) -> Option<usize> {
        self.name_to_gid.get(name).map(|&g| usize::from(g))
    }

    /// Glifo de un código de StandardEncoding, para `seac`.
    pub fn gid_for_standard_code(&self, code: f64) -> Option<usize> {
        if !(0.0..256.0).contains(&code) {
            return None;
        }
        self.gid_for_name(standard_encoding(code as u8)?.as_bytes())
    }

    /// Glifo de un código en la codificación del programa.
    pub fn gid_for_code(&self, code: u8) -> Option<usize> {
        let gid = self.encoding.as_ref()?[usize::from(code)];
        (gid != 0).then_some(usize::from(gid))
    }

    /// Si es una CFF con claves de CID.
    pub fn is_cid(&self) -> bool {
        self.cid_to_gid.is_some()
    }

    /// Glifo de un CID. Sin claves de CID, el CID es el índice del glifo.
    pub fn gid_for_cid(&self, cid: u32) -> Option<usize> {
        match &self.cid_to_gid {
            Some(map) => map.get(&u16::try_from(cid).ok()?).map(|&g| usize::from(g)),
            None => ((cid as usize) < self.glyph_count()).then_some(cid as usize),
        }
    }
}
