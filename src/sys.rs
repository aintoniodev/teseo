//! Mapeo de archivos en memoria, consejos al sistema, NEON, GPU y pool de hilos.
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
const MAP_FIXED: c_int = 0x10;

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
    fn getrusage(who: c_int, usage: *mut i64) -> c_int;
}

/// `F_RDADVISE` de `<sys/fcntl.h>` en macOS.
#[cfg(target_os = "macos")]
const F_RDADVISE: c_int = 44;

/// `struct radvisory` de `<sys/fcntl.h>` en macOS.
#[cfg(target_os = "macos")]
#[repr(C)]
struct ReadAdvisory {
    offset: i64,
    count: c_int,
}

// SAFETY: firma de `<fcntl.h>` en macOS; con `F_RDADVISE` el tercer argumento
// es un puntero a `struct radvisory` que solo se lee durante la llamada.
#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
}

/// `POSIX_FADV_WILLNEED` de `<fcntl.h>` en Linux.
#[cfg(target_os = "linux")]
const POSIX_FADV_WILLNEED: c_int = 3;

// SAFETY: firma de `<fcntl.h>` en Linux de 64 bits; no recibe punteros.
#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn posix_fadvise(fd: c_int, offset: i64, len: i64, advice: c_int) -> c_int;
}

/// Pide al sistema que vaya trayendo a su caché los primeros `len` bytes de
/// `file`, sin mapearlos ni copiarlos: no cuentan como memoria del proceso.
/// Con el archivo ya en caché cuesta microsegundos; si no lo estaba, el disco
/// se lee en tramos grandes en vez de página a página con cada fallo. Es un
/// consejo: si el sistema lo rechaza, la lectura llega igual con los fallos.
#[cfg(target_os = "macos")]
pub(crate) fn read_ahead(file: &File, len: usize) {
    // `ra_count` es un `int`: el archivo se pide en tramos de 1 GiB.
    const STEP: usize = 1 << 30;
    let mut offset = 0usize;
    while offset < len {
        let count = (len - offset).min(STEP);
        let advisory = ReadAdvisory {
            offset: offset as i64,
            count: count as c_int,
        };
        // SAFETY: el descriptor está abierto y `advisory` vive durante la
        // llamada, que solo lo lee.
        let status = unsafe { fcntl(file.as_raw_fd(), F_RDADVISE, &raw const advisory) };
        if status != 0 {
            return;
        }
        offset += count;
    }
}

/// Ver la versión de macOS: aquí con `posix_fadvise`.
#[cfg(target_os = "linux")]
pub(crate) fn read_ahead(file: &File, len: usize) {
    // SAFETY: el descriptor está abierto y la llamada no recibe punteros. Su
    // resultado no importa: es un consejo.
    unsafe { posix_fadvise(file.as_raw_fd(), 0, len as i64, POSIX_FADV_WILLNEED) };
}

/// `RUSAGE_SELF` en macOS y Linux.
const RUSAGE_SELF: c_int = 0;

/// `struct rusage` del proceso: 144 bytes en macOS y Linux de 64 bits. Empieza
/// por dos `timeval` de 16 bytes (segundos en 64 bits y microsegundos en los
/// 32 bits bajos del segundo campo) y sigue con 14 contadores de 64 bits.
fn raw_usage() -> Option<[i64; 18]> {
    let mut usage = [0i64; 18];
    // SAFETY: el búfer tiene el tamaño y la alineación de `struct rusage` y
    // `getrusage` solo escribe en él durante la llamada.
    let status = unsafe { getrusage(RUSAGE_SELF, usage.as_mut_ptr()) };
    (status == 0).then_some(usage)
}

/// La memoria residente máxima que ha usado el proceso.
#[cfg(target_os = "macos")]
pub fn peak_resident_bytes() -> Option<u64> {
    // `ru_maxrss` va tras los dos tiempos, en bytes.
    raw_usage().map(|usage| usage[4].max(0) as u64)
}

/// Ver la versión de macOS. En Linux, `ru_maxrss` conserva tras `exec` el
/// máximo del proceso que lanzó a este; `VmHWM` es solo el suyo.
#[cfg(target_os = "linux")]
pub fn peak_resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
    let kib: u64 = line.split_whitespace().next()?.parse().ok()?;
    Some(kib * 1024)
}

/// Tiempo de CPU del proceso (usuario más sistema), para los bancos de medida.
/// Devuelve cero si el sistema no lo da.
pub fn process_cpu_time() -> std::time::Duration {
    let Some(usage) = raw_usage() else {
        return std::time::Duration::ZERO;
    };
    let micros = |sec: i64, usec: i64| {
        let usec = (usec & 0xFFFF_FFFF) as u64;
        std::time::Duration::from_secs(sec.max(0) as u64) + std::time::Duration::from_micros(usec)
    };
    micros(usage[0], usage[1]) + micros(usage[2], usage[3])
}

/// Lo que el sistema cuenta del proceso, para diagnosticar una medida.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// CPU de usuario más sistema, en segundos.
    pub cpu: f64,
    /// Fallos de página resueltos sin leer del disco.
    pub faults: u64,
    /// Fallos de página que leyeron del disco.
    pub disk_faults: u64,
    /// Bloques leídos del disco.
    pub blocks_in: u64,
    /// Cambios de contexto, voluntarios e involuntarios.
    pub switches: u64,
}

impl Usage {
    /// Lo gastado por el proceso hasta ahora; ceros si el sistema no lo da.
    pub fn now() -> Self {
        let Some(raw) = raw_usage() else {
            return Self::default();
        };
        let count = |value: i64| value.max(0) as u64;
        Self {
            cpu: process_cpu_time().as_secs_f64(),
            faults: count(raw[8]),
            disk_faults: count(raw[9]),
            blocks_in: count(raw[11]),
            switches: count(raw[16]) + count(raw[17]),
        }
    }

    /// Lo gastado desde `earlier`.
    pub fn since(self, earlier: Self) -> Self {
        Self {
            cpu: (self.cpu - earlier.cpu).max(0.0),
            faults: self.faults.saturating_sub(earlier.faults),
            disk_faults: self.disk_faults.saturating_sub(earlier.disk_faults),
            blocks_in: self.blocks_in.saturating_sub(earlier.blocks_in),
            switches: self.switches.saturating_sub(earlier.switches),
        }
    }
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

