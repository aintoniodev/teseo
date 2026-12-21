//! Bytes inmutables del archivo, compartidos sin copiar.

use crate::error::Error;
use crate::sys::{Advice, Mmap};
use std::fs::File;
use std::ops::{Deref, Range};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// Archivos abiertos, para saber de cuál sale un trozo de mapeo.
static OPEN_FILES: Mutex<Vec<Weak<Inner>>> = Mutex::new(Vec::new());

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
        let inner = Arc::new(Inner::Mapped(map, file));
        let mut open = OPEN_FILES.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|weak| weak.strong_count() > 0);
        open.push(Arc::downgrade(&inner));
        Ok(Self { inner })
    }

    /// Archivo abierto cuyo mapeo contiene `slice`, y la posición en él. Sirve
    /// a quien solo recibe los bytes y quiere leerlos sin hacerlos residentes.
    pub(crate) fn backing_of(slice: &[u8]) -> Option<(Self, usize)> {
        let open = OPEN_FILES.lock().unwrap_or_else(PoisonError::into_inner);
        open.iter().filter_map(Weak::upgrade).find_map(|inner| {
            let source = Self { inner };
            let offset = source.offset_of(slice)?;
            Some((source, offset))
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

    /// Deja de contar `range` como memoria residente; ver `Mmap::release`. En
    /// memoria no hace nada. Es un ahorro: si el sistema no puede, los bytes
    /// siguen ahí y no hay nada que corregir.
    pub fn release(&self, range: Range<usize>) {
        if let Inner::Mapped(mmap, file) = &*self.inner
            && let Err(error) = mmap.release(file, range)
        {
            debug_assert!(false, "no se soltaron páginas: {error}");
        }
    }

    /// Pide al sistema que vaya leyendo el archivo entero hacia su caché; ver
    /// `sys::read_ahead`. En memoria no hace nada.
    pub(crate) fn read_ahead(&self) {
        if let Inner::Mapped(mmap, file) = &*self.inner {
            crate::sys::read_ahead(file, mmap.len());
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
    fn backing_of_finds_only_mapped_slices() {
        let path = path("backing");
        std::fs::write(&path, vec![7u8; 5000]).unwrap();
        let source = Source::open(&path).unwrap();
        let (found, offset) = Source::backing_of(&source[100..200]).unwrap();
        assert_eq!(offset, 100);
        assert_eq!(found.len(), source.len());
        assert!(Source::backing_of(&[7u8; 100]).is_none());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn released_pages_read_back_the_same() {
        let path = path("released");
        let data: Vec<u8> = (0..200_000).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let source = Source::open(&path).unwrap();
        assert_eq!(&*source, &data[..]);
        // Con extremos sin alinear, vacío y más allá del final.
        for range in [1..100_001, 5..5, 100_000..usize::MAX] {
            source.release(range);
            assert_eq!(&*source, &data[..]);
        }
        std::fs::remove_file(&path).unwrap();
        let owned = Source::from(data.clone());
        owned.release(0..data.len());
        assert_eq!(&*owned, &data[..]);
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
