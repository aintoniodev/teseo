//! Documento PDF: tabla de referencias cruzadas, flujos de objetos y caché.
//!
//! Solo firmas. La implementación llegará en otra tarea.

use crate::error::Error;
use crate::source::Source;
use crate::syntax::{Dict, Obj, ObjRef, Stream};
use std::path::Path;
use std::sync::Arc;

/// Documento PDF abierto y listo para resolver objetos.
pub struct Document {
    source: Source,
    _private: (),
}

impl Document {
    /// Bytes inmutables del archivo del documento.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Abre un documento desde un archivo mapeado en memoria.
    pub fn open(_path: &Path) -> Result<Self, Error> {
        Err(Error::Unsupported("document sin implementar".into()))
    }

    /// Abre un documento desde bytes ya leídos.
    pub fn from_bytes(_bytes: Vec<u8>) -> Result<Self, Error> {
        Err(Error::Unsupported("document sin implementar".into()))
    }

    /// Diccionario del trailer.
    pub fn trailer(&self) -> Result<&Dict, Error> {
        Err(Error::Unsupported("document sin implementar".into()))
    }

    /// Resuelve una referencia indirecta a su objeto.
    pub fn resolve(&self, _reference: ObjRef) -> Result<Obj, Error> {
        Err(Error::Unsupported("document sin implementar".into()))
    }

    /// Sigue una referencia si el objeto es `Obj::Ref`; devuelve el resto tal cual.
    pub fn deref(&self, _obj: &Obj) -> Result<Obj, Error> {
        Err(Error::Unsupported("document sin implementar".into()))
    }

    /// Bytes en bruto de un flujo, sin descomprimir, dentro del archivo.
    pub fn raw_stream<'a>(&'a self, _stream: &Stream) -> Result<&'a [u8], Error> {
        Err(Error::Unsupported("document sin implementar".into()))
    }

    /// Contenido de un flujo ya descomprimido y filtrado.
    pub fn stream_data(&self, _stream: &Stream) -> Result<Arc<[u8]>, Error> {
        Err(Error::Unsupported("document sin implementar".into()))
    }
}
