//! Etapas de un reparto a demanda: cada una empieza cuando los trabajos de la
//! anterior están hechos.
//!
//! No es una barrera de hilos: no se espera a que lleguen todos, sino a que se
//! acaben los trabajos, así que un hilo que muere antes de tomar ninguno no
//! retiene a nadie. El que muere con alguno tomado aborta las etapas.

use crate::pauses::{Point, pause_at};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

struct State<const N: usize> {
    done: [usize; N],
    aborted: bool,
}

pub(super) struct Steps<const N: usize> {
    /// Trabajos repartidos de cada etapa.
    claimed: [AtomicUsize; N],
    state: Mutex<State<N>>,
    changed: Condvar,
}

impl<const N: usize> Default for Steps<N> {
    fn default() -> Self {
        Self {
            claimed: [const { AtomicUsize::new(0) }; N],
            state: Mutex::new(State {
                done: [0; N],
                aborted: false,
            }),
            changed: Condvar::new(),
        }
    }
}

impl<const N: usize> Steps<N> {
    /// El número del siguiente trabajo de la etapa.
    pub(super) fn claim(&self, step: usize) -> usize {
        // Relaxed: solo se reparten números distintos; lo que escribe cada
        // trabajo lo publica el cerrojo de `finish`.
        self.claimed[step].fetch_add(1, Ordering::Relaxed)
    }

    /// Apunta `count` trabajos hechos y espera a los `total` de la etapa.
    /// `false` si ya no se van a hacer.
    pub(super) fn finish(&self, step: usize, count: usize, total: usize) -> bool {
        pause_at(Point::Publish);
        let mut state = self.lock();
        state.done[step] += count;
        if count > 0 && state.done[step] == total {
            self.changed.notify_all();
        }
        while state.done[step] < total && !state.aborted {
            state = crate::sys::threads::wait(&self.changed, state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        !state.aborted
    }

    /// Mientras viva, si el hilo muere por un pánico nadie espera sus
    /// trabajos.
    pub(super) fn abort_on_panic(&self) -> AbortOnPanic<'_, N> {
        AbortOnPanic(self)
    }

    fn lock(&self) -> MutexGuard<'_, State<N>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) struct AbortOnPanic<'a, const N: usize>(&'a Steps<N>);

impl<const N: usize> Drop for AbortOnPanic<'_, N> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.lock().aborted = true;
            self.0.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Steps;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// Lanza `body` y falla si no acaba: lo que se vigila es un hilo colgado.
    fn finishes(body: impl FnOnce() -> bool + Send + 'static) -> bool {
        let (done, wait) = mpsc::channel();
        std::thread::spawn(move || done.send(body()).expect("quien espera sigue"));
        wait.recv_timeout(Duration::from_secs(10))
            .expect("un hilo se ha quedado colgado")
    }

    #[test]
    fn a_thread_that_dies_with_a_job_releases_the_others() {
        for delay in [0, 20] {
            let steps = Arc::new(Steps::<1>::default());
            assert_eq!(steps.claim(0), 0);
            let dying = Arc::clone(&steps);
            let thread = std::thread::spawn(move || {
                let _guard = dying.abort_on_panic();
                std::thread::sleep(Duration::from_millis(delay));
                panic!("muere con un trabajo");
            });
            assert!(!finishes(move || steps.finish(0, 0, 1)));
            assert!(thread.join().is_err());
        }
    }

    #[test]
    fn a_thread_that_never_arrives_holds_nobody_back() {
        let steps = Steps::<2>::default();
        assert!(finishes(move || (0..2).all(|step| {
            assert_eq!(steps.claim(step), 0);
            steps.finish(step, 1, 1)
        })));
    }
}
