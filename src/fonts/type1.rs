//! Lector del programa Type 1 (Adobe Type 1 Font Format): parte en claro,
//! cifrado `eexec`, `Subrs`, `CharStrings` y codificación propia.

use super::bytes::invalid;
use super::encoding::standard_encoding;
use crate::error::Error;
use crate::geom::Matrix;
use std::collections::HashMap;

const MAX_SUBRS: usize = 1 << 16;
const MAX_GLYPHS: usize = 1 << 16;

/// Cifrado de Type 1: `R` inicial 55665 para `eexec` y 4330 para charstrings.
fn decrypt(data: &[u8], mut r: u16, skip: usize) -> Vec<u8> {
    let mut plain = Vec::with_capacity(data.len());
    for &c in data {
        plain.push(c ^ (r >> 8) as u8);
        r = u16::from(c)
            .wrapping_add(r)
            .wrapping_mul(52845)
            .wrapping_add(22719);
    }
    plain.drain(..skip.min(plain.len()));
    plain
}

fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|w| w == needle)
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0 | 12)
}

/// Lector de palabras PostScript: lo justo para los diccionarios de Type 1.
struct Words<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Words<'a> {
    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            while self.data.get(self.pos).is_some_and(|&b| is_space(b)) {
                self.pos += 1;
            }
            if self.data.get(self.pos) != Some(&b'%') {
                break;
            }
            while self
                .data
                .get(self.pos)
                .is_some_and(|&b| !matches!(b, b'\r' | b'\n'))
            {
                self.pos += 1;
            }
        }
        let start = self.pos;
        let first = *self.data.get(start)?;
        self.pos += 1;
        if !matches!(first, b'[' | b']' | b'{' | b'}') {
            let ends = |b: u8| is_space(b) || b"[]{}()/<>%".contains(&b);
            while self.data.get(self.pos).is_some_and(|&b| !ends(b)) {
                self.pos += 1;
            }
        }
        Some(&self.data[start..self.pos])
    }

    fn number(&mut self) -> Option<f64> {
        std::str::from_utf8(self.next()?).ok()?.parse().ok()
    }

    /// Bytes binarios tras `RD` o `-|`: un espacio y `len` bytes.
    fn binary(&mut self, len: usize) -> Result<&'a [u8], Error> {
        self.next();
        let start = self.pos + 1;
        let end = start.checked_add(len);
        let bytes = end.and_then(|e| self.data.get(start..e));
        let bytes = bytes.ok_or_else(|| invalid("Type 1: datos binarios truncados"))?;
        self.pos = start + len;
        Ok(bytes)
    }
}

/// Quita las cabeceras de segmento de un fichero PFB, si las hay.
fn strip_pfb(data: Vec<u8>) -> Vec<u8> {
    if data.first() != Some(&0x80) {
        return data;
    }
    let mut out = Vec::with_capacity(data.len());
    let mut pos = 0;
    while let Some(&[0x80, 1 | 2, a, b, c, d]) = data.get(pos..pos + 6) {
        let len = u32::from_le_bytes([a, b, c, d]) as usize;
        let end = (pos + 6).saturating_add(len).min(data.len());
        out.extend_from_slice(&data[pos + 6..end]);
        pos = end;
    }
    out
}

/// La sección cifrada puede venir en binario o en hexadecimal.
fn eexec_bytes(data: &[u8]) -> Vec<u8> {
    let start = data.iter().position(|&b| !is_space(b)).unwrap_or(0);
    let data = &data[start..];
    let hex = data.len() >= 4 && data[..4].iter().all(u8::is_ascii_hexdigit);
    if !hex {
        return data.to_vec();
    }
    let mut digits = data
        .iter()
        .filter(|&&b| !is_space(b))
        .map_while(|&b| char::from(b).to_digit(16));
    let mut out = Vec::with_capacity(data.len() / 2);
    while let (Some(high), Some(low)) = (digits.next(), digits.next()) {
        out.push((high * 16 + low) as u8);
    }
    out
}

#[derive(Debug)]
pub struct Type1Font {
    pub matrix: Matrix,
    pub subrs: Vec<Vec<u8>>,
    glyphs: Vec<Vec<u8>>,
    name_to_gid: HashMap<Vec<u8>, usize>,
    encoding: Vec<Option<Vec<u8>>>,
}

fn parse_clear(clear: &[u8], font: &mut Type1Font) {
    if let Some(at) = find(clear, b"/FontMatrix") {
        let mut words = Words {
            data: clear,
            pos: at + 11,
        };
        words.next();
        let v: Vec<f64> = std::iter::from_fn(|| words.number()).take(6).collect();
        if let Some(&[a, b, c, d, e, f]) = v.first_chunk::<6>() {
            font.matrix = Matrix::new(a, b, c, d, e, f);
        }
    }
    let Some(at) = find(clear, b"/Encoding") else {
        return;
    };
    let mut words = Words {
        data: clear,
        pos: at + 9,
    };
    let standard = words.next() == Some(b"StandardEncoding");
    font.encoding = (0..=255u8)
        .map(|c| {
            let name = standard.then(|| standard_encoding(c)).flatten();
            name.map(|n| n.as_bytes().to_vec())
        })
        .collect();
    while let Some(word) = words.next() {
        if word == b"readonly" || word == b"def" {
            break;
        }
        if word == b"dup"
            && let Some(code) = words.number()
            && let Some(name) = words.next().and_then(|n| n.strip_prefix(b"/"))
            && (0.0..256.0).contains(&code)
        {
            font.encoding[code as usize] = Some(name.to_vec());
        }
    }
}

