//! Páginas enormes de trazos sueltos (planos de CAD pintados a puntos):
//! millones de `x y m x y l S` con extremo redondo, cada uno un disco.
//!
//! El contenido se infla en paralelo por trozos y cada hilo lee el suyo nada
//! más inflarlo, sin guardar escena. El estado gráfico se aplica en el orden
//! del contenido y los discos se pintan en máscaras de cobertura por color
//! (`paint`), y la frase de cada trazo se lee por la vía corta (`quick`) si
//! viene escrita como la escriben los productores. Lo que no sea un trazo opaco sin uniones con estado sencillo
//! hace que la página siga por el camino general.

mod paint;
mod parse;
mod quick;
mod state;

#[cfg(test)]
mod tests;

use crate::geom::Matrix;
use crate::image::Image;
use crate::view::View;
use paint::{Canvas, Layer, SAMPLES};
use parse::{Parsed, Unsupported};
use state::{Spec, State};
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// Contenido del principio que se lee antes de decidir.
const PREFIX: usize = 64 << 10;
/// Trazos sueltos que debe tener ese principio.
const MIN_PREFIX_SEGMENTS: usize = 200;
/// Bytes inflados en vuelo.
const IN_FLIGHT: usize = 48 << 20;
/// Tope de una frase partida entre trozos.
const MAX_CARRY: usize = 1 << 20;
/// Texto de un trozo: acota también lo que ocupa una vez leído.
const MAX_CHUNK: usize = 16 << 20;
/// Texto leído en espera de turno a partir del cual se frena al descompresor.
const MAX_PENDING: usize = 128 << 20;
/// Lo que se espera sin que avance el turno antes de renunciar.
const STALL: Duration = Duration::from_secs(10);
/// Lado máximo de la imagen.
const MAX_SIDE: usize = 1 << 14;

/// Racha de un trozo ya leído, lista para pintar.
struct Job {
    parsed: Arc<Parsed>,
    spec: Spec,
    start: usize,
    end: usize,
}

/// Trozo leído en espera de su turno: la cabeza y la cola son medias frases.
struct Chunk {
    head: Vec<u8>,
    body: Option<Parsed>,
    tail: Vec<u8>,
    len: u64,
}

struct Ordered {
    state: State,
    next: u64,
    pending: BTreeMap<u64, Chunk>,
    pending_bytes: usize,
    /// Final de la frase que sigue en el trozo siguiente.
    carry: Vec<u8>,
    jobs: VecDeque<Job>,
}

struct Run<'c> {
    canvas: &'c Canvas,
    ordered: Mutex<Ordered>,
    /// Avisa a quien está frenado de que el turno avanzó o de la renuncia.
    advanced: Condvar,
    max_pending: usize,
    stall: Duration,
}

impl Ordered {
    /// Aplica un trozo leído en su sitio del contenido.
    fn apply(&mut self, canvas: &Canvas, parsed: Parsed) -> Result<(), Unsupported> {
        let mut jobs = Vec::new();
        self.state.run(canvas, &parsed, &mut jobs)?;
        let parsed = Arc::new(parsed);
        self.jobs
            .extend(jobs.into_iter().map(|(spec, start, end)| Job {
                parsed: Arc::clone(&parsed),
                spec,
                start,
                end,
            }));
        Ok(())
    }

    /// Lee y aplica la frase guardada entre dos trozos.
    fn flush_carry(&mut self, canvas: &Canvas) -> Result<(), Unsupported> {
        let parsed = parse::parse(&self.carry)?;
        self.carry.clear();
        self.apply(canvas, parsed)
    }

    fn drain(&mut self, canvas: &Canvas) -> Result<(), Unsupported> {
        while let Some(chunk) = self.pending.remove(&self.next) {
            self.next += chunk.len;
            self.pending_bytes -= chunk.len as usize;
            self.carry.extend_from_slice(&chunk.head);
            if let Some(body) = chunk.body {
                self.flush_carry(canvas)?;
                self.apply(canvas, body)?;
                self.carry = chunk.tail;
            }
            if self.carry.len() > MAX_CARRY {
                return Err(Unsupported);
            }
        }
        Ok(())
    }
}

