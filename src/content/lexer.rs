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

/// Pieza del léxico rápido de tramos numéricos y de texto.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FastToken<'a> {
    Number(f64),
    Name(&'a [u8]),
    Literal(&'a [u8]),
    Keyword(&'a [u8]),
}

/// Lee la siguiente pieza de un tramo rápido. Solo salta blancos; cualquier
/// pieza que no sea un número corto, un nombre, una cadena literal o una
/// palabra deja el cursor intacto y devuelve `None` para volver al léxico
/// general, que conserva los errores y los casos raros.
pub fn fast_token<'a>(data: &'a [u8], pos: usize) -> Option<(usize, FastToken<'a>)> {
    let len = data.len();
    let mut p = pos;
    while p < len && is_white(data[p]) {
        p += 1;
    }
    if p >= len {
        return None;
    }
    let b = data[p];
    if b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.') {
        let (end, value) = fast_number(data, p)?;
        return Some((end, FastToken::Number(value)));
    }
    if b == b'/' {
        let start = p + 1;
        let mut e = start;
        while e < len && !BREAK[data[e] as usize] {
            e += 1;
        }
        return Some((e, FastToken::Name(&data[start..e])));
    }
    if b == b'(' {
        let inside = p + 1;
        let mut e = inside;
        let mut depth = 1usize;
        while e < len {
            let c = data[e];
            e += 1;
            match c {
                b'\\' => {
                    if e < len {
                        e += 1;
                    }
                }
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((e, FastToken::Literal(&data[inside..e - 1])));
                    }
                }
                _ => {}
            }
        }
        return None;
    }
    if BREAK[b as usize] {
        return None;
    }
    let start = p;
    while p < len && !BREAK[data[p] as usize] {
        p += 1;
    }
    Some((p, FastToken::Keyword(&data[start..p])))
}

