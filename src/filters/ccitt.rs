//! `CCITTFaxDecode`: T.4 en una y dos dimensiones y T.6 (ISO 32000-1, 7.4.6).
//!
//! Una fila es la lista de sus elementos de cambio: las columnas donde el color
//! pasa de blanco a negro (posiciones pares) o de negro a blanco (impares).

pub(super) mod tables;

use crate::error::Error;
use crate::syntax::{Dict, Obj};
use tables::{BLACK, LUT_BITS, WHITE};

/// Anchura máxima de una fila.
const MAX_COLUMNS: usize = 1 << 20;
/// La de un bloque de JBIG2, que junta en una tira todos los símbolos de una
/// altura; sus píxeles los acota quien llama. También la de una carrera.
const MAX_STRIP: usize = 1 << 28;

/// Parámetros de la tabla 11 de ISO 32000-1.
#[derive(Debug, Clone, Copy)]
pub struct Params {
    pub k: i64,
    pub columns: usize,
    /// Cero si no se conoce.
    pub rows: usize,
    pub black_is_1: bool,
    pub byte_align: bool,
    pub end_of_line: bool,
    pub end_of_block: bool,
}

impl Params {
    pub fn parse(parms: &Dict) -> Result<Self, Error> {
        let flag =
            |key: &[u8], default: bool| parms.get(key).and_then(Obj::as_bool).unwrap_or(default);
        let columns = super::integer(parms, b"Columns", 1728)?;
        let columns = usize::try_from(columns)
            .ok()
            .filter(|&c| c > 0 && c <= MAX_COLUMNS)
            .ok_or_else(|| Error::Invalid("CCITTFaxDecode: /Columns fuera de rango".into()))?;
        Ok(Self {
            k: super::integer(parms, b"K", 0)?,
            columns,
            rows: usize::try_from(super::integer(parms, b"Rows", 0)?).unwrap_or(0),
            black_is_1: flag(b"BlackIs1", false),
            byte_align: flag(b"EncodedByteAlign", false),
            end_of_line: flag(b"EndOfLine", false),
            end_of_block: flag(b"EndOfBlock", true),
        })
    }
}

/// Por qué se deja de leer una fila.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    /// Se acabaron los datos: valen las filas ya leídas.
    End,
    Bad,
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    /// Los `n` ≤ 24 bits siguientes, con ceros tras el final.
    fn peek(&self, n: u32) -> u32 {
        let at = self.pos / 8;
        let mut word = 0u32;
        for i in 0..4 {
            word = (word << 8) | u32::from(self.data.get(at + i).copied().unwrap_or(0));
        }
        (word << (self.pos % 8)) >> (32 - n)
    }

    fn take(&mut self, n: u32) -> Result<(), Stop> {
        self.pos += n as usize;
        if self.pos > self.data.len() * 8 {
            Err(Stop::End)
        } else {
            Ok(())
        }
    }

    fn done(&self) -> bool {
        self.pos >= self.data.len() * 8
    }

    fn align(&mut self) {
        self.pos = self.pos.div_ceil(8) * 8;
    }

    /// Salta un `EOL` con sus ceros de relleno si es lo que viene. Con
    /// `on_byte` solo vale el que acaba en frontera de byte, que es como lo
    /// rellena un codificador con filas alineadas.
    fn eol(&mut self, on_byte: bool) -> bool {
        if self.peek(11) != 0 {
            return false;
        }
        let mut at = self.pos + 11;
        while at < self.data.len() * 8 {
            let one = self.data[at / 8] & (0x80 >> (at % 8)) != 0;
            at += 1;
            if one {
                if on_byte && !at.is_multiple_of(8) {
                    return false;
                }
                self.pos = at;
                return true;
            }
        }
        false
    }

    /// `EOL` de una fila alineada a byte. Sin `EOL`, la fila empieza en la
    /// frontera siguiente aunque nada lo anuncie; con `EOL`, o empieza en una
    /// frontera o acaba en ella.
    fn eol_aligned(&mut self, required: bool) -> bool {
        let start = self.pos;
        self.align();
        if self.eol(false) {
            return true;
        }
        // Sin `/EndOfLine` no se admite un `EOL` que empiece fuera de la
        // frontera: el relleno y un código largo de ceros lo imitarían.
        self.pos = start;
        if required && self.eol(true) {
            return true;
        }
        self.align();
        false
    }

    /// Una longitud: códigos de relleno y un código final menor de 64.
    fn run(&mut self, black: bool) -> Result<usize, Stop> {
        let table = if black { &BLACK } else { &WHITE };
        let mut total = 0;
        loop {
            let (len, run) = table[self.peek(LUT_BITS) as usize];
            if len == 0 {
                return Err(if self.peek(LUT_BITS) == 0 {
                    Stop::End
                } else {
                    Stop::Bad
                });
            }
            self.take(u32::from(len))?;
            total += usize::from(run);
            if run < 64 {
                return Ok(total);
            }
            if total > MAX_STRIP {
                return Err(Stop::Bad);
            }
        }
    }
}

