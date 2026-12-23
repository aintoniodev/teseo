//! Léxico rápido de flujos de contenido PDF.
//!
//! Lee números directamente del texto, sin reservar memoria por operando, y
//! representa las cadenas y los nombres como tramos prestados de los bytes de
//! entrada para decodificarlos solo cuando un operador los usa.

use crate::error::Error;
use std::borrow::Cow;

const POW10: [f64; 16] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

fn is_white(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

fn is_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

/// Tabla de bytes que cortan un número o una palabra: espacio o delimitador.
const fn break_table() -> [bool; 256] {
    let mut table = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = b == 0x00
            || b == 0x09
            || b == 0x0a
            || b == 0x0c
            || b == 0x0d
            || b == 0x20
            || b == b'('
            || b == b')'
            || b == b'<'
            || b == b'>'
            || b == b'['
            || b == b']'
            || b == b'{'
            || b == b'}'
            || b == b'/'
            || b == b'%';
        i += 1;
    }
    table
}

static BREAK: [bool; 256] = break_table();

/// Clase del primer byte de una pieza para el léxico especializado.
const OTHER: u8 = 0;
const WHITE: u8 = 1;
const NUMBER: u8 = 2;
const LETTER: u8 = 3;
const OPEN_ARRAY: u8 = 4;
const CLOSE_ARRAY: u8 = 5;

const fn class_table() -> [u8; 256] {
    let mut table = [OTHER; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        table[i] = if b == 0x00 || b == 0x09 || b == 0x0a || b == 0x0c || b == 0x0d || b == 0x20 {
            WHITE
        } else if b.is_ascii_digit() || b == b'+' || b == b'-' || b == b'.' {
            NUMBER
        } else if b.is_ascii_alphabetic() {
            LETTER
        } else if b == b'[' {
            OPEN_ARRAY
        } else if b == b']' {
            CLOSE_ARRAY
        } else {
            OTHER
        };
        i += 1;
    }
    table
}

static CLASS: [u8; 256] = class_table();

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn syntax(offset: u64, what: &'static str) -> Error {
    Error::Syntax { offset, what }
}

