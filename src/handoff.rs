//! Esperas entre etapas de una tubería que giran antes de dormir lo que
//! cuesta despertar: despertar a un hilo dormido puede costar milisegundos en
//! algunas máquinas y el trabajo suele llegar mucho antes. Ese coste se mide
//! en el propio proceso; si es pequeño no se gira nada.

use crate::pauses::{Point, pause_at};
use crate::sys::threads;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Lo que se gira sin ceder el núcleo antes de empezar a ceder.
const PURE_SPIN: Duration = Duration::from_micros(50);

/// Nanosegundos desde el primer uso, para guardarlos en un atómico.
fn now_ns() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    let base = *BASE.get_or_init(Instant::now);
    // +1: el cero queda para «nunca».
    u64::try_from(base.elapsed().as_nanos())
        .unwrap_or(u64::MAX - 1)
        .saturating_add(1)
}

/// Aviso de un cambio de estado a quien espera en un `Mutex`.
///
/// `notify` y `notify_one` se llaman con el cerrojo del estado tomado, igual
/// que con un `Condvar` a secas; `wait` suelta ese cerrojo para girar.
#[derive(Default)]
pub(crate) struct Signal {
    cond: Condvar,
    /// Cuenta de avisos: lo que ve girar a quien espera.
    epoch: AtomicU64,
    /// Hilos dormidos en `cond`, para no llamar al sistema sin nadie dormido.
    sleepers: AtomicUsize,
    /// Cuándo se avisó por última vez a un hilo dormido (0: nunca).
    woken_at: AtomicU64,
}

impl Signal {
    /// Avisa a todos: a los que giran, con la cuenta, y a los dormidos.
    pub(crate) fn notify(&self) {
        pause_at(Point::Publish);
        // Release: quien gira lee la cuenta con Acquire y, al ver el cambio,
        // vuelve a tomar el cerrojo, que ya contiene el estado nuevo.
        self.epoch.fetch_add(1, Ordering::Release);
        // Relaxed: `sleepers` solo se toca con el cerrojo del estado tomado,
        // que ya ordena este acceso con el de quien se duerme.
        if self.sleepers.load(Ordering::Relaxed) > 0 {
            self.woken_at.store(now_ns(), Ordering::Relaxed);
            pause_at(Point::Notify);
            self.cond.notify_all();
        }
    }

    /// Como `notify`, pero despierta como mucho a un hilo dormido: para un
    /// aviso que solo puede aprovechar uno (un bloque nuevo en la cola).
    pub(crate) fn notify_one(&self) {
        pause_at(Point::Publish);
        self.epoch.fetch_add(1, Ordering::Release);
        if self.sleepers.load(Ordering::Relaxed) > 0 {
            self.woken_at.store(now_ns(), Ordering::Relaxed);
            pause_at(Point::Notify);
            self.cond.notify_one();
        }
    }

    #[cfg(test)]
    pub(crate) fn epoch_for_tests(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Gira hasta `spin` esperando un aviso nuevo desde `seen`; `true` si
    /// llegó.
    fn spin_until(&self, seen: u64, spin: Duration) -> bool {
        let start = Instant::now();
        while self.epoch.load(Ordering::Acquire) == seen {
            let spent = start.elapsed();
            if spent >= spin {
                return false;
            }
            if spent < PURE_SPIN {
                for _ in 0..32 {
                    std::hint::spin_loop();
                }
            } else {
                // Con la máquina ocupada, ceder el núcleo a quien tiene
                // trabajo en vez de quitárselo girando.
                std::thread::yield_now();
            }
        }
        true
    }

    /// Gira como mucho `spin` esperando un aviso, sin dormir nunca. Devuelve
    /// el cerrojo tomado y si hubo aviso: si no lo hubo, quien llama tiene
    /// tiempo para hacer otra cosa en vez de dormir.
    #[track_caller]
    pub(crate) fn spin_wait<'a, T>(
        &self,
        state: &'a Mutex<T>,
        guard: MutexGuard<'a, T>,
        spin: Duration,
    ) -> (MutexGuard<'a, T>, bool) {
        let seen = self.epoch.load(Ordering::Acquire);
        drop(guard);
        pause_at(Point::Sleep);
        self.spin_until(seen, spin);
        let guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        // Se mira la cuenta ya con el cerrojo: un aviso llegado justo al
        // acabar el giro no puede darse por no recibido, porque quien llama
        // dormiría después sin que nadie vuelva a avisarle.
        let notified = self.epoch.load(Ordering::Acquire) != seen;
        (guard, notified)
    }

