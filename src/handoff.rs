//! Aviso entre hilos que se pasan trabajo bajo un cerrojo: antes de dormir,
//! el que espera gira unos microsegundos mirando una época que cambia con cada
//! aviso, porque despertar a un hilo dormido puede costar milisegundos y casi
//! siempre el trabajo llega antes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Cuánto gira quien espera antes de dormir.
pub const SPIN: Duration = Duration::from_micros(40);

/// Condvar con época. Quien avisa lo hace con el cerrojo tomado, y quien
/// espera compara la época con el cerrojo tomado: no se pierde ningún aviso.
#[derive(Default)]
pub struct Signal {
    cv: Condvar,
    /// Cuenta los avisos. `Release` al subirla y `Acquire` al leerla sin
    /// cerrojo, para que quien gira vea también lo que escribió quien avisa.
    epoch: AtomicU64,
}

impl Signal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Despierta a todos. El guard prueba que el cerrojo está tomado.
    pub fn notify_all<T>(&self, _held: &MutexGuard<'_, T>) {
        self.epoch.fetch_add(1, Ordering::Release);
        self.cv.notify_all();
    }

    /// Suelta el cerrojo y espera un aviso: primero gira `spin` y, si no
    /// llega, duerme. Vuelve con el cerrojo; quien llama repite su condición.
    pub fn wait<'a, T>(
        &self,
        mutex: &'a Mutex<T>,
        held: MutexGuard<'a, T>,
        spin: Duration,
    ) -> MutexGuard<'a, T> {
        let seen = self.epoch.load(Ordering::Acquire);
        if spin.is_zero() {
            return crate::sys::threads::wait(&self.cv, held)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(held);
        let deadline = Instant::now() + spin;
        while self.epoch.load(Ordering::Acquire) == seen && Instant::now() < deadline {
            std::hint::spin_loop();
        }
        let held = mutex.lock().unwrap_or_else(PoisonError::into_inner);
        if self.epoch.load(Ordering::Acquire) != seen {
            return held;
        }
        crate::sys::threads::wait(&self.cv, held).unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::{SPIN, Signal};
    use std::sync::Mutex;
    use std::time::Duration;

    /// Dos hilos se pasan un contador sin que ningún aviso se pierda.
    fn ping_pong(spin: Duration) {
        const ROUNDS: u32 = 2000;
        let turn = Mutex::new(0u32);
        let signal = Signal::new();
        std::thread::scope(|scope| {
            for parity in 0..2u32 {
                let (turn, signal) = (&turn, &signal);
                scope.spawn(move || {
                    let mut guard = turn.lock().unwrap();
                    while *guard < ROUNDS {
                        if *guard % 2 == parity {
                            *guard += 1;
                            signal.notify_all(&guard);
                        } else {
                            guard = signal.wait(turn, guard, spin);
                        }
                    }
                });
            }
        });
        assert_eq!(*turn.lock().unwrap(), ROUNDS);
    }

    #[test]
    fn no_wakeup_is_lost_when_sleeping_at_once() {
        ping_pong(Duration::ZERO);
    }

    #[test]
    fn no_wakeup_is_lost_when_spinning_first() {
        ping_pong(SPIN);
        ping_pong(Duration::from_micros(3));
    }

    #[test]
    fn a_notice_during_the_spin_avoids_the_sleep() {
        let ready = Mutex::new(false);
        let signal = Signal::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(5));
                let guard = ready.lock().unwrap();
                signal.notify_all(&guard);
            });
            let guard = ready.lock().unwrap();
            let start = std::time::Instant::now();
            let _guard = signal.wait(&ready, guard, Duration::from_millis(500));
            assert!(start.elapsed() < Duration::from_millis(400));
        });
    }
}
