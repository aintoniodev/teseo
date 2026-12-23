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

/// Analiza un array que empieza en el token `[` ya consumido.
pub fn parse_array<'a, const B: bool>(
    lex: &mut Lexer<'a, B>,
    arena: &mut Vec<ArrayItem<'a>>,
    offset: u64,
) -> Result<(usize, usize, bool), Error> {
    let start = arena.len();
    let mut flawed = false;
    loop {
        let Some(tok) = lex.next_common()? else {
            if lex.at_limit() {
                lex.mark_limit_bad();
            }
            return Err(Error::Syntax {
                offset,
                what: "array sin cerrar",
            });
        };
        match tok.kind {
            TokenKind::Number(v) => arena.push(ArrayItem::Number(v)),
            TokenKind::Name(n) => arena.push(ArrayItem::Name(n)),
            TokenKind::Literal(s) => arena.push(ArrayItem::Str(s, StringKind::Literal)),
            TokenKind::Hex(s) => arena.push(ArrayItem::Str(s, StringKind::Hex)),
            TokenKind::ArrayEnd => break,
            TokenKind::ArrayStart => {
                skip_array(lex)?;
                arena.push(ArrayItem::Other);
            }
            TokenKind::DictStart => {
                skip_dict(lex)?;
                arena.push(ArrayItem::Other);
            }
            TokenKind::DictEnd => flawed = true,
            TokenKind::Keyword(word) => match word {
                b"true" | b"false" => arena.push(ArrayItem::Bool),
                b"null" => arena.push(ArrayItem::Null),
                // Falta el `]`: se cierra aquí y el operador se ejecuta.
                _ if is_known_operator(word) => {
                    lex.unread(word.len());
                    flawed = true;
                    break;
                }
                // Basura dentro del array: se salta.
                _ => flawed = true,
            },
        }
    }
    let len = arena.len() - start;
    Ok((start, len, flawed))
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
