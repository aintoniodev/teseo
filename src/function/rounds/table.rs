//! Estado final de todas las celdas de entrada de unas rondas, repartido entre
//! la CPU y, si la hay, la GPU.
//!
//! Con mezclas y restos cualesquiera las rondas no siempre son reversibles,
//! pero no hay atajo conocido para saltarse ninguna: solo queda hacerlas deprisa. Las dos aritméticas son enteras y exactas: el
//! resultado, reducido a `[0, m)`, no depende de quién calcule cada celda.

use super::Rounds;
use super::stages::Stage;
use crate::sys;
use crate::sys::metal::{Gpu, GpuKernel, GpuStage};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// Celdas que toma de una vez un hilo de la CPU.
const CPU_CELLS: usize = 4 * sys::ROUND_LANES;
/// Celdas por envío a la GPU, como máximo y como mínimo.
const GPU_CELLS: usize = 1024 * CPU_CELLS;
const GPU_LEAST: usize = 64 * CPU_CELLS;
/// Con más celdas la tabla ocupa demasiado.
const MAX_CELLS: usize = 1 << 22;
/// Carriles por ronda por debajo de los cuales no compensa la tabla.
const MIN_WORK: u64 = 1 << 31;
/// Módulo mínimo con el que el cociente en `float` de la GPU es fiable.
const GPU_MIN_MODULUS: i32 = 64;
/// Núcleos que se dejan libres mientras arranca la GPU. Compilar el kernel pasa en
/// otro proceso, que sin núcleos libres tarda más del doble.
const GPU_SPARED: usize = 2;

/// Fallos de la GPU que las pruebas provocan.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Fault {
    /// No hay dispositivo o el kernel no compila.
    Open,
    /// Un envío termina con error.
    Run,
}

/// Retiene a los hilos apartados hasta que la GPU está lista o ya no importa.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn open(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        drop(self.changed.wait_while(open, |open| !*open));
    }
}

/// Abre la puerta al soltarse, también si preparar la GPU falla.
struct Opener(Arc<Gate>);

impl Drop for Opener {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// Par final de cada par inicial, tal como lo deja el núcleo.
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

    /// Celdas de la tabla, si la página, de `pixels` píxeles, es comparable al
    /// número de celdas y el trabajo lo merece.
    pub(crate) fn wanted(&self, pixels: usize) -> Option<usize> {
        let cells = self
            .span(self.start[0])
            .1
            .saturating_mul(self.span(self.start[1]).1);
        let work = (cells as u64).saturating_mul(self.count as u64);
        (cells <= MAX_CELLS.min(pixels.saturating_mul(2)) && work >= MIN_WORK).then_some(cells)
    }

