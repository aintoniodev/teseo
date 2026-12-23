//! Léxico y objetos del PDF.

use crate::error::Error;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

/// Referencia indirecta a un objeto: número y generación.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub num: u32,
    pub r#gen: u16,
}

/// Objeto PDF ya analizado.
#[derive(Debug, Clone, PartialEq)]
pub enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Str(Arc<[u8]>),
    Name(Arc<[u8]>),
    Array(Arc<[Obj]>),
    Dict(Arc<Dict>),
    Stream(Arc<Stream>),
    Ref(ObjRef),
}

impl Obj {
    /// Valor numérico como `f64`, tanto si es entero como real.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Obj::Int(n) => Some(*n as f64),
            Obj::Real(r) => Some(*r),
            _ => None,
        }
    }

    /// Valor entero. Un real no se convierte aunque no tenga parte fraccionaria.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Obj::Int(n) => Some(*n),
            _ => None,
        }
    }

    /// Nombre sin la barra inicial.
    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Obj::Name(n) => Some(n),
            _ => None,
        }
    }

    /// Cadena de bytes sin los paréntesis.
    pub fn as_str(&self) -> Option<&[u8]> {
        match self {
            Obj::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Obj::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Obj]> {
        match self {
            Obj::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Obj::Dict(d) => Some(d),
            Obj::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    pub fn as_stream(&self) -> Option<&Stream> {
        match self {
            Obj::Stream(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_ref(&self) -> Option<ObjRef> {
        match self {
            Obj::Ref(r) => Some(*r),
            _ => None,
        }
    }
}

/// Con más claves que estas, un diccionario las busca por su índice.
const INDEX_FROM: usize = 32;

/// Diccionario PDF con las claves en orden de inserción.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dict {
    entries: Vec<(Arc<[u8]>, Obj)>,
    /// Posición de cada clave en `entries`; solo en los diccionarios grandes,
    /// donde compararlas de una en una cuesta un tiempo cuadrático.
    index: Option<HashMap<Arc<[u8]>, usize>>,
}

impl Dict {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserta o sustituye el valor de una clave.
    pub fn insert(&mut self, key: impl Into<Arc<[u8]>>, value: Obj) {
        let key = key.into();
        if let Some(at) = self.position(&key) {
            self.entries[at].1 = value;
            return;
        }
        let at = self.entries.len();
        if let Some(index) = &mut self.index {
            index.insert(key.clone(), at);
        }
        self.entries.push((key, value));
        if at == INDEX_FROM {
            let keys = self.entries.iter().enumerate();
            self.index = Some(keys.map(|(i, (k, _))| (k.clone(), i)).collect());
        }
    }

    fn position(&self, key: &[u8]) -> Option<usize> {
        match &self.index {
            Some(index) => index.get(key).copied(),
            None => self.entries.iter().position(|(k, _)| k.as_ref() == key),
        }
    }

    /// Busca una clave por sus bytes, sin barra inicial.
    pub fn get(&self, key: &[u8]) -> Option<&Obj> {
        self.position(key).map(|at| &self.entries[at].1)
    }

    /// Recorre los pares clave y valor.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &Obj)> {
        self.entries.iter().map(|(k, v)| (k.as_ref(), v))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Flujo de datos: su objeto, su diccionario y el rango de bytes dentro del
/// archivo.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    /// De él sale la clave de descifrado.
    pub id: ObjRef,
    pub dict: Dict,
    pub range: Range<u64>,
}

/// Pieza léxica del PDF.
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Str(Arc<[u8]>),
    Name(Arc<[u8]>),
    ArrayStart,
    ArrayEnd,
    DictStart,
    DictEnd,
    Keyword(Arc<[u8]>),
    Eof,
}

const MAX_DEPTH: usize = 256;

const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn syntax(offset: usize, what: &'static str) -> Error {
    Error::Syntax {
        offset: offset as u64,
        what,
    }
}

/// Analizador léxico sobre un tramo de bytes ya en memoria.
pub struct Lexer<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    /// Crea un léxico que empieza en `pos`.
    pub fn new(input: &'a [u8], pos: usize) -> Self {
        Self { input, pos }
    }

    /// Posición actual dentro de los bytes de entrada.
    pub fn pos(&self) -> usize {
        self.pos
    }

    fn skip_white_and_comments(&mut self) {
        loop {
            while self.pos < self.input.len() && is_white(self.input[self.pos]) {
                self.pos += 1;
            }
            if self.pos < self.input.len() && self.input[self.pos] == b'%' {
                self.pos += 1;
                while self.pos < self.input.len()
                    && self.input[self.pos] != b'\r'
                    && self.input[self.pos] != b'\n'
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    /// Devuelve la siguiente pieza léxica.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Token, Error> {
        self.skip_white_and_comments();
        if self.pos >= self.input.len() {
            return Ok(Token::Eof);
        }
        let start = self.pos;
        let b = self.input[self.pos];
        match b {
            b'(' => self.scan_literal(),
            b')' => Err(syntax(start, "paréntesis de cierre inesperado")),
            b'<' => {
                if self.input.get(self.pos + 1) == Some(&b'<') {
                    self.pos += 2;
                    Ok(Token::DictStart)
                } else {
                    self.scan_hex()
                }
            }
            b'>' => {
                if self.input.get(self.pos + 1) == Some(&b'>') {
                    self.pos += 2;
                    Ok(Token::DictEnd)
                } else {
                    Err(syntax(start, "signo > inesperado"))
                }
            }
            b'[' => {
                self.pos += 1;
                Ok(Token::ArrayStart)
            }
            b']' => {
                self.pos += 1;
                Ok(Token::ArrayEnd)
            }
            b'/' => self.scan_name(),
            b'{' | b'}' => {
                self.pos += 1;
                Ok(Token::Keyword(Arc::from(&self.input[start..self.pos])))
            }
            _ => {
                while self.pos < self.input.len() {
                    let c = self.input[self.pos];
                    if is_white(c) || is_delimiter(c) {
                        break;
                    }
                    self.pos += 1;
                }
                if self.pos == start {
                    return Err(syntax(start, "delimitador inesperado"));
                }
                self.classify_word(start)
            }
        }
    }

    fn classify_word(&mut self, start: usize) -> Result<Token, Error> {
        let input = self.input;
        let mut word = &input[start..self.pos];
        // `59endobj`: hay productores que se comen el blanco.
        if let Some(number) = word.strip_suffix(b"endobj")
            && number.last().is_some_and(u8::is_ascii_digit)
        {
            word = number;
            self.pos = start + number.len();
        }
        match word {
            b"true" => return Ok(Token::Bool(true)),
            b"false" => return Ok(Token::Bool(false)),
            b"null" => return Ok(Token::Null),
            _ => {}
        }
        let first = word[0];
        if (first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.'))
            && let Some(tok) = parse_number(word, start)?
        {
            return Ok(tok);
        }
        Ok(Token::Keyword(Arc::from(word)))
    }

    fn scan_literal(&mut self) -> Result<Token, Error> {
        let start = self.pos;
        self.pos += 1;
        let mut depth = 1usize;
        let mut out = Vec::new();
        while self.pos < self.input.len() {
            let b = self.input[self.pos];
            self.pos += 1;
            match b {
                b'(' => {
                    depth += 1;
                    out.push(b'(');
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(Token::Str(Arc::from(out)));
                    }
                    out.push(b')');
                }
                b'\\' => {
                    if self.pos >= self.input.len() {
                        return Err(syntax(start, "cadena sin cerrar"));
                    }
                    let e = self.input[self.pos];
                    self.pos += 1;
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
                            if self.input.get(self.pos) == Some(&b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'0'..=b'7' => {
                            let mut v = u32::from(e - b'0');
                            for _ in 0..2 {
                                match self.input.get(self.pos) {
                                    Some(&d @ b'0'..=b'7') => {
                                        v = v * 8 + u32::from(d - b'0');
                                        self.pos += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((v & 0xff) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'\r' => {
                    if self.input.get(self.pos) == Some(&b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }
        Err(syntax(start, "cadena sin cerrar"))
    }

    fn scan_hex(&mut self) -> Result<Token, Error> {
        let start = self.pos;
        self.pos += 1;
        let mut out = Vec::new();
        let mut high: Option<u8> = None;
        while self.pos < self.input.len() {
            let b = self.input[self.pos];
            self.pos += 1;
            if b == b'>' {
                if let Some(h) = high {
                    out.push(h << 4);
                }
                return Ok(Token::Str(Arc::from(out)));
            }
            if is_white(b) {
                continue;
            }
            let Some(v) = hex_val(b) else {
                return Err(syntax(self.pos - 1, "dígito hexadecimal no válido"));
            };
            match high.take() {
                Some(h) => out.push((h << 4) | v),
                None => high = Some(v),
            }
        }
        Err(syntax(start, "cadena hexadecimal sin cerrar"))
    }

    fn scan_name(&mut self) -> Result<Token, Error> {
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.input.len() {
            let b = self.input[self.pos];
            if is_white(b) || is_delimiter(b) {
                break;
            }
            self.pos += 1;
            if b == b'#' {
                let h = self.input.get(self.pos).copied().and_then(hex_val);
                let l = self.input.get(self.pos + 1).copied().and_then(hex_val);
                match (h, l) {
                    (Some(h), Some(l)) => {
                        out.push((h << 4) | l);
                        self.pos += 2;
                    }
                    _ => return Err(syntax(self.pos - 1, "escape # incompleto")),
                }
            } else {
                out.push(b);
            }
        }
        Ok(Token::Name(Arc::from(out)))
    }

    /// Analiza un objeto PDF completo en la posición actual.
    pub fn parse_object(&mut self) -> Result<Obj, Error> {
        let tok = self.next()?;
        self.parse_token(tok, 0)
    }

    fn parse_object_depth(&mut self, depth: usize) -> Result<Obj, Error> {
        let tok = self.next()?;
        self.parse_token(tok, depth)
    }

    fn parse_token(&mut self, tok: Token, depth: usize) -> Result<Obj, Error> {
        let start = self.pos;
        match tok {
            Token::Null => Ok(Obj::Null),
            Token::Bool(b) => Ok(Obj::Bool(b)),
            Token::Int(n) => self.maybe_reference(n),
            Token::Real(r) => Ok(Obj::Real(r)),
            Token::Str(s) => Ok(Obj::Str(s)),
            Token::Name(n) => Ok(Obj::Name(n)),
            Token::ArrayStart => {
                if depth >= MAX_DEPTH {
                    return Err(syntax(start, "anidamiento excesivo"));
                }
                let mut items = Vec::new();
                loop {
                    let t = self.next()?;
                    match t {
                        Token::ArrayEnd => break,
                        Token::Eof => return Err(syntax(self.pos, "array sin cerrar")),
                        t => {
                            let obj = self.parse_token(t, depth + 1)?;
                            items.push(obj);
                        }
                    }
                }
                Ok(Obj::Array(Arc::from(items)))
            }
            Token::DictStart => {
                if depth >= MAX_DEPTH {
                    return Err(syntax(start, "anidamiento excesivo"));
                }
                let mut dict = Dict::new();
                loop {
                    let key = self.next()?;
                    match key {
                        Token::DictEnd => break,
                        Token::Name(name) => {
                            let value = self.parse_object_depth(depth + 1)?;
                            dict.insert(name, value);
                        }
                        Token::Eof => return Err(syntax(self.pos, "diccionario sin cerrar")),
                        _ => return Err(syntax(start, "clave de diccionario no es nombre")),
                    }
                }
                Ok(Obj::Dict(Arc::new(dict)))
            }
            Token::Keyword(_) => Err(syntax(start, "objeto inesperado")),
            Token::ArrayEnd => Err(syntax(start, "cierre de array inesperado")),
            Token::DictEnd => Err(syntax(start, "cierre de diccionario inesperado")),
            Token::Eof => Err(syntax(self.pos, "fin de archivo inesperado")),
        }
    }

    fn maybe_reference(&mut self, num: i64) -> Result<Obj, Error> {
        let after_first = self.pos;
        if num >= 0 && num <= i64::from(u32::MAX) {
            let second = self.next();
            if let Ok(Token::Int(g)) = second {
                let third = self.next();
                if let Ok(Token::Keyword(word)) = third
                    && word.as_ref() == b"R"
                    && (0..=i64::from(u16::MAX)).contains(&g)
                {
                    return Ok(Obj::Ref(ObjRef {
                        num: num as u32,
                        r#gen: g as u16,
                    }));
                }
            }
        }
        self.pos = after_first;
        Ok(Obj::Int(num))
    }
}

/// Reconoce un número PDF y lo convierte con el mismo redondeo que `str::parse`.
fn parse_number(word: &[u8], start: usize) -> Result<Option<Token>, Error> {
    let mut i = 0usize;
    let mut negative = false;
    if word[i] == b'+' || word[i] == b'-' {
        negative = word[i] == b'-';
        i += 1;
    }
    let int_start = i;
    while i < word.len() && word[i].is_ascii_digit() {
        i += 1;
    }
    let int_end = i;
    let mut is_real = false;
    if i < word.len() && word[i] == b'.' {
        is_real = true;
        i += 1;
        while i < word.len() && word[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i != word.len() || int_end == int_start && !is_real {
        return Ok(None);
    }
    if is_real && int_end == int_start && i == int_end + 1 {
        return Ok(None);
    }
    if !is_real {
        // Hasta 18 cifras caben en un i64 sin desbordar: se suman sin pasar por
        // `str::parse`, que pesaba al leer muchos objetos pequeños.
        if int_end - int_start <= 18 {
            let magnitude = word[int_start..int_end]
                .iter()
                .fold(0i64, |acc, &digit| acc * 10 + i64::from(digit - b'0'));
            return Ok(Some(Token::Int(if negative {
                -magnitude
            } else {
                magnitude
            })));
        }
        let text = std::str::from_utf8(word).map_err(|_| syntax(start, "número no válido"))?;
        let n: i64 = text
            .parse()
            .map_err(|_| syntax(start, "entero fuera de rango"))?;
        return Ok(Some(Token::Int(n)));
    }
    let text = std::str::from_utf8(word).map_err(|_| syntax(start, "número no válido"))?;
    let value = parse_real(word, negative)
        .or_else(|| text.parse::<f64>().ok())
        .ok_or_else(|| syntax(start, "real no válido"))?;
    if !value.is_finite() {
        return Err(syntax(start, "real fuera de rango"));
    }
    Ok(Some(Token::Real(value)))
}

fn parse_real(word: &[u8], negative: bool) -> Option<f64> {
    let mut mantissa: u64 = 0;
    let mut frac_digits: u32 = 0;
    let mut after_point = false;
    for &b in word {
        match b {
            b'+' | b'-' if mantissa == 0 && !after_point => continue,
            b'.' => after_point = true,
            b'0'..=b'9' => {
                mantissa = mantissa.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
                if mantissa > (1u64 << 53) {
                    return None;
                }
                if after_point {
                    frac_digits = frac_digits.checked_add(1)?;
                }
            }
            _ => return None,
        }
    }
    if frac_digits > 22 {
        return None;
    }
    let value = if frac_digits == 0 {
        mantissa as f64
    } else {
        mantissa as f64 / POW10[frac_digits as usize]
    };
    Some(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::{Dict, Lexer, Obj, ObjRef, Token};
    use crate::error::Error;

    #[test]
    fn dictionary_and_conversions() {
        let mut d = Dict::new();
        d.insert(&b"Type"[..], Obj::Name(b"Page".to_vec().into()));
        d.insert(&b"Count"[..], Obj::Int(3));
        assert_eq!(d.get(b"Count"), Some(&Obj::Int(3)));
        assert_eq!(d.iter().count(), 2);
        assert_eq!(Obj::Int(3).as_f64(), Some(3.0));
        assert_eq!(Obj::Real(2.5).as_i64(), None);
        assert_eq!(
            Obj::Name(b"Foo".to_vec().into()).as_name(),
            Some(&b"Foo"[..])
        );
    }

    #[test]
    fn a_wide_dictionary_keeps_order_and_replaces_repeated_keys() {
        let mut d = Dict::new();
        for k in 0..200_000i64 {
            d.insert(format!("N{k}").into_bytes(), Obj::Int(k));
        }
        for k in [0, 31, 32, 33, 199_999i64] {
            d.insert(format!("N{k}").into_bytes(), Obj::Int(-k - 1));
            assert_eq!(d.get(format!("N{k}").as_bytes()), Some(&Obj::Int(-k - 1)));
        }
        assert_eq!(d.len(), 200_000);
        assert_eq!(d.get(b"N34"), Some(&Obj::Int(34)));
        assert_eq!(d.get(b"M"), None);
        let first: Vec<_> = d.iter().take(2).map(|(k, _)| k.to_vec()).collect();
        assert_eq!(first, [b"N0".to_vec(), b"N1".to_vec()]);
    }

    fn tokens(input: &[u8]) -> Vec<Token> {
        let mut lex = Lexer::new(input, 0);
        let mut out = Vec::new();
        loop {
            match lex.next().unwrap() {
                Token::Eof => break,
                t => out.push(t),
            }
        }
        out
    }

    #[test]
    fn whitespace_and_comments() {
        let t = tokens(b"  % comentario\n 1\t2%otro\r\n3");
        assert_eq!(t, vec![Token::Int(1), Token::Int(2), Token::Int(3)]);
    }

    #[test]
    fn valid_numbers() {
        let t = tokens(b"0 +.5 4. -.002 -0.0 .5 +4 -12");
        assert_eq!(t[0], Token::Int(0));
        assert_eq!(t[1], Token::Real(0.5));
        assert_eq!(t[2], Token::Real(4.0));
        let neg = match t[3] {
            Token::Real(r) => r,
            _ => panic!(),
        };
        assert_eq!(neg.to_bits(), (-0.002f64).to_bits());
        match t[4] {
            Token::Real(r) => assert_eq!(r.to_bits(), (-0.0f64).to_bits()),
            _ => panic!(),
        }
        assert_eq!(t[5], Token::Real(0.5));
        assert_eq!(t[6], Token::Int(4));
        assert_eq!(t[7], Token::Int(-12));
        assert_eq!(tokens(b"-0"), vec![Token::Int(0)]);
    }

    #[test]
    fn reals_bits_equal_parse() {
        let mut state = 0x1234_5678_9abc_def0u64;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            state
        };
        for i in 0..4000 {
            let digits = 1 + (next() % 19) as usize;
            let mut text = String::new();
            if next() & 1 == 0 {
                text.push('-');
            } else if next() % 3 == 0 {
                text.push('+');
            }
            let point = (next() as usize) % (digits + 1);
            for d in 0..digits {
                if d == point {
                    text.push('.');
                }
                let digit = if d == 0 && next() % 5 == 0 {
                    0
                } else {
                    (next() % 10) as u8
                };
                text.push(char::from(b'0' + digit));
            }
            if point == digits {
                text.push('.');
            }
            let expected: f64 = text.parse().unwrap();
            let got = tokens(text.as_bytes());
            assert_eq!(got.len(), 1, "caso {i}: {text}");
            match got[0] {
                Token::Real(r) => {
                    assert_eq!(r.to_bits(), expected.to_bits(), "caso {i}: {text}")
                }
                Token::Int(n) => {
                    assert_eq!((n as f64).to_bits(), expected.to_bits(), "caso {i}: {text}")
                }
                ref other => panic!("caso {i}: {text} -> {other:?}"),
            }
        }
    }

    #[test]
    fn literal_strings() {
        let t = tokens(b"(hola (mundo) \\(x\\) \\101\\n\\\r\nfin)");
        assert_eq!(
            t,
            vec![Token::Str(b"hola (mundo) (x) A\nfin".to_vec().into())]
        );
        let t = tokens(b"(a\r\nb\rc)");
        assert_eq!(t, vec![Token::Str(b"a\nb\nc".to_vec().into())]);
        let t = tokens(b"(\\000\\377\\8)");
        assert_eq!(t, vec![Token::Str(vec![0, 255, b'8'].into())]);
        let mut lex = Lexer::new(b"(sin cerrar", 0);
        assert!(matches!(lex.next(), Err(Error::Syntax { .. })));
    }

    #[test]
    fn hex_strings() {
        let t = tokens(b"<48 65 6C 6C 6f> <> <4>");
        assert_eq!(t[0], Token::Str(b"Hello".to_vec().into()));
        assert_eq!(t[1], Token::Str(Vec::new().into()));
        assert_eq!(t[2], Token::Str(vec![0x40].into()));
        let mut lex = Lexer::new(b"<4g>", 0);
        assert!(lex.next().is_err());
    }

    #[test]
    fn names_with_escapes() {
        let t = tokens(b"/Name /A#20B /");
        assert_eq!(t[0], Token::Name(b"Name".to_vec().into()));
        assert_eq!(t[1], Token::Name(b"A B".to_vec().into()));
        assert_eq!(t[2], Token::Name(Vec::new().into()));
        let mut lex = Lexer::new(b"/A#2", 0);
        assert!(lex.next().is_err());
    }

    #[test]
    fn arrays_dictionaries_and_references() {
        let mut lex = Lexer::new(b"[1 2 0 R << /A (x) /B true /C null >> 3.5]", 0);
        let obj = lex.parse_object().unwrap();
        let arr = obj.as_array().unwrap();
        assert_eq!(arr.len(), 4);
        assert_eq!(arr[0], Obj::Int(1));
        assert_eq!(arr[1], Obj::Ref(ObjRef { num: 2, r#gen: 0 }));
        assert_eq!(arr[3], Obj::Real(3.5));
        let dict = arr[2].as_dict().unwrap();
        assert_eq!(dict.get(b"A").unwrap().as_str(), Some(&b"x"[..]));
        assert_eq!(dict.get(b"B").and_then(Obj::as_bool), Some(true));
        assert_eq!(dict.get(b"C"), Some(&Obj::Null));
    }

    #[test]
    fn reference_only_with_three_tokens() {
        let mut lex = Lexer::new(b"1 0 obj", 0);
        assert_eq!(lex.parse_object().unwrap(), Obj::Int(1));
        assert_eq!(lex.next().unwrap(), Token::Int(0));
        assert_eq!(lex.next().unwrap(), Token::Keyword(b"obj".to_vec().into()));
        let mut lex = Lexer::new(b"[1 0 1]", 0);
        let obj = lex.parse_object().unwrap();
        assert_eq!(obj.as_array().unwrap().len(), 3);
    }

    #[test]
    fn nesting_limit() {
        let mut ok = vec![b'['; 256];
        ok.extend(vec![b']'; 256]);
        let mut lex = Lexer::new(&ok, 0);
        assert!(lex.parse_object().is_ok());
        let mut bad = vec![b'['; 301];
        bad.extend(vec![b']'; 301]);
        let mut lex = Lexer::new(&bad, 0);
        assert!(matches!(lex.parse_object(), Err(Error::Syntax { .. })));
    }

    #[test]
    fn words_are_operators() {
        let t = tokens(b"q 1 0 0 1 0 0 cm /X Do Q --5");
        assert_eq!(t[0], Token::Keyword(b"q".to_vec().into()));
        assert_eq!(t[10], Token::Keyword(b"Q".to_vec().into()));
        assert_eq!(t[11], Token::Keyword(b"--5".to_vec().into()));
    }

    #[test]
    fn integer_out_of_range_is_error() {
        let mut lex = Lexer::new(b"999999999999999999999999999999", 0);
        assert!(lex.next().is_err());
    }
}
