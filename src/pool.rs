//! Reparto de trabajo entre los hilos persistentes del pool.

use crate::sys;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

pub(crate) fn thread_count() -> usize {
    if let Ok(text) = std::env::var("TESEO_THREADS")
        && let Ok(n) = text.trim().parse::<usize>()
        && n > 0
    {
        return n;
    }
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

pub(crate) use sys::threads::{Latecomers, scoped};

/// Crea de antemano los hilos del pool, fuera de cualquier reloj.
pub fn warm_up() {
    let threads = thread_count();
    if threads > 1 {
        // Antes de crear hilos: lo que cueste despertar decide si el pool
        // gira. Con un solo hilo nadie espera a nadie y no se mide.
        sys::threads::calibrate_wake();
        sys::threads::reserve(threads);
    }
}

/// Pide a los hilos dormidos del pool que giren de nuevo, para que la región
/// que viene no espere a que despierte nadie. Sin efecto con un solo hilo.
pub fn rouse() {
    if thread_count() > 1 {
        sys::threads::rouse();
    }
}

/// Cuánto se espera como mucho a que los hilos despierten.
const ROUSE_LIMIT: std::time::Duration = std::time::Duration::from_millis(20);

/// `rouse` y espera a que los hilos del pool estén girando (20 ms como
/// mucho). Devuelve si lo están. Con un solo hilo no hay a quién esperar.
pub fn rouse_and_wait() -> bool {
    thread_count() <= 1 || sys::threads::rouse_and_wait(ROUSE_LIMIT)
}

fn chunks_of(len: usize, chunk: usize) -> usize {
    if len == 0 { 0 } else { len.div_ceil(chunk) }
}

/// Reparte `0..len` en trozos de tamaño `chunk` entre como máximo
/// `available_parallelism` hilos, o los que fije `TESEO_THREADS`.
///
/// `f` recibe el índice del trabajador y el rango del trozo. Con un solo trozo
/// no se crean hilos. Un pánico en cualquier trabajador se propaga.
pub fn parallel_chunks(len: usize, chunk: usize, f: impl Fn(usize, Range<usize>) + Sync) {
    assert!(chunk > 0, "el tamaño de trozo debe ser mayor que cero");
    let total = chunks_of(len, chunk);
    if total == 0 {
        return;
    }
    if total == 1 {
        f(0, 0..len);
        return;
    }
    let workers = thread_count().min(total);
    let next = AtomicUsize::new(0);
    let work = |worker: usize| {
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= total {
                break;
            }
            let start = i * chunk;
            let end = (start + chunk).min(len);
            f(worker, start..end);
        }
    };
    if workers == 1 {
        work(0);
        return;
    }
    scoped(workers - 1, Latecomers::Revoke, &|i| work(i + 1), || {
        work(0)
    });
}

/// Corre `work` en hasta `threads` hilos, contando el que llama, que también
/// trabaja. `work` saca su trabajo de una cola común: cuando el que llama la
/// agota, los hilos que aún no han empezado ya no lo hacen. Un pánico en cualquiera de ellos se propaga.
pub(crate) fn run_workers(threads: usize, work: &(impl Fn() + Sync)) {
    if threads <= 1 {
        work();
        return;
    }
    scoped(threads - 1, Latecomers::Revoke, &|_| work(), work);
}

/// Reparte `jobs` entre los hilos; cada uno toma el siguiente que quede.
/// Ninguno espera a otro.
pub(crate) fn for_each_job<T: Send>(jobs: Vec<T>, f: impl Fn(T) + Sync) {
    let threads = thread_count().min(jobs.len());
    let queue = std::sync::Mutex::new(jobs.into_iter());
    run_workers(threads, &|| {
        loop {
            let job = queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .next();
            let Some(job) = job else {
                break;
            };
            f(job);
        }
    });
}