fn parse_private(private: &[u8], font: &mut Type1Font) -> Result<(), Error> {
    let len_iv = find(private, b"/lenIV").and_then(|at| {
        let mut words = Words {
            data: private,
            pos: at + 6,
        };
        words.number()
    });
    // Un `lenIV` de -1 significa charstrings sin cifrar.
    let len_iv = len_iv.unwrap_or(4.0).clamp(-1.0, 64.0) as i64;
    let plain = |bytes: &[u8]| match usize::try_from(len_iv) {
        Ok(skip) => decrypt(bytes, 4330, skip),
        Err(_) => bytes.to_vec(),
    };
    if let Some(at) = find(private, b"/Subrs") {
        parse_subrs(private, at + 6, font, &plain)?;
    }
    let at = find(private, b"/CharStrings").ok_or_else(|| invalid("Type 1 sin CharStrings"))?;
    let mut words = Words {
        data: private,
        pos: at + 12,
    };
    while let Some(word) = words.next() {
        if word == b"end" {
            break;
        }
        let Some(name) = word.strip_prefix(b"/") else {
            continue;
        };
        let Some(len) = words.number() else {
            continue;
        };
        let bytes = words.binary(len as usize)?;
        if font.glyphs.len() >= MAX_GLYPHS {
            return Err(invalid("Type 1 con demasiados glifos"));
        }
        font.name_to_gid.insert(name.to_vec(), font.glyphs.len());
        font.glyphs.push(plain(bytes));
    }
    Ok(())
}

fn parse_subrs(
    private: &[u8],
    pos: usize,
    font: &mut Type1Font,
    plain: &dyn Fn(&[u8]) -> Vec<u8>,
) -> Result<(), Error> {
    let mut words = Words { data: private, pos };
    let count = words.number().unwrap_or(0.0).clamp(0.0, MAX_SUBRS as f64) as usize;
    font.subrs = vec![Vec::new(); count];
    // Cada entrada es `dup índice longitud RD bytes NP`.
    while let Some(word) = words.next() {
        // Las fuentes con ajuste para alta resolución traen dos juegos: vale
        // el primero, que puede no acabar en `ND`.
        if matches!(word, b"ND" | b"|-" | b"def" | b"/Subrs" | b"/CharStrings") {
            break;
        }
        if word == b"dup"
            && let (Some(index), Some(len)) = (words.number(), words.number())
        {
            let bytes = words.binary(len as usize)?;
            if let Some(slot) = font.subrs.get_mut(index as usize) {
                *slot = plain(bytes);
            }
        }
    }
    Ok(())
}

impl Type1Font {
    pub fn parse(data: Vec<u8>) -> Result<Self, Error> {
        let data = strip_pfb(data);
        let at = find(&data, b"eexec").ok_or_else(|| invalid("Type 1 sin eexec"))?;
        let mut font = Self {
            matrix: Matrix::new(0.001, 0.0, 0.0, 0.001, 0.0, 0.0),
            subrs: Vec::new(),
            glyphs: Vec::new(),
            name_to_gid: HashMap::new(),
            encoding: Vec::new(),
        };
        parse_clear(&data[..at], &mut font);
        let private = decrypt(&eexec_bytes(&data[at + 5..]), 55665, 4);
        parse_private(&private, &mut font)?;
        Ok(font)
    }

    pub fn charstring(&self, gid: usize) -> Result<&[u8], Error> {
        let code = self.glyphs.get(gid);
        code.map(Vec::as_slice)
            .ok_or_else(|| invalid("glifo fuera de rango"))
    }

    pub fn gid_for_name(&self, name: &[u8]) -> Option<usize> {
        self.name_to_gid.get(name).copied()
    }

    /// Nombre del glifo de un código en la codificación del programa.
    pub fn name_for_code(&self, code: u8) -> Option<&[u8]> {
        self.encoding.get(usize::from(code))?.as_deref()
    }
}

/// Cifra como lo hace un fabricante de fuentes; para construir las pruebas.
#[cfg(test)]
pub fn encrypt(plain: &[u8], mut r: u16) -> Vec<u8> {
    plain
        .iter()
        .map(|&p| {
            let c = p ^ (r >> 8) as u8;
            r = u16::from(c)
                .wrapping_add(r)
                .wrapping_mul(52845)
                .wrapping_add(22719);
            c
        })
        .collect()
}