/// Número PDF del camino corto: mismo redondeo que `single_number` y `None`
/// si tiene más de 15 dígitos o caracteres que obliguen al camino general.
fn fast_number(data: &[u8], start: usize) -> Option<(usize, f64)> {
    let len = data.len();
    let first = data[start];
    let mut i = start;
    let mut negative = false;
    let mut saw_digit = false;
    let mut after_dot = false;
    let mut mantissa: u64 = 0;
    let mut total_digits: u32 = 0;
    let mut frac_digits: u32 = 0;
    if matches!(first, b'+' | b'-') {
        negative = first == b'-';
        i += 1;
    }
    while i < len {
        let c = data[i];
        if c.wrapping_sub(b'0') <= 9 {
            saw_digit = true;
            total_digits += 1;
            if total_digits > 15 {
                return None;
            }
            mantissa = mantissa * 10 + u64::from(c - b'0');
            if after_dot {
                frac_digits += 1;
                if frac_digits > 15 {
                    return None;
                }
            }
        } else if c == b'.' && !after_dot {
            after_dot = true;
        } else if BREAK[c as usize] {
            break;
        } else {
            return None;
        }
        i += 1;
    }
    if !saw_digit {
        return None;
    }
    let value = if frac_digits == 0 {
        mantissa as f64
    } else {
        mantissa as f64 / POW10[frac_digits as usize]
    };
    Some((i, if negative { -value } else { value }))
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

impl<'a, const B: bool> Lexer<'a, B> {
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
    /// Acceso al flujo único para el intérprete especializado; `None` si hay
    /// varios flujos o un límite artificial que el camino rápido no respeta.
    pub fn fast_cursor(&self) -> Option<(&'a [u8], usize)> {
        if self.chunks.len() != 1 || self.offset_base != 0 {
            return None;
        }
        if B && (self.limit < self.total_len || self.boundary_bad) {
            return None;
        }
        Some((self.chunks[0].as_slice(), self.pos))
    }

    pub fn set_fast_pos(&mut self, pos: usize) {
        self.pos = pos;
    }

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

    /// Devuelve la siguiente pieza léxica, o `None` al agotar todos los flujos.
    pub fn next(&mut self) -> Result<Option<Token<'a>>, Error> {
        if !B && self.chunks.len() == 1 {
            return self.next_single();
        }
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
                    let mut i = start;
                    let mut negative = false;
                    let mut saw_digit = false;
                    let mut after_dot = false;
                    let mut mantissa: u64 = 0;
                    let mut total_digits: u32 = 0;
                    let mut frac_digits: u32 = 0;
                    let mut numeric = true;
                    if matches!(first, b'+' | b'-') {
                        negative = first == b'-';
                        i += 1;
                    }
                    while i < view.len() {
                        let c = view[i];
                        if c.wrapping_sub(b'0') <= 9 {
                            saw_digit = true;
                            total_digits = total_digits.saturating_add(1);
                            if total_digits <= 15 {
                                mantissa = mantissa * 10 + u64::from(c - b'0');
                            }
                            if after_dot {
                                frac_digits = frac_digits.saturating_add(1);
                            }
                        } else if c == b'.' && !after_dot {
                            after_dot = true;
                        } else if BREAK[c as usize] {
                            break;
                        } else {
                            numeric = false;
                            i += 1;
                            while i < view.len() && !BREAK[view[i] as usize] {
                                i += 1;
                            }
                            break;
                        }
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
                    let word = &view[start..i];
                    if numeric && saw_digit {
                        if total_digits <= 15 && frac_digits <= 15 {
                            let value = if frac_digits == 0 {
                                mantissa as f64
                            } else {
                                mantissa as f64 / POW10[frac_digits as usize]
                            };
                            TokenKind::Number(if negative { -value } else { value })
                        } else if let Some(v) = parse_number_word(word, offset)? {
                            TokenKind::Number(v)
                        } else {
                            TokenKind::Keyword(word)
                        }
                    } else {
                        TokenKind::Keyword(word)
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

    /// Camino rápido para un único flujo contiguo, sin límites artificiales.
    fn next_single(&mut self) -> Result<Option<Token<'a>>, Error> {
        let data: &'a [u8] = self.chunks.first().map(Vec::as_slice).unwrap_or(&[]);
        let start = skip_single_white(data, self.pos);
        if start >= data.len() {
            self.pos = start;
            return Ok(None);
        }
        let offset = self.offset_base + start as u64;
        let (pos, kind) = single_token(data, start, offset)?;
        self.pos = pos;
        Ok(Some(Token { kind, offset }))
    }
}

/// Salta blancos y comentarios de un único flujo.
fn skip_single_white(data: &[u8], mut pos: usize) -> usize {
    let len = data.len();
    loop {
        while pos < len && is_white(data[pos]) {
            pos += 1;
        }
        if pos < len && data[pos] == b'%' {
            pos += 1;
            while pos < len && data[pos] != b'\r' && data[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        return pos;
    }
}

/// Lee la pieza que empieza en `start` dentro de un único flujo.
fn single_token(data: &[u8], start: usize, offset: u64) -> Result<(usize, TokenKind<'_>), Error> {
    match data[start] {
        b'(' => single_literal(data, start, offset),
        b'<' => single_hex(data, start, offset),
        b'>' => {
            if data.get(start + 1) == Some(&b'>') {
                Ok((start + 2, TokenKind::DictEnd))
            } else {
                Err(syntax(offset, "signo > inesperado"))
            }
        }
        b'[' => Ok((start + 1, TokenKind::ArrayStart)),
        b']' => Ok((start + 1, TokenKind::ArrayEnd)),
        b')' => Err(syntax(offset, "paréntesis de cierre inesperado")),
        b'/' => Ok(single_name(data, start)),
        b'{' | b'}' => Ok((start + 1, TokenKind::Keyword(&data[start..start + 1]))),
        b => {
            if b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.') {
                single_number(data, start, offset)
            } else {
                Ok(single_keyword(data, start))
            }
        }
    }
}

fn single_literal(data: &[u8], start: usize, offset: u64) -> Result<(usize, TokenKind<'_>), Error> {
    let len = data.len();
    let inside = start + 1;
    let mut pos = inside;
    let mut depth = 1usize;
    while pos < len {
        let c = data[pos];
        pos += 1;
        match c {
            b'\\' => {
                if pos < len {
                    pos += 1;
                }
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok((pos, TokenKind::Literal(&data[inside..pos - 1])));
                }
            }
            _ => {}
        }
    }
    Err(syntax(offset, "cadena literal sin cerrar"))
}

fn single_hex(data: &[u8], start: usize, offset: u64) -> Result<(usize, TokenKind<'_>), Error> {
    if data.get(start + 1) == Some(&b'<') {
        return Ok((start + 2, TokenKind::DictStart));
    }
    let len = data.len();
    let inside = start + 1;
    let mut pos = inside;
    while pos < len {
        if data[pos] == b'>' {
            let raw = &data[inside..pos];
            for &h in raw {
                if !is_white(h) && hex_val(h).is_none() {
                    return Err(syntax(offset, "dígito hexadecimal no válido"));
                }
            }
            return Ok((pos + 1, TokenKind::Hex(raw)));
        }
        pos += 1;
    }
    Err(syntax(offset, "cadena hexadecimal sin cerrar"))
}

fn single_name(data: &[u8], start: usize) -> (usize, TokenKind<'_>) {
    let name_start = start + 1;
    let mut pos = name_start;
    while pos < data.len() && !BREAK[data[pos] as usize] {
        pos += 1;
    }
    (pos, TokenKind::Name(&data[name_start..pos]))
}

/// Lee un número o una palabra que empieza por signo, punto o dígito.
fn single_number(data: &[u8], start: usize, offset: u64) -> Result<(usize, TokenKind<'_>), Error> {
    let len = data.len();
    let first = data[start];
    let mut i = start;
    let mut negative = false;
    let mut saw_digit = false;
    let mut after_dot = false;
    let mut mantissa: u64 = 0;
    let mut total_digits: u32 = 0;
    let mut frac_digits: u32 = 0;
    let mut numeric = true;
    if matches!(first, b'+' | b'-') {
        negative = first == b'-';
        i += 1;
    }
    while i < len {
        let c = data[i];
        if c.wrapping_sub(b'0') <= 9 {
            saw_digit = true;
            total_digits = total_digits.saturating_add(1);
            if total_digits <= 15 {
                mantissa = mantissa * 10 + u64::from(c - b'0');
            }
            if after_dot {
                frac_digits = frac_digits.saturating_add(1);
            }
        } else if c == b'.' && !after_dot {
            after_dot = true;
        } else if BREAK[c as usize] {
            break;
        } else {
            numeric = false;
            i += 1;
            while i < len && !BREAK[data[i] as usize] {
                i += 1;
            }
            break;
        }
        i += 1;
    }
    let word = &data[start..i];
    if !numeric || !saw_digit {
        return Ok((i, TokenKind::Keyword(word)));
    }
    if total_digits <= 15 && frac_digits <= 15 {
        let value = if frac_digits == 0 {
            mantissa as f64
        } else {
            mantissa as f64 / POW10[frac_digits as usize]
        };
        let value = if negative { -value } else { value };
        return Ok((i, TokenKind::Number(value)));
    }
    if let Some(v) = parse_number_word(word, offset)? {
        Ok((i, TokenKind::Number(v)))
    } else {
        Ok((i, TokenKind::Keyword(word)))
    }
}

fn single_keyword(data: &[u8], start: usize) -> (usize, TokenKind<'_>) {
    let mut i = start;
    while i < data.len() && !BREAK[data[i] as usize] {
        i += 1;
    }
    (i, TokenKind::Keyword(&data[start..i]))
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

    fn same_tokens(single_data: &[u8], general_chunks: &[Vec<u8>], start: u64, end: u64) {
        let owned = single_data.to_vec();
        let mut fast = Lexer::new(std::slice::from_ref(&owned));
        let mut general = Lexer::<true>::new_range(general_chunks, start, end);
        loop {
            let a = fast.next();
            let b = general.next();
            match (a, b) {
                (Ok(Some(ta)), Ok(Some(tb))) => {
                    assert_eq!(ta.kind, tb.kind, "pieza distinta");
                    assert_eq!(ta.offset, tb.offset, "desplazamiento distinto");
                    assert!(!general.boundary_bad());
                }
                (Ok(None), Ok(None)) => return,
                (Err(ea), Err(eb)) => {
                    assert_eq!(format!("{ea:?}"), format!("{eb:?}"), "error distinto");
                    return;
                }
                (a, b) => panic!("final distinto: {a:?} frente a {b:?}"),
            }
        }
    }

    #[test]
    fn single_and_general_lexers_agree_on_random_content() {
        let fixed: &[&[u8]] = &[
            b"1234567890123456789012345 +.5 -. 1.2.3 0.5 -.002 1.23456789012345",
            b"% comment\n1 2 (a \\(b\\) (c) \\101) <48 65 6C> << /A#20B >> >",
            b"[[1 2] 3] <</K 4>> true false null /Name%x\n42",
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let alphabet = b"0123456789+-.()<>[]{}/% \t\r\nabcdefABCDEF#\\";
        for round in 0..400 {
            let case: Vec<u8> = if round < fixed.len() {
                fixed[round].to_vec()
            } else {
                let len = (next() % 120) as usize + 1;
                (0..len)
                    .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                    .collect()
            };
            let one = vec![case.clone()];
            same_tokens(&case, &one, 0, case.len() as u64);
        }
    }
}