/// Aplica `f` a `0..len` y devuelve los resultados en orden.
///
/// Un pánico en cualquier trabajador se propaga.
pub fn parallel_map<T: Send>(len: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    if len == 0 {
        return Vec::new();
    }
    let threads = thread_count().min(len);
    if threads == 1 {
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            out.push(f(i));
        }
        return out;
    }
    let chunk = len.div_ceil(threads * 4).max(1);
    let total = len.div_ceil(chunk);
    let next = AtomicUsize::new(0);
    let parts = std::sync::Mutex::new(Vec::with_capacity(total));
    let workers = threads.min(total);
    if workers == 1 {
        for i in 0..total {
            let start = i * chunk;
            let end = (start + chunk).min(len);
            let values: Vec<T> = (start..end).map(&f).collect();
            parts.lock().unwrap().push((start, values));
        }
    } else {
        let work = |_worker: usize| {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= total {
                    break;
                }
                let start = i * chunk;
                let end = (start + chunk).min(len);
                let values: Vec<T> = (start..end).map(&f).collect();
                parts.lock().unwrap().push((start, values));
            }
        };
        scoped(workers, Latecomers::Run, &work, || {});
    }
    let mut parts = parts.into_inner().unwrap();
    parts.sort_unstable_by_key(|(start, _)| *start);
    let mut out = Vec::with_capacity(len);
    for (_, values) in parts {
        out.extend(values);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Latecomers, parallel_chunks, parallel_map, rouse, rouse_and_wait, scoped};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Reparte `count` tareas que se cuentan a sí mismas y comprueba que cada
    /// una corrió una sola vez.
    fn run_counting(count: usize, latecomers: Latecomers) {
        let hits: Vec<AtomicUsize> = (0..count).map(|_| AtomicUsize::new(0)).collect();
        scoped(
            count,
            latecomers,
            &|i| {
                hits[i].fetch_add(1, Ordering::Relaxed);
            },
            || {
                if latecomers == Latecomers::Run {
                    std::thread::sleep(Duration::from_millis(1));
                }
            },
        );
        for hit in &hits {
            assert!(hit.load(Ordering::Relaxed) <= 1);
            if latecomers == Latecomers::Run {
                assert_eq!(hit.load(Ordering::Relaxed), 1);
            }
        }
    }

    #[test]
    fn delivers_to_spinning_and_sleeping_threads() {
        // Los hilos acaban de terminar una tarea: giran.
        run_counting(4, Latecomers::Run);
        run_counting(4, Latecomers::Run);
        // Pasado el presupuesto de giro duermen; el aviso debe despertarlos.
        std::thread::sleep(Duration::from_millis(60));
        run_counting(4, Latecomers::Run);
        // `rouse` los pone a girar de nuevo sin tarea, y luego reciben una.
        rouse();
        std::thread::sleep(Duration::from_millis(2));
        run_counting(4, Latecomers::Run);
    }

    #[test]
    fn revoke_with_spinning_threads() {
        for _ in 0..200 {
            run_counting(6, Latecomers::Revoke);
            // Si la región no retiró bien una tarea, la siguiente lo notaría.
            run_counting(3, Latecomers::Run);
        }
    }

    #[test]
    fn panic_in_task_propagates_and_pool_survives() {
        for _ in 0..20 {
            let res = std::panic::catch_unwind(|| {
                scoped(
                    3,
                    Latecomers::Run,
                    &|i| {
                        if i == 1 {
                            panic!("fallo en la tarea 1");
                        }
                    },
                    || {},
                );
            });
            assert!(res.is_err());
            run_counting(3, Latecomers::Run);
        }
    }

    #[test]
    fn nested_regions_do_not_block() {
        let total = AtomicUsize::new(0);
        parallel_chunks(64, 1, |_, _| {
            parallel_chunks(16, 1, |_, _| {
                total.fetch_add(1, Ordering::Relaxed);
            });
        });
        assert_eq!(total.load(Ordering::Relaxed), 64 * 16);
    }

    #[test]
    fn rouse_and_wait_returns_soon_and_regions_still_run() {
        run_counting(4, Latecomers::Run);
        // Da tiempo a que los hilos se duerman.
        std::thread::sleep(Duration::from_millis(15));
        let start = std::time::Instant::now();
        rouse_and_wait();
        assert!(start.elapsed() < Duration::from_secs(2));
        run_counting(4, Latecomers::Run);
    }

    #[test]
    fn stress_many_short_regions_from_many_threads() {
        let total = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    for round in 0..1500 {
                        let hits = AtomicUsize::new(0);
                        parallel_chunks(8, 1, |_, _| {
                            hits.fetch_add(1, Ordering::Relaxed);
                        });
                        assert_eq!(hits.load(Ordering::Relaxed), 8);
                        total.fetch_add(1, Ordering::Relaxed);
                        if round % 500 == 0 {
                            rouse();
                        }
                        if round % 500 == 250 {
                            rouse_and_wait();
                        }
                    }
                });
            }
        });
        assert_eq!(total.load(Ordering::Relaxed), 6 * 1500);
    }

    #[test]
    fn chunks_cover_everything_once() {
        let views = Mutex::new(Vec::new());
        parallel_chunks(1000, 37, |worker, range| {
            views.lock().unwrap().push((worker, range));
        });
        let mut views = views.into_inner().unwrap();
        views.sort_by_key(|(_, r)| r.start);
        let mut expected = 0;
        for (_, r) in &views {
            assert_eq!(r.start, expected);
            expected = r.end;
        }
        assert_eq!(expected, 1000);
        assert_eq!(views.len(), 1000usize.div_ceil(37));
    }

    #[test]
    fn single_chunk_creates_no_threads() {
        let seen = Mutex::new(None);
        parallel_chunks(10, 10, |worker, range| {
            *seen.lock().unwrap() = Some((worker, range));
        });
        assert_eq!(*seen.lock().unwrap(), Some((0, 0..10)));
        parallel_chunks(0, 4, |_, _| panic!("no debe llamar"));
    }

    #[test]
    fn map_preserves_order() {
        let values: Vec<usize> = parallel_map(5000, |i| i * i % 97);
        let expected: Vec<usize> = (0..5000).map(|i| i * i % 97).collect();
        assert_eq!(values, expected);
        assert!(parallel_map(0, |_| 1u8).is_empty());
        assert_eq!(parallel_map(1, |i| i + 3), vec![3]);
    }

    #[test]
    fn propagates_panic_from_chunks() {
        let res = std::panic::catch_unwind(|| {
            parallel_chunks(100, 1, |_, range| {
                if range.start == 50 {
                    panic!("fallo en el trozo 50");
                }
            });
        });
        assert!(res.is_err());
    }

    #[test]
    fn propagates_panic_from_map() {
        let res = std::panic::catch_unwind(|| {
            parallel_map(1000, |i| {
                if i == 700 {
                    panic!("fallo en el índice 700");
                }
                i
            })
        });
        assert!(res.is_err());
    }
}
