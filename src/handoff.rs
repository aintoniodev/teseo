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
            return crate::sys::threads::wait(&self.cv, held).unwrap_or_else(PoisonError::into_inner);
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