/// Anota un elemento de cambio. Dos cambios en la misma columna (una carrera
/// de longitud cero) se anulan: `b1` y `b2` se definen sobre los píxeles de la
/// línea, no sobre las carreras, y la paridad de la lista debe seguir siendo el
/// color.
fn push_change(out: &mut Vec<usize>, at: usize) {
    if out.last() == Some(&at) {
        out.pop();
    } else {
        out.push(at);
    }
}

/// Fila en una dimensión: longitudes alternas, empezando por las blancas.
fn row_1d(bits: &mut Bits<'_>, columns: usize, out: &mut Vec<usize>) -> Result<(), Stop> {
    let (mut at, mut black) = (0, false);
    while at < columns {
        at += bits.run(black)?;
        black = !black;
        if at > columns {
            return Err(Stop::Bad);
        }
        if at < columns {
            push_change(out, at);
        }
    }
    Ok(())
}

/// Modos de una fila en dos dimensiones (T.6, tabla 1).
enum Mode {
    Pass,
    Horizontal,
    Vertical(i64),
}

fn mode(bits: &mut Bits<'_>) -> Result<Mode, Stop> {
    let word = bits.peek(7);
    let (len, mode) = match word {
        64.. => (1, Mode::Vertical(0)),
        48..64 => (3, Mode::Vertical(1)),
        32..48 => (3, Mode::Vertical(-1)),
        16..32 => (3, Mode::Horizontal),
        8..16 => (4, Mode::Pass),
        6..8 => (6, Mode::Vertical(2)),
        4..6 => (6, Mode::Vertical(-2)),
        3 => (7, Mode::Vertical(3)),
        2 => (7, Mode::Vertical(-3)),
        // 0000001 es la extensión sin comprimir, que no se admite.
        1 => return Err(Stop::Bad),
        0 => return Err(Stop::End),
    };
    bits.take(len)?;
    Ok(mode)
}

/// Fila en dos dimensiones respecto a `reference`.
fn row_2d(
    bits: &mut Bits<'_>,
    columns: usize,
    reference: &[usize],
    out: &mut Vec<usize>,
) -> Result<(), Stop> {
    let (mut a0, mut black) = (None::<usize>, false);
    // Primer cambio de la referencia a la derecha de `a0`.
    let mut next = 0;
    while a0.is_none_or(|a| a < columns) {
        while next < reference.len() && a0.is_some_and(|a| reference[next] <= a) {
            next += 1;
        }
        // Tras un V negativo puede haber que volver atrás.
        while next > 0 && a0.is_none_or(|a| reference[next - 1] > a) {
            next -= 1;
        }
        // `b1` cambia al color contrario al de `a0`: índice par si es blanco.
        let b1 = next + usize::from((next % 2 == 1) != black);
        let at = |i: usize| reference.get(i).copied().unwrap_or(columns);
        match mode(bits)? {
            Mode::Pass => a0 = Some(at(b1 + 1)),
            Mode::Horizontal => {
                let first = a0.unwrap_or(0) + bits.run(black)?;
                let second = first + bits.run(!black)?;
                if second > columns {
                    return Err(Stop::Bad);
                }
                for change in [first, second] {
                    if change < columns {
                        push_change(out, change);
                    }
                }
                a0 = Some(second);
            }
            Mode::Vertical(offset) => {
                let a1 = at(b1) as i64 + offset;
                let a1 = usize::try_from(a1).map_err(|_| Stop::Bad)?;
                if a1 > columns || a0.is_some_and(|a| a1 < a) {
                    return Err(Stop::Bad);
                }
                if a1 < columns {
                    push_change(out, a1);
                }
                a0 = Some(a1);
                black = !black;
            }
        }
        if out.len() > columns + 1 {
            return Err(Stop::Bad);
        }
    }
    Ok(())
}

/// Añade la fila empaquetada, un bit por píxel, el de mayor peso primero.
fn pack(changes: &[usize], params: &Params, out: &mut Vec<u8>) {
    let start = out.len();
    let white = if params.black_is_1 { 0x00 } else { 0xff };
    out.resize(start + params.columns.div_ceil(8), white);
    let row = &mut out[start..];
    for pair in changes.chunks(2) {
        let end = pair.get(1).copied().unwrap_or(params.columns);
        for x in pair[0]..end.min(params.columns) {
            row[x / 8] ^= 0x80 >> (x % 8);
        }
    }
}

