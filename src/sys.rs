//! Mapeo de archivos en memoria de solo lectura y consejos al sistema.
//!
//! Es el único módulo con `unsafe` (ADR 0004). Los campos son privados para
//! sostener el invariante: el puntero y la longitud describen un mapeo vivo.

#![allow(unsafe_code)]

use crate::error::Error;
use std::ffi::{c_int, c_void};
use std::fs::File;
use std::ops::Deref;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::ptr::NonNull;

const PROT_READ: c_int = 0x1;
const MAP_PRIVATE: c_int = 0x2;

#[cfg(target_os = "macos")]
const MADV_SEQUENTIAL: c_int = 2;
#[cfg(target_os = "macos")]
const MADV_RANDOM: c_int = 1;
#[cfg(target_os = "macos")]
const MADV_WILLNEED: c_int = 3;
#[cfg(target_os = "macos")]
const MADV_DONTNEED: c_int = 4;

#[cfg(target_os = "linux")]
const MADV_SEQUENTIAL: c_int = 2;
#[cfg(target_os = "linux")]
const MADV_RANDOM: c_int = 1;
#[cfg(target_os = "linux")]
const MADV_WILLNEED: c_int = 3;
#[cfg(target_os = "linux")]
const MADV_DONTNEED: c_int = 4;

// SAFETY: las firmas coinciden con las de `<sys/mman.h>` y `<unistd.h>` en
// macOS y Linux de 64 bits; `mmap` y `madvise` no retienen punteros de Rust.
unsafe extern "C" {
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn madvise(addr: *mut c_void, len: usize, advice: c_int) -> c_int;
    fn getpagesize() -> c_int;
}

/// Consejo de acceso para el sistema operativo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advice {
    /// Acceso en orden.
    Sequential,
    /// Acceso aleatorio.
    Random,
    /// El rango se usará pronto.
    WillNeed,
    /// El rango no se usará en breve.
    DontNeed,
}

/// Archivo mapeado en memoria, inmutable y de solo lectura.
pub struct Mmap {
    ptr: *mut c_void,
    len: usize,
}

// SAFETY: el mapeo es de solo lectura y no cambia mientras vive; compartir la
// referencia entre hilos solo permite lecturas de bytes inmutables.
unsafe impl Send for Mmap {}

// SAFETY: igual que `Send`: todo acceso es de solo lectura y `munmap` exige
// acceso exclusivo en `Drop`, así que no coincide con ninguna lectura viva.
unsafe impl Sync for Mmap {}

impl Mmap {
    /// Abre `path` y lo mapea entero en solo lectura. Un archivo vacío no llama
    /// a `mmap` y produce un segmento vacío.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let file = File::open(path)?;
        let len_u64 = file.metadata()?.len();
        let len = usize::try_from(len_u64)
            .map_err(|_| Error::Invalid("archivo demasiado grande".into()))?;
        if len == 0 {
            return Ok(Self {
                ptr: NonNull::<u8>::dangling().as_ptr().cast::<c_void>(),
                len: 0,
            });
        }
        if len > isize::MAX as usize {
            return Err(Error::Invalid(
                "archivo demasiado grande para el mapeo".into(),
            ));
        }
        // SAFETY: `file` sigue abierto durante la llamada, `len` es positivo y
        // no supera `isize::MAX`; el descriptor es válido y el desplazamiento 0
        // está dentro del archivo. El resultado se comprueba contra MAP_FAILED.
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                PROT_READ,
                MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == usize::MAX as *mut c_void {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        Ok(Self { ptr, len })
    }