    /// Calcula la tabla si [`Self::wanted`] la quiere.
    pub(crate) fn precompute(&self, pixels: usize, threads: usize) {
        let Some(cells) = self.wanted(pixels) else {
            return;
        };
        let (low_a, width) = self.span(self.start[0]);
        let low_b = self.span(self.start[1]).0;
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
    /// `gate` se abre cuando termina de prepararla, bien o mal.
    fn open_gpu(&self, threads: usize, gate: &Arc<Gate>) -> Option<Receiver<Gpu>> {
        let off = std::env::var_os("TESEO_GPU").is_some_and(|v| v == "0");
        if off || threads < 2 {
            return None;
        }
        #[cfg(test)]
        if self.fault == Some(Fault::Open) {
            return None;
        }
        let stages = gpu_stages(&self.stages)?;
        let (sender, receiver) = channel();
        let opener = Opener(Arc::clone(gate));
        std::thread::Builder::new()
            .spawn(move || {
                if let Ok(gpu) = Gpu::open(&stages, GPU_CELLS) {
                    // Si nadie escucha es que la CPU ya ha terminado.
                    sender.send(gpu).ok();
                }
                drop(opener);
            })
            .ok()?;
        Some(receiver)
    }

    fn run(&self, a: &mut [i32], b: &mut [i32], threads: usize) {
        let gate = Arc::new(Gate::default());
        let Some(gpu) = self.open_gpu(threads, &gate) else {
            return self.run_cpu(a, b, threads);
        };
        let queue: Queue<'_> = Mutex::new((a, b));
        let gpu = Mutex::new(Some(gpu));
        // Los primeros en llegar calculan ya; el resto espera a la GPU.
        let busy = threads.saturating_sub(GPU_SPARED).max(2);
        let arrived = AtomicUsize::new(0);
        let job = |_: usize| {
            let driver = gpu.lock().unwrap_or_else(PoisonError::into_inner).take();
            if arrived.fetch_add(1, Ordering::Relaxed) >= busy {
                gate.wait();
            }
            self.drain(&queue, driver, threads);
            // Sin celdas por repartir no hay nada que esperar.
            gate.open();
        };
        // El hilo que lleva la GPU duerme casi siempre: va de más.
        sys::threads::scoped(threads, sys::threads::Latecomers::Revoke, &job, || job(0));
    }

    fn run_cpu(&self, a: &mut [i32], b: &mut [i32], threads: usize) {
        let queue: Queue<'_> = Mutex::new((a, b));
        let job = |_: usize| self.drain(&queue, None, threads);
        sys::threads::scoped(
            threads.saturating_sub(1),
            sys::threads::Latecomers::Revoke,
            &job,
            || job(0),
        );
    }

    /// Calcula bloques hasta vaciar la cola. Quien tiene `driver` pasa a usar
    /// la GPU en cuanto está lista; si un envío falla, rehace sus celdas en la
    /// CPU con `threads` hilos y no la vuelve a usar.
    fn drain(&self, queue: &Queue<'_>, driver: Option<Receiver<Gpu>>, threads: usize) {
        let mut gpu = None;
        loop {
            if gpu.is_none() {
                gpu = driver.as_ref().and_then(|d| d.try_recv().ok());
            }
            let Some(device) = &mut gpu else {
                let Some((a, b)) = take(queue, false, |_| CPU_CELLS) else {
                    return;
                };
                self.apply(a, b);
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
            if !self.submit(device, a, b) {
                self.run_cpu(a, b, threads);
                gpu = None;
            }
        }
    }

    /// Un envío a la GPU; `false` deja las celdas como estaban.
    fn submit(&self, device: &mut Gpu, a: &mut [i32], b: &mut [i32]) -> bool {
        #[cfg(test)]
        if self.fault == Some(Fault::Run) {
            return false;
        }
        device.run(a, b)
    }
}

/// Los tramos para la GPU, con el paso que deja exacto cada tramo modular que
/// no es el último. `None` si algún módulo es demasiado pequeño para ella.
pub(super) fn gpu_stages(stages: &[Stage]) -> Option<Vec<GpuStage>> {
    let mut out = Vec::with_capacity(2 * stages.len());
    for (i, stage) in stages.iter().enumerate() {
        out.push(gpu_stage(stage)?);
        if let Some(([da, db], [ma, mb])) = stage.pending()
            && i + 1 < stages.len()
        {
            out.push(GpuStage {
                kernel: GpuKernel::Settle,
                table: vec![[da, db, ma, mb].map(i32::cast_unsigned)],
                rounds: 1,
            });
        }
    }
    Some(out)
}

fn gpu_stage(stage: &Stage) -> Option<GpuStage> {
    let (kernel, table, rounds) = match stage {
        Stage::Modular { table, exact, .. } => {
            if table.iter().any(|r| r[3] < GPU_MIN_MODULUS) {
                return None;
            }
            let kernel = GpuKernel::Modular {
                fixed: !exact,
                squares: sys::squares_only(table),
            };
            let words = table.iter().map(|r| r.map(|v| (v as f32).to_bits()));
            (kernel, words.collect(), table.len())
        }
        Stage::Mask(table) => {
            let pair = |lo: u16, hi: u16| u32::from(lo) | u32::from(hi) << 16;
            let words = table
                .iter()
                .map(|r| std::array::from_fn(|i| pair(r[2 * i], r[2 * i + 1])));
            (GpuKernel::Mask, words.collect(), table.len())
        }
        Stage::General(table) => {
            let words = table
                .iter()
                .flat_map(|r| r.as_chunks::<4>().0)
                .map(|w| w.map(i32::cast_unsigned));
            (GpuKernel::General, words.collect(), table.len())
        }
    };
    Some(GpuStage {
        kernel,
        table,
        rounds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::function::rounds::tests::{function, program, standard};

    const CELLS: usize = 4 * GPU_LEAST;

    fn rounds(fault: Option<Fault>) -> Rounds {
        let source = program(2_000, standard);
        let mut rounds = Rounds::recognize(&function(&source, 300.0)).expect("se reconoce");
        rounds.fault = fault;
        rounds
    }

    fn inputs() -> (Vec<i32>, Vec<i32>) {
        let a = (0..CELLS as i32).map(|i| i % 301).collect();
        let b = (0..CELLS as i32).map(|i| i / 301 % 301).collect();
        (a, b)
    }

    fn reduced(rounds: &Rounds, (a, b): (Vec<i32>, Vec<i32>)) -> Vec<i32> {
        let pairs = a.iter().zip(&b).map(|(&a, &b)| rounds.residues(a, b));
        pairs.flat_map(|(a, b)| [a, b]).collect()
    }

    fn expected() -> Vec<i32> {
        let rounds = rounds(None);
        let (mut a, mut b) = inputs();
        rounds.run_cpu(&mut a, &mut b, 1);
        reduced(&rounds, (a, b))
    }

    #[test]
    fn without_a_gpu_every_cell_is_computed_on_the_cpu() {
        let rounds = rounds(Some(Fault::Open));
        let (mut a, mut b) = inputs();
        rounds.run(&mut a, &mut b, 4);
        assert_eq!(reduced(&rounds, (a, b)), expected());
    }

    /// La GPU ya está lista y falla en su primer envío. Sin GPU en la máquina
    /// no hay envío que hacer fallar, pero el resultado es el mismo.
    #[test]
    fn a_failed_submission_is_redone_on_the_cpu() {
        let rounds = rounds(Some(Fault::Run));
        let gate = Arc::new(Gate::default());
        let gpu = self::rounds(None).open_gpu(4, &gate);
        if gpu.is_some() {
            gate.wait();
        }
        let (mut a, mut b) = inputs();
        rounds.drain(&Mutex::new((&mut a, &mut b)), gpu, 4);
        assert_eq!(reduced(&rounds, (a, b)), expected());
    }
}