    /// Saca del proceso las páginas enteras de `range`, que dejan de contar en
    /// su memoria residente. Vuelve a mapear el mismo trozo de `file`, el
    /// archivo de este mapeo, encima: los bytes son los mismos y el siguiente
    /// acceso los trae de la caché del sistema. `madvise` no sirve en macOS
    /// para páginas de archivo (ni `DONTNEED` ni `FREE` bajan el RSS).
    pub(crate) fn release(&self, file: &File, range: std::ops::Range<usize>) -> Result<(), Error> {
        // SAFETY: `getpagesize` no recibe punteros ni tiene precondiciones.
        let page = usize::try_from(unsafe { getpagesize() }).map_or(4096, |p| p.max(4096));
        let start = range.start.next_multiple_of(page);
        let end = range.end.min(self.len) & !(page - 1);
        if start >= end {
            return Ok(());
        }
        let offset = i64::try_from(start).map_err(|_| Error::Invalid("rango".into()))?;
        // SAFETY: `[start, end)` son páginas enteras dentro del mapeo vivo, así
        // que `MAP_FIXED` solo sustituye páginas propias. Se ponen las del mismo
        // archivo y posición, en solo lectura y en una operación atómica del
        // núcleo: las referencias vivas siguen viendo los mismos bytes.
        let ptr = unsafe {
            mmap(
                self.ptr.cast::<u8>().add(start).cast::<c_void>(),
                end - start,
                PROT_READ,
                MAP_PRIVATE | MAP_FIXED,
                file.as_raw_fd(),
                offset,
            )
        };
        if ptr == usize::MAX as *mut c_void {
            return Err(Error::Io(std::io::Error::last_os_error()));
        }
        Ok(())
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

    /// Escribe `values` en `start..start + values.len()` reclamando todos los
    /// índices de una vez. Entra en pánico si alguno ya estaba escrito.
    pub fn write_run(&self, start: usize, values: &[T]) {
        let end = start
            .checked_add(values.len())
            .expect("rango fuera de la reserva");
        assert!(end <= self.cap, "rango fuera de la reserva");
        if values.is_empty() {
            return;
        }
        let first = start / 64;
        let last = (end - 1) / 64;
        for (word, slot) in self.claimed.iter().enumerate().take(last + 1).skip(first) {
            let lo = (word * 64).max(start);
            let hi = ((word + 1) * 64).min(end);
            let w = hi - lo;
            let mask = if w == 64 {
                u64::MAX
            } else {
                ((1u64 << w) - 1) << (lo - word * 64)
            };
            let prev = slot.fetch_or(mask, std::sync::atomic::Ordering::Relaxed);
            assert!(prev & mask == 0, "índice escrito dos veces");
        }
        // SAFETY: todos los índices del rango están dentro de la reserva viva,
        // alineados para `T`, y este hilo acaba de reclamarlos: nadie más los
        // escribe ni crea referencias a ellos.
        unsafe {
            std::ptr::copy_nonoverlapping(
                values.as_ptr(),
                self.ptr.as_ptr().add(start),
                values.len(),
            );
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
            let empty_v = vdupq_n_u32(0);
            let c0 = vdupq_n_f32(c[0]);
            let c1 = vdupq_n_f32(c[1]);
            let c2 = vdupq_n_f32(c[2]);
            let c3 = vdupq_n_f32(c[3]);
            let c4 = vdupq_n_f32(c[4]);
            let c5 = vdupq_n_f32(c[5]);
            let c6 = vdupq_n_f32(c[6]);
            let c7 = vdupq_n_f32(c[7]);
            let c8 = vdupq_n_f32(c[8]);
            let mut hits = 0u32;
            for group in 0..4 {
                let base = group * 4;
                let x = vld1q_f32(sample_x.as_ptr().add(base));
                let y = vld1q_f32(sample_y.as_ptr().add(base));
                let n0 = vaddq_f32(vaddq_f32(vmulq_f32(c0, x), vmulq_f32(c1, y)), c2);
                let n1 = vaddq_f32(vaddq_f32(vmulq_f32(c3, x), vmulq_f32(c4, y)), c5);
                let n2 = vaddq_f32(vaddq_f32(vmulq_f32(c6, x), vmulq_f32(c7, y)), c8);
                let inside = vandq_u32(
                    vandq_u32(vcgeq_f32(n0, zero), vcgeq_f32(n1, zero)),
                    vcgeq_f32(n2, zero),
                );
                let vptr = vis.as_mut_ptr().add(base);
                let old = vld1q_u32(vptr);
                let empty = vceqq_u32(old, empty_v);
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

#[cfg(target_arch = "aarch64")]
#[inline(always)]
#[allow(clippy::excessive_precision)]
fn reduce_pair_rad(
    x: std::arch::aarch64::float64x2_t,
) -> (
    std::arch::aarch64::float64x2_t,
    std::arch::aarch64::uint64x2_t,
) {
    unsafe {
        use std::arch::aarch64::*;
        let inv_pi2 = vdupq_n_f64(0.636_619_772_367_581_3);
        let kf = vrndnq_f64(vmulq_f64(x, inv_pi2));
        let ki = vcvtq_s64_f64(kf);
        let p1 = vdupq_n_f64(1.570_796_326_734_125_6);
        let p2 = vdupq_n_f64(6.077_100_506_303_966e-11);
        let p3 = vdupq_n_f64(2.022_266_248_795_950_6e-21);
        let mut r = vsubq_f64(x, vmulq_f64(kf, p1));
        r = vsubq_f64(r, vmulq_f64(kf, p2));
        r = vsubq_f64(r, vmulq_f64(kf, p3));
        (r, vreinterpretq_u64_s64(ki))
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
#[allow(clippy::excessive_precision)]
fn sin_pair_deg(x0: f64, x1: f64) -> [f64; 2] {
    unsafe {
        use std::arch::aarch64::*;
        let input = [x0, x1];
        let x = vmulq_f64(
            vld1q_f64(input.as_ptr()),
            vdupq_n_f64(0.017_453_292_519_943_295),
        );
        let (r, q) = reduce_pair_rad(x);
        let z = vmulq_f64(r, r);
        let s1 = vdupq_n_f64(-1.666_666_666_666_663_2e-1);
        let s2 = vdupq_n_f64(8.333_333_333_322_49e-3);
        let s3 = vdupq_n_f64(-1.984_126_982_985_795e-4);
        let s4 = vdupq_n_f64(2.755_731_370_707_007e-6);
        let s5 = vdupq_n_f64(-2.505_076_025_340_686_4e-8);
        let s6 = vdupq_n_f64(1.589_690_995_211_550_2e-10);
        let mut poly = vaddq_f64(s5, vmulq_f64(z, s6));
        poly = vaddq_f64(s4, vmulq_f64(z, poly));
        poly = vaddq_f64(s3, vmulq_f64(z, poly));
        poly = vaddq_f64(s2, vmulq_f64(z, poly));
        let sin_v = vaddq_f64(
            r,
            vmulq_f64(vmulq_f64(z, r), vaddq_f64(s1, vmulq_f64(z, poly))),
        );
        let one = vdupq_n_f64(1.0);
        let c1 = vdupq_n_f64(4.166_666_666_666_660_6e-2);
        let c2 = vdupq_n_f64(-1.388_888_888_887_411e-3);
        let c3 = vdupq_n_f64(2.480_158_728_947_673e-5);
        let c4 = vdupq_n_f64(-2.755_731_435_139_066_4e-7);
        let c5 = vdupq_n_f64(2.087_572_321_298_174_8e-9);
        let c6 = vdupq_n_f64(-1.135_964_755_778_819_5e-11);
        let mut cpoly = vaddq_f64(c5, vmulq_f64(z, c6));
        cpoly = vaddq_f64(c4, vmulq_f64(z, cpoly));
        cpoly = vaddq_f64(c3, vmulq_f64(z, cpoly));
        cpoly = vaddq_f64(c2, vmulq_f64(z, cpoly));
        cpoly = vaddq_f64(c1, vmulq_f64(z, cpoly));
        let cos_v = vsubq_f64(
            one,
            vsubq_f64(
                vmulq_f64(vdupq_n_f64(0.5), z),
                vmulq_f64(z, vmulq_f64(z, cpoly)),
            ),
        );
        let one_u = vdupq_n_u64(1);
        let zero_u = vdupq_n_u64(0);
        let bit0 = vandq_u64(q, one_u);
        let swap = vsubq_u64(zero_u, bit0);
        let base = vbslq_f64(swap, cos_v, sin_v);
        let bit1 = vandq_u64(vshrq_n_u64::<1>(q), one_u);
        let neg = vsubq_u64(zero_u, bit1);
        let val = vbslq_f64(neg, vnegq_f64(base), base);
        let mut out = [0.0f64; 2];
        vst1q_f64(out.as_mut_ptr(), val);
        out
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
#[allow(clippy::excessive_precision)]
fn cos_pair_deg(x0: f64, x1: f64) -> [f64; 2] {
    unsafe {
        use std::arch::aarch64::*;
        let input = [x0, x1];
        let x = vmulq_f64(
            vld1q_f64(input.as_ptr()),
            vdupq_n_f64(0.017_453_292_519_943_295),
        );
        let (r, q) = reduce_pair_rad(x);
        let z = vmulq_f64(r, r);
        let s1 = vdupq_n_f64(-1.666_666_666_666_663_2e-1);
        let s2 = vdupq_n_f64(8.333_333_333_322_49e-3);
        let s3 = vdupq_n_f64(-1.984_126_982_985_795e-4);
        let s4 = vdupq_n_f64(2.755_731_370_707_007e-6);
        let s5 = vdupq_n_f64(-2.505_076_025_340_686_4e-8);
        let s6 = vdupq_n_f64(1.589_690_995_211_550_2e-10);
        let mut poly = vaddq_f64(s5, vmulq_f64(z, s6));
        poly = vaddq_f64(s4, vmulq_f64(z, poly));
        poly = vaddq_f64(s3, vmulq_f64(z, poly));
        poly = vaddq_f64(s2, vmulq_f64(z, poly));
        let sin_v = vaddq_f64(
            r,
            vmulq_f64(vmulq_f64(z, r), vaddq_f64(s1, vmulq_f64(z, poly))),
        );
        let one = vdupq_n_f64(1.0);
        let c1 = vdupq_n_f64(4.166_666_666_666_660_6e-2);
        let c2 = vdupq_n_f64(-1.388_888_888_887_411e-3);
        let c3 = vdupq_n_f64(2.480_158_728_947_673e-5);
        let c4 = vdupq_n_f64(-2.755_731_435_139_066_4e-7);
        let c5 = vdupq_n_f64(2.087_572_321_298_174_8e-9);
        let c6 = vdupq_n_f64(-1.135_964_755_778_819_5e-11);
        let mut cpoly = vaddq_f64(c5, vmulq_f64(z, c6));
        cpoly = vaddq_f64(c4, vmulq_f64(z, cpoly));
        cpoly = vaddq_f64(c3, vmulq_f64(z, cpoly));
        cpoly = vaddq_f64(c2, vmulq_f64(z, cpoly));
        cpoly = vaddq_f64(c1, vmulq_f64(z, cpoly));
        let cos_v = vsubq_f64(
            one,
            vsubq_f64(
                vmulq_f64(vdupq_n_f64(0.5), z),
                vmulq_f64(z, vmulq_f64(z, cpoly)),
            ),
        );
        let one_u = vdupq_n_u64(1);
        let zero_u = vdupq_n_u64(0);
        let bit0 = vandq_u64(q, one_u);
        let swap = vsubq_u64(zero_u, bit0);
        let base = vbslq_f64(swap, sin_v, cos_v);
        let bit1 = vandq_u64(vshrq_n_u64::<1>(q), one_u);
        let neg_bit = veorq_u64(bit1, bit0);
        let neg = vsubq_u64(zero_u, neg_bit);
        let val = vbslq_f64(neg, vnegq_f64(base), base);
        let mut out = [0.0f64; 2];
        vst1q_f64(out.as_mut_ptr(), val);
        out
    }
}

/// Seno en grados de dos arrays de igual longitud; usa NEON en aarch64.
pub fn sin_block(input: &[f64], output: &mut [f64]) {
    assert_eq!(input.len(), output.len());
    let n = input.len();
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    while i + 1 < n {
        let x0 = input[i];
        let x1 = input[i + 1];
        if x0.is_finite() && x1.is_finite() && x0.abs() <= 1.0e6 && x1.abs() <= 1.0e6 {
            // SAFETY: los arrays tienen al menos dos elementos en i..
            let r = sin_pair_deg(x0, x1);
            output[i] = r[0];
            output[i + 1] = r[1];
        } else {
            output[i] = x0.to_radians().sin();
            output[i + 1] = x1.to_radians().sin();
        }
        i += 2;
    }
    while i < n {
        output[i] = input[i].to_radians().sin();
        i += 1;
    }
}

/// Coseno en grados de dos arrays de igual longitud; usa NEON en aarch64.
pub fn cos_block(input: &[f64], output: &mut [f64]) {
    assert_eq!(input.len(), output.len());
    let n = input.len();
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    while i + 1 < n {
        let x0 = input[i];
        let x1 = input[i + 1];
        if x0.is_finite() && x1.is_finite() && x0.abs() <= 1.0e6 && x1.abs() <= 1.0e6 {
            // SAFETY: los arrays tienen al menos dos elementos en i..
            let r = cos_pair_deg(x0, x1);
            output[i] = r[0];
            output[i + 1] = r[1];
        } else {
            output[i] = x0.to_radians().cos();
            output[i + 1] = x1.to_radians().cos();
        }
        i += 2;
    }
    while i < n {
        output[i] = input[i].to_radians().cos();
        i += 1;
    }
}

/// Celdas de rejilla de dos puntos a la vez con NEON en aarch64. Devuelve
/// `u64::MAX` en un carril fuera de la caja. `strict_y_low` replica la
/// condición `py > y0` (si no, `py >= y0`).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub fn grid_cells2(
    p: [(f64, f64); 2],
    x0: f64,
    x1: f64,
    y0: f64,
    y1: f64,
    inv_dx: f64,
    inv_dy: f64,
    nx: usize,
    ny: usize,
    strict_y_low: bool,
) -> [u64; 2] {
    let mut out = [u64::MAX; 2];
    for k in 0..2 {
        let (px, py) = p[k];
        let ok = px >= x0 && px <= x1 && py <= y1 && if strict_y_low { py > y0 } else { py >= y0 };
        if !ok {
            continue;
        }
        let ix = (((px - x0) * inv_dx) as usize).min(nx - 1);
        let iy = (((py - y0) * inv_dy) as usize).min(ny - 1);
        out[k] = (iy * nx + ix) as u64;
    }
    out
}

/// Cuatro `f32` que se operan a la vez: un registro NEON en aarch64 y un
/// arreglo en las demás arquitecturas. Todas las operaciones son seguras.
#[derive(Clone, Copy)]
pub struct F4(
    #[cfg(target_arch = "aarch64")] std::arch::aarch64::float32x4_t,
    #[cfg(not(target_arch = "aarch64"))] [f32; 4],
);

#[cfg(target_arch = "aarch64")]
impl F4 {
    #[inline(always)]
    pub fn new(values: [f32; 4]) -> Self {
        // SAFETY: el arreglo tiene los cuatro valores que lee la carga.
        Self(unsafe { std::arch::aarch64::vld1q_f32(values.as_ptr()) })
    }

    #[inline(always)]
    pub fn splat(value: f32) -> Self {
        // SAFETY: NEON forma parte de la base de aarch64.
        Self(unsafe { std::arch::aarch64::vdupq_n_f32(value) })
    }

    /// Los cuatro valores de `values[start..start + 4]`.
    #[inline(always)]
    pub fn load(values: &[f32], start: usize) -> Self {
        let chunk = &values[start..start + 4];
        // SAFETY: el trozo tiene cuatro valores, comprobado al cortarlo.
        Self(unsafe { std::arch::aarch64::vld1q_f32(chunk.as_ptr()) })
    }

    #[inline(always)]
    pub fn store(self, values: &mut [f32], start: usize) {
        let chunk = &mut values[start..start + 4];
        // SAFETY: el trozo tiene cuatro valores, comprobado al cortarlo.
        unsafe { std::arch::aarch64::vst1q_f32(chunk.as_mut_ptr(), self.0) }
    }

    #[inline(always)]
    pub fn to_array(self) -> [f32; 4] {
        let mut out = [0.0f32; 4];
        self.store(&mut out, 0);
        out
    }

    /// `self + a * b`.
    #[inline(always)]
    pub fn mul_add(self, a: Self, b: Self) -> Self {
        // SAFETY: NEON forma parte de la base de aarch64.
        Self(unsafe { std::arch::aarch64::vfmaq_f32(self.0, a.0, b.0) })
    }

    #[inline(always)]
    pub fn scale(self, factor: f32) -> Self {
        // SAFETY: NEON forma parte de la base de aarch64.
        Self(unsafe { std::arch::aarch64::vmulq_n_f32(self.0, factor) })
    }

    #[inline(always)]
    pub fn min(self, other: Self) -> Self {
        // SAFETY: NEON forma parte de la base de aarch64.
        Self(unsafe { std::arch::aarch64::vminnmq_f32(self.0, other.0) })
    }

    #[inline(always)]
    pub fn max(self, other: Self) -> Self {
        // SAFETY: NEON forma parte de la base de aarch64.
        Self(unsafe { std::arch::aarch64::vmaxnmq_f32(self.0, other.0) })
    }

    #[inline(always)]
    pub fn sqrt(self) -> Self {
        // SAFETY: NEON forma parte de la base de aarch64.
        Self(unsafe { std::arch::aarch64::vsqrtq_f32(self.0) })
    }

    /// `|self - other|`.
    #[inline(always)]
    pub fn abs_diff(self, other: Self) -> Self {
        // SAFETY: NEON forma parte de la base de aarch64.
        Self(unsafe { std::arch::aarch64::vabdq_f32(self.0, other.0) })
    }

    #[inline(always)]
    pub fn lane<const N: i32>(self) -> f32 {
        // SAFETY: NEON forma parte de la base de aarch64; `N` se comprueba al compilar.
        unsafe { std::arch::aarch64::vgetq_lane_f32::<N>(self.0) }
    }

    #[inline(always)]
    pub fn with_lane<const N: i32>(self, value: f32) -> Self {
        // SAFETY: NEON forma parte de la base de aarch64; `N` se comprueba al compilar.
        Self(unsafe { std::arch::aarch64::vsetq_lane_f32::<N>(value, self.0) })
    }
}

#[cfg(not(target_arch = "aarch64"))]
impl F4 {
    #[inline(always)]
    pub fn new(values: [f32; 4]) -> Self {
        Self(values)
    }

    #[inline(always)]
    pub fn splat(value: f32) -> Self {
        Self([value; 4])
    }

    /// Los cuatro valores de `values[start..start + 4]`.
    #[inline(always)]
    pub fn load(values: &[f32], start: usize) -> Self {
        let chunk = &values[start..start + 4];
        Self([chunk[0], chunk[1], chunk[2], chunk[3]])
    }

    #[inline(always)]
    pub fn store(self, values: &mut [f32], start: usize) {
        values[start..start + 4].copy_from_slice(&self.0);
    }

    #[inline(always)]
    pub fn to_array(self) -> [f32; 4] {
        self.0
    }

    #[inline(always)]
    fn zip(self, other: Self, f: impl Fn(f32, f32) -> f32) -> Self {
        let (a, b) = (self.0, other.0);
        Self([f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])])
    }

    /// `self + a * b`.
    #[inline(always)]
    pub fn mul_add(self, a: Self, b: Self) -> Self {
        self + a * b
    }

    #[inline(always)]
    pub fn scale(self, factor: f32) -> Self {
        Self(self.0.map(|a| a * factor))
    }

    #[inline(always)]
    pub fn min(self, other: Self) -> Self {
        self.zip(other, f32::min)
    }

    #[inline(always)]
    pub fn max(self, other: Self) -> Self {
        self.zip(other, f32::max)
    }

    #[inline(always)]
    pub fn sqrt(self) -> Self {
        Self(self.0.map(f32::sqrt))
    }

    /// `|self - other|`.
    #[inline(always)]
    pub fn abs_diff(self, other: Self) -> Self {
        self.zip(other, |a, b| (a - b).abs())
    }

    #[inline(always)]
    pub fn lane<const N: i32>(self) -> f32 {
        self.0[N as usize]
    }

    #[inline(always)]
    pub fn with_lane<const N: i32>(self, value: f32) -> Self {
        let mut out = self.0;
        out[N as usize] = value;
        Self(out)
    }
}

macro_rules! f4_operator {
    ($trait:ident, $method:ident, $neon:ident, $op:tt) => {
        impl std::ops::$trait for F4 {
            type Output = Self;

            #[inline(always)]
            fn $method(self, other: Self) -> Self {
                #[cfg(target_arch = "aarch64")]
                // SAFETY: NEON forma parte de la base de aarch64.
                let out = Self(unsafe { std::arch::aarch64::$neon(self.0, other.0) });
                #[cfg(not(target_arch = "aarch64"))]
                let out = self.zip(other, |a, b| a $op b);
                out
            }
        }
    };
}

f4_operator!(Add, add, vaddq_f32, +);
f4_operator!(Sub, sub, vsubq_f32, -);
f4_operator!(Mul, mul, vmulq_f32, *);

/// Adler-32 de `data` partiendo de `adler`, con NEON. Cada tanda de bloques
/// de 64 bytes acumula por carril la suma de bytes, la suma de las sumas
/// previas y la suma por posición; al cerrar la tanda se pesan las
/// posiciones (64 - i) y se reduce módulo 65521.
#[cfg(target_arch = "aarch64")]
pub fn adler32(adler: u32, data: &[u8]) -> u32 {
    use std::arch::aarch64::*;
    const BASE: u64 = 65521;
    // 80 bloques por tanda: las sumas por posición (255 · 80) caben en u16 y
    // los carriles de 32 bits no desbordan.
    const BATCH: usize = 80;
    const WEIGHTS: [u16; 64] = {
        let mut w = [0u16; 64];
        let mut i = 0;
        while i < 64 {
            w[i] = 64 - i as u16;
            i += 1;
        }
        w
    };
    let mut s1 = u64::from(adler & 0xFFFF);
    let mut s2 = u64::from(adler >> 16);
    let (blocks, rest) = data.as_chunks::<64>();
    for batch in blocks.chunks(BATCH) {
        let n = batch.len() as u64;
        // SAFETY: cada bloque tiene 64 bytes y se lee con cuatro cargas de
        // 16; `WEIGHTS` tiene 64 `u16` y se lee con ocho cargas de 8. NEON
        // forma parte de la base de aarch64.
        let (sum, prefix, weighted) = unsafe {
            let mut v_s1 = vdupq_n_u32(0);
            let mut v_s2 = vdupq_n_u32(0);
            let mut cols = [vdupq_n_u16(0); 8];
            for block in batch {
                let ptr = block.as_ptr();
                let b0 = vld1q_u8(ptr);
                let b1 = vld1q_u8(ptr.add(16));
                let b2 = vld1q_u8(ptr.add(32));
                let b3 = vld1q_u8(ptr.add(48));
                v_s2 = vaddq_u32(v_s2, v_s1);
                let pairs = vpadalq_u8(vpadalq_u8(vpadalq_u8(vpaddlq_u8(b0), b1), b2), b3);
                v_s1 = vpadalq_u16(v_s1, pairs);
                for (k, b) in [b0, b1, b2, b3].into_iter().enumerate() {
                    cols[2 * k] = vaddw_u8(cols[2 * k], vget_low_u8(b));
                    cols[2 * k + 1] = vaddw_u8(cols[2 * k + 1], vget_high_u8(b));
                }
            }
            let mut acc = vdupq_n_u32(0);
            for (k, col) in cols.into_iter().enumerate() {
                let w = vld1q_u16(WEIGHTS.as_ptr().add(8 * k));
                acc = vmlal_u16(acc, vget_low_u16(col), vget_low_u16(w));
                acc = vmlal_high_u16(acc, col, w);
            }
            (vaddvq_u32(v_s1), vaddvq_u32(v_s2), vaddvq_u32(acc))
        };
        s2 += 64 * n * s1 + 64 * u64::from(prefix) + u64::from(weighted);
        s1 += u64::from(sum);
        s1 %= BASE;
        s2 %= BASE;
    }
    for &byte in rest {
        s1 += u64::from(byte);
        s2 += s1;
    }
    ((s2 % BASE) << 16 | (s1 % BASE)) as u32
}

/// Carriles de 32 bits que `modular_rounds` lleva a la vez.
pub const ROUND_LANES: usize = 48;

/// Aplica a cada par `(x[i], y[i])` las rondas de `table`, cada una
/// `[k, c, a, m]` con su `round(2^31 / m)` en `inverses`:
/// `(x, y) → (y, x + y (a y + c) + k - q m)`, con `q` el cociente redondeado.
/// Sin `canonical` el resto queda cerca de `[-m/2, m/2]` y solo es congruente
/// con el exacto; con él queda en `[0, m)`.
///
/// Quien llama garantiza que las sumas no pasan de 2^24 en valor absoluto. Las
/// longitudes de `x` e `y` son iguales y múltiplos de [`ROUND_LANES`].
pub fn modular_rounds(
    table: &[[i32; 4]],
    inverses: &[i32],
    canonical: bool,
    x: &mut [i32],
    y: &mut [i32],
) {
    assert_eq!(x.len(), y.len(), "un segundo valor por cada primero");
    assert_eq!(table.len(), inverses.len(), "un inverso por ronda");
    assert!(x.len().is_multiple_of(ROUND_LANES), "bloques incompletos");
    let blocks = x
        .as_chunks_mut::<ROUND_LANES>()
        .0
        .iter_mut()
        .zip(y.as_chunks_mut::<ROUND_LANES>().0);
    // Cada forma de tabla tiene su núcleo, sin las operaciones que le sobran.
    let factor = !squares_only(table);
    let constant = table.iter().any(|&[k, ..]| k != 0);
    let kernel = match (canonical, factor, constant) {
        (false, false, _) => rounds_block::<false, false, true>,
        (false, true, false) => rounds_block::<false, true, false>,
        (false, true, true) => rounds_block::<false, true, true>,
        (true, false, _) => rounds_block::<true, false, true>,
        (true, true, _) => rounds_block::<true, true, true>,
    };
    for (x, y) in blocks {
        kernel(table, inverses, x, y);
    }
}

/// Si todas las rondas son `y² + k`: su núcleo no multiplica por `a` ni suma `c`.
pub fn squares_only(table: &[[i32; 4]]) -> bool {
    table.iter().all(|&[_, c, a, _]| (a, c) == (1, 0))
}

/// Las rondas van de dos en dos y en el sitio: la primera escribe sobre `a` y
/// la segunda sobre `b`, sin mover registros. Doce vectores independientes
/// bastan para tener ocupadas todas las unidades pese a la latencia; con más,
/// las constantes de la ronda no caben en registros. Sin `FACTOR` es `y² + k`
/// y sin `CONSTANT`, `k = 0`.
#[cfg(target_arch = "aarch64")]
fn rounds_block<const CANONICAL: bool, const FACTOR: bool, const CONSTANT: bool>(
    table: &[[i32; 4]],
    inverses: &[i32],
    a: &mut [i32; ROUND_LANES],
    b: &mut [i32; ROUND_LANES],
) {
    use std::arch::aarch64::*;
    const VECTORS: usize = ROUND_LANES / 4;

    #[inline(always)]
    fn step<const CANONICAL: bool, const FACTOR: bool, const CONSTANT: bool>(
        entry: &[i32; 4],
        inverse: i32,
        target: &mut [int32x4_t; VECTORS],
        source: &[int32x4_t; VECTORS],
    ) {
        // SAFETY: NEON forma parte de la base de aarch64 y la entrada tiene
        // los cuatro valores que lee la carga.
        unsafe {
            let e = vld1q_s32(entry.as_ptr());
            let k = vdupq_laneq_s32::<0>(e);
            let c = vdupq_laneq_s32::<1>(e);
            let inverse = vdupq_n_s32(inverse);
            for (t, s) in target.iter_mut().zip(source) {
                // `a y + c`, el otro factor de `y`.
                let factor = if FACTOR {
                    vmlaq_laneq_s32::<2>(c, *s, e)
                } else {
                    *s
                };
                let base = if CONSTANT { vaddq_s32(*t, k) } else { *t };
                let sum = vmlaq_s32(base, *s, factor);
                let q = vqrdmulhq_s32(sum, inverse);
                let mut r = vmlsq_laneq_s32::<3>(sum, q, e);
                if CANONICAL {
                    let negative = vshrq_n_s32::<31>(r);
                    r = vaddq_s32(r, vandq_s32(negative, vdupq_laneq_s32::<3>(e)));
                }
                *t = r;
            }
        }
    }

    // SAFETY: cada carga y cada escritura cae dentro de los `ROUND_LANES` valores.
    let load = |v: &[i32; ROUND_LANES]| -> [int32x4_t; VECTORS] {
        std::array::from_fn(|i| unsafe { vld1q_s32(v.as_ptr().add(4 * i)) })
    };
    let mut x = load(a);
    let mut y = load(b);
    let (pairs, odd) = table.as_chunks::<2>();
    let (inverse_pairs, inverse_odd) = inverses.as_chunks::<2>();
    for ([first, second], &[i, j]) in pairs.iter().zip(inverse_pairs) {
        step::<CANONICAL, FACTOR, CONSTANT>(first, i, &mut x, &y);
        step::<CANONICAL, FACTOR, CONSTANT>(second, j, &mut y, &x);
    }
    if let ([last], &[i]) = (odd, inverse_odd) {
        step::<CANONICAL, FACTOR, CONSTANT>(last, i, &mut x, &y);
        std::mem::swap(&mut x, &mut y);
    }
    for i in 0..VECTORS {
        // SAFETY: como en la carga.
        unsafe {
            vst1q_s32(a.as_mut_ptr().add(4 * i), x[i]);
            vst1q_s32(b.as_mut_ptr().add(4 * i), y[i]);
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn rounds_block<const CANONICAL: bool, const FACTOR: bool, const CONSTANT: bool>(
    table: &[[i32; 4]],
    inverses: &[i32],
    a: &mut [i32; ROUND_LANES],
    b: &mut [i32; ROUND_LANES],
) {
    for (&[k, c, square, m], &inverse) in table.iter().zip(inverses) {
        for (a, b) in a.iter_mut().zip(b.iter_mut()) {
            let factor = if FACTOR { square * *b + c } else { *b };
            let k = if CONSTANT { k } else { 0 };
            let sum = *a + *b * factor + k;
            let q = (i64::from(sum) * i64::from(inverse) + (1 << 30)) >> 31;
            let mut r = sum - q as i32 * m;
            if CANONICAL && r < 0 {
                r += m;
            }
            (*a, *b) = (*b, r);
        }
    }
}

/// Ronda con máscara de 16 bits: `[k, c, a, sum, mask, _, _, _]`, que aplica
/// `(x, y) → (y, t & mask)` con `s = k + y (a y + c)` y `t` la suma `x + s` si
/// `sum` es `0xFFFF` o `x ^ s` si es cero. Todas las de una tabla comparten
/// `mask`, así que solo se recorta al final: los bits de arriba no cambian los
/// de abajo.
pub type MaskRound = [u16; 8];

/// Ronda general: `[k, c, a, w, m, inv, mask, _]`, con `s` como en
/// [`MaskRound`], la mezcla `t = (x ^ s) + w (x & s)` sin truncar y el
/// resultado `(t mod m) & mask`, con `inv = round(2^31 / m)`.
pub type GeneralRound = [i32; 8];

fn assert_blocks(x: &[i32], y: &[i32]) {
    assert_eq!(x.len(), y.len(), "un segundo valor por cada primero");
    assert!(x.len().is_multiple_of(ROUND_LANES), "bloques incompletos");
}

/// Rondas con máscara sobre cada par, de 16 en 16 bits: solo cuentan los bits
/// bajos. Los dos valores salen recortados.
///
/// Las longitudes son iguales y múltiplos de [`ROUND_LANES`].
pub fn mask_rounds(table: &[MaskRound], x: &mut [i32], y: &mut [i32]) {
    assert_blocks(x, y);
    // Dos bloques a la vez: con uno la latencia de la ronda deja huecos.
    let (x_pairs, x_rest) = x.as_chunks_mut::<{ 2 * ROUND_LANES }>();
    let (y_pairs, y_rest) = y.as_chunks_mut::<{ 2 * ROUND_LANES }>();
    for (x, y) in x_pairs.iter_mut().zip(y_pairs) {
        mask_block::<{ 2 * ROUND_LANES }, { ROUND_LANES / 4 }>(table, x, y);
    }
    let x_rest = x_rest.as_chunks_mut::<ROUND_LANES>().0;
    let y_rest = y_rest.as_chunks_mut::<ROUND_LANES>().0;
    for (x, y) in x_rest.iter_mut().zip(y_rest) {
        mask_block::<ROUND_LANES, { ROUND_LANES / 8 }>(table, x, y);
    }
}

/// `LANES == 8 * VECTORS`.
#[cfg(target_arch = "aarch64")]
fn mask_block<const LANES: usize, const VECTORS: usize>(
    table: &[MaskRound],
    a: &mut [i32; LANES],
    b: &mut [i32; LANES],
) {
    use std::arch::aarch64::*;
    const { assert!(LANES == 8 * VECTORS) };

    #[inline(always)]
    fn step<const VECTORS: usize>(
        entry: &MaskRound,
        target: &mut [uint16x8_t; VECTORS],
        source: &[uint16x8_t; VECTORS],
    ) {
        // SAFETY: NEON forma parte de la base de aarch64 y la entrada tiene
        // los ocho valores que lee la carga.
        unsafe {
            let e = vld1q_u16(entry.as_ptr());
            let k = vdupq_laneq_u16::<0>(e);
            let c = vdupq_laneq_u16::<1>(e);
            let sum = vdupq_laneq_u16::<3>(e);
            for (t, &s) in target.iter_mut().zip(source) {
                let value = vmlaq_u16(k, s, vmlaq_laneq_u16::<2>(c, s, e));
                *t = vbslq_u16(sum, vaddq_u16(*t, value), veorq_u16(*t, value));
            }
        }
    }

    // SAFETY: cada carga y cada escritura cae dentro de los `LANES` valores.
    let load = |v: &[i32; LANES]| -> [uint16x8_t; VECTORS] {
        std::array::from_fn(|i| unsafe {
            let low = vld1q_s32(v.as_ptr().add(8 * i));
            let high = vld1q_s32(v.as_ptr().add(8 * i + 4));
            vreinterpretq_u16_s16(vmovn_high_s32(vmovn_s32(low), high))
        })
    };
    let mut x = load(a);
    let mut y = load(b);
    let (pairs, odd) = table.as_chunks::<2>();
    for [first, second] in pairs {
        step(first, &mut x, &y);
        step(second, &mut y, &x);
    }
    if let [last] = odd {
        step(last, &mut x, &y);
        std::mem::swap(&mut x, &mut y);
    }
    let mask = table.first().map_or(u16::MAX, |r| r[4]);
    for (values, lanes) in [(a, x), (b, y)] {
        for (i, v) in lanes.into_iter().enumerate() {
            // SAFETY: como en la carga.
            unsafe {
                let v = vandq_u16(v, vdupq_n_u16(mask));
                let at = values.as_mut_ptr().add(8 * i).cast::<u32>();
                vst1q_u32(at, vmovl_u16(vget_low_u16(v)));
                vst1q_u32(at.add(4), vmovl_high_u16(v));
            }
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn mask_block<const LANES: usize, const VECTORS: usize>(
    table: &[MaskRound],
    a: &mut [i32; LANES],
    b: &mut [i32; LANES],
) {
    for &[k, c, square, sum, ..] in table {
        for (a, b) in a.iter_mut().zip(b.iter_mut()) {
            let (x, y) = (*a as u16, *b as u16);
            let s = y.wrapping_mul(y.wrapping_mul(square).wrapping_add(c));
            let s = s.wrapping_add(k);
            let mixed = if sum != 0 { x.wrapping_add(s) } else { x ^ s };
            (*a, *b) = (*b, i32::from(mixed));
        }
    }
    let mask = table.first().map_or(u16::MAX, |r| r[4]);
    for v in a.iter_mut().chain(b) {
        *v &= i32::from(mask);
    }
}

/// Rondas generales sobre cada par. Quien llama garantiza que los valores y las
/// mezclas quedan en `[0, 2^24)`.
///
/// Las longitudes son iguales y múltiplos de [`ROUND_LANES`].
pub fn general_rounds(table: &[GeneralRound], x: &mut [i32], y: &mut [i32]) {
    assert_blocks(x, y);
    let x = x.as_chunks_mut::<ROUND_LANES>().0;
    let y = y.as_chunks_mut::<ROUND_LANES>().0;
    for (x, y) in x.iter_mut().zip(y) {
        general_block(table, x, y);
    }
}

#[cfg(target_arch = "aarch64")]
fn general_block(table: &[GeneralRound], a: &mut [i32; ROUND_LANES], b: &mut [i32; ROUND_LANES]) {
    use std::arch::aarch64::*;
    const VECTORS: usize = ROUND_LANES / 4;

    #[inline(always)]
    fn step(
        entry: &GeneralRound,
        target: &mut [int32x4_t; VECTORS],
        source: &[int32x4_t; VECTORS],
    ) {
        // SAFETY: NEON forma parte de la base de aarch64 y la entrada tiene
        // los ocho valores que leen las dos cargas.
        unsafe {
            let e = vld1q_s32(entry.as_ptr());
            let f = vld1q_s32(entry.as_ptr().add(4));
            let k = vdupq_laneq_s32::<0>(e);
            let c = vdupq_laneq_s32::<1>(e);
            let m = vdupq_laneq_s32::<0>(f);
            let inverse = vdupq_laneq_s32::<1>(f);
            let mask = vdupq_laneq_s32::<2>(f);
            for (t, &s) in target.iter_mut().zip(source) {
                let value = vmlaq_s32(k, s, vmlaq_laneq_s32::<2>(c, s, e));
                let carried = vandq_s32(*t, value);
                let mixed = vmlaq_laneq_s32::<3>(veorq_s32(*t, value), carried, e);
                let q = vqrdmulhq_s32(mixed, inverse);
                let r = vmlsq_s32(mixed, q, m);
                let negative = vshrq_n_s32::<31>(r);
                *t = vandq_s32(vaddq_s32(r, vandq_s32(negative, m)), mask);
            }
        }
    }

    // SAFETY: cada carga y cada escritura cae dentro de los `ROUND_LANES` valores.
    let load = |v: &[i32; ROUND_LANES]| -> [int32x4_t; VECTORS] {
        std::array::from_fn(|i| unsafe { vld1q_s32(v.as_ptr().add(4 * i)) })
    };
    let mut x = load(a);
    let mut y = load(b);
    let (pairs, odd) = table.as_chunks::<2>();
    for [first, second] in pairs {
        step(first, &mut x, &y);
        step(second, &mut y, &x);
    }
    if let [last] = odd {
        step(last, &mut x, &y);
        std::mem::swap(&mut x, &mut y);
    }
    for i in 0..VECTORS {
        // SAFETY: como en la carga.
        unsafe {
            vst1q_s32(a.as_mut_ptr().add(4 * i), x[i]);
            vst1q_s32(b.as_mut_ptr().add(4 * i), y[i]);
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn general_block(table: &[GeneralRound], a: &mut [i32; ROUND_LANES], b: &mut [i32; ROUND_LANES]) {
    for &[k, c, square, weight, m, _, mask, _] in table {
        for (a, b) in a.iter_mut().zip(b.iter_mut()) {
            let s = *b * (square * *b + c) + k;
            let mixed = (*a ^ s) + (*a & s) * weight;
            (*a, *b) = (*b, (mixed % m) & mask);
        }
    }
}

/// Las rondas de [`modular_rounds`] en la GPU, con Metal cargado al vuelo: el
/// resto de documentos no paga ni el enlace ni el arranque.
#[cfg(target_os = "macos")]
pub(crate) mod metal {
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::ptr::{NonNull, null_mut};

    type Id = *mut c_void;

    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    const RTLD_NOW: c_int = 2;
    /// Rondas por despacho: ninguno ocupa la GPU más de unos milisegundos.
    const DISPATCH_ROUNDS: usize = 5000;

    /// Los valores son enteros por debajo de 2^24 y `fma` no redondea, así que
    /// la aritmética en `float` es exacta. `rint` da un resto en
    /// `[-0,6 m, 0,6 m]`; con `canonical` se pasa a `[0, m)`.
    const SOURCE: &CStr = cr"
#include <metal_stdlib>
using namespace metal;

// `(x, y) -> (x + y (a y + c) + k, y)`, con `table[r] = (k, c, a, m)`: el nuevo
// valor queda en el primer operando. Con `square`, `a = 1` y `c = 0` en todas.
#define ROUND(to, from, r) { float4 e = table[r]; \
    float4 factor = square ? from : fma(from, float4(e.z), float4(e.y)); \
    float4 s = fma(from, factor, to + e.x); \
    to = fma(-rint(s * inverse), float4(m), s); }

template <bool square>
static void fixed_rounds(device int4 *pa, device int4 *pb, const device float4 *table, uint count) {
    float4 x = float4(*pa), y = float4(*pb);
    const float m = table[0].w, inverse = 1.0 / m;
    uint r = 0;
    // Ocho rondas por vuelta: la GPU pierde menos en el control del bucle.
    for (; r + 7 < count; r += 8) {
        ROUND(x, y, r) ROUND(y, x, r + 1) ROUND(x, y, r + 2) ROUND(y, x, r + 3)
        ROUND(x, y, r + 4) ROUND(y, x, r + 5) ROUND(x, y, r + 6) ROUND(y, x, r + 7)
    }
    for (; r < count; r++) {
        ROUND(x, y, r)
        float4 last = x;
        x = y;
        y = last;
    }
    *pa = int4(x);
    *pb = int4(y);
}

kernel void fixed_modulus(device int *a [[buffer(0)]], device int *b [[buffer(1)]],
    const device float4 *table [[buffer(2)]], constant uint &count [[buffer(3)]],
    uint i [[thread_position_in_grid]]) {
    fixed_rounds<false>((device int4 *)a + i, (device int4 *)b + i, table, count);
}

kernel void square_modulus(device int *a [[buffer(0)]], device int *b [[buffer(1)]],
    const device float4 *table [[buffer(2)]], constant uint &count [[buffer(3)]],
    uint i [[thread_position_in_grid]]) {
    fixed_rounds<true>((device int4 *)a + i, (device int4 *)b + i, table, count);
}

kernel void mixed_modulus(device int *a [[buffer(0)]], device int *b [[buffer(1)]],
    const device float4 *table [[buffer(2)]], constant uint &count [[buffer(3)]],
    uint i [[thread_position_in_grid]]) {
    device int4 *pa = (device int4 *)a + i, *pb = (device int4 *)b + i;
    float4 x = float4(*pa), y = float4(*pb);
    for (uint r = 0; r < count; r++) {
        float4 e = table[r];
        float4 s = fma(y, fma(y, float4(e.z), float4(e.y)), x + e.x);
        float4 rest = fma(-rint(s / e.w), float4(e.w), s);
        x = y;
        y = select(rest, rest + e.w, rest < 0.0);
    }
    *pa = int4(x);
    *pb = int4(y);
}

// Rondas con máscara: solo cuentan los 16 bits bajos.
#define MASKED(to, from, r) { ushort4 e = table[2 * (r)]; \
    ushort4 s = from * (from * e.z + e.y) + e.x; \
    to = select(to ^ s, to + s, bool4(e.w != 0)); }

kernel void mask_rounds(device int *a [[buffer(0)]], device int *b [[buffer(1)]],
    const device ushort4 *table [[buffer(2)]], constant uint &count [[buffer(3)]],
    uint i [[thread_position_in_grid]]) {
    device int4 *pa = (device int4 *)a + i, *pb = (device int4 *)b + i;
    ushort4 x = ushort4(*pa), y = ushort4(*pb);
    uint r = 0;
    for (; r + 7 < count; r += 8) {
        MASKED(x, y, r) MASKED(y, x, r + 1) MASKED(x, y, r + 2) MASKED(y, x, r + 3)
        MASKED(x, y, r + 4) MASKED(y, x, r + 5) MASKED(x, y, r + 6) MASKED(y, x, r + 7)
    }
    for (; r < count; r++) {
        MASKED(x, y, r)
        ushort4 last = x;
        x = y;
        y = last;
    }
    ushort mask = table[1].x;
    *pa = int4(x & mask);
    *pb = int4(y & mask);
}

kernel void general_rounds(device int *a [[buffer(0)]], device int *b [[buffer(1)]],
    const device int4 *table [[buffer(2)]], constant uint &count [[buffer(3)]],
    uint i [[thread_position_in_grid]]) {
    device int4 *pa = (device int4 *)a + i, *pb = (device int4 *)b + i;
    int4 x = *pa, y = *pb;
    for (uint r = 0; r < count; r++) {
        int4 e = table[2 * r], f = table[2 * r + 1];
        int4 s = y * (y * e.z + e.y) + e.x;
        int4 rest = (((x ^ s) + (x & s) * e.w) % f.x) & f.z;
        x = y;
        y = rest;
    }
    *pa = x;
    *pb = y;
}

// Deja exactos los valores de un tramo modular antes de pasar al siguiente:
// `table` es `(da, db, ma, mb)`.
kernel void settle(device int *a [[buffer(0)]], device int *b [[buffer(1)]],
    const device int4 *table [[buffer(2)]], constant uint &count [[buffer(3)]],
    uint i [[thread_position_in_grid]]) {
    device int4 *pa = (device int4 *)a + i, *pb = (device int4 *)b + i;
    int4 e = table[0];
    int4 x = (*pa - e.x) % e.z, y = (*pb - e.y) % e.w;
    *pa = select(x, x + e.z, x < 0);
    *pb = select(y, y + e.w, y < 0);
}
";

    #[repr(C)]
    struct Size {
        width: usize,
        height: usize,
        depth: usize,
    }

    /// Envía un mensaje de Objective-C con la firma indicada.
    macro_rules! send {
        ($api:expr, $obj:expr, $sel:literal $(, $arg:expr => $ty:ty)* ; $ret:ty) => {{
            let function: unsafe extern "C" fn(Id, Id $(, $ty)*) -> $ret =
                std::mem::transmute::<*mut c_void, _>($api.message);
            function($obj, ($api.selector)($sel.as_ptr()) $(, $arg)*)
        }};
    }

    #[derive(Clone, Copy)]
    struct Api {
        message: *mut c_void,
        selector: unsafe extern "C" fn(*const c_char) -> Id,
        class: unsafe extern "C" fn(*const c_char) -> Id,
        pool_push: unsafe extern "C" fn() -> *mut c_void,
        pool_pop: unsafe extern "C" fn(*mut c_void),
        copy_devices: unsafe extern "C" fn() -> Id,
    }

    fn symbol(library: &CStr, name: &CStr) -> Option<NonNull<c_void>> {
        // SAFETY: las dos cadenas acaban en cero y la biblioteca no se cierra.
        unsafe {
            let handle = NonNull::new(dlopen(library.as_ptr(), RTLD_NOW))?;
            NonNull::new(dlsym(handle.as_ptr(), name.as_ptr()))
        }
    }

    impl Api {
        fn load() -> Option<Self> {
            let objc = c"/usr/lib/libobjc.A.dylib";
            let metal = c"/System/Library/Frameworks/Metal.framework/Metal";
            let devices = symbol(metal, c"MTLCopyAllDevices")?.as_ptr();
            let message = symbol(objc, c"objc_msgSend")?.as_ptr();
            let selector = symbol(objc, c"sel_registerName")?.as_ptr();
            let class = symbol(objc, c"objc_getClass")?.as_ptr();
            let push = symbol(objc, c"objc_autoreleasePoolPush")?.as_ptr();
            let pop = symbol(objc, c"objc_autoreleasePoolPop")?.as_ptr();
            // SAFETY: cada puntero es la función del nombre pedido y cada tipo
            // es su firma en las cabeceras del sistema.
            unsafe {
                Some(Self {
                    message,
                    selector: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*const c_char) -> Id,
                    >(selector),
                    class: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*const c_char) -> Id,
                    >(class),
                    pool_push: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn() -> *mut c_void,
                    >(push),
                    pool_pop: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void)>(
                        pop,
                    ),
                    copy_devices: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> Id>(
                        devices,
                    ),
                })
            }
        }
    }

    /// Un tramo de rondas para la GPU.
    pub(crate) struct GpuStage {
        pub(crate) kernel: GpuKernel,
        /// La tabla del kernel, en palabras de 16 bytes.
        pub(crate) table: Vec<[u32; 4]>,
        pub(crate) rounds: usize,
    }

    #[derive(Clone, Copy)]
    pub(crate) enum GpuKernel {
        /// `fixed`: un solo módulo en todo el tramo.
        Modular {
            fixed: bool,
            squares: bool,
        },
        Mask,
        General,
        /// Una sola «ronda»: `(da, db, ma, mb)`.
        Settle,
    }

    impl GpuKernel {
        fn name(self) -> &'static CStr {
            match self {
                Self::Modular { fixed: false, .. } => c"mixed_modulus",
                Self::Modular { squares: true, .. } => c"square_modulus",
                Self::Modular { .. } => c"fixed_modulus",
                Self::Mask => c"mask_rounds",
                Self::General => c"general_rounds",
                Self::Settle => c"settle",
            }
        }
    }

    /// Un tramo ya cargado en la GPU.
    struct Loaded {
        pipeline: Id,
        table: Id,
        rounds: usize,
        /// Bytes de la tabla por ronda.
        stride: usize,
    }

    /// Por qué no hay GPU.
    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum OpenError {
        /// No hay Metal o no hay ningún dispositivo.
        NoDevice,
        /// Hay GPU, pero la biblioteca no compila o no se puede preparar.
        Build,
    }

    /// GPU preparada para unas rondas concretas.
    pub(crate) struct Gpu {
        api: Api,
        device: Id,
        queue: Id,
        stages: Vec<Loaded>,
        a: Id,
        b: Id,
        capacity: usize,
    }

    impl Drop for Gpu {
        fn drop(&mut self) {
            let stages = self.stages.iter().flat_map(|s| [s.table, s.pipeline]);
            let owned = stages.chain([self.a, self.b, self.queue, self.device]);
            // SAFETY: cada objeto se creó con `new…` o `Create…`, así que es
            // nuestro, y ningún envío sigue en marcha: `run` los espera.
            unsafe {
                let api = self.api;
                for object in owned {
                    send!(api, object, c"release"; ());
                }
            }
        }
    }

    // SAFETY: los objetos de Metal se pueden usar desde cualquier hilo, y `Gpu`
    // solo se usa desde uno a la vez porque `run` pide `&mut self`.
    unsafe impl Send for Gpu {}

    impl Gpu {
        /// `capacity` es el máximo de carriles de un `run`.
        pub(crate) fn open(stages: &[GpuStage], capacity: usize) -> Result<Self, OpenError> {
            let api = Api::load().ok_or(OpenError::NoDevice)?;
            // SAFETY: los selectores y sus firmas son los de `Metal.h`; los
            // búferes se crean con el tamaño que luego se copia en ellos.
            unsafe {
                let pool = (api.pool_push)();
                let device = Self::first_device(&api);
                let gpu = device
                    .ok_or(OpenError::NoDevice)
                    .and_then(|d| Self::build(api, d, stages, capacity).ok_or(OpenError::Build));
                (api.pool_pop)(pool);
                gpu
            }
        }

        /// # Safety
        /// Necesita un `autoreleasepool` abierto y un `device` propio.
        unsafe fn build(
            api: Api,
            device: Id,
            stages: &[GpuStage],
            capacity: usize,
        ) -> Option<Self> {
            // SAFETY: ver `open`.
            unsafe {
                let library = Self::compile(&api, device)?;
                let buffer = |bytes: usize| {
                    let made = send!(api, device, c"newBufferWithLength:options:",
                        bytes => usize, 0 => usize; Id);
                    NonNull::new(made).map(NonNull::as_ptr)
                };
                let mut gpu = Self {
                    api,
                    device,
                    queue: NonNull::new(send!(api, device, c"newCommandQueue"; Id))?.as_ptr(),
                    stages: Vec::with_capacity(stages.len()),
                    a: buffer(capacity * 4)?,
                    b: buffer(capacity * 4)?,
                    capacity,
                };
                for stage in stages {
                    let bytes = std::mem::size_of_val(&stage.table[..]);
                    let loaded = Loaded {
                        pipeline: Self::pipeline(&api, device, library, stage.kernel.name())?,
                        table: buffer(bytes)?,
                        rounds: stage.rounds,
                        stride: bytes / stage.rounds,
                    };
                    let contents = send!(api, loaded.table, c"contents"; *mut [u32; 4]);
                    std::ptr::copy_nonoverlapping(
                        stage.table.as_ptr(),
                        contents,
                        stage.table.len(),
                    );
                    gpu.stages.push(loaded);
                }
                send!(api, library, c"release"; ());
                Some(gpu)
            }
        }

        /// El primer dispositivo, propiedad de quien llama. `MTLCopyAllDevices`
        /// tarda una quinta parte que `MTLCreateSystemDefaultDevice`, que
        /// además pregunta por la pantalla.
        ///
        /// # Safety
        /// Como `build`.
        unsafe fn first_device(api: &Api) -> Option<Id> {
            // SAFETY: ver `open`; la matriz es nuestra y el dispositivo se
            // retiene antes de soltarla.
            unsafe {
                let devices = NonNull::new((api.copy_devices)())?.as_ptr();
                let device = if send!(api, devices, c"count"; usize) == 0 {
                    None
                } else {
                    let first = send!(api, devices, c"objectAtIndex:", 0 => usize; Id);
                    NonNull::new(send!(api, first, c"retain"; Id)).map(NonNull::as_ptr)
                };
                send!(api, devices, c"release"; ());
                device
            }
        }

        /// # Safety
        /// Como `build`.
        unsafe fn string(api: &Api, text: &CStr) -> Id {
            // SAFETY: ver `open`.
            unsafe {
                let class = (api.class)(c"NSString".as_ptr());
                send!(api, class, c"stringWithUTF8String:", text.as_ptr() => *const c_char; Id)
            }
        }

        /// La biblioteca con todos los kernels, propiedad de quien llama.
        ///
        /// # Safety
        /// `device` es un `MTLDevice` y hay un `autoreleasepool` abierto.
        unsafe fn compile(api: &Api, device: Id) -> Option<Id> {
            // SAFETY: ver `open`.
            unsafe {
                let class = (api.class)(c"MTLCompileOptions".as_ptr());
                let options = send!(api, send!(api, class, c"alloc"; Id), c"init"; Id);
                send!(api, options, c"setFastMathEnabled:", false => bool; ());
                let library = send!(api, device, c"newLibraryWithSource:options:error:",
                    Self::string(api, SOURCE) => Id, options => Id, null_mut() => *mut Id; Id);
                send!(api, options, c"release"; ());
                Some(NonNull::new(library)?.as_ptr())
            }
        }

        /// # Safety
        /// Como `compile`, con `library` recién compilada en `device`.
        unsafe fn pipeline(api: &Api, device: Id, library: Id, kernel_name: &CStr) -> Option<Id> {
            // SAFETY: ver `open`.
            unsafe {
                let kernel = send!(api, library, c"newFunctionWithName:",
                    Self::string(api, kernel_name) => Id; Id);
                let kernel = NonNull::new(kernel)?.as_ptr();
                let pipeline = send!(api, device, c"newComputePipelineStateWithFunction:error:",
                    kernel => Id, null_mut() => *mut Id; Id);
                send!(api, kernel, c"release"; ());
                Some(NonNull::new(pipeline)?.as_ptr())
            }
        }

        /// Aplica las rondas en el sitio. Si devuelve `false`, `a` y `b` quedan
        /// como estaban. Las longitudes son iguales, múltiplos de 4 y no pasan
        /// de la capacidad.
        pub(crate) fn run(&mut self, a: &mut [i32], b: &mut [i32]) -> bool {
            assert_eq!(a.len(), b.len(), "un segundo valor por cada primero");
            assert!(a.len().is_multiple_of(4) && a.len() <= self.capacity);
            // SAFETY: los búferes tienen `capacity` enteros y la GPU ha
            // terminado con ellos cuando se vuelven a leer.
            unsafe {
                let api = self.api;
                let pool = (api.pool_push)();
                let pa = send!(api, self.a, c"contents"; *mut i32);
                let pb = send!(api, self.b, c"contents"; *mut i32);
                std::ptr::copy_nonoverlapping(a.as_ptr(), pa, a.len());
                std::ptr::copy_nonoverlapping(b.as_ptr(), pb, b.len());
                let done = self.submit(a.len() / 4);
                if done {
                    std::ptr::copy_nonoverlapping(pa, a.as_mut_ptr(), a.len());
                    std::ptr::copy_nonoverlapping(pb, b.as_mut_ptr(), b.len());
                }
                (api.pool_pop)(pool);
                done
            }
        }

        /// # Safety
        /// Hay un `autoreleasepool` abierto y los búferes tienen `4 * threads`.
        unsafe fn submit(&self, threads: usize) -> bool {
            /// `MTLCommandBufferStatusCompleted`.
            const COMPLETED: usize = 4;
            // SAFETY: ver `open`.
            unsafe {
                let api = self.api;
                let commands = send!(api, self.queue, c"commandBuffer"; Id);
                if commands.is_null() {
                    return false;
                }
                for stage in &self.stages {
                    if !self.encode(commands, stage, threads) {
                        return false;
                    }
                }
                send!(api, commands, c"commit"; ());
                send!(api, commands, c"waitUntilCompleted"; ());
                send!(api, commands, c"status"; usize) == COMPLETED
            }
        }

        /// Añade a `commands` los despachos de un tramo.
        ///
        /// # Safety
        /// Como `submit`, con `commands` sin confirmar.
        unsafe fn encode(&self, commands: Id, stage: &Loaded, threads: usize) -> bool {
            // SAFETY: ver `open`.
            unsafe {
                let api = self.api;
                let width = send!(api, stage.pipeline, c"maxTotalThreadsPerThreadgroup"; usize);
                for first in (0..stage.rounds).step_by(DISPATCH_ROUNDS) {
                    let count = (stage.rounds - first).min(DISPATCH_ROUNDS) as u32;
                    let encoder = send!(api, commands, c"computeCommandEncoder"; Id);
                    if encoder.is_null() {
                        return false;
                    }
                    send!(api, encoder, c"setComputePipelineState:", stage.pipeline => Id; ());
                    let offset = first * stage.stride;
                    for (index, buffer, offset) in
                        [(0, self.a, 0), (1, self.b, 0), (2, stage.table, offset)]
                    {
                        send!(api, encoder, c"setBuffer:offset:atIndex:",
                            buffer => Id, offset => usize, index => usize; ());
                    }
                    send!(api, encoder, c"setBytes:length:atIndex:",
                        (&raw const count).cast() => *const c_void, 4 => usize, 3 => usize; ());
                    let grid = Size {
                        width: threads,
                        height: 1,
                        depth: 1,
                    };
                    let group = Size {
                        width,
                        height: 1,
                        depth: 1,
                    };
                    send!(api, encoder, c"dispatchThreads:threadsPerThreadgroup:",
                        grid => Size, group => Size; ());
                    send!(api, encoder, c"endEncoding"; ());
                }
                true
            }
        }
    }
}

/// Sin Metal no hay GPU: todo va por la CPU.
#[cfg(not(target_os = "macos"))]
// Sin Metal los tramos se construyen igual, pero nadie los lee.
#[allow(dead_code)]
pub(crate) mod metal {
    pub(crate) struct GpuStage {
        pub(crate) kernel: GpuKernel,
        pub(crate) table: Vec<[u32; 4]>,
        pub(crate) rounds: usize,
    }

    #[derive(Clone, Copy)]
    pub(crate) enum GpuKernel {
        Modular { fixed: bool, squares: bool },
        Mask,
        General,
        Settle,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum OpenError {
        NoDevice,
        Build,
    }

    pub(crate) struct Gpu;

    impl Gpu {
        pub(crate) fn open(_: &[GpuStage], _: usize) -> Result<Self, OpenError> {
            Err(OpenError::NoDevice)
        }

        pub(crate) fn run(&mut self, _: &mut [i32], _: &mut [i32]) -> bool {
            false
        }
    }
}

/// Pool de hilos persistente con ámbito. Los hilos esperan dormidos en vez de
/// lanzarse en cada región paralela. Cada tarea ocupa un hilo libre (se crean
/// los que falten), así que las tareas de una región pueden esperarse entre sí
/// y las regiones pueden anidarse sin bloquearse.
pub(crate) mod threads {
    use crate::pauses::{Point, pause_at};
    use std::any::Any;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, LockResult, Mutex, MutexGuard, PoisonError};
    use std::thread::Builder;
    use std::time::{Duration, Instant};

    type Job = dyn Fn(usize) + Sync;
    type Panic = Box<dyn Any + Send>;

    /// Pila de cada hilo. El modo exacto admite hasta 300 niveles de nodos
    /// anidados, con marcos grandes; 64 MiB dejan más de 200 KiB por nivel. La
    /// reserva es virtual y solo se toca lo que se usa.
    const STACK_SIZE: usize = 64 * 1024 * 1024;

    static IDLE: Mutex<Vec<Arc<Slot>>> = Mutex::new(Vec::new());

    /// Lo que han hecho los hilos desde la última lectura, para diagnosticar
    /// una medida.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct Stats {
        /// Regiones paralelas del pool.
        pub regions: u64,
        /// Tareas que arrancó un hilo del pool.
        pub tasks: u64,
        /// Suma de lo que tardó cada tarea en arrancar desde que se repartió.
        pub wake_ns: u64,
        /// La tarea que más tardó en arrancar.
        pub wake_max_ns: u64,
        /// Veces que un hilo durmió esperando a otro.
        pub waits: u64,
        /// Tiempo dormido en esas esperas, sumado entre hilos.
        pub wait_ns: u64,
    }

    static REGIONS: AtomicU64 = AtomicU64::new(0);
    static TASKS: AtomicU64 = AtomicU64::new(0);
    static WAKE_NS: AtomicU64 = AtomicU64::new(0);
    static WAKE_MAX_NS: AtomicU64 = AtomicU64::new(0);
    static WAITS: AtomicU64 = AtomicU64::new(0);
    static WAIT_NS: AtomicU64 = AtomicU64::new(0);

    /// Lee los contadores y los pone a cero.
    pub fn take_stats() -> Stats {
        let take = |counter: &AtomicU64| counter.swap(0, Ordering::Relaxed);
        Stats {
            regions: take(&REGIONS),
            tasks: take(&TASKS),
            wake_ns: take(&WAKE_NS),
            wake_max_ns: take(&WAKE_MAX_NS),
            waits: take(&WAITS),
            wait_ns: take(&WAIT_NS),
        }
    }

    fn nanos_since(start: Instant) -> u64 {
        u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Apunta lo que tardó en arrancar una tarea repartida en `born`.
    fn woke(born: Instant) {
        let nanos = nanos_since(born);
        TASKS.fetch_add(1, Ordering::Relaxed);
        WAKE_NS.fetch_add(nanos, Ordering::Relaxed);
        WAKE_MAX_NS.fetch_max(nanos, Ordering::Relaxed);
    }

    /// Retraso artificial tras cada despertar, solo con la feature
    /// `slow-wake`: emula una máquina donde un hilo dormido tarda en volver a
    /// correr. Lo fija `TESEO_WAKE_DELAY_US`, en microsegundos.
    #[cfg(feature = "slow-wake")]
    fn wake_delay() -> std::time::Duration {
        static DELAY: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
        *DELAY.get_or_init(|| {
            let micros = std::env::var("TESEO_WAKE_DELAY_US")
                .ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .unwrap_or(0);
            std::time::Duration::from_micros(micros)
        })
    }

    /// Alarga una espera ya terminada como si el hilo hubiera despertado
    /// tarde: sigue dormido, con el cerrojo suelto, hasta cumplir el retraso.
    /// Si en ese rato se traga un aviso que iba para otro hilo, lo repite.
    #[cfg(feature = "slow-wake")]
    fn oversleep<'a, T>(condvar: &Condvar, mut guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        let deadline = Instant::now() + wake_delay();
        let mut swallowed = false;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (next, timeout) = condvar
                .wait_timeout(guard, left)
                .unwrap_or_else(PoisonError::into_inner);
            guard = next;
            swallowed |= !timeout.timed_out();
        }
        if swallowed {
            condvar.notify_all();
        }
        guard
    }

    /// `Condvar::wait` que apunta cuánto durmió el hilo. Para las esperas de
    /// un hilo a otro dentro de una página, no para los hilos libres del pool.
    pub(crate) fn wait<'a, T>(
        condvar: &Condvar,
        guard: MutexGuard<'a, T>,
    ) -> LockResult<MutexGuard<'a, T>> {
        let start = Instant::now();
        pause_at(Point::Sleep);
        let result = condvar.wait(guard);
        #[cfg(feature = "slow-wake")]
        let result = result.map(|guard| oversleep(condvar, guard));
        WAITS.fetch_add(1, Ordering::Relaxed);
        WAIT_NS.fetch_add(nanos_since(start), Ordering::Relaxed);
        result
    }

    struct Task {
        job: &'static Job,
        index: usize,
        region: Arc<Region>,
        /// Cuándo se repartió, para el diagnóstico.
        born: Instant,
    }

    /// Lo que guarda el cerrojo de un hilo: la tarea y si duerme.
    #[derive(Default)]
    struct SlotState {
        task: Option<Task>,
        /// Duerme en `wake`: quien reparte debe avisarle. Solo cambia con el
        /// cerrojo cogido, así el aviso no se pierde.
        asleep: bool,
        /// Orden de volver a girar aunque no haya tarea (`rouse`).
        rouse: bool,
        /// Cuándo se avisó al hilo dormido, para aprender lo que tarda en volver.
        notified_at: Option<Instant>,
    }

    #[derive(Default)]
    struct Slot {
        state: Mutex<SlotState>,
        wake: Condvar,
        /// Hay tarea esperando. Los hilos que giran miran solo esto, sin
        /// cerrojo ni llamadas al sistema.
        pending: AtomicBool,
        /// Espejo de `SlotState::asleep` para elegir a quién repartir antes;
        /// es una pista, no sincroniza nada.
        asleep_hint: AtomicBool,
    }

    /// Tareas pendientes de una región y el primer pánico.
    struct Region {
        state: Mutex<(usize, Option<Panic>)>,
        done: Condvar,
        /// Ya no quedan tareas: quien espera la región gira sobre esto antes
        /// de dormir.
        finished: AtomicBool,
    }

    /// Despertar que no compensa esperar girando: el pool no gira.
    const CHEAP_WAKE_NS: u64 = 400_000;
    /// Tope de lo que gira cualquier espera, por mucho que cueste despertar.
    pub(crate) const MAX_SPIN: Duration = Duration::from_millis(20);
    /// Tiempo máximo de la calibración al arrancar.
    const CALIBRATION_LIMIT: Duration = Duration::from_millis(60);

    /// Lo que cuesta despertar a un hilo dormido en esta máquina, en
    /// nanosegundos: la mediana de `RECENT_NS`. Cero hasta saberlo: no se
    /// gira. Solo es una pista, no sincroniza nada.
    static WAKE_COST_NS: AtomicU64 = AtomicU64::new(0);
    /// Los últimos despertares: los llena `calibrate_wake` y los renuevan
    /// los reales (`learn_wake`). Con la mediana, un despertar suelto que
    /// llega tarde (el sistema dio el núcleo a otro) no enciende el giro;
    /// una máquina donde todos tardan sí, en cuanto lo hacen tres.
    static RECENT_NS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    static RECENT_AT: AtomicUsize = AtomicUsize::new(0);
    /// Lo que midió la calibración inicial, en nanosegundos (0: sin calibrar).
    static MEASURED_NS: AtomicU64 = AtomicU64::new(0);

    /// Lo que cuesta ahora despertar a un hilo dormido.
    pub(crate) fn wake_cost() -> Duration {
        Duration::from_nanos(WAKE_COST_NS.load(Ordering::Relaxed))
    }

    /// Lo que midió la calibración inicial, en microsegundos.
    pub(crate) fn measured_wake_us() -> u64 {
        MEASURED_NS.load(Ordering::Relaxed) / 1000
    }

    /// Anota lo que tardó un hilo en volver tras un aviso.
    pub(crate) fn learn_wake(ns: u64) {
        #[cfg(test)]
        if FROZEN.load(Ordering::Relaxed) {
            return;
        }
        let seen = ns.min(u64::try_from(MAX_SPIN.as_nanos()).unwrap_or(u64::MAX));
        // Relaxed: son pistas; una carrera entre dos hilos pierde una muestra.
        let at = RECENT_AT.fetch_add(1, Ordering::Relaxed) % RECENT_NS.len();
        RECENT_NS[at].store(seen, Ordering::Relaxed);
        let recent = RECENT_NS.each_ref().map(|v| v.load(Ordering::Relaxed));
        WAKE_COST_NS.store(median(recent), Ordering::Relaxed);
    }

    fn median(mut values: [u64; 5]) -> u64 {
        values.sort_unstable();
        values[values.len() / 2]
    }

    /// Cuánto gira una espera antes de dormir: nada si despertar es barato
    /// (girar solo le quita el núcleo a quien trabaja) y, si no, el doble de lo
    /// que cuesta despertar, con tope: dormir solo compensa si el trabajo tarda
    /// más que eso y nunca cuesta más del doble que acertar.
    pub(crate) fn spin_budget() -> Duration {
        // Sin núcleos libres tampoco giran las esperas de las tuberías.
        if congested(nanos_since(base())) {
            Duration::ZERO
        } else {
            budget_for(wake_cost())
        }
    }

    fn budget_for(cost: Duration) -> Duration {
        if cost.as_nanos() < u128::from(CHEAP_WAKE_NS) {
            Duration::ZERO
        } else {
            (cost * 2).min(MAX_SPIN)
        }
    }

    /// Con el coste fijado a mano, los despertares de otras pruebas no lo
    /// cambian.
    #[cfg(test)]
    static FROZEN: AtomicBool = AtomicBool::new(false);

    /// Fija el coste a mano (pruebas) hasta `unfreeze_for_tests`.
    #[cfg(test)]
    pub(crate) fn set_wake_cost_for_tests(ns: u64) {
        FROZEN.store(true, Ordering::Relaxed);
        WAKE_COST_NS.store(ns, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn unfreeze_for_tests() {
        FROZEN.store(false, Ordering::Relaxed);
    }

    /// Duerme un hilo de verdad y lo despierta `rounds` veces, dejándolo
    /// dormir `dwell` antes de cada aviso. Da lo que tardó en volver cada vez
    /// (mediana de las que cupieron antes de `limit`), o `None` si ninguna.
    fn measure_wake(dwell: Duration, rounds: usize, limit: Duration) -> Option<u64> {
        let deadline = Instant::now() + limit;
        // (turno, instante en que volvió el hilo)
        let shared = Arc::new((Mutex::new((0usize, None::<Instant>)), Condvar::new()));
        let echo = Arc::clone(&shared);
        let sleeper = Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let (state, condvar) = &*echo;
                let mut guard = lock(state);
                let mut handled = 0;
                loop {
                    while guard.0 == handled {
                        guard = wait(condvar, guard).unwrap_or_else(PoisonError::into_inner);
                    }
                    if guard.0 == usize::MAX {
                        return;
                    }
                    handled = guard.0;
                    guard.1 = Some(Instant::now());
                    condvar.notify_all();
                }
            })
            .ok()?;
        let (state, condvar) = &*shared;
        let mut samples = Vec::with_capacity(rounds);
        for round in 1..=rounds {
            std::thread::sleep(dwell);
            let mut guard = lock(state);
            let sent = Instant::now();
            guard.0 = round;
            guard.1 = None;
            condvar.notify_all();
            // Si no vuelve a tiempo, cuenta lo esperado y se acaba.
            while guard.1.is_none() {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                guard = condvar
                    .wait_timeout(guard, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            let back = guard.1.unwrap_or_else(Instant::now);
            samples.push(u64::try_from(back.duration_since(sent).as_nanos()).unwrap_or(u64::MAX));
            if guard.1.is_none() || Instant::now() >= deadline {
                break;
            }
        }
        lock(state).0 = usize::MAX;
        condvar.notify_all();
        // Un hilo que sigue dormido por `slow-wake` se desprende: acabará solo.
        drop(sleeper);
        samples.sort_unstable();
        samples.get(samples.len() / 2).copied()
    }

    /// Mide al arrancar lo que cuesta despertar un hilo y fija con ello el
    /// coste inicial. Dura como mucho 60 ms. Va antes de poner el reloj.
    pub fn calibrate_wake() {
        let dwell = Duration::from_millis(2);
        if let Some(ns) = measure_wake(dwell, 7, CALIBRATION_LIMIT) {
            MEASURED_NS.store(ns.max(1), Ordering::Relaxed);
            // Lo que pasa del tope de giro no es el coste de despertar sino
            // una máquina sin núcleos libres: girar allí estorba. El coste se
            // queda sin saber y lo fijan los despertares reales.
            if Duration::from_nanos(ns) < MAX_SPIN {
                for slot in &RECENT_NS {
                    slot.store(ns.max(1), Ordering::Relaxed);
                }
                WAKE_COST_NS.store(ns.max(1), Ordering::Relaxed);
            }
        }
    }

    /// Última orden de `rouse`, en nanosegundos desde `base`. Los hilos que
    /// giran alargan con ella su presupuesto sin ninguna llamada al sistema.
    static ROUSED_NS: AtomicU64 = AtomicU64::new(0);

    fn base() -> Instant {
        static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        *BASE.get_or_init(Instant::now)
    }

    /// Gira hasta que `ready` sea cierto o pase `budget` desde que empezó o
    /// desde el último `rouse`. Con muchos más hilos que núcleos cede el turno
    /// de vez en cuando, para no quitarle el núcleo al hilo que sí tiene
    /// trabajo.
    fn spin_until(budget: Duration, rousable: bool, ready: impl Fn() -> bool) -> bool {
        if budget.is_zero() {
            return ready();
        }
        // Relaxed: es un simple contador de cupo, no ordena otros datos.
        let taken = SPINNING.fetch_add(1, Ordering::Relaxed);
        let found = if taken < spin_cap() {
            spin_loop_until(budget, rousable, &ready)
        } else {
            ready()
        };
        SPINNING.fetch_sub(1, Ordering::Relaxed);
        found
    }

    /// Hilos girando ahora mismo. Con más hilos que núcleos, los que giran
    /// de más le quitan el núcleo al que sí trabaja (medido con 20 hilos en
    /// 10 núcleos: `babel` p2 un 39 % más lento).
    static SPINNING: AtomicUsize = AtomicUsize::new(0);

    /// Cuántos hilos pueden girar a la vez: tantos como núcleos (los del
    /// pool más el que lanza la región, que también gira al esperar).
    fn spin_cap() -> usize {
        static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *CAP.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
    }

    /// Un hilo que gira y no vuelve a correr en este tiempo es que el sistema
    /// lo sacó del núcleo para dar paso a otro: hay más trabajo que núcleos.
    const PREEMPTED_NS: u64 = 200_000;
    /// Tres de esas expulsiones seguidas, con menos de 10 ms entre ellas,
    /// apagan el giro durante 200 ms: girar entonces solo le quita el núcleo
    /// a quien trabaja (con 10 procesos ajenos compitiendo, `oraculo` iba un
    /// 25 % más lento).
    const CONGESTION_WINDOW_NS: u64 = 10_000_000;
    const CONGESTION_HOLD_NS: u64 = 200_000_000;
    static PREEMPTIONS: AtomicU64 = AtomicU64::new(0);
    static LAST_PREEMPTION_NS: AtomicU64 = AtomicU64::new(0);
    static CONGESTED_UNTIL_NS: AtomicU64 = AtomicU64::new(0);

    fn congested(now: u64) -> bool {
        // Relaxed: son pistas estadísticas; equivocarse un poco no rompe nada.
        now < CONGESTED_UNTIL_NS.load(Ordering::Relaxed)
    }

    fn note_preemption(now: u64) {
        let last = LAST_PREEMPTION_NS.swap(now, Ordering::Relaxed);
        let count = if now.saturating_sub(last) < CONGESTION_WINDOW_NS {
            PREEMPTIONS.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            PREEMPTIONS.store(1, Ordering::Relaxed);
            1
        };
        if count >= 3 {
            CONGESTED_UNTIL_NS.store(now + CONGESTION_HOLD_NS, Ordering::Relaxed);
        }
    }

    fn spin_loop_until(budget: Duration, rousable: bool, ready: &impl Fn() -> bool) -> bool {
        let start = nanos_since(base());
        let budget = u64::try_from(budget.as_nanos()).unwrap_or(u64::MAX);
        let mut last = start;
        let mut rounds = 0u32;
        loop {
            for _ in 0..32 {
                if ready() {
                    return true;
                }
                std::hint::spin_loop();
            }
            let now = nanos_since(base());
            if now - last > PREEMPTED_NS {
                note_preemption(now);
            }
            last = now;
            // Relaxed: es solo un plazo, no ordena nada más.
            let from = if rousable {
                start.max(ROUSED_NS.load(Ordering::Relaxed))
            } else {
                start
            };
            if now >= from.saturating_add(budget) || congested(now) {
                return false;
            }
            rounds += 1;
            if rounds.is_multiple_of(64) {
                std::thread::yield_now();
                // Ceder el turno ya puede tardar: no cuenta como expulsión.
                last = nanos_since(base());
            }
        }
    }

    /// Gira hasta que `ready` sea cierto o se acabe el presupuesto de giro.
    /// Para esperas cortas de un hilo a otro: evita dormir si el aviso llega
    /// enseguida. Devuelve si `ready` se cumplió.
    pub(crate) fn spin_wait(ready: impl Fn() -> bool) -> bool {
        spin_until(spin_budget(), false, ready)
    }

    impl Region {
        /// Descuenta una tarea con el cerrojo de `state` cogido.
        fn finish_one(&self, state: &mut (usize, Option<Panic>)) {
            state.0 -= 1;
            if state.0 == 0 {
                // Release: quien gira y lo ve cierto ya ve los efectos de
                // todas las tareas (las escrituras de cada una están
                // ordenadas por el cerrojo de `state`).
                pause_at(Point::Pool);
                self.finished.store(true, Ordering::Release);
                self.done.notify_one();
            }
        }
    }

    /// Espera a todas las tareas de la región, también si quien las lanzó
    /// entra en pánico: hasta entonces su préstamo sigue en uso.
    struct Wait<'a>(&'a Region);

    impl Drop for Wait<'_> {
        fn drop(&mut self) {
            // Los rezagados suelen acabar enseguida: se les espera girando.
            spin_until(spin_budget(), false, || {
                self.0.finished.load(Ordering::Acquire)
            });
            let mut state = lock(&self.0.state);
            while state.0 > 0 {
                state = wait(&self.0.done, state).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Espera la siguiente tarea: primero girando, luego dormido.
    fn next_task(slot: &Slot) -> Task {
        loop {
            slot.asleep_hint.store(false, Ordering::Relaxed);
            // Acquire: empareja con el Release de quien reparte.
            spin_until(spin_budget(), true, || slot.pending.load(Ordering::Acquire));
            let mut state = lock(&slot.state);
            loop {
                if let Some(task) = state.task.take() {
                    slot.pending.store(false, Ordering::Relaxed);
                    return task;
                }
                if state.rouse {
                    state.rouse = false;
                    break;
                }
                pause_at(Point::Pool);
                state.asleep = true;
                state.notified_at = None;
                slot.asleep_hint.store(true, Ordering::Relaxed);
                state = slot
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                #[cfg(feature = "slow-wake")]
                {
                    state = oversleep(&slot.wake, state);
                }
                // Solo ahora ha despertado de verdad: `rouse_and_wait` mira
                // la pista para saber cuándo puede seguir.
                state.asleep = false;
                slot.asleep_hint.store(false, Ordering::Relaxed);
                if let Some(at) = state.notified_at.take() {
                    learn_wake(nanos_since(at));
                }
            }
        }
    }

    fn work(slot: Arc<Slot>) {
        loop {
            let Task {
                job,
                index,
                region,
                born,
            } = next_task(&slot);
            woke(born);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                pause_at(Point::Start);
                job(index)
            }));
            // Libre antes de avisar: la región siguiente ya lo encuentra.
            lock(&IDLE).push(Arc::clone(&slot));
            let mut state = lock(&region.state);
            if let Err(payload) = result {
                state.1.get_or_insert(payload);
            }
            region.finish_one(&mut state);
        }
    }

    /// Da la tarea a un hilo. Si gira no hay ninguna llamada al sistema: solo
    /// se avisa al que duerme.
    fn deliver(slot: &Slot, task: Task) {
        pause_at(Point::Pool);
        let notify = {
            let mut state = lock(&slot.state);
            state.task = Some(task);
            // Release: el hilo que gira ve la tarea ya escrita.
            slot.pending.store(true, Ordering::Release);
            if state.asleep && state.notified_at.is_none() {
                state.notified_at = Some(Instant::now());
            }
            state.asleep
        };
        if notify {
            pause_at(Point::Pool);
            slot.wake.notify_one();
        }
    }

    /// Despierta a los hilos libres que duermen para que ya estén girando
    /// cuando llegue la región. Llámese al empezar una fase larga en serie.
    pub(crate) fn rouse() {
        if spin_budget().is_zero() {
            return;
        }
        ROUSED_NS.store(nanos_since(base()), Ordering::Relaxed);
        let idle: Vec<_> = lock(&IDLE).clone();
        for slot in idle
            .iter()
            .filter(|s| s.asleep_hint.load(Ordering::Relaxed))
        {
            let notify = {
                let mut state = lock(&slot.state);
                // Con la orden ya dada no se repite el aviso: el hilo aún
                // está despertando.
                let notify = state.asleep && !state.rouse;
                state.rouse |= notify;
                if notify && state.notified_at.is_none() {
                    state.notified_at = Some(Instant::now());
                }
                notify
            };
            if notify {
                slot.wake.notify_one();
            }
        }
    }

    /// `rouse` y, además, espera a que los hilos libres estén girando, como
    /// mucho `limit`. Para los puntos donde esperar no cuesta o cuesta menos
    /// que encontrarse a los hilos dormidos en la primera región: al acabar
    /// el calentamiento y al acabar de abrir un documento. Devuelve si todos
    /// giran.
    pub(crate) fn rouse_and_wait(limit: Duration) -> bool {
        if spin_budget().is_zero() {
            return true;
        }
        // Con más hilos libres que cupo de giro, los que sobran vuelven a
        // dormirse enseguida: esperarlos sería despertarlos una y otra vez
        // hasta agotar el plazo.
        if lock(&IDLE).len() > spin_cap() {
            rouse();
            return false;
        }
        let deadline = Instant::now() + limit;
        loop {
            rouse();
            let asleep = lock(&IDLE)
                .iter()
                .any(|slot| slot.asleep_hint.load(Ordering::Relaxed));
            if !asleep {
                // Presupuesto de giro entero desde ahora.
                ROUSED_NS.store(nanos_since(base()), Ordering::Relaxed);
                return true;
            }
            // Con el giro apagado los hilos vuelven a dormir enseguida:
            // esperarlos no sirve.
            if congested(nanos_since(base())) || Instant::now() >= deadline {
                return false;
            }
            std::thread::yield_now();
        }
    }

    fn spawn() -> Arc<Slot> {
        let slot = Arc::new(Slot::default());
        let own = Arc::clone(&slot);
        Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(move || work(own))
            .expect("no se pudo crear un hilo del pool");
        slot
    }

    /// Crea hilos hasta tener `count` libres.
    pub(crate) fn reserve(count: usize) {
        let mut idle = lock(&IDLE);
        while idle.len() < count {
            idle.push(spawn());
        }
    }

    /// Retira las tareas que ningún hilo ha empezado todavía.
    fn revoke(workers: &[Arc<Slot>], region: &Arc<Region>) {
        for slot in workers {
            let taken = {
                let mut state = lock(&slot.state);
                let taken = state.task.take_if(|task| Arc::ptr_eq(&task.region, region));
                if taken.is_some() {
                    slot.pending.store(false, Ordering::Relaxed);
                }
                taken
            };
            if taken.is_some() {
                lock(&IDLE).push(Arc::clone(slot));
                let mut state = lock(&region.state);
                region.finish_one(&mut state);
            }
        }
    }

    /// Qué pasa con las tareas sin empezar cuando `caller` termina.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Latecomers {
        /// Se esperan: las tareas se necesitan entre sí o hacen cada una lo suyo.
        Run,
        /// Se retiran: todas sacan trabajo de la misma cola y `caller` solo
        /// termina cuando ya no queda nada por repartir.
        Revoke,
    }

    /// Corre `job(i)` para cada `i` en `0..count` en hilos del pool y, a la
    /// vez, `caller` en este hilo. Vuelve cuando todo ha terminado y propaga el
    /// primer pánico.
    pub(crate) fn scoped<R>(
        count: usize,
        latecomers: Latecomers,
        job: &(dyn Fn(usize) + Sync),
        caller: impl FnOnce() -> R,
    ) -> R {
        // SAFETY: solo se alarga el tiempo de vida del préstamo. Los hilos
        // usan `job` hasta descontar su tarea de la región, y `Wait` no deja
        // salir de esta función, ni con pánico, antes de que no quede ninguna.
        let job = unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), &'static Job>(job) };
        let region = Arc::new(Region {
            state: Mutex::new((count, None)),
            done: Condvar::new(),
            finished: AtomicBool::new(count == 0),
        });
        let workers: Vec<_> = {
            let mut idle = lock(&IDLE);
            while idle.len() < count {
                idle.push(spawn());
            }
            // Los que giran van al final: son los que se reparten primero. La
            // pista cambia mientras se ordena, así que se lee una vez por hilo.
            idle.sort_by_cached_key(|slot| !slot.asleep_hint.load(Ordering::Relaxed));
            let keep = idle.len() - count;
            idle.split_off(keep)
        };
        REGIONS.fetch_add(1, Ordering::Relaxed);
        let born = Instant::now();
        let result = {
            let _wait = Wait(&region);
            for (index, slot) in workers.iter().enumerate() {
                let task = Task {
                    job,
                    index,
                    region: Arc::clone(&region),
                    born,
                };
                deliver(slot, task);
            }
            let result = caller();
            if latecomers == Latecomers::Revoke {
                revoke(&workers, &region);
            }
            result
        };
        let payload = lock(&region.state).1.take();
        if let Some(payload) = payload {
            std::panic::resume_unwind(payload);
        }
        result
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Mutex;

        /// Las pruebas que fijan el coste a mano no corren a la vez.
        static COST: Mutex<()> = Mutex::new(());

        /// Fija el coste mientras vive; al soltarse devuelve el que había,
        /// para no dejar girando a las demás pruebas del proceso.
        struct FixedCost(u64);

        impl FixedCost {
            fn new(ns: u64) -> Self {
                let old = WAKE_COST_NS.load(Ordering::Relaxed);
                set_wake_cost_for_tests(ns);
                Self(old)
            }
        }

        impl Drop for FixedCost {
            fn drop(&mut self) {
                WAKE_COST_NS.store(self.0, Ordering::Relaxed);
                unfreeze_for_tests();
            }
        }

        #[test]
        fn calibration_ends_even_under_load() {
            let _own = COST.lock().unwrap_or_else(PoisonError::into_inner);
            let start = Instant::now();
            calibrate_wake();
            // El plazo es de 60 ms; el margen es para una máquina cargada,
            // donde dormir 2 ms puede tardar mucho más. Lo que se comprueba
            // es que no se queda esperando al hilo.
            assert!(start.elapsed() < CALIBRATION_LIMIT + Duration::from_secs(5));
            assert!(MEASURED_NS.load(Ordering::Relaxed) > 0);
        }

        #[test]
        fn cheap_cost_means_no_spinning() {
            let _own = COST.lock().unwrap_or_else(PoisonError::into_inner);
            let _cost = FixedCost::new(50_000);
            assert!(budget_for(wake_cost()).is_zero());
            assert!(spin_budget().is_zero());
            // Sin presupuesto no se gira ni se despierta a nadie: `ready` se
            // mira una sola vez.
            let looks = AtomicUsize::new(0);
            let found = spin_wait(|| {
                looks.fetch_add(1, Ordering::Relaxed);
                false
            });
            assert!(!found);
            assert_eq!(looks.load(Ordering::Relaxed), 1);
            assert!(rouse_and_wait(Duration::from_secs(1)));
            rouse();
        }

        #[test]
        fn expensive_cost_spins_twice_the_cost() {
            let budget = budget_for(Duration::from_millis(3));
            assert_eq!(budget, Duration::from_millis(6));
            assert_eq!(budget_for(Duration::from_secs(10)), MAX_SPIN);
            // Nunca se cumple: gira el presupuesto entero. Solo lo acorta el
            // detector de expulsiones (máquina cargada): entonces se espera a
            // que pase el apagado y se reintenta.
            for _ in 0..40 {
                let from = nanos_since(base());
                let start = Instant::now();
                assert!(!spin_loop_until(budget, false, &|| false));
                if start.elapsed() >= Duration::from_millis(5) {
                    break;
                }
                assert!(
                    CONGESTED_UNTIL_NS.load(Ordering::Relaxed) > from,
                    "giró menos que el presupuesto sin que hubiera congestión"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        #[test]
        fn one_late_wake_does_not_change_the_cost_but_three_do() {
            let late = 20_000_000;
            assert_eq!(median([7_000, 7_000, late, 7_000, 7_000]), 7_000);
            assert_eq!(median([late, 7_000, late, 7_000, 7_000]), 7_000);
            assert_eq!(median([late, 7_000, late, 7_000, late]), late);
        }

        /// Cuánto cuesta despertar según cuánto lleva dormido el hilo:
        /// `cargo test --lib -- --ignored --nocapture dwell`.
        #[test]
        #[ignore]
        fn dwell_dependence() {
            for dwell_us in [300, 3000, 30_000] {
                let ns = measure_wake(Duration::from_micros(dwell_us), 9, Duration::from_secs(2));
                println!("dormido {dwell_us} us: {:?} us", ns.map(|n| n / 1000));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Advice, Mmap, ScatterVec, cos_block, grid_cells2, sin_block};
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
    #[test]
    fn sin_cos_block_match_libm_within_rounding() {
        let mut seed = 0x1234_5678_9abc_def1u64;
        for _ in 0..200 {
            let x: Vec<f64> = (0..64)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    ((seed >> 11) as f64 / (1u64 << 53) as f64 * 40.0 - 20.0).sin() * 300.0
                })
                .collect();
            let mut s = vec![0.0; x.len()];
            let mut c = vec![0.0; x.len()];
            sin_block(&x, &mut s);
            cos_block(&x, &mut c);
            for (i, &v) in x.iter().enumerate() {
                assert!((s[i] - v.to_radians().sin()).abs() <= 4.0 * f64::EPSILON);
                assert!((c[i] - v.to_radians().cos()).abs() <= 4.0 * f64::EPSILON);
            }
        }
    }
    #[test]
    fn grid_cells2_matches_scalar() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..2000 {
            let mut vals = [0.0f64; 4];
            for v in &mut vals {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *v = (seed >> 11) as f64 / (1u64 << 53) as f64 * 120.0 - 10.0;
            }
            let p = [(vals[0], vals[1]), (vals[2], vals[3])];
            let nx = 257usize;
            let ny = 251usize;
            let got = grid_cells2(
                p,
                0.0,
                100.0,
                0.0,
                100.0,
                nx as f64 / 100.0,
                ny as f64 / 100.0,
                nx,
                ny,
                true,
            );
            for (k, &(px, py)) in p.iter().enumerate() {
                let want = if (0.0..=100.0).contains(&px) && py > 0.0 && py <= 100.0 {
                    let ix = (((px - 0.0) * (nx as f64 / 100.0)) as usize).min(nx - 1);
                    let iy = (((py - 0.0) * (ny as f64 / 100.0)) as usize).min(ny - 1);
                    (iy * nx + ix) as u64
                } else {
                    u64::MAX
                };
                assert_eq!(got[k], want, "p={p:?} k={k}");
            }
        }
    }
}