/// Tipo de pieza léxica de un contenido.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TokenKind<'a> {
    Number(f64),
    Name(&'a [u8]),
    Literal(&'a [u8]),
    Hex(&'a [u8]),
    ArrayStart,
    ArrayEnd,
    DictStart,
    DictEnd,
    Keyword(&'a [u8]),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Token<'a> {
    pub kind: TokenKind<'a>,
    pub offset: u64,
}

/// Concatena varios flujos como si fueran uno solo, con un espacio virtual en
/// cada frontera.
///
/// Con `B = true` recorre solo el rango global `[start, end)` de los flujos y
/// detecta si una pieza quedaría cortada por el límite artificial `end`. Los
/// flujos en serie usan `B = false`, sin ninguna comprobación extra.
pub struct Lexer<'a, const B: bool = false> {
    chunks: &'a [Vec<u8>],
    chunk: usize,
    pos: usize,
    offset_base: u64,
    limit: u64,
    total_len: u64,
    boundary_bad: bool,
}

impl<'a> Lexer<'a, false> {
    pub fn new(chunks: &'a [Vec<u8>]) -> Self {
        Self {
            chunks,
            chunk: 0,
            pos: 0,
            offset_base: 0,
            limit: u64::MAX,
            total_len: u64::MAX,
            boundary_bad: false,
        }
    }
}

impl<'a> Lexer<'a, true> {
    /// Léxico acotado al rango global `[start, end)`.
    pub fn new_range(chunks: &'a [Vec<u8>], start: u64, end: u64) -> Self {
        assert!(start <= end, "rango léxico invertido");
        let mut chunk = 0usize;
        let mut base = 0u64;
        for (index, data) in chunks.iter().enumerate() {
            let next = base + data.len() as u64;
            if start < next {
                chunk = index;
                break;
            }
            base = next;
            chunk = index + 1;
        }
        let mut pos = 0usize;
        if chunk < chunks.len() {
            let data = &chunks[chunk];
            let next = base + data.len() as u64;
            if start >= next {
                chunk += 1;
                base = next;
                pos = 0;
            } else {
                pos = (start - base) as usize;
            }
        }
        let total_len: u64 = chunks.iter().map(|c| c.len() as u64).sum();
        Self {
            chunks,
            chunk,
            pos,
            offset_base: base,
            limit: end,
            total_len,
            boundary_bad: false,
        }
    }
}

impl<'a, const B: bool> Lexer<'a, B> {
    /// Indica si un token, cadena, comentario o array cruzaba el límite
    /// artificial y quedó cortado por él.
    pub fn boundary_bad(&self) -> bool {
        self.boundary_bad
    }

    pub fn at_limit(&self) -> bool {
        B && self.offset() >= self.limit
    }

    pub fn mark_limit_bad(&mut self) {
        if B && self.limit < self.total_len {
            self.boundary_bad = true;
        }
    }

    pub fn offset(&self) -> u64 {
        self.offset_base + self.pos as u64
    }

    /// Lo que queda del flujo actual, para leer datos que no son piezas.
    pub fn rest(&self) -> &'a [u8] {
        let data = self.current_chunk().unwrap_or(&[]);
        data.get(self.pos..).unwrap_or(&[])
    }

    /// Dónde va la lectura, para volver con `rewind`.
    pub(crate) fn position(&self) -> (usize, usize, u64) {
        (self.chunk, self.pos, self.offset_base)
    }

    pub(crate) fn rewind(&mut self, (chunk, pos, offset_base): (usize, usize, u64)) {
        (self.chunk, self.pos, self.offset_base) = (chunk, pos, offset_base);
    }

    /// Devuelve a `rest` los últimos `count` bytes leídos del flujo actual.
    pub(crate) fn unread(&mut self, count: usize) {
        self.pos = self.pos.saturating_sub(count);
    }

    /// Salta `count` bytes de `rest`.
    pub fn advance(&mut self, count: usize) {
        self.pos += count.min(self.rest().len());
        if B && self.offset() > self.limit {
            self.mark_limit_bad();
        }
    }

    fn current_chunk(&self) -> Option<&'a [u8]> {
        let chunks: &'a [Vec<u8>] = self.chunks;
        let item = chunks.get(self.chunk)?;
        Some(item)
    }

    fn skip_white_and_comments(&mut self) {
        loop {
            if B && self.offset() >= self.limit {
                return;
            }
            let Some(data) = self.chunks.get(self.chunk) else {
                return;
            };
            let data_len = data.len();
            let mut pos = self.pos;
            loop {
                if B && self.offset_base + pos as u64 >= self.limit {
                    self.pos = pos;
                    return;
                }
                if pos >= data_len {
                    self.pos = pos;
                    if B && self.offset_base + data_len as u64 >= self.limit {
                        return;
                    }
                    self.offset_base += data_len as u64;
                    self.chunk += 1;
                    self.pos = 0;
                    break;
                }
                let b = data[pos];
                if is_white(b) {
                    pos += 1;
                    continue;
                }
                if b == b'%' {
                    pos += 1;
                    while pos < data_len {
                        if B && self.offset_base + pos as u64 >= self.limit {
                            break;
                        }
                        let c = data[pos];
                        if c == b'\r' || c == b'\n' {
                            break;
                        }
                        pos += 1;
                    }
                    self.pos = pos;
                    if B && self.offset_base + pos as u64 >= self.limit
                        && pos < data_len
                        && !matches!(data[pos], b'\r' | b'\n')
                    {
                        self.boundary_bad = true;
                        return;
                    }
                    continue;
                }
                self.pos = pos;
                return;
            }
        }
    }

    /// Como `next`, pero prueba antes el léxico especializado en lo que más
    /// abunda en un contenido de trazos: números cortos, operadores de letras
    /// y corchetes de array. Ante cualquier otra forma (comentarios, cadenas,
    /// nombres, números largos, fin de un flujo) cae al léxico general, que da
    /// exactamente las mismas piezas.
    #[inline(always)]
    pub fn next_common(&mut self) -> Result<Option<Token<'a>>, Error> {
        if !B && let Some(token) = self.common_token() {
            return Ok(Some(token));
        }
        self.next()
    }

    /// La pieza siguiente si es de las comunes; si no, deja `pos` en el primer
    /// byte que no es espacio (o donde estaba) para que siga el general.
    #[inline(always)]
    fn common_token(&mut self) -> Option<Token<'a>> {
        let chunks: &'a [Vec<u8>] = self.chunks;
        let data: &'a [u8] = chunks.get(self.chunk)?;
        let mut pos = self.pos;
        while pos < data.len() && CLASS[data[pos] as usize] == WHITE {
            pos += 1;
        }
        let &first = data.get(pos)?;
        self.pos = pos;
        let offset = self.offset_base + pos as u64;
        let kind = match CLASS[first as usize] {
            NUMBER => {
                let (end, NumberScan::Exact(value)) = scan_number(data, pos) else {
                    return None;
                };
                self.pos = end;
                TokenKind::Number(value)
            }
            LETTER => {
                let mut end = pos + 1;
                while end < data.len() && !BREAK[data[end] as usize] {
                    end += 1;
                }
                self.pos = end;
                TokenKind::Keyword(&data[pos..end])
            }
            OPEN_ARRAY => {
                self.pos = pos + 1;
                TokenKind::ArrayStart
            }
            CLOSE_ARRAY => {
                self.pos = pos + 1;
                TokenKind::ArrayEnd
            }
            _ => return None,
        };
        Some(Token { kind, offset })
    }

    /// Devuelve la siguiente pieza léxica, o `None` al agotar todos los flujos.
    pub fn next(&mut self) -> Result<Option<Token<'a>>, Error> {
        self.skip_white_and_comments();
        if B && (self.boundary_bad || self.offset() >= self.limit) {
            return Ok(None);
        }
        let Some(data) = self.current_chunk() else {
            return Ok(None);
        };
        if self.pos >= data.len() {
            return Ok(None);
        }
        let allowed = if B {
            ((self.limit - self.offset_base) as usize).min(data.len())
        } else {
            data.len()
        };
        let view: &'a [u8] = &data[..allowed];
        let artificial = allowed < data.len();
        let start = self.pos;
        let offset = self.offset_base + start as u64;
        let b = view[start];
        let kind = match b {
            b'(' => {
                self.pos = start + 1;
                let inside = start + 1;
                let mut depth = 1usize;
                while self.pos < view.len() {
                    let c = view[self.pos];
                    self.pos += 1;
                    match c {
                        b'\\' => {
                            if self.pos < view.len() {
                                self.pos += 1;
                            }
                        }
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                let end = self.pos - 1;
                                return Ok(Some(Token {
                                    kind: TokenKind::Literal(&view[inside..end]),
                                    offset,
                                }));
                            }
                        }
                        _ => {}
                    }
                }
                if artificial {
                    self.boundary_bad = true;
                    return Ok(None);
                }
                return Err(syntax(offset, "cadena literal sin cerrar"));
            }
            b'<' => {
                if view.get(start + 1) == Some(&b'<') {
                    self.pos = start + 2;
                    TokenKind::DictStart
                } else {
                    self.pos = start + 1;
                    let inside = self.pos;
                    while self.pos < view.len() {
                        let c = view[self.pos];
                        if c == b'>' {
                            let end = self.pos;
                            self.pos += 1;
                            let raw = &view[inside..end];
                            for &h in raw {
                                if !is_white(h) && hex_val(h).is_none() {
                                    return Err(syntax(offset, "dígito hexadecimal no válido"));
                                }
                            }
                            return Ok(Some(Token {
                                kind: TokenKind::Hex(raw),
                                offset,
                            }));
                        }
                        self.pos += 1;
                    }
                    if artificial {
                        self.boundary_bad = true;
                        return Ok(None);
                    }
                    return Err(syntax(offset, "cadena hexadecimal sin cerrar"));
                }
            }
            b'>' => {
                if view.get(start + 1) == Some(&b'>') {
                    self.pos = start + 2;
                    TokenKind::DictEnd
                } else if artificial && start + 1 == allowed && data.get(allowed) == Some(&b'>') {
                    self.boundary_bad = true;
                    return Ok(None);
                } else {
                    return Err(syntax(offset, "signo > inesperado"));
                }
            }
            b'[' => {
                self.pos = start + 1;
                TokenKind::ArrayStart
            }
            b']' => {
                self.pos = start + 1;
                TokenKind::ArrayEnd
            }
            b')' => return Err(syntax(offset, "paréntesis de cierre inesperado")),
            b'/' => {
                self.pos = start + 1;
                let name_start = self.pos;
                while self.pos < view.len() && !BREAK[view[self.pos] as usize] {
                    self.pos += 1;
                }
                if artificial
                    && self.pos == view.len()
                    && let Some(&next) = data.get(allowed)
                    && !is_white(next)
                    && !is_delimiter(next)
                {
                    self.boundary_bad = true;
                    return Ok(None);
                }
                TokenKind::Name(&view[name_start..self.pos])
            }
            b'{' | b'}' => {
                self.pos = start + 1;
                TokenKind::Keyword(&view[start..self.pos])
            }
            _ => {
                let first = view[start];
                if first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.') {
                    let (i, scan) = scan_number(view, start);
                    if artificial
                        && i == view.len()
                        && let Some(&next) = data.get(allowed)
                        && !is_white(next)
                        && !is_delimiter(next)
                    {
                        self.boundary_bad = true;
                        return Ok(None);
                    }
                    self.pos = i;
                    let word = &view[start..i];
                    match scan {
                        NumberScan::Exact(value) => TokenKind::Number(value),
                        NumberScan::Long => match parse_number_word(word, offset)? {
                            Some(v) => TokenKind::Number(v),
                            None => TokenKind::Keyword(word),
                        },
                        NumberScan::Word => TokenKind::Keyword(word),
                    }
                } else {
                    let mut i = start;
                    while i < view.len() && !BREAK[view[i] as usize] {
                        i += 1;
                    }
                    if artificial
                        && i == view.len()
                        && let Some(&next) = data.get(allowed)
                        && !is_white(next)
                        && !is_delimiter(next)
                    {
                        self.boundary_bad = true;
                        return Ok(None);
                    }
                    self.pos = i;
                    TokenKind::Keyword(&view[start..i])
                }
            }
        };
        Ok(Some(Token { kind, offset }))
    }
}