    /// Da un consejo al sistema sobre un rango del mapeo. El rango se redondea
    /// a páginas completas; debe estar dentro del archivo.
    pub fn advise(&self, advice: Advice, range: std::ops::Range<usize>) -> Result<(), Error> {
        if range.start > range.end || range.end > self.len {
            return Err(Error::Invalid(format!(
                "rango fuera del mapeo: {}..{} de {}",
                range.start, range.end, self.len
            )));
        }
        if range.start == range.end {
            return Ok(());
        }
        // SAFETY: `getpagesize` no recibe punteros ni tiene precondiciones y
        // devuelve un entero positivo en macOS y Linux.
        let page_raw = unsafe { getpagesize() };
        let page = if page_raw > 0 {
            page_raw as usize
        } else {
            4096
        };
        let redondear = |x: usize| x.saturating_add(page - 1) & !(page - 1);
        let inicio = range.start & !(page - 1);
        let fin = redondear(range.end).min(redondear(self.len));
        let longitud = fin.saturating_sub(inicio);
        if longitud == 0 {
            return Ok(());
        }
        let valor = match advice {
            Advice::Sequential => MADV_SEQUENTIAL,
            Advice::Random => MADV_RANDOM,
            Advice::WillNeed => MADV_WILLNEED,
            Advice::DontNeed => MADV_DONTNEED,
        };
        // SAFETY: `inicio` está alineado a página, es menor que `self.len` y
        // `longitud` no sale de las páginas del mapeo vivo devuelto por mmap.
        let rc = unsafe {
            madvise(
                self.ptr.cast::<u8>().add(inicio).cast::<c_void>(),
                longitud,
                valor,
            )
        };
        if rc != 0 {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        Ok(())
    }
}

impl Deref for Mmap {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: `self.ptr` apunta a `self.len` bytes inicializados y vivos
        // desde `mmap`, o es un puntero colgante alineado si `len` es cero.
        // El mapeo es de solo lectura y no se desmapea hasta `Drop`.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.len) }
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        if self.len == 0 {
            return;
        }
        // SAFETY: el puntero y la longitud son exactamente los de un `mmap`
        // correcto y todavía no se han desmapeado. `&mut self` garantiza que
        // no queda ninguna referencia al contenido.
        unsafe {
            munmap(self.ptr, self.len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Advice, Mmap};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn assert_send_sync<T: Send + Sync>() {}

    fn ruta(nombre: &str) -> std::path::PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("teseo-sys-{}-{}-{nombre}", std::process::id(), n))
    }

    #[test]
    fn mmap_es_send_y_sync() {
        assert_send_sync::<Mmap>();
    }

    #[test]
    fn archivo_vacio() {
        let ruta = ruta("vacio");
        std::fs::write(&ruta, b"").unwrap();
        let m = Mmap::open(&ruta).unwrap();
        assert!(m.is_empty());
        assert_eq!(&*m, b"");
        assert!(m.advise(Advice::Sequential, 0..0).is_ok());
        assert!(m.advise(Advice::Random, 0..1).is_err());
        std::fs::remove_file(&ruta).unwrap();
    }

    #[test]
    fn lee_contenido_y_aconceja() {
        let ruta = ruta("datos");
        let datos: Vec<u8> = (0..10_000).map(|i| (i % 251) as u8).collect();
        std::fs::write(&ruta, &datos).unwrap();
        let m = Mmap::open(&ruta).unwrap();
        assert_eq!(&*m, &datos[..]);
        assert_eq!(&m[100..110], &datos[100..110]);
        assert!(m.advise(Advice::Sequential, 0..m.len()).is_ok());
        assert!(m.advise(Advice::Random, 1..5000).is_ok());
        assert!(m.advise(Advice::WillNeed, 0..100).is_ok());
        assert!(m.advise(Advice::DontNeed, 0..m.len()).is_ok());
        let malo = std::ops::Range { start: 10, end: 5 };
        assert!(m.advise(Advice::Sequential, malo).is_err());
        assert!(m.advise(Advice::Sequential, 0..m.len() + 1).is_err());
        drop(m);
        std::fs::remove_file(&ruta).unwrap();
    }

    #[test]
    fn archivo_inexistente() {
        let ruta = ruta("no-existe");
        assert!(Mmap::open(&ruta).is_err());
    }
}
