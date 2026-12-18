//! Bytes inmutables del archivo, compartidos sin copiar.

use crate::error::Error;
use crate::sys::{Advice, Mmap};
use std::fs::File;
use std::ops::{Deref, Range};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Arc;

/// Contenido de un PDF, mapeado o en memoria, barato de clonar.
#[derive(Clone)]
pub struct Source {
    inner: Arc<Inner>,
}

enum Inner {
    /// El archivo sigue abierto para leer rangos sin tocar el mapeo.
    Mapped(Mmap, File),
    Owned(Vec<u8>),
}

impl Source {
    /// Abre `path` mapeado en memoria en solo lectura.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let map = Mmap::open(path)?;
        let file = File::open(path)?;
        Ok(Self {
            inner: Arc::new(Inner::Mapped(map, file)),
        })
    }

    /// Desplazamiento de `slice` dentro de estos bytes, si sale de ellos.
    pub fn offset_of(&self, slice: &[u8]) -> Option<usize> {
        let base = self.as_ptr() as usize;
        let start = (slice.as_ptr() as usize).checked_sub(base)?;
        (start.checked_add(slice.len())? <= self.len()).then_some(start)
    }

    /// Lee bytes desde `offset` sin pasar por el mapeo. Leer del archivo no
    /// cuenta como memoria residente del proceso, y las páginas mapeadas sí:
    /// sirve para recorrer una vez un rango enorme.
    pub fn read_at(&self, offset: usize, out: &mut [u8]) -> Result<usize, Error> {
        if offset > self.len() {
            return Err(Error::Invalid("lectura fuera del archivo".into()));
        }
        let len = out.len().min(self.len() - offset);
        match &*self.inner {
            Inner::Mapped(_, file) => Ok(file.read_at(&mut out[..len], offset as u64)?),
            Inner::Owned(bytes) => {
                out[..len].copy_from_slice(&bytes[offset..offset + len]);
                Ok(len)
            }
        }
    }

    /// Da un consejo al sistema sobre un rango. En memoria no hace nada.
    pub fn advise(&self, advice: Advice, range: Range<usize>) -> Result<(), Error> {
        match &*self.inner {
            Inner::Mapped(mmap, _) => mmap.advise(advice, range),
            Inner::Owned(_) => Ok(()),
        }
    }
}

impl Deref for Source {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match &*self.inner {
            Inner::Mapped(mmap, _) => mmap,
            Inner::Owned(bytes) => bytes,
        }
    }
}

impl From<Vec<u8>> for Source {
    fn from(bytes: Vec<u8>) -> Self {
        Self {
            inner: Arc::new(Inner::Owned(bytes)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Source;
    use crate::sys::Advice;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn path(name: &str) -> std::path::PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("teseo-source-{}-{}-{name}", std::process::id(), n))
    }

    #[test]
    fn open_shares_mapped_bytes() {
        let path = path("mapped");
        let data: Vec<u8> = (0..10_000).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let source = Source::open(&path).unwrap();
        assert_eq!(&*source, &data[..]);
        let clone = source.clone();
        assert_eq!(&*clone, &data[..]);
        assert!(source.advise(Advice::Sequential, 0..source.len()).is_ok());
        let bad = std::ops::Range { start: 10, end: 5 };
        assert!(source.advise(Advice::Random, bad).is_err());
        drop(source);
        assert_eq!(&*clone, &data[..]);
        drop(clone);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn owned_shares_bytes_without_advice() {
        let data = vec![1u8, 2, 3, 4];
        let source = Source::from(data.clone());
        assert_eq!(&*source, &data[..]);
        assert!(source.advise(Advice::WillNeed, 0..4).is_ok());
        assert!(source.advise(Advice::DontNeed, 100..200).is_ok());
        let clone = source.clone();
        assert_eq!(&*clone, &data[..]);
    }

    #[test]
    fn missing_file_fails() {
        assert!(Source::open(&path("missing")).is_err());
    }

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn source_is_send_and_sync() {
        assert_send_sync::<Source>();
        assert!(std::mem::size_of::<Source>() <= 2 * std::mem::size_of::<Arc<()>>());
    }
}