/// Resultado de leer una pieza que empieza como número.
enum NumberScan {
    /// Número de como mucho 15 cifras, ya calculado.
    Exact(f64),
    /// Número con demasiadas cifras para el camino corto.
    Long,
    /// No es un número: se trata como palabra clave.
    Word,
}

/// Lee una pieza que empieza por cifra, signo o punto. Devuelve dónde acaba
/// y qué es. Recorre la parte entera y la decimal en bucles separados, sin
/// comprobar en cada cifra si ya pasó el punto.
#[inline(always)]
fn scan_number(view: &[u8], start: usize) -> (usize, NumberScan) {
    let mut i = start;
    let first = view[start];
    let negative = first == b'-';
    if matches!(first, b'+' | b'-') {
        i += 1;
    }
    let mut mantissa: u64 = 0;
    let int_start = i;
    while let Some(&c) = view.get(i) {
        let d = c.wrapping_sub(b'0');
        if d > 9 {
            break;
        }
        mantissa = mantissa.wrapping_mul(10).wrapping_add(u64::from(d));
        i += 1;
    }
    let int_digits = i - int_start;
    let mut frac_digits = 0usize;
    if view.get(i) == Some(&b'.') {
        i += 1;
        let frac_start = i;
        while let Some(&c) = view.get(i) {
            let d = c.wrapping_sub(b'0');
            if d > 9 {
                break;
            }
            mantissa = mantissa.wrapping_mul(10).wrapping_add(u64::from(d));
            i += 1;
        }
        frac_digits = i - frac_start;
    }
    if let Some(&c) = view.get(i)
        && !BREAK[c as usize]
    {
        i += 1;
        while i < view.len() && !BREAK[view[i] as usize] {
            i += 1;
        }
        return (i, NumberScan::Word);
    }
    let digits = int_digits + frac_digits;
    if digits == 0 {
        return (i, NumberScan::Word);
    }
    if digits > 15 {
        return (i, NumberScan::Long);
    }
    let value = if frac_digits == 0 {
        mantissa as f64
    } else {
        mantissa as f64 / POW10[frac_digits]
    };
    (i, NumberScan::Exact(if negative { -value } else { value }))
}

