//! Léxico de un bloque ya cortado para el intérprete directo.
//!
//! Lee los mismos números que `content::lexer` (mantisa entera entre potencia
//! de diez exacta, o `str::parse` si hay más de quince cifras), de modo que
//! los puntos salen idénticos bit a bit a los del intérprete general.

use crate::content::lexer::StringKind;
use crate::digits::swar_digits;

const POW10: [f64; 16] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

const fn class_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let white = b"\x00\t\n\x0c\r ";
    let mut i = 0;
    while i < white.len() {
        table[white[i] as usize] = WHITE;
        i += 1;
    }
    let delims = b"()<>[]{}/%";
    let mut i = 0;
    while i < delims.len() {
        table[delims[i] as usize] = DELIM;
        i += 1;
    }
    table
}

const WHITE: u8 = 1;
const DELIM: u8 = 2;
static CLASS: [u8; 256] = class_table();

#[inline(always)]
fn breaks(b: u8) -> bool {
    CLASS[b as usize] != 0
}

/// Pieza léxica de un bloque.
#[derive(Clone, Copy)]
pub(super) enum Tok<'a> {
    Num(f64),
    Name(&'a [u8]),
    Str(&'a [u8], StringKind),
    ArrayStart,
    ArrayEnd,
    Word(&'a [u8]),
    End,
}

/// Algo que el intérprete directo no sabe leer: el bloque va por otro camino.
#[derive(Debug)]
pub(super) struct Unreadable;

pub(super) struct Scanner<'a> {
    data: &'a [u8],
    pos: usize,
    /// El último comentario llegó al final del bloque sin salto de línea.
    pub(super) open_comment: bool,
}

impl<'a> Scanner<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            open_comment: false,
        }
    }

    #[inline(always)]
    fn skip_blank(&mut self) {
        let data = self.data;
        let mut pos = self.pos;
        while pos < data.len() {
            let b = data[pos];
            if CLASS[b as usize] == WHITE {
                pos += 1;
            } else if b == b'%' {
                while pos < data.len() && !matches!(data[pos], b'\r' | b'\n') {
                    pos += 1;
                }
                self.open_comment = pos >= data.len();
            } else {
                break;
            }
        }
        self.pos = pos;
    }

    /// Si tras un único blanco viene un número, lo lee sin pasar por el
    /// reparto general: es el caso de casi todos los operandos.
    #[inline(always)]
    pub(super) fn next_number(&mut self) -> Option<f64> {
        let data = self.data;
        let &[blank, first] = data.get(self.pos..)?.first_chunk::<2>()?;
        if CLASS[blank as usize] != WHITE || !first.is_ascii_digit() {
            return None;
        }
        let (end, value) = scan_number(data, self.pos + 1);
        let value = value?;
        self.pos = end;
        Some(value)
    }

    /// Lee entero un tramo `l`, `c`, `v` o `y` si es lo que sigue y devuelve
    /// su operador, con los operandos al principio de `args`. Si no, no
    /// avanza.
    #[inline(always)]
    pub(super) fn next_segment(&mut self, args: &mut [f64; 6]) -> Option<u8> {
        let mark = self.pos;
        let mut count = 0;
        while count < args.len()
            && let Some(v) = self.next_number()
        {
            args[count] = v;
            count += 1;
        }
        if let Some(&[blank, op]) = self.data.get(self.pos..).and_then(|d| d.first_chunk())
            && matches!((op, count), (b'l', 2) | (b'v' | b'y', 4) | (b'c', 6))
            && CLASS[blank as usize] == WHITE
            && self.data.get(self.pos + 2).is_none_or(|&c| breaks(c))
        {
            self.pos += 2;
            return Some(op);
        }
        self.pos = mark;
        None
    }

    /// Siguiente pieza, o `Tok::End` al acabar el bloque.
    #[inline(always)]
    pub(super) fn next(&mut self) -> Result<Tok<'a>, Unreadable> {
        self.skip_blank();
        let data = self.data;
        let start = self.pos;
        let Some(&b) = data.get(start) else {
            return Ok(Tok::End);
        };
        if b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.') {
            let (end, value) = scan_number(data, start);
            self.pos = end;
            return Ok(match value {
                Some(v) => Tok::Num(v),
                None => Tok::Word(&data[start..end]),
            });
        }
        match b {
            b'/' => {
                let end = word_end(data, start + 1);
                self.pos = end;
                Ok(Tok::Name(&data[start + 1..end]))
            }
            b'(' => self.literal(start),
            b'<' => self.hex(start),
            b'[' => {
                self.pos = start + 1;
                Ok(Tok::ArrayStart)
            }
            b']' => {
                self.pos = start + 1;
                Ok(Tok::ArrayEnd)
            }
            b')' | b'>' | b'{' | b'}' => Err(Unreadable),
            _ => {
                let end = word_end(data, start);
                self.pos = end;
                Ok(Tok::Word(&data[start..end]))
            }
        }
    }

    fn literal(&mut self, start: usize) -> Result<Tok<'a>, Unreadable> {
        let data = self.data;
        let mut pos = start + 1;
        let mut depth = 1usize;
        while pos < data.len() {
            let c = data[pos];
            pos += 1;
            match c {
                b'\\' => pos += 1,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        self.pos = pos;
                        return Ok(Tok::Str(&data[start + 1..pos - 1], StringKind::Literal));
                    }
                }
                _ => {}
            }
        }
        Err(Unreadable)
    }

    fn hex(&mut self, start: usize) -> Result<Tok<'a>, Unreadable> {
        let data = self.data;
        if data.get(start + 1) == Some(&b'<') {
            // Diccionario en línea (BDC, BI): no se lee aquí.
            return Err(Unreadable);
        }
        let inside = start + 1;
        let mut pos = inside;
        while pos < data.len() {
            let c = data[pos];
            if c == b'>' {
                self.pos = pos + 1;
                return Ok(Tok::Str(&data[inside..pos], StringKind::Hex));
            }
            if CLASS[c as usize] != WHITE && !c.is_ascii_hexdigit() {
                return Err(Unreadable);
            }
            pos += 1;
        }
        Err(Unreadable)
    }
}

