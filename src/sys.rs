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
        let round_up = |x: usize| x.saturating_add(page - 1) & !(page - 1);
        let start = range.start & !(page - 1);
        let end = round_up(range.end).min(round_up(self.len));
        let length = end.saturating_sub(start);
        if length == 0 {
            return Ok(());
        }
        let value = match advice {
            Advice::Sequential => MADV_SEQUENTIAL,
            Advice::Random => MADV_RANDOM,
            Advice::WillNeed => MADV_WILLNEED,
            Advice::DontNeed => MADV_DONTNEED,
        };
        // SAFETY: `inicio` está alineado a página, es menor que `self.len` y
        // `longitud` no sale de las páginas del mapeo vivo devuelto por mmap.
        let rc = unsafe {
            madvise(
                self.ptr.cast::<u8>().add(start).cast::<c_void>(),
                length,
                value,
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

/// Vector reservado sin inicializar cuyos huecos escriben varios hilos.
///
/// Cada índice se reclama en un mapa de bits atómico antes de escribirlo: una
/// segunda escritura del mismo índice entra en pánico en lugar de competir, y
/// `finish` comprueba que `[0, len)` está entero. Así la interfaz es segura.
pub struct ScatterVec<T: Copy> {
    ptr: std::ptr::NonNull<T>,
    cap: usize,
    claimed: Vec<std::sync::atomic::AtomicU64>,
}

// SAFETY: `write` reclama el índice con `fetch_or` antes de escribirlo, así que
// cada posición la escribe un solo hilo y nunca se crean referencias al resto.
unsafe impl<T: Copy + Send> Sync for ScatterVec<T> {}
unsafe impl<T: Copy + Send> Send for ScatterVec<T> {}

impl<T: Copy> ScatterVec<T> {
    pub fn with_capacity(cap: usize) -> Self {
        assert!(
            std::mem::size_of::<T>() != 0,
            "ScatterVec no admite tipos de tamaño cero"
        );
        let mut v: Vec<T> = Vec::with_capacity(cap);
        // `from_raw_parts` pide la capacidad real de la reserva, que puede ser mayor.
        let cap = v.capacity();
        let ptr = std::ptr::NonNull::new(v.as_mut_ptr()).unwrap_or(std::ptr::NonNull::dangling());
        std::mem::forget(v);
        let claimed = (0..cap.div_ceil(64))
            .map(|_| std::sync::atomic::AtomicU64::new(0))
            .collect();
        Self { ptr, cap, claimed }
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Escribe `value` en `index`. Entra en pánico si el índice está fuera de
    /// la reserva o ya se escribió.
    pub fn write(&self, index: usize, value: T) {
        assert!(index < self.cap, "índice fuera de la reserva");
        let bit = 1u64 << (index % 64);
        let prev = self.claimed[index / 64].fetch_or(bit, std::sync::atomic::Ordering::Relaxed);
        assert!(prev & bit == 0, "índice escrito dos veces");
        // SAFETY: el índice está dentro de la reserva viva, alineada para `T`,
        // y este hilo acaba de reclamarlo: nadie más lo escribe.
        unsafe {
            self.ptr.as_ptr().add(index).write(value);
        }
    }

    /// Fija la longitud y devuelve el vector. Entra en pánico si algún índice
    /// de `[0, len)` no se escribió.
    pub fn finish(self, len: usize) -> Vec<T> {
        assert!(len <= self.cap, "longitud mayor que la reserva");
        let full = len / 64;
        let ok = self.claimed[..full]
            .iter()
            .all(|w| w.load(std::sync::atomic::Ordering::Relaxed) == u64::MAX)
            && (len.is_multiple_of(64) || {
                let mask = (1u64 << (len % 64)) - 1;
                self.claimed[full].load(std::sync::atomic::Ordering::Relaxed) & mask == mask
            });
        assert!(ok, "faltan índices por escribir");
        let ptr = self.ptr.as_ptr();
        let cap = self.cap;
        // `self` se consume por valor: los hilos que escribieron ya terminaron.
        let mut me = std::mem::ManuallyDrop::new(self);
        drop(std::mem::take(&mut me.claimed));
        // SAFETY: la memoria viene de un `Vec<T>` con capacidad `cap`, y los
        // `len` primeros elementos están escritos (comprobado arriba).
        unsafe { Vec::from_raw_parts(ptr, len, cap) }
    }
}

impl<T: Copy> Drop for ScatterVec<T> {
    fn drop(&mut self) {
        // SAFETY: la memoria se reservó como `Vec<T>` con capacidad `self.cap`
        // y no se ha liberado; se descarta con longitud cero (`T: Copy`).
        unsafe {
            drop(Vec::from_raw_parts(self.ptr.as_ptr(), 0, self.cap));
        }
    }
}

/// Clasifica cuatro píxeles a la vez: devuelve un bit por píxel si alguno de
/// sus cuatro vértices empaquetados es el centinela o si la extensión de
/// celdas supera `jump`. Los empaquetados son `(fila << 16) | columna`.
pub fn fold4_u32(a: [u32; 4], b: [u32; 4], c: [u32; 4], d: [u32; 4], jump: u32) -> u32 {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        // SAFETY: los arrays tienen longitud 4; las cargas y el almacén usan
        // exactamente 4 elementos y las direcciones son válidas y alineadas.
        unsafe {
            let va = vld1q_u32(a.as_ptr());
            let vb = vld1q_u32(b.as_ptr());
            let vc = vld1q_u32(c.as_ptr());
            let vd = vld1q_u32(d.as_ptr());
            let low = vdupq_n_u32(0xffff);
            let xmin = vminq_u32(
                vminq_u32(vandq_u32(va, low), vandq_u32(vb, low)),
                vminq_u32(vandq_u32(vc, low), vandq_u32(vd, low)),
            );
            let xmax = vmaxq_u32(
                vmaxq_u32(vandq_u32(va, low), vandq_u32(vb, low)),
                vmaxq_u32(vandq_u32(vc, low), vandq_u32(vd, low)),
            );
            let ymin = vminq_u32(
                vminq_u32(vshrq_n_u32::<16>(va), vshrq_n_u32::<16>(vb)),
                vminq_u32(vshrq_n_u32::<16>(vc), vshrq_n_u32::<16>(vd)),
            );
            let ymax = vmaxq_u32(
                vmaxq_u32(vshrq_n_u32::<16>(va), vshrq_n_u32::<16>(vb)),
                vmaxq_u32(vshrq_n_u32::<16>(vc), vshrq_n_u32::<16>(vd)),
            );
            let jumpv = vdupq_n_u32(jump);
            let mut flag = vorrq_u32(
                vcgtq_u32(vsubq_u32(xmax, xmin), jumpv),
                vcgtq_u32(vsubq_u32(ymax, ymin), jumpv),
            );
            let ones = vdupq_n_u32(u32::MAX);
            let sentinel = vorrq_u32(
                vorrq_u32(vceqq_u32(va, ones), vceqq_u32(vb, ones)),
                vorrq_u32(vceqq_u32(vc, ones), vceqq_u32(vd, ones)),
            );
            flag = vorrq_u32(flag, sentinel);
            let mut lanes = [0u32; 4];
            vst1q_u32(lanes.as_mut_ptr(), vshrq_n_u32::<31>(flag));
            lanes[0] | (lanes[1] << 1) | (lanes[2] << 2) | (lanes[3] << 3)
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut mask = 0u32;
        for k in 0..4 {
            let corners = [a[k], b[k], c[k], d[k]];
            let mut flag = corners.contains(&u32::MAX);
            if !flag {
                let mut min_x = u32::MAX;
                let mut max_x = 0u32;
                let mut min_y = u32::MAX;
                let mut max_y = 0u32;
                for &corner in &corners {
                    let x = corner & 0xffff;
                    let y = corner >> 16;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
                flag = max_x - min_x > jump || max_y - min_y > jump;
            }
            if flag {
                mask |= 1 << k;
            }
        }
        mask
    }
}

/// Prueba tres aristas (nueve coeficientes) contra 16 muestras en `f32` y
/// escribe `key` en las visibilidades aún a cero que quedan dentro.
/// Devuelve cuántas se marcaron. En aarch64 usa NEON con las mismas
/// operaciones mul/add separadas que el camino escalar.
pub fn edge_hits16(
    c: &[f32; 9],
    key: u32,
    sample_x: &[f32; 16],
    sample_y: &[f32; 16],
    vis: &mut [u32; 16],
) -> u32 {
    #[cfg(target_arch = "aarch64")]
    let hits = {
        use std::arch::aarch64::*;
        // SAFETY: los punteros vienen de arrays de longitud 16; `vld1q`/`vst1q`
        // leen y escriben 4 elementos y se recorren 4 grupos dentro de rango;
        // las visibilidades no se solapan con las entradas.
        unsafe {
            let zero = vdupq_n_f32(0.0);
            let keyv = vdupq_n_u32(key);
            let mut hits = 0u32;
            for group in 0..4 {
                let base = group * 4;
                let x = vld1q_f32(sample_x.as_ptr().add(base));
                let y = vld1q_f32(sample_y.as_ptr().add(base));
                let n0 = vaddq_f32(
                    vaddq_f32(
                        vmulq_f32(vdupq_n_f32(c[0]), x),
                        vmulq_f32(vdupq_n_f32(c[1]), y),
                    ),
                    vdupq_n_f32(c[2]),
                );
                let n1 = vaddq_f32(
                    vaddq_f32(
                        vmulq_f32(vdupq_n_f32(c[3]), x),
                        vmulq_f32(vdupq_n_f32(c[4]), y),
                    ),
                    vdupq_n_f32(c[5]),
                );
                let n2 = vaddq_f32(
                    vaddq_f32(
                        vmulq_f32(vdupq_n_f32(c[6]), x),
                        vmulq_f32(vdupq_n_f32(c[7]), y),
                    ),
                    vdupq_n_f32(c[8]),
                );
                let inside = vandq_u32(
                    vandq_u32(vcgeq_f32(n0, zero), vcgeq_f32(n1, zero)),
                    vcgeq_f32(n2, zero),
                );
                let vptr = vis.as_mut_ptr().add(base);
                let old = vld1q_u32(vptr);
                let empty = vceqq_u32(old, vdupq_n_u32(0));
                let hit = vandq_u32(inside, empty);
                let new = vbslq_u32(hit, keyv, old);
                vst1q_u32(vptr, new);
                hits += vaddvq_u32(vshrq_n_u32::<31>(hit));
            }
            hits
        }
    };
    #[cfg(not(target_arch = "aarch64"))]
    let hits = {
        let mut hits = 0u32;
        for k in 0..16 {
            let x = sample_x[k];
            let y = sample_y[k];
            let n0 = c[0] * x + c[1] * y + c[2];
            let n1 = c[3] * x + c[4] * y + c[5];
            let n2 = c[6] * x + c[7] * y + c[8];
            if n0 >= 0.0 && n1 >= 0.0 && n2 >= 0.0 && vis[k] == 0 {
                vis[k] = key;
                hits += 1;
            }
        }
        hits
    };
    hits
}

#[cfg(test)]
mod tests {
    use super::{Advice, Mmap, ScatterVec};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn assert_send_sync<T: Send + Sync>() {}

    fn path(name: &str) -> std::path::PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("teseo-sys-{}-{}-{name}", std::process::id(), n))
    }

    #[test]
    fn mmap_is_send_and_sync() {
        assert_send_sync::<Mmap>();
    }

    #[test]
    fn empty_file() {
        let path = path("vacio");
        std::fs::write(&path, b"").unwrap();
        let m = Mmap::open(&path).unwrap();
        assert!(m.is_empty());
        assert_eq!(&*m, b"");
        assert!(m.advise(Advice::Sequential, 0..0).is_ok());
        assert!(m.advise(Advice::Random, 0..1).is_err());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn reads_content_and_advises() {
        let path = path("datos");
        let data: Vec<u8> = (0..10_000).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let m = Mmap::open(&path).unwrap();
        assert_eq!(&*m, &data[..]);
        assert_eq!(&m[100..110], &data[100..110]);
        assert!(m.advise(Advice::Sequential, 0..m.len()).is_ok());
        assert!(m.advise(Advice::Random, 1..5000).is_ok());
        assert!(m.advise(Advice::WillNeed, 0..100).is_ok());
        assert!(m.advise(Advice::DontNeed, 0..m.len()).is_ok());
        let bad = std::ops::Range { start: 10, end: 5 };
        assert!(m.advise(Advice::Sequential, bad).is_err());
        assert!(m.advise(Advice::Sequential, 0..m.len() + 1).is_err());
        drop(m);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn missing_file() {
        let path = path("no-existe");
        assert!(Mmap::open(&path).is_err());
    }

    #[test]
    fn scatter_vec_fills_from_threads() {
        let v = ScatterVec::<u32>::with_capacity(1000);
        std::thread::scope(|s| {
            for t in 0..4 {
                let v = &v;
                s.spawn(move || {
                    for i in (t..1000).step_by(4) {
                        v.write(i, i as u32 * 3);
                    }
                });
            }
        });
        let out = v.finish(1000);
        assert!(out.iter().enumerate().all(|(i, &x)| x == i as u32 * 3));
    }

    #[test]
    #[should_panic(expected = "índice escrito dos veces")]
    fn scatter_vec_rejects_double_write() {
        let v = ScatterVec::<u8>::with_capacity(10);
        v.write(3, 1);
        v.write(3, 2);
    }

    #[test]
    #[should_panic(expected = "faltan índices por escribir")]
    fn scatter_vec_rejects_gaps() {
        let v = ScatterVec::<u8>::with_capacity(100);
        for i in (0..70).filter(|&i| i != 65) {
            v.write(i, 0);
        }
        drop(v.finish(70));
    }
}