/// Lo que precede a una fila: relleno, `EOL` y, con `K > 0`, el bit que dice su
/// dimensión. `None` si es el fin de los datos.
fn row_header(bits: &mut Bits<'_>, params: &Params) -> Option<bool> {
    if params.byte_align && params.k < 0 {
        bits.align();
    }
    if params.k < 0 {
        // Fin de bloque de T.6: dos `EOL` seguidos.
        let eofb = params.end_of_block && bits.peek(24) == 0x00_1001;
        return (!eofb && !bits.done()).then_some(true);
    }
    let had_eol = if params.byte_align {
        bits.eol_aligned(params.end_of_line)
    } else {
        bits.eol(false)
    };
    let mut two_dimensions = false;
    if params.k > 0 {
        two_dimensions = bits.peek(1) == 0;
        bits.take(1).ok()?;
    }
    // Otro `EOL` pegado es el retorno a control (RTC).
    let rtc = had_eol && params.end_of_block && bits.peek(12) == 1;
    (!rtc && !bits.done()).then_some(two_dimensions)
}

/// Un bloque T.6 de `rows` filas de `columns` píxeles, con el negro a 1, para
/// JBIG2: devuelve las filas empaquetadas y los bytes gastados, contando el fin
/// de bloque si lo lleva. Las filas que no se puedan leer quedan en blanco.
pub(crate) fn decode_mmr(
    input: &[u8],
    columns: usize,
    rows: usize,
) -> Result<(Vec<u8>, usize), Error> {
    if columns == 0 || columns > MAX_STRIP {
        return Err(Error::Invalid("JBIG2Decode: anchura MMR no válida".into()));
    }
    let params = Params {
        k: -1,
        columns,
        rows,
        black_is_1: true,
        byte_align: false,
        end_of_line: false,
        end_of_block: true,
    };
    let mut bits = Bits {
        data: input,
        pos: 0,
    };
    let total = rows.saturating_mul(columns.div_ceil(8));
    let mut out = Vec::new();
    let (mut reference, mut current) = (Vec::new(), Vec::new());
    for _ in 0..rows {
        current.clear();
        if row_2d(&mut bits, columns, &reference, &mut current).is_err() {
            break;
        }
        pack(&current, &params, &mut out);
        std::mem::swap(&mut reference, &mut current);
    }
    if bits.peek(24) == 0x00_1001 {
        bits.pos += 24;
    }
    out.resize(total, 0);
    Ok((out, bits.pos.div_ceil(8).min(input.len())))
}

/// Decodifica hasta `rows` filas, el fin de bloque o el fin de los datos, sin
/// pasar de una fila más allá de `limit` bytes. Con `/Rows` conocido, las filas
/// que falten quedan en blanco.
pub fn decode(input: &[u8], params: &Params, limit: usize) -> Result<Vec<u8>, Error> {
    let mut bits = Bits {
        data: input,
        pos: 0,
    };
    let row_bytes = params.columns.div_ceil(8);
    let max_rows = if params.rows > 0 {
        params.rows
    } else {
        usize::MAX
    };
    let mut out = Vec::new();
    let (mut reference, mut current) = (Vec::new(), Vec::new());
    let mut rows = 0;
    while rows < max_rows && out.len() <= limit {
        let Some(two_dimensions) = row_header(&mut bits, params) else {
            break;
        };
        current.clear();
        let read = if two_dimensions {
            row_2d(&mut bits, params.columns, &reference, &mut current)
        } else {
            row_1d(&mut bits, params.columns, &mut current)
        };
        match read {
            Ok(()) => {}
            Err(Stop::End) => break,
            Err(Stop::Bad) if rows > 0 => break,
            Err(Stop::Bad) => {
                return Err(Error::Invalid("CCITTFaxDecode: código no válido".into()));
            }
        }
        pack(&current, params, &mut out);
        std::mem::swap(&mut reference, &mut current);
        rows += 1;
    }
    if rows == 0 && !input.is_empty() {
        return Err(Error::Invalid(
            "CCITTFaxDecode: ninguna fila legible".into(),
        ));
    }
    if params.rows > 0 {
        let total = params.rows.saturating_mul(row_bytes).min(limit);
        if out.len() < total {
            out.resize(total, if params.black_is_1 { 0x00 } else { 0xff });
        }
    }
    Ok(out)
}
