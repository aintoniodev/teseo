//! Cortes seguros del contenido en bloques.
//!
//! Un bloque solo puede acabar tras un operador que esté fuera de cadenas,
//! comentarios y datos en línea: cortado dentro, el bloque siguiente se leería
//! como operadores sueltos. Para el lector general se sigue la sintaxis desde
//! el principio de cada bloque, saltando de un byte especial al siguiente. El
//! intérprete directo se ahorra ese recorrido en el hilo que infla: ya lee
//! cada bloque entero y abandona el que acaba dentro de algo.

const fn break_table() -> [bool; 256] {
    let mut table = [false; 256];
    let breaks = b"\x00\t\n\x0c\r ()<>[]{}/%";
    let mut i = 0;
    while i < breaks.len() {
        table[breaks[i] as usize] = true;
        i += 1;
    }
    table
}

static BREAK: [bool; 256] = break_table();

/// Operadores tras los que se puede cerrar un bloque sin dejar texto abierto
/// ni operandos colgando. Se evitan a propósito los de texto (`BT`, `Tf`,
/// `Td`, `Tj`...) salvo `ET`, y `q`/`Q`, `W`/`W*`, `Do` y `sh`.
fn safe_operator(token: &[u8]) -> bool {
    matches!(
        token,
        b"ET"
            | b"re"
            | b"l"
            | b"m"
            | b"h"
            | b"c"
            | b"v"
            | b"y"
            | b"S"
            | b"s"
            | b"f"
            | b"F"
            | b"B"
            | b"b"
            | b"n"
            | b"rg"
            | b"RG"
            | b"g"
            | b"G"
            | b"k"
            | b"K"
            | b"w"
            | b"J"
            | b"j"
            | b"M"
            | b"d"
    )
}

/// Busca el final de un operador seguro a partir de `start`, sin mirar si cae
/// dentro de una cadena. Los tokens se leen completos; si el último queda
/// cortado por el fin del búfer se espera a más bytes.
fn find_operator(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    let mut i = start.min(len);
    while i < len && !BREAK[bytes[i] as usize] {
        i += 1;
    }
    loop {
        while i < len && BREAK[bytes[i] as usize] {
            i += 1;
        }
        if i >= len {
            return None;
        }
        let begin = i;
        while i < len && !BREAK[bytes[i] as usize] {
            i += 1;
        }
        if i >= len {
            return None;
        }
        if safe_operator(&bytes[begin..i]) {
            return Some(i);
        }
    }
}

/// Cuánto mira hacia atrás el corte rápido.
const LOOK_BACK: usize = 256;

/// Lo anterior a `end` deja abierta una cadena o un comentario, a juzgar por
/// lo más cercano. Puede equivocarse en los dos sentidos.
fn looks_inside(bytes: &[u8], end: usize) -> bool {
    let near = &bytes[end.saturating_sub(LOOK_BACK)..end];
    let open = |start: u8, stop: &[u8]| {
        near.iter()
            .rev()
            .find(|&&b| b == start || stop.contains(&b))
            == Some(&start)
    };
    open(b'(', b")") || open(b'%', b"\r\n") || open(b'<', b">")
}

/// Corte sin seguir la sintaxis, para quien rechaza el bloque que acaba
/// dentro de algo: evita los candidatos sospechosos para que pase poco.
pub(super) fn find_likely_operator(bytes: &[u8], start: usize) -> Option<usize> {
    let mut cut = find_operator(bytes, start)?;
    // Si todo parece sospechoso, se corta igual.
    while looks_inside(bytes, cut) && cut - start < PATIENCE {
        cut = find_operator(bytes, cut)?;
    }
    Some(cut)
}

/// Bytes tras los que el corte rápido deja de buscar uno mejor.
const PATIENCE: usize = 4 << 10;

/// Bytes que abren algo dentro de lo cual no se puede cortar; `I` por los
/// operadores `BI`/`ID` de las imágenes en línea.
#[inline(always)]
fn is_special(b: u8) -> bool {
    // Sin cortocircuito: con `matches!` el recorrido no se vectoriza.
    (b == b'(') | (b == b'%') | (b == b'<') | (b == b'I')
}

/// Primer byte especial de `bytes`.
fn next_special(bytes: &[u8]) -> Option<usize> {
    const WIDTH: usize = 32;
    let (chunks, rest) = bytes.as_chunks::<WIDTH>();
    let mut at = 0;
    for chunk in chunks {
        // Sin salida temprana ni `bool` en el acumulado, para que se vectorice.
        if chunk
            .iter()
            .fold(0u8, |any, &b| any | u8::from(is_special(b)))
            != 0
        {
            return chunk.iter().position(|&b| is_special(b)).map(|i| at + i);
        }
        at += WIDTH;
    }
    rest.iter().position(|&b| is_special(b)).map(|i| at + i)
}

/// Lo que abre el byte especial de `at`.
enum Opened {
    /// Acaba justo antes de esta posición.
    Until(usize),
    /// No acaba dentro de lo que hay: faltan bytes.
    Unclosed,
    /// Imagen en línea: sus datos binarios no se saben recorrer.
    InlineImage,
}

