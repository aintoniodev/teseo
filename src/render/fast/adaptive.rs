//! Elección entre dibujar una página pequeña en un solo hilo o repartirla.
//!
//! Repartir una página de un par de milisegundos solo compensa si despertar a
//! los hilos es rápido; en una máquina cargada puede tardar más que el propio
//! dibujo. En vez de suponerlo, el proceso mide las dos formas con las
//! páginas pequeñas que va dibujando y se queda con la más rápida. El reparto
//! no cambia la imagen, solo quién dibuja cada banda.

use crate::pool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Media móvil de lo que tardó la forma repartida y la de un solo hilo, en
/// nanosegundos (0: aún sin medir).
static PARALLEL_NS: AtomicU64 = AtomicU64::new(0);
static SERIAL_NS: AtomicU64 = AtomicU64::new(0);
static PAGES: AtomicU64 = AtomicU64::new(0);

/// Cada cuántas páginas se vuelve a probar la forma que perdía.
const REPROBE_EVERY: u64 = 32;

/// `true` si la página pequeña debe dibujarse en un solo hilo.
pub(super) fn choose_serial() -> bool {
    if pool::thread_count() == 1 {
        return true;
    }
    let parallel = PARALLEL_NS.load(Ordering::Relaxed);
    let serial = SERIAL_NS.load(Ordering::Relaxed);
    if parallel == 0 {
        return false;
    }
    if serial == 0 {
        return true;
    }
    let page = PAGES.fetch_add(1, Ordering::Relaxed) + 1;
    let serial_wins = serial <= parallel;
    if page.is_multiple_of(REPROBE_EVERY) {
        !serial_wins
    } else {
        serial_wins
    }
}

/// Apunta lo que tardó una página pequeña dibujada de la forma `serial`.
pub(super) fn record(serial: bool, took: Duration) {
    let slot = if serial { &SERIAL_NS } else { &PARALLEL_NS };
    let nanos = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX).max(1);
    let old = slot.load(Ordering::Relaxed);
    let new = if old == 0 {
        nanos
    } else {
        (old * 3 + nanos) / 4
    };
    slot.store(new, Ordering::Relaxed);
}
