//! Pila fija de operandos y análisis de arrays y diccionarios de contenido.

use crate::content::interp::is_known_operator;
use crate::content::lexer::{Lexer, StringKind, TokenKind};
use crate::error::Error;

const CAP: usize = 64;

/// Elemento de un array de operandos de contenido.
#[derive(Debug, Clone, Copy)]
pub enum ArrayItem<'a> {
    Number(f64),
    Name(&'a [u8]),
    Str(&'a [u8], StringKind),
    Bool,
    Null,
    Other,
}

/// Operando de un operador de contenido.
#[derive(Debug, Clone, Copy, Default)]
pub enum Operand<'a> {
    Number(f64),
    Name(&'a [u8]),
    Str(&'a [u8], StringKind),
    Bool,
    #[default]
    Null,
    Dict,
    Array {
        start: u32,
        len: u32,
    },
}

/// Pila de operandos de tamaño fijo. Conserva solo los últimos `CAP`; los
/// operandos de más se ignoran por delante, así que basta con los últimos.
pub struct OperandStack<'a> {
    slots: [Operand<'a>; CAP],
    total: usize,
}

impl<'a> OperandStack<'a> {
    pub fn new() -> Self {
        Self {
            slots: [Operand::Null; CAP],
            total: 0,
        }
    }

    pub fn push(&mut self, op: Operand<'a>) {
        let index = self.total % CAP;
        self.slots[index] = op;
        self.total += 1;
    }

    pub fn reset(&mut self) {
        self.total = 0;
    }

    pub fn len(&self) -> usize {
        self.total
    }

    pub fn require(&self, n: usize, name: &str) -> Result<(), Error> {
        if self.total < n {
            return Err(Error::Invalid(format!(
                "el operador {name} necesita {n} operandos y tiene {}",
                self.total
            )));
        }
        Ok(())
    }

    /// Operando `back` contando desde el último (0 es el último).
    pub fn back(&self, back: usize) -> Result<Operand<'a>, Error> {
        if back >= self.total {
            return Err(Error::Invalid("faltan operandos para el operador".into()));
        }
        let index = (self.total - 1 - back) % CAP;
        Ok(self.slots[index])
    }

    pub fn number(&self, back: usize, name: &str) -> Result<f64, Error> {
        match self.back(back)? {
            Operand::Number(v) => Ok(v),
            _ => Err(Error::Invalid(format!(
                "el operador {name} espera un número"
            ))),
        }
    }

    pub fn integer(&self, back: usize, name: &str) -> Result<i64, Error> {
        let v = self.number(back, name)?;
        if v.is_finite() && v.fract() == 0.0 && v >= i64::MIN as f64 && v <= i64::MAX as f64 {
            Ok(v as i64)
        } else {
            Err(Error::Invalid(format!(
                "el operador {name} espera un entero"
            )))
        }
    }

    pub fn name(&self, back: usize, name: &str) -> Result<&'a [u8], Error> {
        match self.back(back)? {
            Operand::Name(n) => Ok(n),
            _ => Err(Error::Invalid(format!(
                "el operador {name} espera un nombre"
            ))),
        }
    }

    pub fn string(&self, back: usize, name: &str) -> Result<(&'a [u8], StringKind), Error> {
        match self.back(back)? {
            Operand::Str(s, k) => Ok((s, k)),
            _ => Err(Error::Invalid(format!(
                "el operador {name} espera una cadena"
            ))),
        }
    }

    pub fn array(&self, back: usize, name: &str) -> Result<(usize, usize), Error> {
        match self.back(back)? {
            Operand::Array { start, len } => Ok((start as usize, len as usize)),
            _ => Err(Error::Invalid(format!(
                "el operador {name} espera un array"
            ))),
        }
    }
}

