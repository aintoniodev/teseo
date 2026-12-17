//! Funciones de cálculo del PDF, tipos 2 y 4.
//!
//! Solo firmas. La implementación llegará en otra tarea.

use crate::document::Document;
use crate::error::Error;
use crate::syntax::Obj;

/// Función de cálculo ya analizada.
#[derive(Debug, Clone)]
pub struct Function {
    _private: (),
}

impl Function {
    /// Analiza una función PDF a partir de su objeto.
    pub fn parse(_doc: &Document, _obj: &Obj) -> Result<Self, Error> {
        Err(Error::Unsupported("function sin implementar".into()))
    }

    /// Número de entradas de la función.
    pub fn inputs(&self) -> usize {
        0
    }

    /// Número de salidas de la función.
    pub fn outputs(&self) -> usize {
        0
    }

    /// Evalúa la función sobre `input` y escribe el resultado en `output`.
    pub fn eval(&self, _input: &[f64], _output: &mut [f64]) -> Result<(), Error> {
        Err(Error::Unsupported("function sin implementar".into()))
    }
}
