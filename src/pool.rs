//! Reparto de trabajo entre hilos con `std::thread::scope`.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::{self, Builder};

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

/// Pila de cada hilo del pool.
///
/// El modo exacto admite hasta 300 niveles de nodos anidados (grupos, celdas
/// de patrón y máscaras). En depuración cada nivel encadena varias llamadas
/// (`eval_node`, `eval_node_ops`, `eval_op`, `eval_shape`, `eval_child` o
/// `paint_tiling`) con marcos grandes por las variables locales, así que la
/// pila por defecto de 2 MiB no basta. 64 MiB dejan más de 200 KiB por nivel;
/// la reserva es virtual y solo se toca lo que se usa.
const WORKER_STACK_SIZE: usize = 64 * 1024 * 1024;

fn spawn_worker<'scope, 'env, F, T>(
    scope: &'scope thread::Scope<'scope, 'env>,
    work: F,
) -> thread::ScopedJoinHandle<'scope, T>
where
    F: FnOnce() -> T + Send + 'scope,
    T: Send + 'scope,
{
    Builder::new()
        .stack_size(WORKER_STACK_SIZE)
        .spawn_scoped(scope, work)
        .expect("no se pudo crear un hilo del pool")
}

fn join_handles<T>(handles: Vec<thread::ScopedJoinHandle<'_, T>>) {
    let mut first_panic = None;
    for handle in handles {
        if let Err(payload) = handle.join()
            && first_panic.is_none()
        {
            first_panic = Some(payload);
        }
    }
    if let Some(payload) = first_panic {
        std::panic::resume_unwind(payload);
    }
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
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for worker in 0..workers {
            let work = &work;
            handles.push(spawn_worker(scope, move || work(worker)));
        }
        join_handles(handles);
    });
}

/// Corre `work` en `threads` hilos, contando el que llama, que también
/// trabaja. Un pánico en cualquiera de ellos se propaga.
pub(crate) fn run_workers(threads: usize, work: &(impl Fn() + Sync)) {
    if threads <= 1 {
        work();
        return;
    }
    thread::scope(|scope| {
        let handles: Vec<_> = (1..threads).map(|_| spawn_worker(scope, work)).collect();
        work();
        join_handles(handles);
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
        thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for worker in 0..workers {
                let work = &work;
                handles.push(spawn_worker(scope, move || work(worker)));
            }
            join_handles(handles);
        });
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
    use super::{parallel_chunks, parallel_map};
    use std::sync::Mutex;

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