    /// Espera un aviso: gira y, si no llega, duerme. Gira el doble de lo que
    /// cuesta despertar (`threads::spin_budget`, o `spin`, si es más): dormir solo compensa si el
    /// trabajo tarda más que eso en llegar, y nunca cuesta más del doble que
    /// acertar. Vuelve con el cerrojo tomado y sin garantía de que la
    /// condición se cumpla: quien llama la vuelve a comprobar.
    #[track_caller]
    pub(crate) fn wait<'a, T>(
        &self,
        state: &'a Mutex<T>,
        guard: MutexGuard<'a, T>,
        spin: Duration,
    ) -> MutexGuard<'a, T> {
        // Con el cerrojo tomado: todo aviso posterior es nuevo para este hilo.
        let seen = self.epoch.load(Ordering::Acquire);
        drop(guard);
        pause_at(Point::Sleep);
        // Con despertares baratos el presupuesto es cero: girar solo le quita
        // el núcleo a otro.
        let spin = spin.max(threads::spin_budget()).min(threads::MAX_SPIN);
        if !spin.is_zero() {
            self.spin_until(seen, spin);
        }
        let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.epoch.load(Ordering::Acquire) != seen {
            return guard;
        }
        self.sleepers.fetch_add(1, Ordering::Relaxed);
        guard =
            crate::sys::threads::wait(&self.cond, guard).unwrap_or_else(PoisonError::into_inner);
        self.sleepers.fetch_sub(1, Ordering::Relaxed);
        self.learn_wake();
        guard
    }

    /// Anota lo que tardó este hilo en volver desde el último aviso.
    fn learn_wake(&self) {
        let woken = self.woken_at.load(Ordering::Relaxed);
        let now = now_ns();
        if woken != 0 && now >= woken {
            threads::learn_wake(now - woken);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Signal;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn wait_returns_after_a_notify_while_spinning_or_sleeping() {
        for spin in [Duration::ZERO, Duration::from_millis(50)] {
            let state = Mutex::new(false);
            let signal = Signal::default();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(20));
                    let mut guard = state.lock().unwrap();
                    *guard = true;
                    signal.notify();
                });
                let mut guard = state.lock().unwrap();
                while !*guard {
                    guard = signal.wait(&state, guard, spin);
                }
            });
        }
    }

    /// Un aviso que llega justo al acabar el giro no se pierde: quien llama
    /// lo ve en el valor devuelto y no se duerme sin motivo.
    #[test]
    fn spin_wait_never_misses_a_notify_that_lands_as_the_spin_ends() {
        let state = Mutex::new(0u32);
        let signal = Signal::default();
        let rounds = 20_000;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..rounds {
                    let mut guard = state.lock().unwrap();
                    *guard += 1;
                    signal.notify();
                    drop(guard);
                    std::thread::yield_now();
                }
            });
            let mut guard = state.lock().unwrap();
            while *guard < rounds {
                let seen = *guard;
                let (next, notified) = signal.spin_wait(&state, guard, Duration::ZERO);
                guard = next;
                if !notified && *guard == seen {
                    // Sin aviso y sin cambio: dormir hasta el siguiente.
                    guard = signal.wait(&state, guard, Duration::ZERO);
                }
            }
        });
    }

    /// Como la tubería con la cola llena: quien llama se fía de lo devuelto
    /// y, sin aviso, duerme sin volver a mirar el estado. Cada ronda espera a
    /// la anterior, así que un solo aviso dado por no recibido la cuelga.
    #[test]
    fn spin_wait_reports_every_notify_to_a_caller_that_trusts_it() {
        // Sin giro, el aviso cae a menudo en la ventana; con el giro del
        // productor de la tubería, casi solo si las pausas lo llevan al borde.
        for spin in [Duration::ZERO, Duration::from_micros(30)] {
            trusting_caller_rounds(spin);
        }
    }

    fn trusting_caller_rounds(spin: Duration) {
        let shared = Arc::new((Mutex::new(0u32), Signal::default(), AtomicU32::new(0)));
        let other = Arc::clone(&shared);
        let rounds = 20_000;
        // Sin `scope`: si se cuelga, el hilo dormido se queda y la prueba falla.
        std::thread::spawn(move || {
            let (state, signal, seen) = &*other;
            let mut guard = state.lock().unwrap();
            for round in 1..=rounds {
                while *guard < round {
                    let (next, notified) = signal.spin_wait(state, guard, spin);
                    guard = next;
                    if !notified {
                        guard = signal.wait(state, guard, Duration::ZERO);
                    }
                }
                seen.store(round, Ordering::Release);
            }
        });
        let (state, signal, seen) = &*shared;
        for round in 1..=rounds {
            {
                let mut guard = state.lock().unwrap();
                *guard = round;
                signal.notify();
            }
            let start = Instant::now();
            while seen.load(Ordering::Acquire) < round {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "aviso perdido en la ronda {round} con giro {spin:?}"
                );
                std::thread::yield_now();
            }
        }
    }

    #[test]
    fn notify_one_wakes_a_single_sleeper_per_item() {
        let state = Mutex::new(0usize);
        let signal = Signal::default();
        let taken = Mutex::new(0usize);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    let mut guard = state.lock().unwrap();
                    loop {
                        if *guard == usize::MAX {
                            return;
                        }
                        if *guard > 0 {
                            *guard -= 1;
                            *taken.lock().unwrap() += 1;
                            continue;
                        }
                        guard = signal.wait(&state, guard, Duration::ZERO);
                    }
                });
            }
            for _ in 0..50 {
                {
                    let mut guard = state.lock().unwrap();
                    *guard += 1;
                    signal.notify_one();
                }
                std::thread::yield_now();
            }
            // Cierra: espera a que se vacíe y avisa a todos.
            while *state.lock().unwrap() != 0 {
                std::thread::yield_now();
            }
            let mut guard = state.lock().unwrap();
            *guard = usize::MAX;
            signal.notify();
        });
        assert_eq!(*taken.lock().unwrap(), 50);
    }
}