fn opened_at(bytes: &[u8], at: usize) -> Opened {
    let rest = &bytes[at + 1..];
    let ending = |i: Option<usize>, extra: usize| match i {
        Some(i) => Opened::Until(at + 1 + i + extra),
        None => Opened::Unclosed,
    };
    match bytes[at] {
        b'(' => ending(literal_end(rest), 0),
        b'%' => ending(rest.iter().position(|&b| matches!(b, b'\r' | b'\n')), 0),
        b'<' if rest.first() == Some(&b'<') => Opened::Until(at + 2),
        b'<' => ending(rest.iter().position(|&b| b == b'>'), 1),
        _ => {
            let begins =
                at >= 1 && bytes[at - 1] == b'B' && (at < 2 || BREAK[bytes[at - 2] as usize]);
            if begins && rest.first().is_none_or(|&b| BREAK[b as usize]) {
                Opened::InlineImage
            } else {
                Opened::Until(at + 1)
            }
        }
    }
}

/// Longitud de una cadena literal tras su `(`, incluido el `)` que la cierra.
fn literal_end(rest: &[u8]) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            b'\\' => i += 1,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Recorrido de un bloque en construcción. `plain` es una posición ya
/// comprobada fuera de cadenas y comentarios.
#[derive(Default)]
pub(super) struct Cutter {
    plain: usize,
}

/// El contenido no se puede cortar de forma segura.
pub(super) struct Uncuttable;

impl Cutter {
    /// Corte seguro de `bytes`, que empieza fuera de toda cadena, a partir de
    /// `target`. `Ok(None)` si hacen falta más bytes.
    pub(super) fn cut(&mut self, bytes: &[u8], target: usize) -> Result<Option<usize>, Uncuttable> {
        let mut from = target.max(self.plain);
        loop {
            let Some(cut) = find_operator(bytes, from) else {
                return Ok(None);
            };
            match self.advance(bytes, cut)? {
                None => return Ok(None),
                Some(true) => {
                    self.plain = 0;
                    return Ok(Some(cut));
                }
                Some(false) => from = self.plain,
            }
        }
    }

    /// Avanza hasta `end`: `true` si queda fuera de toda cadena; `false` si
    /// cae dentro de una, con `plain` en su final. `None` si no acaba.
    fn advance(&mut self, bytes: &[u8], end: usize) -> Result<Option<bool>, Uncuttable> {
        while self.plain < end {
            let Some(at) = next_special(&bytes[self.plain..end]) else {
                self.plain = end;
                break;
            };
            match opened_at(bytes, self.plain + at) {
                Opened::Until(next) => self.plain = next,
                Opened::Unclosed => {
                    self.plain += at;
                    return Ok(None);
                }
                Opened::InlineImage => return Err(Uncuttable),
            }
        }
        Ok(Some(self.plain == end))
    }

    /// Los bytes que quedan, hasta el final de un flujo, no dejan abierta una
    /// cadena: el lector general no permite que cruce de un flujo a otro.
    pub(super) fn closes(&self, bytes: &[u8]) -> bool {
        let mut pos = self.plain;
        while let Some(at) = bytes.get(pos..).and_then(next_special) {
            let at = pos + at;
            match opened_at(bytes, at) {
                Opened::Until(next) => pos = next,
                // Un comentario sí acaba con el flujo.
                Opened::Unclosed => return bytes[at] == b'%',
                Opened::InlineImage => return true,
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(text: &str, target: usize) -> Option<usize> {
        Cutter::default()
            .cut(text.as_bytes(), target)
            .ok()
            .flatten()
    }

    #[test]
    fn skips_strings_comments_and_hex() {
        assert_eq!(cut("(a f b) Tj 0 0 m ", 2), Some(16));
        assert_eq!(cut("% 0 0 m f\n1 1 l ", 3), Some(15));
        assert_eq!(cut("<4 f 2> Tj h ", 1), Some(12));
        assert_eq!(cut("(a \\) f (b) f ) Tj n ", 4), Some(20));
        assert_eq!(cut("(a f ", 1), None);
        assert_eq!(cut("BI /W 1 ID f f EI f ", 1), None);
    }

    #[test]
    fn open_string_at_end_of_stream() {
        assert!(Cutter::default().closes(b"0 g % abierto ("));
        assert!(!Cutter::default().closes(b"0 g (abierta"));
    }

    fn words(chunk: &[u8]) -> Vec<String> {
        let chunks = vec![chunk.to_vec()];
        let mut lexer = crate::content::lexer::Lexer::new(&chunks);
        let mut out = Vec::new();
        while let Some(token) = lexer.next().expect("bloque mal cortado") {
            out.push(format!("{:?}", token.kind));
        }
        out
    }

    /// Cortado en bloques diminutos, el contenido se lee igual que entero.
    #[test]
    fn blocks_lex_like_the_whole_content() {
        const PIECES: [&str; 8] = [
            "1 2 m 3 4 l S ",
            "% 0 0 9 9 re f ( <\n",
            "%x f n\r",
            "(a f b % (n) \\) re f\n) Tj ",
            "<41 f 2> Tj ",
            "/T << /K (f g) >> BDC ",
            "0 0 9 9 re f ",
            "[(f f) -2 (\\\\)] TJ ",
        ];
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..200 {
            let mut text = String::new();
            for _ in 0..40 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                text.push_str(PIECES[(seed % PIECES.len() as u64) as usize]);
            }
            let target = 1 + (seed >> 8) as usize % 60;
            let mut rest = text.as_bytes();
            let mut cutter = Cutter::default();
            let mut got = Vec::new();
            while let Ok(Some(at)) = cutter.cut(rest, target) {
                got.extend(words(&rest[..at]));
                rest = &rest[at..];
            }
            got.extend(words(rest));
            assert_eq!(got, words(text.as_bytes()), "objetivo {target}: {text}");
        }
    }
}
