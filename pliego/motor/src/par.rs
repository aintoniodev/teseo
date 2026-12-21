//! Paralelismo por filas con `std::thread::scope`. Cada fila (o grupo de
//! filas) es una función pura de sus entradas, de modo que el resultado no
//! depende del número de hilos ni del orden en que se reparte el trabajo.

use std::sync::Mutex;

/// Número de hilos: `PLIEGO_THREADS` si está definido y es válido; si no, el
/// paralelismo disponible.
pub fn default_threads() -> usize {
    if let Ok(v) = std::env::var("PLIEGO_THREADS")
        && let Ok(n) = v.trim().parse::<usize>()
        && n >= 1
    {
        return n;
    }
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Aplica `f(fila_inicial, filas)` a bloques consecutivos de `block` filas.
pub fn rows<T, F>(data: &mut [T], row_bytes: usize, block: usize, threads: usize, f: F)
where
    T: Send,
    F: Fn(usize, &mut [T]) + Sync,
{
    if row_bytes == 0 || data.is_empty() {
        return;
    }
    let block = block.max(1);
    let chunks: Vec<(usize, &mut [T])> = data
        .chunks_mut(row_bytes * block)
        .enumerate()
        .map(|(i, c)| (i * block, c))
        .collect();
    let threads = threads.max(1).min(chunks.len());
    if threads <= 1 {
        for (y, c) in chunks {
            f(y, c);
        }
        return;
    }
    let queue = Mutex::new(chunks.into_iter());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let next = queue.lock().map(|mut q| q.next()).unwrap_or(None);
                    match next {
                        Some((y, c)) => f(y, c),
                        None => break,
                    }
                }
            });
        }
    });
}
