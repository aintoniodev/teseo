//! Imagen en línea `BI … ID … EI` (ISO 32000-1, 8.9.7): su diccionario y dónde
//! acaban sus datos.

use crate::content::interp::is_known_operator;
use crate::error::Error;
use crate::filters::{self, Cap};
use crate::syntax::{Dict, Lexer, Obj, Token};
use std::ops::Range;

/// Una imagen en línea leída a partir de lo que sigue a `BI`.
pub(crate) struct Inline {
    /// Con las claves y los nombres en su forma completa.
    pub dict: Dict,
    pub data: Range<usize>,
    /// Bytes consumidos, incluido el `EI`.
    pub end: usize,
}

/// Claves que puede tener el diccionario como mucho.
const MAX_ENTRIES: usize = 64;
/// Candidatos a `EI` que se descomprimen como mucho.
const MAX_TRIALS: usize = 8;

fn is_white(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

fn is_break(b: u8) -> bool {
    is_white(b) || b"()<>[]{}/%".contains(&b)
}

fn invalid(what: &str) -> Error {
    Error::Invalid(format!("imagen en línea: {what}"))
}

/// Lee desde justo detrás de `BI`. `resolve` completa el diccionario y dice
/// cuántas componentes tiene su espacio de color.
pub(crate) fn read(
    bytes: &[u8],
    resolve: impl FnOnce(&mut Dict) -> Result<Option<usize>, Error>,
) -> Result<Inline, Error> {
    let (mut dict, id_end) = read_dict(bytes)?;
    let components = resolve(&mut dict)?;
    let mut start = id_end;
    // Un solo separador tras `ID`; `CR LF` cuenta como uno.
    if bytes.get(start).is_some_and(|&b| is_white(b)) {
        start += 1 + usize::from(bytes[start..].starts_with(b"\r\n"));
    }
    let (data_end, end) = find_end(bytes, start, &dict, components)?;
    Ok(Inline {
        dict,
        data: start..data_end,
        end,
    })
}

/// Pares clave y valor hasta `ID`; devuelve además dónde acaba `ID`.
fn read_dict(bytes: &[u8]) -> Result<(Dict, usize), Error> {
    let mut lexer = Lexer::new(bytes, 0);
    let mut dict = Dict::new();
    for _ in 0..MAX_ENTRIES {
        match lexer.next()? {
            Token::Name(key) => {
                let key = full_key(&key);
                let value = lexer.parse_object()?;
                dict.insert(key.to_vec(), full_value(key, value));
            }
            Token::Keyword(word) if word.as_ref() == b"ID" => return Ok((dict, lexer.pos())),
            _ => return Err(invalid("falta `ID`")),
        }
    }
    Err(invalid("diccionario demasiado largo"))
}

fn full_key(key: &[u8]) -> &[u8] {
    match key {
        b"BPC" => b"BitsPerComponent",
        b"CS" => b"ColorSpace",
        b"D" => b"Decode",
        b"DP" => b"DecodeParms",
        b"F" => b"Filter",
        b"H" => b"Height",
        b"IM" => b"ImageMask",
        b"I" => b"Interpolate",
        b"L" => b"Length",
        b"W" => b"Width",
        other => other,
    }
}

/// Abreviaturas de las tablas 93 y 94 en el valor de `key`.
fn full_value(key: &[u8], value: Obj) -> Obj {
    let name = |n: &[u8]| -> Obj {
        let long: &[u8] = match (key, n) {
            (b"Filter", _) => filters::full_name(n),
            (b"ColorSpace", b"G") => b"DeviceGray",
            (b"ColorSpace", b"RGB") => b"DeviceRGB",
            (b"ColorSpace", b"CMYK") => b"DeviceCMYK",
            (b"ColorSpace", b"I") => b"Indexed",
            _ => n,
        };
        Obj::Name(long.into())
    };
    match value {
        Obj::Name(n) if matches!(key, b"Filter" | b"ColorSpace") => name(&n),
        Obj::Array(items) if matches!(key, b"Filter" | b"ColorSpace") => Obj::Array(
            items
                .iter()
                .map(|item| match item {
                    Obj::Name(n) => name(n),
                    other => other.clone(),
                })
                .collect(),
        ),
        other => other,
    }
}

/// Dónde acaban los datos y dónde el `EI`. Por orden: la longitud declarada,
/// la que se deduce de una imagen sin filtro y, si no, la búsqueda.
fn find_end(
    bytes: &[u8],
    start: usize,
    dict: &Dict,
    components: Option<usize>,
) -> Result<(usize, usize), Error> {
    let declared = dict
        .get(b"Length")
        .and_then(Obj::as_i64)
        .and_then(|n| usize::try_from(n).ok());
    let size = raw_size(dict, components);
    let plain = size.filter(|_| dict.get(b"Filter").is_none());
    for len in [declared, plain].into_iter().flatten() {
        let Some(data_end) = start.checked_add(len).filter(|&n| n <= bytes.len()) else {
            continue;
        };
        let mut at = data_end;
        while bytes.get(at).is_some_and(|&b| is_white(b)) {
            at += 1;
        }
        if is_end_operator(bytes, at) {
            return Ok((data_end, at + 2));
        }
    }
    search_end(bytes, start, dict, size)
}

/// El primer `EI` tras el que sigue algo con forma de contenido y, si se puede
/// saber, delante del cual están todas las muestras.
fn search_end(
    bytes: &[u8],
    start: usize,
    dict: &Dict,
    size: Option<usize>,
) -> Result<(usize, usize), Error> {
    let mut rejected = Vec::new();
    let mut at = start;
    while at + 2 <= bytes.len() && rejected.len() < MAX_TRIALS {
        let separated = at == start || is_white(bytes[at - 1]);
        if separated && is_end_operator(bytes, at) && looks_like_content(&bytes[at + 2..]) {
            // El separador de antes del `EI` no es parte de los datos.
            let data_end = if at > start { at - 1 } else { at };
            if holds_samples(dict, size, &bytes[start..data_end]) {
                return Ok((data_end, at + 2));
            }
            rejected.push((data_end, at + 2));
        }
        at += 1;
    }
    // Ninguno descomprime entero: que el error salga al decodificar.
    rejected
        .first()
        .copied()
        .or_else(|| glued_end(bytes, start))
        .ok_or_else(|| invalid("falta `EI`"))
}

/// Un `EI` pegado a los datos, sin blanco: solo si cierra el contenido.
fn glued_end(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let tail = bytes.iter().rposition(|&b| !is_white(b))? + 1;
    let at = tail.checked_sub(2).filter(|&at| at >= start)?;
    is_end_operator(bytes, at).then_some((at, tail))
}

/// Falso solo si se sabe que `data` se queda corto.
fn holds_samples(dict: &Dict, size: Option<usize>, data: &[u8]) -> bool {
    let Some(size) = size.filter(|_| dict.get(b"Filter").is_some()) else {
        return true;
    };
    let decoded = filters::parse(dict, |obj| Ok(obj.clone()))
        .and_then(|chain| filters::decode(&chain, data, Cap::truncated(size)));
    match decoded {
        Ok(out) => out.len() >= size,
        Err(Error::Unsupported(_)) => true,
        Err(_) => false,
    }
}

fn is_end_operator(bytes: &[u8], at: usize) -> bool {
    bytes.get(at..at + 2) == Some(b"EI") && bytes.get(at + 2).is_none_or(|&b| is_break(b))
}

/// Bytes de las muestras ya sin filtros, si el espacio es conocido.
fn raw_size(dict: &Dict, components: Option<usize>) -> Option<usize> {
    let number = |key: &[u8]| {
        dict.get(key)
            .and_then(Obj::as_i64)
            .and_then(|n| usize::try_from(n).ok())
    };
    let mask = dict.get(b"ImageMask").and_then(Obj::as_bool) == Some(true);
    let (components, bits) = if mask {
        (1, 1)
    } else {
        (components?, number(b"BitsPerComponent")?)
    };
    number(b"Width")?
        .checked_mul(components * bits.min(16))?
        .div_ceil(8)
        .checked_mul(number(b"Height")?)
}

/// Lo que sigue a un `EI` de verdad son operandos y un operador conocido, no
/// más datos binarios.
fn looks_like_content(rest: &[u8]) -> bool {
    let mut at = 0;
    for _ in 0..16 {
        while rest.get(at).is_some_and(|&b| is_white(b)) {
            at += 1;
        }
        let Some(&first) = rest.get(at) else {
            return true;
        };
        match first {
            // Lo que abre una cadena, un diccionario o un comentario basta.
            b'(' | b'<' | b'%' => return true,
            b'[' | b']' => at += 1,
            _ => {
                let start = at;
                at += 1;
                while rest.get(at).is_some_and(|&b| !is_break(b)) {
                    at += 1;
                }
                let word = &rest[start..at];
                let number = word
                    .iter()
                    .all(|b| b.is_ascii_digit() || b"+-.".contains(b));
                let name = first == b'/' && word[1..].iter().all(u8::is_ascii_graphic);
                if !number && !name {
                    return is_known_operator(word);
                }
            }
        }
    }
    true
}

/// Indica si algún flujo puede llevar una imagen en línea: `BI` suelto.
pub(crate) fn may_contain(chunks: &[Vec<u8>]) -> bool {
    chunks.iter().any(|chunk| {
        let mut from = 0;
        while let Some(found) = find_i(&chunk[from..]) {
            let at = from + found;
            let alone =
                |i: Option<usize>| i.and_then(|i| chunk.get(i)).is_none_or(|&b| is_break(b));
            if at >= 1 && chunk[at - 1] == b'B' && alone(at.checked_sub(2)) && alone(Some(at + 1)) {
                return true;
            }
            from = at + 1;
        }
        false
    })
}

/// Primer `I`, por bloques para que se vectorice.
fn find_i(bytes: &[u8]) -> Option<usize> {
    const WIDTH: usize = 64;
    let (blocks, rest) = bytes.as_chunks::<WIDTH>();
    for (i, block) in blocks.iter().enumerate() {
        if block.iter().fold(0u8, |any, &b| any | u8::from(b == b'I')) != 0 {
            return block.iter().position(|&b| b == b'I').map(|j| i * WIDTH + j);
        }
    }
    let base = blocks.len() * WIDTH;
    rest.iter().position(|&b| b == b'I').map(|j| base + j)
}
/// Tras el `EI` de una imagen que no se entiende; sin él, todo son sus datos.
pub(super) fn past_end(rest: &[u8]) -> usize {
    let white = |b: &u8| matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20);
    let ends = |b: &u8| white(b) || b"()<>[]{}/%".contains(b);
    let found = (0..rest.len().saturating_sub(1)).find(|&at| {
        &rest[at..at + 2] == b"EI"
            && at.checked_sub(1).is_none_or(|before| white(&rest[before]))
            && rest.get(at + 2).is_none_or(ends)
    });
    found.map_or(rest.len(), |at| at + 2)
}
