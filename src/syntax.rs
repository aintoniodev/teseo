//! Léxico y objetos del PDF.
//!
//! Solo están definidos los tipos compartidos. El analizador léxico se
//! completará en una tarea posterior.

use crate::error::Error;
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

/// Diccionario PDF con las claves en orden de inserción.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dict {
    entries: Vec<(Arc<[u8]>, Obj)>,
}

impl Dict {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserta o sustituye el valor de una clave.
    pub fn insert(&mut self, key: impl Into<Arc<[u8]>>, value: Obj) {
        let key = key.into();
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            *existing = value;
        } else {
            self.entries.push((key, value));
        }
    }

    /// Busca una clave por sus bytes, sin barra inicial.
    pub fn get(&self, key: &[u8]) -> Option<&Obj> {
        self.entries
            .iter()
            .find(|(k, _)| k.as_ref() == key)
            .map(|(_, v)| v)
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

/// Flujo de datos: su diccionario y el rango de bytes dentro del archivo.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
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

/// Analizador léxico sobre un tramo de bytes ya en memoria.
pub struct Lexer<'a> {
    _input: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    /// Crea un léxico que empieza en `pos`.
    pub fn new(input: &'a [u8], pos: usize) -> Self {
        Self { _input: input, pos }
    }

    /// Posición actual dentro de los bytes de entrada.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Devuelve la siguiente pieza léxica.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Token, Error> {
        Err(Error::Unsupported("syntax sin implementar".into()))
    }

    /// Analiza un objeto PDF completo en la posición actual.
    pub fn parse_object(&mut self) -> Result<Obj, Error> {
        Err(Error::Unsupported("syntax sin implementar".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::{Dict, Lexer, Obj};

    #[test]
    fn diccionario_y_conversiones() {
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
    fn lexer_sin_implementar() {
        let mut lex = Lexer::new(b"<< >>", 0);
        assert_eq!(lex.pos(), 0);
        assert!(lex.next().is_err());
        assert!(lex.parse_object().is_err());
    }
}
