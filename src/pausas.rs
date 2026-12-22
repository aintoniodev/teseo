//! Pausas al azar donde se cruzan los hilos, para que las carreras y los
//! avisos perdidos salgan antes. Solo con la feature `pausas`; sin ella
//! `pausa_en` es una función vacía y no queda código.
//!
//! La semilla va en `TESEO_PAUSAS` (un entero); sin ella no hay pausas. Cada
//! hilo lleva su generador, sembrado con la semilla y con su número de
//! llegada al primer punto: la misma semilla da la misma secuencia al hilo
//! que llega n-ésimo, pero qué hilo llega antes, y cómo se cruzan, lo decide
//! el sistema. Un fallo se repite a menudo con su semilla, no siempre.
//!
//! Con `TESEO_PANICOS` (otra semilla) además entra en pánico, una sola vez,
//! un hilo al azar al publicar, avisar o empezar una tarea: el programa tiene
//! que acabar con error y no colgarse.

/// Qué va a hacer el hilo que pasa por el punto.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Point {
    /// Publicar un valor que otro hilo mira.
    Publish,
    /// Avisar a un hilo dormido.
    Notify,
    /// Empezar una tarea.
    Start,
    /// Dormir o girar esperando. Aquí solo se pausa: lo cruza la espera que
    /// hace segura a `scoped`, que no puede salir antes de tiempo.
    Sleep,
    /// Cuentas del pool fuera de toda tarea. Solo se pausa: un pánico ahí no
    /// puede pasar de verdad y dejaría la región sin cerrar.
    Pool,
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
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    /// Incremento de splitmix64.
    const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;

    /// Uno de cada tantos cruces entra en pánico, hasta que uno lo hace.
    const PANIC_ONE_IN: u64 = 128;

    fn env_seed(name: &str) -> Option<u64> {
        std::env::var(name).ok()?.trim().parse().ok()
    }

    /// Semillas de las pausas y de los pánicos.
    fn seeds() -> (Option<u64>, Option<u64>) {
        static SEEDS: OnceLock<(Option<u64>, Option<u64>)> = OnceLock::new();
        *SEEDS.get_or_init(|| (env_seed("TESEO_PAUSAS"), env_seed("TESEO_PANICOS")))
    }

    /// Entra en pánico si toca. Nunca dos veces ni durante otro pánico.
    #[track_caller]
    fn maybe_panic(seed: u64, point: Point) {
        static CROSSINGS: AtomicU64 = AtomicU64::new(0);
        static FIRED: AtomicBool = AtomicBool::new(false);
        if matches!(point, Point::Sleep | Point::Pool) || std::thread::panicking() {
            return;
        }
        // Relaxed: solo se cuentan cruces.
        let crossing = CROSSINGS.fetch_add(1, Ordering::Relaxed);
        let random = mix(seed ^ mix(crossing.wrapping_add(GOLDEN)));
        if random % PANIC_ONE_IN == 0 && !FIRED.swap(true, Ordering::Relaxed) {
            panic!("pánico provocado en el cruce {crossing} ({point:?})");
        }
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
    #[track_caller]
    pub(crate) fn pausa_en(point: Point) {
        let (pauses, panics) = seeds();
        if let Some(seed) = panics {
            maybe_panic(seed, point);
        }
        let Some(seed) = pauses else { return };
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