impl Run<'_> {
    fn fail(&self) {
        // Relaxed: solo avisa de que el trabajo que quede sobra.
        self.canvas.failed.store(true, Ordering::Relaxed);
        self.advanced.notify_all();
    }

    fn failed(&self) -> bool {
        self.canvas.failed.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ordered> {
        self.ordered.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Trozo recién inflado, en el byte `at` del contenido y desde el hilo
    /// que sea: se lee aquí y se pinta lo que ya tenga estado.
    fn chunk(&self, at: u64, data: &[u8]) {
        if self.failed() {
            return;
        }
        let Ok(chunk) = read_chunk(data) else {
            return self.fail();
        };
        {
            let mut ordered = self.lock();
            ordered.pending_bytes += data.len();
            ordered.pending.insert(at, chunk);
            if ordered.drain(self.canvas).is_err() {
                return self.fail();
            }
        }
        self.advanced.notify_all();
        self.work();
        self.brake();
    }

    /// Con demasiado leído fuera de turno, este hilo espera al trozo que
    /// falta en vez de seguir inflando. Si nadie lo trae, se renuncia.
    fn brake(&self) {
        let mut ordered = self.lock();
        while ordered.pending_bytes > self.max_pending && !self.failed() {
            let before = ordered.next;
            let (guard, wait) = self
                .advanced
                .wait_timeout(ordered, self.stall)
                .unwrap_or_else(PoisonError::into_inner);
            ordered = guard;
            if wait.timed_out() && ordered.next == before {
                drop(ordered);
                return self.fail();
            }
        }
    }

    fn work(&self) {
        while !self.failed() {
            let Some(job) = self.lock().jobs.pop_front() else {
                return;
            };
            let segments = &job.parsed.segments[job.start..job.end];
            if !job.spec.paint(self.canvas, segments) {
                self.fail();
            }
        }
    }
}

/// Lee lo que se puede de un trozo sin saber lo que hay antes.
fn read_chunk(data: &[u8]) -> Result<Chunk, Unsupported> {
    if data.len() > MAX_CHUNK {
        return Err(Unsupported);
    }
    let len = data.len() as u64;
    let Some((first, last)) = parse::split_points(data) else {
        return Ok(Chunk {
            head: data.to_vec(),
            body: None,
            tail: Vec::new(),
            len,
        });
    };
    Ok(Chunk {
        head: data[..first].to_vec(),
        body: Some(parse::parse(&data[first..last])?),
        tail: data[last..].to_vec(),
        len,
    })
}

/// Si el principio del contenido es de los de esta ruta. Así otra página no
/// paga el inflado entero para acabar renunciando.
fn prefix_fits(raws: &[&[u8]]) -> bool {
    let mut prefix = Vec::with_capacity(PREFIX);
    let mut buf = vec![0u8; PREFIX];
    for raw in raws {
        let Ok(mut decoder) = crate::flate::Decoder::new(raw) else {
            return false;
        };
        while prefix.len() < PREFIX {
            match decoder.read(&mut buf[..PREFIX - prefix.len()]) {
                Ok(0) => break,
                Ok(n) => prefix.extend_from_slice(&buf[..n]),
                Err(_) => return false,
            }
        }
        if prefix.len() >= PREFIX {
            break;
        }
        prefix.push(b'\n');
    }
    let Some((_, last)) = parse::split_points(&prefix) else {
        return false;
    };
    parse::parse(&prefix[..last]).is_ok_and(|parsed| parsed.segments.len() >= MIN_PREFIX_SEGMENTS)
}

/// Infla y lee todos los flujos; `false` si hubo que renunciar.
fn read_all(run: &Run<'_>, raws: &[&[u8]]) -> bool {
    let mut base = 0u64;
    for raw in raws {
        let hint = raw.len().saturating_mul(6);
        let total = crate::flate::inflate_chunks_bounded(raw, Some(hint), IN_FLIGHT, |at, data| {
            run.chunk(base + at, data);
        });
        let Ok(total) = total else {
            return false;
        };
        // Entre dos flujos hay un blanco (ISO 32000, 7.8.2).
        run.chunk(base + total, b"\n");
        base += total + 1;
        if run.failed() {
            return false;
        }
    }
    true
}

/// Compone las capas sobre blanco: cada muestra es del último color que la
/// cubre.
fn compose(canvas: &Canvas, layers: &[Arc<Layer>]) -> Vec<u8> {
    let full = (SAMPLES * SAMPLES) as u32;
    let rows = crate::pool::parallel_map(canvas.height, |y| {
        let mut row = vec![255u8; canvas.width * 3];
        for x in 0..canvas.width {
            let mut taken = 0u64;
            let mut sum = [0.0f32; 3];
            for layer in layers.iter().rev() {
                let own = layer.shown(x, y) & !taken;
                if own != 0 {
                    let count = own.count_ones() as f32;
                    for (s, c) in sum.iter_mut().zip(layer.color) {
                        *s += count * c;
                    }
                    taken |= own;
                }
            }
            if taken != 0 {
                let white = (full - taken.count_ones()) as f32;
                for (i, s) in sum.iter().enumerate() {
                    row[x * 3 + i] = ((s + white) / full as f32 * 255.0 + 0.5) as u8;
                }
            }
        }
        row
    });
    rows.concat()
}

impl<'c> Run<'c> {
    fn new(canvas: &'c Canvas, page_to_pixel: Matrix) -> Self {
        Self {
            canvas,
            ordered: Mutex::new(Ordered {
                state: State::new(canvas, page_to_pixel),
                next: 0,
                pending: BTreeMap::new(),
                pending_bytes: 0,
                carry: Vec::new(),
                jobs: VecDeque::new(),
            }),
            advanced: Condvar::new(),
            max_pending: MAX_PENDING,
            stall: STALL,
        }
    }

    /// Tras el último trozo: la frase guardada, lo que quede por pintar y la
    /// composición. `None` si hubo que renunciar.
    fn finish(self) -> Option<Vec<u8>> {
        {
            let mut ordered = self.lock();
            if !ordered.pending.is_empty() || ordered.flush_carry(self.canvas).is_err() {
                return None;
            }
        }
        self.work();
        if self.failed() {
            return None;
        }
        let ordered = self
            .ordered
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        Some(compose(self.canvas, &ordered.state.layers))
    }
}

/// Dibuja la página si su contenido es de trazos sueltos; `None` si hay que
/// seguir por el camino general.
pub(super) fn render(raws: &[&[u8]], view: &View) -> Option<Image> {
    let (width, height) = (view.width as usize, view.height as usize);
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE || !prefix_fits(raws) {
        return None;
    }
    let canvas = Canvas::new(width, height);
    let run = Run::new(&canvas, view.page_to_pixel);
    if !read_all(&run, raws) {
        return None;
    }
    let rgb = run.finish()?;
    Image::new(view.width, view.height, rgb).ok()
}
