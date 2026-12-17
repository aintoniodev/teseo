//! Reparto de trabajo entre hilos con `std::thread::scope`.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

fn thread_count() -> usize {
    if let Ok(texto) = std::env::var("TESEO_THREADS")
        && let Ok(n) = texto.trim().parse::<usize>()
        && n > 0
    {
        return n;
    }
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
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
        let mut handles = Vec::with_capacity(workers - 1);
        for worker in 1..workers {
            let work = &work;
            handles.push(scope.spawn(move || work(worker)));
        }
        work(0);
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
    let partes = std::sync::Mutex::new(Vec::with_capacity(total));
    let workers = threads.min(total);
    if workers == 1 {
        for i in 0..total {
            let start = i * chunk;
            let end = (start + chunk).min(len);
            let valores: Vec<T> = (start..end).map(&f).collect();
            partes.lock().unwrap().push((start, valores));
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
                let valores: Vec<T> = (start..end).map(&f).collect();
                partes.lock().unwrap().push((start, valores));
            }
        };
        thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers - 1);
            for worker in 1..workers {
                let work = &work;
                handles.push(scope.spawn(move || work(worker)));
            }
            work(0);
            join_handles(handles);
        });
    }
    let mut partes = partes.into_inner().unwrap();
    partes.sort_unstable_by_key(|(start, _)| *start);
    let mut out = Vec::with_capacity(len);
    for (_, valores) in partes {
        out.extend(valores);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{parallel_chunks, parallel_map};
    use std::sync::Mutex;

    #[test]
    fn chunks_cubren_todo_una_vez() {
        let vistas = Mutex::new(Vec::new());
        parallel_chunks(1000, 37, |worker, rango| {
            vistas.lock().unwrap().push((worker, rango));
        });
        let mut vistas = vistas.into_inner().unwrap();
        vistas.sort_by_key(|(_, r)| r.start);
        let mut esperado = 0;
        for (_, r) in &vistas {
            assert_eq!(r.start, esperado);
            esperado = r.end;
        }
        assert_eq!(esperado, 1000);
        assert_eq!(vistas.len(), 1000usize.div_ceil(37));
    }

    #[test]
    fn un_solo_trozo_no_crea_hilos() {
        let visto = Mutex::new(None);
        parallel_chunks(10, 10, |worker, rango| {
            *visto.lock().unwrap() = Some((worker, rango));
        });
        assert_eq!(*visto.lock().unwrap(), Some((0, 0..10)));
        parallel_chunks(0, 4, |_, _| panic!("no debe llamar"));
    }

    #[test]
    fn map_conserva_el_orden() {
        let valores: Vec<usize> = parallel_map(5000, |i| i * i % 97);
        let esperado: Vec<usize> = (0..5000).map(|i| i * i % 97).collect();
        assert_eq!(valores, esperado);
        assert!(parallel_map(0, |_| 1u8).is_empty());
        assert_eq!(parallel_map(1, |i| i + 3), vec![3]);
    }

    #[test]
    fn propaga_panico_de_chunks() {
        let res = std::panic::catch_unwind(|| {
            parallel_chunks(100, 1, |_, rango| {
                if rango.start == 50 {
                    panic!("fallo en el trozo 50");
                }
            });
        });
        assert!(res.is_err());
    }

    #[test]
    fn propaga_panico_de_map() {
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
