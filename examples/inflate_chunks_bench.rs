//! Banco de inflado: mide `inflate`, `inflate_parallel` y
//! `inflate_chunks_with_threads` sobre un flujo zlib.
//!
//! Uso: `inflate_chunks_bench FICHERO [HILOS]`.

use std::time::Instant;
use teseo::flate::{inflate, inflate_chunks_with_threads, inflate_parallel};

fn main() {
    let path = std::env::args().nth(1).expect("falta el fichero");
    let threads: Vec<usize> = match std::env::args().nth(2) {
        Some(list) => list
            .split(',')
            .map(|s| s.parse().expect("hilo no válido"))
            .collect(),
        None => vec![1, 2, 3, 4, 6, 8],
    };
    let data = std::fs::read(&path).expect("no se pudo leer");
    let t = Instant::now();
    let out = inflate(&data, None).expect("inflate falló");
    let dt = t.elapsed();
    let mb = out.len() as f64 / 1048576.0;
    println!(
        "inflate       : {:.3?}  {:.0} MB/s  {} MB  adler={}",
        dt,
        mb / dt.as_secs_f64(),
        out.len() >> 20,
        out[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    drop(out);
    let t = Instant::now();
    let out = inflate_parallel(&data, None).expect("parallel falló");
    let dt = t.elapsed();
    println!(
        "inflate_parallel: {:.3?}  {:.0} MB/s",
        dt,
        mb / dt.as_secs_f64()
    );
    drop(out);
    for n in threads {
        let bytes = std::sync::atomic::AtomicUsize::new(0);
        let t = Instant::now();
        let total = inflate_chunks_with_threads(&data, n, |_, chunk| {
            bytes.fetch_add(chunk.len(), std::sync::atomic::Ordering::Relaxed);
        })
        .expect("chunks falló");
        let dt = t.elapsed();
        let sum = bytes.load(std::sync::atomic::Ordering::Relaxed);
        println!(
            "chunks hilos={n}: {:.3?}  {:.0} MB/s  total={total} sum={sum}",
            dt,
            total as f64 / 1048576.0 / dt.as_secs_f64()
        );
    }
}
