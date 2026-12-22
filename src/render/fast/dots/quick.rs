//! Vía corta de la frase `x y m x y l S` con un solo blanco entre piezas: las
//! cifras se leen de ocho en ocho bytes dentro de un `u64`. Ante cualquier
//! otra forma devuelve `None` y decide el lector general, que da los mismos
//! valores.

use super::parse::is_white;

const POW10: [f64; 8] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7];

/// Los ocho bytes desde `pos`, el primero en el byte bajo.
#[inline(always)]
fn word(data: &[u8], pos: usize) -> Option<u64> {
    let bytes = data.get(pos..pos + 8)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// Cifras seguidas al principio de la palabra y su valor. `None` con ocho,
/// porque puede haber más.
#[inline(always)]
fn digits(w: u64) -> Option<(u64, usize)> {
    const HIGH: u64 = 0xF0F0_F0F0_F0F0_F0F0;
    const THREES: u64 = 0x3030_3030_3030_3030;
    // Un byte es cifra si su nibble alto es 3, también tras sumarle 6. El
    // acarreo solo lo dan bytes que no son cifra, y lo que sigue no cuenta.
    let other = ((w & HIGH) ^ THREES) | ((w.wrapping_add(0x0606_0606_0606_0606) & HIGH) ^ THREES);
    let count = (other.trailing_zeros() / 8) as usize;
    if count == 8 {
        return None;
    }
    if count == 0 {
        return Some((0, 0));
    }
    // Alineadas arriba: los bytes bajos hacen de ceros a la izquierda.
    let mut v = (w & 0x0F0F_0F0F_0F0F_0F0F) << (8 * (8 - count));
    v = (v.wrapping_mul(10) + (v >> 8)) & 0x00FF_00FF_00FF_00FF;
    v = (v.wrapping_mul(100) + (v >> 16)) & 0x0000_FFFF_0000_FFFF;
    v = (v.wrapping_mul(10_000) + (v >> 32)) & 0xFFFF_FFFF;
    Some((v, count))
}

/// Número leído y lo que hace falta para reconocerlo si se repite.
#[derive(Clone, Copy)]
struct Number {
    value: f64,
    start: usize,
    /// Bytes que bastan para escribir el mismo valor: los de la parte entera
    /// si no hay decimales que cuenten, o todos.
    len: usize,
}

/// Número seguido de un blanco y la posición tras el blanco.
#[inline(always)]
fn number(data: &[u8], pos: usize) -> Option<(Number, usize)> {
    let sign = *data.get(pos)?;
    let mut i = pos + usize::from(sign == b'-' || sign == b'+');
    let (mut mantissa, whole) = digits(word(data, i)?)?;
    i += whole;
    let mut len = i - pos;
    let mut next = *data.get(i)?;
    let mut fraction = 0;
    if next == b'.' {
        i += 1;
        next = *data.get(i)?;
        // «74616.» y «74616.0», los reales enteros que escribe casi todo
        // productor, no necesitan leer la parte decimal ni dividir.
        if next == b'0' && is_white(*data.get(i + 1)?) && whole > 0 {
            i += 1;
            next = data[i];
        } else if !is_white(next) {
            let (tail, count) = digits(word(data, i)?)?;
            fraction = count;
            mantissa = mantissa * POW10[count] as u64 + tail;
            i += count;
            len = i - pos;
            next = *data.get(i)?;
        }
    }
    if whole + fraction == 0 || !is_white(next) {
        return None;
    }
    let value = if fraction == 0 {
        mantissa as f64
    } else {
        mantissa as f64 / POW10[fraction]
    };
    let number = Number {
        value: if sign == b'-' { -value } else { value },
        start: pos,
        len,
    };
    Some((number, i + 1))
}

/// El número de `pos`, sin releer sus cifras si son las de `first`: un punto
/// repite sus coordenadas en `m` y en `l`, y comparar el texto cuesta menos.
#[inline(always)]
fn repeated(data: &[u8], pos: usize, first: Number) -> Option<(Number, usize)> {
    let len = first.len;
    if (1..8).contains(&len) {
        let differ = word(data, pos)? ^ word(data, first.start)?;
        if differ & (u64::MAX >> (64 - 8 * len)) == 0 && is_white(*data.get(pos + len)?) {
            return Some((first, pos + len + 1));
        }
    }
    number(data, pos)
}

/// El operador de una letra seguido de un blanco.
#[inline(always)]
fn operator(data: &[u8], pos: usize, op: u8) -> Option<usize> {
    (*data.get(pos)? == op && is_white(*data.get(pos + 1)?)).then_some(pos + 2)
}

/// Un trazo suelto desde `pos`; devuelve sus puntos y dónde sigue el texto.
#[inline(always)]
pub(super) fn segment(data: &[u8], pos: usize) -> Option<([f64; 4], usize)> {
    let (x0, i) = number(data, pos)?;
    let (y0, i) = number(data, i)?;
    let i = operator(data, i, b'm')?;
    let (x1, i) = repeated(data, i, x0)?;
    let (y1, i) = repeated(data, i, y0)?;
    let i = operator(data, i, b'l')?;
    let i = operator(data, i, b'S')?;
    Some(([x0.value, y0.value, x1.value, y1.value], i))
}

#[cfg(test)]
mod tests {
    use super::super::parse;

    /// Cuando la vía corta lee una frase, da lo mismo que el lector general.
    #[test]
    fn agrees_with_the_general_reader() {
        let spellings = [
            "0",
            "7",
            "-7",
            "+7",
            "5.",
            "5.0",
            "5.5",
            "5.000",
            "5.05",
            ".5",
            "-.5",
            "0.",
            "-0",
            "102096",
            "102096.",
            "102096.0",
            "1234567",
            "12345678",
            "1234567.1234567",
            "1.12345678",
            "55",
            "50",
            ".",
            "-",
            "1e3",
            "1..2",
        ];
        let mut read = 0;
        for x0 in spellings {
            for x1 in spellings {
                for separator in [" ", "\n", "  "] {
                    let text = format!("{x0} {x1} m{separator}{x1} {x0} l\nS\n{:20}", "");
                    let general = parse::segment(text.as_bytes(), 0);
                    let Some((points, end)) = super::segment(text.as_bytes(), 0) else {
                        continue;
                    };
                    let (want, want_end) = general.expect(&text);
                    assert_eq!(points.map(f64::to_bits), want.map(f64::to_bits), "{text}");
                    assert!(end == want_end || end == want_end + 1, "{text}");
                    read += 1;
                }
            }
        }
        assert!(read > 500, "{read}");
        // El segundo par no se toma por el primero si solo empieza igual.
        for (text, want) in [
            ("5 6 m 55 6.5 l S          ", [5.0, 6.0, 55.0, 6.5]),
            ("5. 6.0 m 5.5 60 l S       ", [5.0, 6.0, 5.5, 60.0]),
        ] {
            let got = super::segment(text.as_bytes(), 0).map(|(points, _)| points);
            assert_eq!(got, Some(want), "{text}");
        }
    }
}
