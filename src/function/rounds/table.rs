//! Estado final de todas las celdas de entrada de unas rondas, repartido entre
//! la CPU y, si la hay, la GPU.
//!
//! Las rondas son una permutación de los pares, sin nada que saltarse, así que
//! solo queda hacerlas deprisa. Las dos aritméticas son enteras y exactas: el
//! resultado, reducido a `[0, m)`, no depende de quién calcule cada celda.

use super::Rounds;
use crate::sys::{self, metal::Gpu};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Mutex, PoisonError};

/// Celdas que toma de una vez un hilo de la CPU.
const CPU_CELLS: usize = 4 * sys::ROUND_LANES;
/// Celdas por envío a la GPU, como máximo y como mínimo.
const GPU_CELLS: usize = 512 * CPU_CELLS;
const GPU_LEAST: usize = 64 * CPU_CELLS;
/// Con más celdas la tabla ocupa demasiado.
const MAX_CELLS: usize = 1 << 22;
/// Carriles por ronda por debajo de los cuales no compensa la tabla.
const MIN_WORK: u64 = 1 << 31;
/// Módulo mínimo con el que el cociente en `float` de la GPU es fiable.
const GPU_MIN_MODULUS: i32 = 64;

/// Par final, ya en `[0, m)`, de cada par inicial.
pub(super) struct States {
    low: [i32; 2],
    width: usize,
    a: Vec<i32>,
    b: Vec<i32>,
}

impl States {
    pub(super) fn get(&self, a: i32, b: i32) -> (i32, i32) {
        let at = (b - self.low[1]) as usize * self.width + (a - self.low[0]) as usize;
        (self.a[at], self.b[at])
    }
}

/// Trabajo sin repartir: la CPU toma por delante y la GPU por detrás.
type Queue<'a> = Mutex<(&'a mut [i32], &'a mut [i32])>;

/// Toma `wanted(quedan)` celdas; `None` cuando no queda nada.
fn take<'a>(
    queue: &Queue<'a>,
    back: bool,
    wanted: impl Fn(usize) -> usize,
) -> Option<(&'a mut [i32], &'a mut [i32])> {
    let mut left = queue.lock().unwrap_or_else(PoisonError::into_inner);
    let len = left.0.len();
    if len == 0 {
        return None;
    }
    let count = wanted(len).min(len);
    let at = if back { len - count } else { count };
    let (a_head, a_tail) = std::mem::take(&mut left.0).split_at_mut(at);
    let (b_head, b_tail) = std::mem::take(&mut left.1).split_at_mut(at);
    if back {
        *left = (a_head, b_head);
        Some((a_tail, b_tail))
    } else {
        *left = (a_tail, b_tail);
        Some((a_head, b_head))
    }
}

impl Rounds {
    /// Celdas de la entrada `input`: la primera y cuántas.
    fn span(&self, input: usize) -> (i32, usize) {
        let (lo, hi) = self.domain[input];
        (lo as i32, (hi as i32 - lo as i32) as usize + 1)
    }

    /// Calcula la tabla si la página, de `pixels` píxeles, es comparable al
    /// número de celdas y el trabajo lo merece.
    pub(crate) fn precompute(&self, pixels: usize, threads: usize) {
        let (low_a, width) = self.span(self.start[0]);
        let (low_b, height) = self.span(self.start[1]);
        let cells = width.saturating_mul(height);
        let work = (cells as u64).saturating_mul(self.table.len() as u64);
        if cells > MAX_CELLS.min(pixels.saturating_mul(2)) || work < MIN_WORK {
            return;
        }
        self.states.get_or_init(|| {
            let padded = cells.next_multiple_of(CPU_CELLS);
            let mut a = vec![0; padded];
            let mut b = vec![0; padded];
            for (row, (a, b)) in a.chunks_mut(width).zip(b.chunks_mut(width)).enumerate() {
                for (column, (a, b)) in a.iter_mut().zip(b).enumerate() {
                    (*a, *b) = (low_a + column as i32, low_b + row as i32);
                }
            }
            self.run(&mut a, &mut b, threads);
            let m = self.table[self.table.len() - 1][2];
            for v in a.iter_mut().chain(&mut b) {
                *v = v.rem_euclid(m);
            }
            States {
                low: [low_a, low_b],
                width,
                a,
                b,
            }
        });
    }

    /// Prepara la GPU en un hilo aparte: puede tardar cientos de milisegundos
    /// la primera vez y la CPU no la espera. Con un solo hilo no se usa.
    fn open_gpu(&self, threads: usize) -> Option<Receiver<Gpu>> {
        let off = std::env::var_os("TESEO_GPU").is_some_and(|v| v == "0");
        if off || threads < 2 || self.table.iter().any(|r| r[2] < GPU_MIN_MODULUS) {
            return None;
        }
        let table: Vec<[f32; 4]> = self
            .table
            .iter()
            .map(|&[k, _, m, _]| [k as f32, 1.0 / m as f32, m as f32, 0.0])
            .collect();
        let mixed = self.exact_each_round;
        let (sender, receiver) = channel();
        std::thread::Builder::new()
            .spawn(move || {
                if let Some(gpu) = Gpu::open(&table, mixed, GPU_CELLS) {
                    // Si nadie escucha es que la CPU ya ha terminado.
                    sender.send(gpu).ok();
                }
            })
            .ok()?;
        Some(receiver)
    }

    fn run(&self, a: &mut [i32], b: &mut [i32], threads: usize) {
        let queue: Queue<'_> = Mutex::new((a, b));
        let gpu = self.open_gpu(threads);
        // El hilo que lleva la GPU duerme casi siempre: va de más.
        let extra = usize::from(gpu.is_some());
        let gpu = Mutex::new(gpu);
        let job = |_: usize| {
            let driver = gpu.lock().unwrap_or_else(PoisonError::into_inner).take();
            self.drain(&queue, driver);
        };
        sys::threads::scoped(
            threads - 1 + extra,
            sys::threads::Latecomers::Revoke,
            &job,
            || job(0),
        );
    }

    /// Calcula bloques hasta vaciar la cola. Quien tiene `driver` pasa a usar
    /// la GPU en cuanto está lista.
    fn drain(&self, queue: &Queue<'_>, driver: Option<Receiver<Gpu>>) {
        let cpu = |a: &mut [i32], b: &mut [i32]| {
            sys::modular_rounds(&self.table, self.exact_each_round, a, b);
        };
        let mut gpu = None;
        loop {
            if gpu.is_none() {
                gpu = driver.as_ref().and_then(|d| d.try_recv().ok());
            }
            let Some(device) = &mut gpu else {
                let Some((a, b)) = take(queue, false, |_| CPU_CELLS) else {
                    return;
                };
                cpu(a, b);
                continue;
            };
            // La mitad de lo que queda: la CPU sigue con el resto y los dos
            // acaban a la vez.
            let half = |left: usize| {
                (left / 2)
                    .clamp(GPU_LEAST, GPU_CELLS)
                    .next_multiple_of(CPU_CELLS)
            };
            let Some((a, b)) = take(queue, true, half) else {
                return;
            };
            if !device.run(a, b) {
                cpu(a, b);
                gpu = None;
            }
        }
    }
}