/// Reconoce un número PDF. El camino corto usa una mantisa entera dividida
/// entre una potencia de diez exacta; si no, delega en `str::parse`.
fn parse_number_word(word: &[u8], offset: u64) -> Result<Option<f64>, Error> {
    let mut i = 0usize;
    let mut negative = false;
    if i < word.len() && (word[i] == b'+' || word[i] == b'-') {
        negative = word[i] == b'-';
        i += 1;
    }
    let mut mantissa: u64 = 0;
    let mut total_digits: u32 = 0;
    let mut frac_digits: u32 = 0;
    let mut after_dot = false;
    let mut saw_digit = false;
    while i < word.len() {
        let b = word[i];
        match b {
            b'0'..=b'9' => {
                saw_digit = true;
                total_digits = total_digits.saturating_add(1);
                if total_digits <= 15 {
                    mantissa = mantissa * 10 + u64::from(b - b'0');
                }
                if after_dot {
                    frac_digits = frac_digits.saturating_add(1);
                }
                i += 1;
            }
            b'.' if !after_dot => {
                after_dot = true;
                i += 1;
            }
            _ => return Ok(None),
        }
    }
    if !saw_digit {
        return Ok(None);
    }
    if total_digits <= 15 && frac_digits <= 15 {
        let value = if frac_digits == 0 {
            mantissa as f64
        } else {
            mantissa as f64 / POW10[frac_digits as usize]
        };
        return Ok(Some(if negative { -value } else { value }));
    }
    let text = std::str::from_utf8(word).map_err(|_| syntax(offset, "número no válido"))?;
    let value: f64 = text
        .parse()
        .map_err(|_| syntax(offset, "número no válido"))?;
    if !value.is_finite() {
        return Err(syntax(offset, "número fuera de rango"));
    }
    Ok(Some(value))
}