/// Analiza un array que empieza en el token `[` ya consumido. El último valor
/// dice si le falta el `]` o traía basura.
pub fn parse_array<'a, const B: bool>(
    lex: &mut Lexer<'a, B>,
    arena: &mut Vec<ArrayItem<'a>>,
    offset: u64,
) -> Result<(usize, usize, bool), Error> {
    let start = arena.len();
    let mut flawed = false;
    // Dónde se cerraría si falta el `]`: antes del primer operador.
    let mut cut = None;
    loop {
        let tok = match lex.next_common() {
            Ok(Some(tok))
                if cut.is_none()
                    || !matches!(tok.kind, TokenKind::ArrayStart | TokenKind::Keyword(b"BI")) =>
            {
                tok
            }
            // Otro `[`, una imagen en línea o el final sin haber visto el `]`:
            // faltaba. Los datos de la imagen pueden traer uno suelto.
            other => {
                if !lex.at_limit()
                    && let Some((position, len)) = cut
                {
                    lex.rewind(position);
                    arena.truncate(len);
                    break;
                }
                let Some(tok) = other? else {
                    if lex.at_limit() {
                        lex.mark_limit_bad();
                    }
                    return Err(Error::Syntax {
                        offset,
                        what: "array sin cerrar",
                    });
                };
                tok
            }
        };
        match tok.kind {
            TokenKind::Number(v) => arena.push(ArrayItem::Number(v)),
            TokenKind::Literal(s) => arena.push(ArrayItem::Str(s, StringKind::Literal)),
            TokenKind::Hex(s) => arena.push(ArrayItem::Str(s, StringKind::Hex)),
            TokenKind::ArrayEnd => break,
            TokenKind::Keyword(word) if cut.is_none() && is_known_operator(word) => {
                lex.unread(word.len());
                cut = Some((lex.position(), arena.len()));
                flawed = true;
                if word == b"BI" {
                    break;
                }
                lex.advance(word.len());
            }
            kind => flawed |= !push_item(lex, arena, kind)?,
        }
    }
    let len = arena.len() - start;
    Ok((start, len, flawed))
}

/// Añade un elemento del array; `false` si es basura y se salta.
fn push_item<'a, const B: bool>(
    lex: &mut Lexer<'a, B>,
    arena: &mut Vec<ArrayItem<'a>>,
    kind: TokenKind<'a>,
) -> Result<bool, Error> {
    let item = match kind {
        TokenKind::Name(n) => ArrayItem::Name(n),
        TokenKind::ArrayStart => {
            skip_array(lex)?;
            ArrayItem::Other
        }
        TokenKind::DictStart => {
            skip_dict(lex)?;
            ArrayItem::Other
        }
        TokenKind::Keyword(b"true" | b"false") => ArrayItem::Bool,
        TokenKind::Keyword(b"null") => ArrayItem::Null,
        _ => return Ok(false),
    };
    arena.push(item);
    Ok(true)
}

/// Descarta un array anidado cuyo `[` ya se consumió.
pub fn skip_array<'a, const B: bool>(lex: &mut Lexer<'a, B>) -> Result<(), Error> {
    let mut depth = 1usize;
    loop {
        let Some(tok) = lex.next()? else {
            if lex.at_limit() {
                lex.mark_limit_bad();
            }
            return Err(Error::Syntax {
                offset: lex.offset(),
                what: "array sin cerrar",
            });
        };
        match tok.kind {
            TokenKind::ArrayStart => depth += 1,
            TokenKind::ArrayEnd => {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}

/// Descarta un diccionario cuyo `<<` ya se consumió.
pub fn skip_dict<'a, const B: bool>(lex: &mut Lexer<'a, B>) -> Result<(), Error> {
    let mut depth = 1usize;
    loop {
        let Some(tok) = lex.next()? else {
            if lex.at_limit() {
                lex.mark_limit_bad();
            }
            return Err(Error::Syntax {
                offset: lex.offset(),
                what: "diccionario sin cerrar",
            });
        };
        match tok.kind {
            TokenKind::DictStart => depth += 1,
            TokenKind::DictEnd => {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}
