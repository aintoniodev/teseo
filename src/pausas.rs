//! Pausas al azar donde se cruzan los hilos, para que las carreras y los
//! avisos perdidos salgan antes. Solo con la feature `pausas`; sin ella
//! `pausa_en` es una función vacía y no queda código.
//!
//! La semilla va en `TESEO_PAUSAS` (un entero); sin ella no hay pausas. Cada
//! hilo lleva su generador, sembrado con la semilla y con su número de
//! llegada al primer punto: la misma semilla da la misma secuencia al hilo
//! que llega n-ésimo, pero qué hilo llega antes, y cómo se cruzan, lo decide
//! el sistema. Un fallo se repite a menudo con su semilla, no siempre.

/// Qué va a hacer el hilo que pasa por el punto.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Point {
    /// Publicar un valor que otro hilo mira.
    Publish,
    /// Avisar a un hilo dormido.
    Notify,
}

#[cfg(not(feature = "pausas"))]
#[inline(always)]
pub(crate) fn pausa_en(_point: Point) {}

#[cfg(feature = "pausas")]
pub(crate) use enabled::pausa_en;

#[cfg(feature = "pausas")]
mod enabled {
    use super::Point;
    use std::cell::Cell;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    /// Incremento de splitmix64.
    const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;

    fn seed() -> Option<u64> {
        static SEED: OnceLock<Option<u64>> = OnceLock::new();
        *SEED.get_or_init(|| std::env::var("TESEO_PAUSAS").ok()?.trim().parse().ok())
    }

    /// Paso de splitmix64.
    fn mix(state: u64) -> u64 {
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// El siguiente número al azar de este hilo.
    fn number(seed: u64) -> u64 {
        static THREADS: AtomicU64 = AtomicU64::new(0);
        thread_local! {
            static STATE: Cell<Option<u64>> = const { Cell::new(None) };
        }
        STATE.with(|state| {
            let now = state.get().unwrap_or_else(|| {
                // Relaxed: solo se reparten números distintos.
                let thread = THREADS.fetch_add(1, Ordering::Relaxed);
                mix(seed ^ mix(thread.wrapping_add(GOLDEN)))
            });
            let next = now.wrapping_add(GOLDEN);
            state.set(Some(next));
            mix(next)
        })
    }

    /// Sigue, gira un poco, cede el núcleo o duerme unos microsegundos.
    pub(crate) fn pausa_en(_point: Point) {
        let Some(seed) = seed() else { return };
        let random = number(seed);
        let amount = random >> 8;
        match random % 8 {
            0..=3 => {}
            4 | 5 => {
                for _ in 0..amount % 2_000 {
                    std::hint::spin_loop();
                }
            }
            6 => std::thread::yield_now(),
            _ => std::thread::sleep(Duration::from_micros(1 + amount % 50)),
        }
    }
}
