//! Errores comunes de Teseo.

use std::fmt;

/// Error devuelto por todas las etapas del lector.
#[derive(Debug)]
pub enum Error {
    /// Fallo de entrada o salida.
    Io(std::io::Error),
    /// El archivo no tiene la forma esperada en un byte concreto.
    Syntax { offset: u64, what: &'static str },
    /// Función del PDF que v1 no admite.
    Unsupported(String),
    /// Falta un elemento obligatorio.
    Missing(&'static str),
    /// Valor fuera de lo permitido.
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "error de entrada/salida: {e}"),
            Error::Syntax { offset, what } => {
                write!(f, "error de sintaxis en el byte {offset}: {what}")
            }
            Error::Unsupported(nombre) => write!(f, "no admitido: {nombre}"),
            Error::Missing(que) => write!(f, "falta {que}"),
            Error::Invalid(detalle) => write!(f, "valor no válido: {detalle}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

#[cfg(test)]
mod tests {
    use super::Error;

    #[test]
    fn muestra_texto_en_espanol() {
        let e = Error::Syntax {
            offset: 12,
            what: "falta endobj",
        };
        assert_eq!(
            e.to_string(),
            "error de sintaxis en el byte 12: falta endobj"
        );
        assert_eq!(
            Error::Unsupported("ShadingType 4".into()).to_string(),
            "no admitido: ShadingType 4"
        );
        assert_eq!(Error::Missing("trailer").to_string(), "falta trailer");
        assert_eq!(
            Error::Invalid("rect".into()).to_string(),
            "valor no válido: rect"
        );
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "sin archivo");
        let e = Error::from(io);
        assert!(e.to_string().contains("sin archivo"));
        assert!(std::error::Error::source(&e).is_some());
    }
}