#[inline(always)]
fn word_end(data: &[u8], mut pos: usize) -> usize {
    while pos < data.len() && !breaks(data[pos]) {
        pos += 1;
    }
    pos
}

const POW10_INT: [u64; 8] = [1, 10, 100, 1_000, 10_000, 100_000, 1_000_000, 10_000_000];

/// Lee las cifras desde `i`: devuelve dónde acaban y suma su valor a
/// `mantissa` (con desbordamiento silencioso, como el léxico general; con más
/// de quince cifras el valor se recalcula aparte).
#[inline(always)]
fn read_digits(data: &[u8], mut i: usize, mantissa: &mut u64) -> usize {
    // De ocho en ocho mientras quepan en la palabra; las tiradas de ocho o más
    // cifras y el final del bloque las acaba el bucle byte a byte.
    if let Some((value, count)) = data.get(i..i + 8).and_then(swar_digits) {
        *mantissa = mantissa.wrapping_mul(POW10_INT[count]).wrapping_add(value);
        return i + count;
    }
    while let Some(&c) = data.get(i) {
        let d = c.wrapping_sub(b'0');
        if d > 9 {
            break;
        }
        *mantissa = mantissa.wrapping_mul(10).wrapping_add(u64::from(d));
        i += 1;
    }
    i
}

/// Lee una pieza que empieza por cifra, signo o punto: su final y su valor,
/// o `None` si no es un número y se trata como palabra.
#[inline(always)]
fn scan_number(data: &[u8], start: usize) -> (usize, Option<f64>) {
    let mut i = start;
    let negative = data[start] == b'-';
    if matches!(data[start], b'+' | b'-') {
        i += 1;
    }
    let mut mantissa: u64 = 0;
    let int_start = i;
    i = read_digits(data, i, &mut mantissa);
    let int_digits = i - int_start;
    let mut frac_digits = 0usize;
    if data.get(i) == Some(&b'.') {
        i += 1;
        let frac_start = i;
        i = read_digits(data, i, &mut mantissa);
        frac_digits = i - frac_start;
    }
    if data.get(i).is_some_and(|&c| !breaks(c)) {
        return (word_end(data, i), None);
    }
    let digits = int_digits + frac_digits;
    if digits == 0 {
        return (i, None);
    }
    if digits > 15 {
        return (i, long_number(&data[start..i]));
    }
    let value = if frac_digits == 0 {
        mantissa as f64
    } else {
        mantissa as f64 / POW10[frac_digits]
    };
    (i, Some(if negative { -value } else { value }))
}