/// Decodifica los escapes `#xx` de un nombre PDF.
pub fn decode_name(raw: &[u8]) -> Result<Cow<'_, [u8]>, Error> {
    if !raw.contains(&b'#') {
        return Ok(Cow::Borrowed(raw));
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        if b == b'#' {
            let h = raw.get(i + 1).copied().and_then(hex_val);
            let l = raw.get(i + 2).copied().and_then(hex_val);
            match (h, l) {
                (Some(h), Some(l)) => {
                    out.push((h << 4) | l);
                    i += 3;
                }
                _ => return Err(Error::Invalid("escape # incompleto en nombre".into())),
            }
        } else {
            out.push(b);
            i += 1;
        }
    }
    Ok(Cow::Owned(out))
}

/// Tipo de cadena literal o hexadecimal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StringKind {
    Literal,
    Hex,
}

/// Decodifica una cadena literal o hexadecimal en `out`.
pub fn decode_string(raw: &[u8], kind: StringKind, out: &mut Vec<u8>) {
    out.clear();
    match kind {
        StringKind::Literal => {
            let mut i = 0usize;
            while i < raw.len() {
                let b = raw[i];
                i += 1;
                match b {
                    b'\\' => {
                        if i >= raw.len() {
                            break;
                        }
                        let e = raw[i];
                        i += 1;
                        match e {
                            b'n' => out.push(b'\n'),
                            b'r' => out.push(b'\r'),
                            b't' => out.push(b'\t'),
                            b'b' => out.push(0x08),
                            b'f' => out.push(0x0c),
                            b'(' => out.push(b'('),
                            b')' => out.push(b')'),
                            b'\\' => out.push(b'\\'),
                            b'\n' => {}
                            b'\r' => {
                                if i < raw.len() && raw[i] == b'\n' {
                                    i += 1;
                                }
                            }
                            b'0'..=b'7' => {
                                let mut v = u32::from(e - b'0');
                                for _ in 0..2 {
                                    if i < raw.len() && (b'0'..=b'7').contains(&raw[i]) {
                                        v = v * 8 + u32::from(raw[i] - b'0');
                                        i += 1;
                                    } else {
                                        break;
                                    }
                                }
                                out.push((v & 0xff) as u8);
                            }
                            other => out.push(other),
                        }
                    }
                    b'\r' => {
                        if i < raw.len() && raw[i] == b'\n' {
                            i += 1;
                        }
                        out.push(b'\n');
                    }
                    other => out.push(other),
                }
            }
        }
        StringKind::Hex => {
            let mut high: Option<u8> = None;
            for &b in raw {
                if is_white(b) {
                    continue;
                }
                let Some(v) = hex_val(b) else {
                    continue;
                };
                match high.take() {
                    Some(h) => out.push((h << 4) | v),
                    None => high = Some(v),
                }
            }
            if let Some(h) = high {
                out.push(h << 4);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(parts: &[&[u8]]) -> Vec<Vec<u8>> {
        parts.iter().map(|p| p.to_vec()).collect()
    }

    #[test]
    fn number_bits_match_parse() {
        let texts = [
            "0",
            "-0",
            "+.5",
            "4.",
            "-.002",
            "1.23456789012345",
            "999999999999999",
            "0.000000000000001",
            "123456789012345.5",
            "-3.141592653589793",
        ];
        for text in texts {
            let c = chunks(&[text.as_bytes()]);
            let mut lex = Lexer::new(&c);
            let tok = lex.next().unwrap().unwrap();
            let expected: f64 = text.parse().unwrap();
            match tok.kind {
                TokenKind::Number(v) => assert_eq!(v.to_bits(), expected.to_bits(), "{text}"),
                other => panic!("{text} -> {other:?}"),
            }
        }
    }

    #[test]
    fn number_like_words_stay_keywords() {
        let words = ["+", "-", ".", "1.2.3", "--5", "+-1", "5-3", "1e5", "4.x"];
        for word in words {
            let c = chunks(&[word.as_bytes(), b" 7"]);
            let mut lex = Lexer::new(&c);
            let tok = lex.next().unwrap().unwrap();
            assert_eq!(tok.kind, TokenKind::Keyword(word.as_bytes()), "{word}");
            let next = lex.next().unwrap().unwrap();
            assert_eq!(next.kind, TokenKind::Number(7.0), "{word}");
        }
        let c = chunks(&[b"12345678901234567.25/x"]);
        let mut lex = Lexer::new(&c);
        let tok = lex.next().unwrap().unwrap();
        assert_eq!(tok.kind, TokenKind::Number(12345678901234567.25));
        assert_eq!(lex.next().unwrap().unwrap().kind, TokenKind::Name(b"x"));
    }

    #[test]
    fn strings_and_comments() {
        let c = chunks(&[b"(hola (mundo) \\(x\\) \\101\\n) % comentario\n <48 65 6C> /A#20B"]);
        let mut lex = Lexer::new(&c);
        let mut out = Vec::new();
        match lex.next().unwrap().unwrap().kind {
            TokenKind::Literal(raw) => decode_string(raw, StringKind::Literal, &mut out),
            other => panic!("{other:?}"),
        }
        assert_eq!(out, b"hola (mundo) (x) A\n");
        match lex.next().unwrap().unwrap().kind {
            TokenKind::Hex(raw) => decode_string(raw, StringKind::Hex, &mut out),
            other => panic!("{other:?}"),
        }
        assert_eq!(out, b"Hel");
        match lex.next().unwrap().unwrap().kind {
            TokenKind::Name(raw) => assert_eq!(decode_name(raw).unwrap().as_ref(), b"A B"),
            other => panic!("{other:?}"),
        }
        assert!(lex.next().unwrap().is_none());
    }

    /// Generador pseudoaleatorio mínimo para las pruebas.
    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    const FRAGMENTS: [&str; 40] = [
        "0",
        "-12.5",
        "+.000001545356",
        ".5",
        "4.",
        "1234567890123456.7",
        "0.0000018605500",
        "-0",
        "1.2.3",
        "--5",
        "+",
        "-",
        ".",
        "1e5",
        "7x",
        "m",
        "l",
        "S",
        "re",
        "cm",
        "q",
        "Q",
        "d",
        "w",
        "SC",
        "T*",
        "'",
        "\"",
        "[",
        "]",
        "/Name",
        "/A#20B",
        "(lit (nest) \\) )",
        "<48 65>",
        "<<",
        ">>",
        "%comment\n",
        "{",
        "}",
        "true",
    ];
    const SPACES: [&str; 6] = [" ", "\n", "\t", "\r\n", "\x0c", ""];

    fn random_content(rng: &mut XorShift) -> Vec<u8> {
        let mut text = Vec::new();
        for _ in 0..rng.below(40) {
            text.extend_from_slice(FRAGMENTS[rng.below(FRAGMENTS.len())].as_bytes());
            text.extend_from_slice(SPACES[rng.below(SPACES.len())].as_bytes());
            if rng.below(30) == 0 {
                text.push(rng.next() as u8);
            }
        }
        text
    }

    fn random_chunks(rng: &mut XorShift, text: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut rest = text;
        while !rest.is_empty() && out.len() < 4 {
            let cut = rng.below(rest.len() + 1);
            out.push(rest[..cut].to_vec());
            rest = &rest[cut..];
        }
        out.push(rest.to_vec());
        out
    }

    /// El léxico especializado da las mismas piezas, posiciones y errores que
    /// el general con contenidos al azar, partidos en flujos y recortados.
    #[test]
    fn common_lexer_matches_general() {
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        for _ in 0..20_000 {
            let mut text = random_content(&mut rng);
            if rng.below(3) == 0 {
                let len = rng.below(text.len() + 1);
                text.truncate(len);
            }
            let c = random_chunks(&mut rng, &text);
            let mut common = Lexer::new(&c);
            let mut general = Lexer::new(&c);
            for _ in 0..200 {
                let a = common.next_common();
                let b = general.next();
                assert_eq!(
                    format!("{a:?}"),
                    format!("{b:?}"),
                    "{:?}",
                    String::from_utf8_lossy(&text)
                );
                assert_eq!(common.offset(), general.offset());
                if !matches!(b, Ok(Some(_))) {
                    break;
                }
            }
        }
    }

    #[test]
    fn multiple_chunks_are_one_stream() {
        let c = chunks(&[b"1 0", b"0 1 0 0", b"cm /F Do"]);
        let mut lex = Lexer::new(&c);
        let mut words = Vec::new();
        while let Some(tok) = lex.next().unwrap() {
            words.push(tok.kind);
        }
        assert_eq!(words.len(), 9);
        assert_eq!(words[7], TokenKind::Name(b"F"));
        assert_eq!(words[8], TokenKind::Keyword(b"Do"));
    }
}