/// Número de más de quince cifras, leído como el léxico general.
fn long_number(word: &[u8]) -> Option<f64> {
    let (negative, digits) = match word.first() {
        Some(b'-') => (true, &word[1..]),
        Some(b'+') => (false, &word[1..]),
        _ => (false, word),
    };
    let mut mantissa: u64 = 0;
    let mut total: u32 = 0;
    let mut frac: u32 = 0;
    let mut after_dot = false;
    for &b in digits {
        if b == b'.' {
            after_dot = true;
            continue;
        }
        total = total.saturating_add(1);
        if total <= 15 {
            mantissa = mantissa * 10 + u64::from(b - b'0');
        }
        if after_dot {
            frac = frac.saturating_add(1);
        }
    }
    if total <= 15 && frac <= 15 {
        let value = if frac == 0 {
            mantissa as f64
        } else {
            mantissa as f64 / POW10[frac as usize]
        };
        return Some(if negative { -value } else { value });
    }
    let value: f64 = std::str::from_utf8(word).ok()?.parse().ok()?;
    value.is_finite().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(text: &[u8]) -> Vec<f64> {
        let mut scanner = Scanner::new(text);
        let mut out = Vec::new();
        while let Ok(tok) = scanner.next() {
            match tok {
                Tok::Num(v) => out.push(v),
                Tok::End => break,
                _ => {}
            }
        }
        out
    }

    /// Cifras de todas las longitudes, también pegadas al final del bloque:
    /// la palabra de ocho bytes no puede leer de más ni de menos.
    #[test]
    fn digit_runs_of_every_length_match_the_general_lexer() {
        let digits = "1234567890123456789";
        let mut text = String::new();
        for whole in 0..=18 {
            for fraction in 0..=18 {
                let (a, b) = (&digits[..whole], &digits[..fraction]);
                text.push_str(&format!("{a}.{b} -{a} "));
            }
        }
        for end in [0, 1, 7, 8, 9, 15] {
            let mut bytes = text.clone().into_bytes();
            bytes.extend_from_slice(&digits.as_bytes()[..end]);
            let mut general = crate::content::lexer::Lexer::new(std::slice::from_ref(&bytes));
            let mut expected = Vec::new();
            while let Ok(Some(tok)) = general.next() {
                if let crate::content::lexer::TokenKind::Number(v) = tok.kind {
                    expected.push(v.to_bits());
                }
            }
            let got: Vec<u64> = numbers(&bytes).iter().map(|v| v.to_bits()).collect();
            assert_eq!(got, expected, "cola de {end} cifras");
        }
    }

    #[test]
    fn numbers_match_general_lexer() {
        let text = b"1 -2.5 +.75 0.000001 123456789012.3456789 7. 14400.0000 -0 %c 9\n3";
        let chunks = vec![text.to_vec()];
        let mut general = crate::content::lexer::Lexer::new(&chunks);
        let mut expected = Vec::new();
        while let Ok(Some(tok)) = general.next() {
            if let crate::content::lexer::TokenKind::Number(v) = tok.kind {
                expected.push(v.to_bits());
            }
        }
        let got: Vec<u64> = numbers(text).iter().map(|v| v.to_bits()).collect();
        assert_eq!(got, expected);
    }

    /// Los atajos leen lo mismo que `next`, o no avanzan.
    #[test]
    fn shortcuts_match_next() {
        const PIECES: [&str; 22] = [
            "1",
            "23.5",
            "-4",
            ".5",
            "7.",
            "123456789.1234567",
            "1.2.3",
            "5x",
            "l",
            "ll",
            "m",
            "h",
            " ",
            " ",
            " ",
            "\n",
            "\r\n",
            "%l 1 2 l\n",
            "/N",
            "[",
            "]",
            "(s)",
        ];
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..below(40) {
                text.push_str(PIECES[below(PIECES.len())]);
                if below(2) == 0 {
                    text.push(' ');
                }
            }
            let mut plain = Scanner::new(text.as_bytes());
            let mut quick = Scanner::new(text.as_bytes());
            loop {
                let mut args = [0.0; 6];
                if below(2) == 0
                    && let Some(op) = quick.next_segment(&mut args)
                {
                    let count = match op {
                        b'l' => 2,
                        b'c' => 6,
                        _ => 4,
                    };
                    for &x in &args[..count] {
                        assert!(
                            matches!(plain.next(), Ok(Tok::Num(v)) if v == x),
                            "{text:?}"
                        );
                    }
                    assert!(
                        matches!(plain.next(), Ok(Tok::Word(w)) if w == [op]),
                        "{text:?}"
                    );
                } else if below(2) == 0
                    && let Some(x) = quick.next_number()
                {
                    assert!(
                        matches!(plain.next(), Ok(Tok::Num(v)) if v == x),
                        "{text:?}"
                    );
                } else {
                    let (a, b) = (quick.next(), plain.next());
                    assert_eq!(describe(&a), describe(&b), "{text:?}");
                    if matches!(a, Ok(Tok::End) | Err(_)) {
                        break;
                    }
                }
                assert!(quick.pos >= plain.pos, "{text:?}");
            }
        }
    }

    fn describe(tok: &Result<Tok<'_>, Unreadable>) -> String {
        match tok {
            Ok(Tok::Num(v)) => format!("n{}", v.to_bits()),
            Ok(Tok::Name(s)) => format!("/{s:?}"),
            Ok(Tok::Str(s, _)) => format!("s{s:?}"),
            Ok(Tok::Word(s)) => format!("w{s:?}"),
            Ok(Tok::ArrayStart) => "[".into(),
            Ok(Tok::ArrayEnd) => "]".into(),
            Ok(Tok::End) => "fin".into(),
            Err(_) => "ilegible".into(),
        }
    }

    #[test]
    fn words_strings_and_names() {
        let mut scanner = Scanner::new(b"/F1 12 Tf (a\\)b) Tj <414> 1.2.3 [(x) -5]TJ");
        let mut words = Vec::new();
        while let Ok(tok) = scanner.next() {
            match tok {
                Tok::Word(w) => words.push(w.to_vec()),
                Tok::End => break,
                _ => {}
            }
        }
        assert_eq!(
            words,
            vec![
                b"Tf".to_vec(),
                b"Tj".to_vec(),
                b"1.2.3".to_vec(),
                b"TJ".to_vec()
            ]
        );
    }
}
