//! Un Flate con predictor deshecho mientras se infla, repartido entre hilos.
//!
//! La salida inflada se junta en bloques de filas enteras y el hilo que
//! completa un bloque lo deshace. Las filas sin filtro o con `Sub` no miran a
//! la de arriba, así que desde la primera de ellas el bloque no depende de
//! nadie. Solo lo de delante, la cabecera, espera a la última fila del bloque
//! anterior: si aún no está, se deja apartada y la deshace quien la termine.
//! Nadie espera a nadie. El tope de memoria lo pone la cadena del inflado, que
//! no se adelanta más de `AHEAD` a lo entregado entero.
//!
//! Con TIFF 2 ninguna fila depende de otra.

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::Predictor;
use crate::error::Error;

mod unfilter;

/// Bytes codificados de un bloque de filas; una fila más larga va sola.
const BLOCK_BYTES: usize = 4 << 20;
/// Cuánto se adelanta el inflado a lo ya entregado entero.
const AHEAD: u64 = 32 << 20;
/// Tope de bytes decodificados sin entregar.
const IN_FLIGHT: usize = 96 << 20;
/// Flujos comprimidos menores que esto se leen en serie: así su salida, que
/// puede ser enorme, no se monta nunca entera.
const SERIAL_INPUT: usize = 1 << 20;

/// Las filas más cortas que esto se juntan antes de entregarlas.
const BATCH: usize = 64 << 10;

/// Recibe bytes ya deshechos con su posición; desde varios hilos, en
/// cualquier orden y cada byte una sola vez.
type Sink<'a> = dyn Fn(u64, &[u8]) + Sync + 'a;

/// Cómo caen las filas en la salida inflada.
#[derive(Clone, Copy)]
struct Layout {
    predictor: Predictor,
    /// Bytes de una fila deshecha.
    row: usize,
    /// Bytes de una fila codificada: la del PNG lleva delante su filtro.
    stride: usize,
    /// Filas de cada bloque.
    rows: usize,
    /// Bytes que se entregan.
    expected: u64,
    /// Bytes codificados que hacen falta para darlos.
    needed: u64,
    /// Bytes codificados que se usan si el flujo los trae: con TIFF de 16
    /// bits, uno más cuando lo pedido acaba a media muestra, para el acarreo.
    wanted: u64,
}

impl Layout {
    fn new(predictor: Predictor, expected: u64) -> Self {
        let row = predictor.row_bytes();
        let tag = usize::from(predictor.png);
        let stride = row + tag;
        let last = match expected % row as u64 {
            0 => 0,
            rest => rest + tag as u64,
        };
        let needed = (expected / row as u64) * stride as u64 + last;
        let half = !predictor.png && predictor.bits == 16 && last % 2 == 1;
        Self {
            predictor,
            row,
            stride,
            rows: (BLOCK_BYTES / stride).max(1),
            expected,
            needed,
            wanted: needed + u64::from(half),
        }
    }

    fn block_bytes(&self) -> u64 {
        (self.rows * self.stride) as u64
    }
}

/// Junta las filas seguidas de un bloque para no entregarlas de una en una.
struct Batch<'a> {
    job: &'a Job<'a>,
    at: u64,
    bytes: Vec<u8>,
}

impl Batch<'_> {
    /// Añade la fila que va en `at`, a continuación de la anterior.
    fn push(&mut self, at: u64, row: &[u8]) {
        let left = self.job.layout.expected.saturating_sub(at);
        let row = &row[..(row.len() as u64).min(left) as usize];
        if row.len() >= BATCH {
            (self.job.sink)(at, row);
            return;
        }
        if self.bytes.is_empty() {
            self.at = at;
        }
        self.bytes.extend_from_slice(row);
        if self.bytes.len() >= BATCH {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.bytes.is_empty() {
            (self.job.sink)(self.at, &self.bytes);
            self.bytes.clear();
        }
    }
}

/// Un bloque que todavía se está llenando.
#[derive(Default)]
struct Filling {
    bytes: Vec<u8>,
    filled: usize,
}

#[derive(Default)]
struct Links {
    filling: HashMap<u64, Arc<Mutex<Filling>>>,
    /// Última fila ya deshecha de un bloque, para la cabecera del siguiente.
    bottoms: HashMap<u64, Vec<u8>>,
    /// Cabeceras que esperan la fila de arriba. Con `true`, la cabecera es el
    /// bloque entero y de ella sale a su vez su última fila. `None`: el bloque
    /// no tiene cabecera y la fila de arriba sobra.
    heads: HashMap<u64, Option<(Vec<u8>, bool)>>,
    spare: Vec<Vec<u8>>,
}

struct Job<'a> {
    layout: Layout,
    links: Mutex<Links>,
    bad_row: AtomicBool,
    sink: &'a Sink<'a>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Job<'_> {
    /// Recoge un trozo de la salida inflada, que empieza en `pos`.
    fn feed(&self, mut pos: u64, mut bytes: &[u8]) {
        let size = self.layout.block_bytes();
        while !bytes.is_empty() && pos < self.layout.wanted {
            let index = pos / size;
            let start = index * size;
            let len = self.block_len(index);
            let at = (pos - start) as usize;
            let take = bytes.len().min(len - at);
            let slot = self.slot(index);
            let complete = {
                let mut block = lock(&slot);
                if block.bytes.len() != len {
                    block.bytes.resize(len, 0);
                }
                block.bytes[at..at + take].copy_from_slice(&bytes[..take]);
                block.filled += take;
                (block.filled == len).then(|| std::mem::take(&mut block.bytes))
            };
            if let Some(block) = complete {
                lock(&self.links).filling.remove(&index);
                self.block(index, block);
            }
            pos += take as u64;
            bytes = &bytes[take..];
        }
    }

    fn block_len(&self, index: u64) -> usize {
        let size = self.layout.block_bytes();
        size.min(self.layout.wanted - index * size) as usize
    }

    /// Si el flujo acaba justo sin el byte de más, deshace el último bloque
    /// sin él.
    fn finish(&self) {
        if self.layout.wanted == self.layout.needed {
            return;
        }
        let index = (self.layout.needed - 1) / self.layout.block_bytes();
        let Some(slot) = lock(&self.links).filling.remove(&index) else {
            return;
        };
        let mut last = std::mem::take(&mut *lock(&slot));
        if last.filled + 1 == self.block_len(index) {
            last.bytes.truncate(last.filled);
            self.block(index, last.bytes);
        }
    }

    fn slot(&self, index: u64) -> Arc<Mutex<Filling>> {
        let mut links = lock(&self.links);
        if let Some(slot) = links.filling.get(&index) {
            return slot.clone();
        }
        let bytes = links.spare.pop().unwrap_or_default();
        let slot = Arc::new(Mutex::new(Filling { bytes, filled: 0 }));
        links.filling.insert(index, slot.clone());
        slot
    }

    /// Primera fila del bloque que no mira a la de arriba, o todas si no hay.
    fn cut(&self, index: u64, block: &[u8]) -> usize {
        if index == 0 || !self.layout.predictor.png {
            return 0;
        }
        let tags = block.chunks(self.layout.stride).map(|row| row[0]);
        tags.clone().position(|tag| tag < 2).unwrap_or(tags.count())
    }

    /// Deshace un bloque completo: primero lo que no depende de nadie.
    fn block(&self, index: u64, mut block: Vec<u8>) {
        let cut = self.cut(index, &block) * self.layout.stride;
        let whole = cut >= block.len();
        if !whole {
            let skipped = (cut / self.layout.stride) as u64;
            let first = index * self.layout.rows as u64 + skipped;
            let Some(bottom) = self.rows(first, &mut block[cut..], None) else {
                return;
            };
            self.publish(index, bottom.to_vec());
        }
        if cut == 0 {
            self.drop_above(index, block);
            return;
        }
        block.truncate(cut);
        let above = {
            let mut links = lock(&self.links);
            let above = index.checked_sub(1).and_then(|i| links.bottoms.remove(&i));
            if above.is_none() {
                let head = std::mem::take(&mut block);
                links.heads.insert(index, Some((head, whole)));
            }
            above
        };
        if let Some(above) = above
            && let Some(bottom) = self.head(index, block, &above)
            && whole
        {
            self.publish(index, bottom);
        }
    }

    /// Un bloque sin cabecera: la última fila del anterior no le hace falta a
    /// nadie, haya llegado ya o no.
    fn drop_above(&self, index: u64, block: Vec<u8>) {
        let mut links = lock(&self.links);
        links.spare.push(block);
        if let Some(previous) = index.checked_sub(1)
            && links.bottoms.remove(&previous).is_none()
        {
            links.heads.insert(index, None);
        }
    }

    /// Deshace una cabecera y devuelve su última fila.
    fn head(&self, index: u64, mut block: Vec<u8>, above: &[u8]) -> Option<Vec<u8>> {
        let first = index * self.layout.rows as u64;
        let bottom = self
            .rows(first, &mut block, Some(above))
            .map(<[u8]>::to_vec);
        lock(&self.links).spare.push(block);
        bottom
    }

    /// Deja la última fila de un bloque y sigue con las cabeceras que la
    /// esperaban, en cadena mientras sean bloques enteros.
    fn publish(&self, mut index: u64, mut bottom: Vec<u8>) {
        loop {
            let (block, whole) = {
                let mut links = lock(&self.links);
                let Some(waiting) = links.heads.remove(&(index + 1)) else {
                    links.bottoms.insert(index, bottom);
                    return;
                };
                let Some(waiting) = waiting else { return };
                waiting
            };
            index += 1;
            match self.head(index, block, &bottom) {
                Some(next) if whole => bottom = next,
                _ => return,
            }
        }
    }

    /// Deshace en su sitio las filas codificadas de `block`, la primera de
    /// ellas la `first` de la imagen, y las entrega. Devuelve la última, o
    /// nada si un filtro no es válido.
    fn rows<'b>(&self, first: u64, block: &'b mut [u8], above: Option<&[u8]>) -> Option<&'b [u8]> {
        let Layout {
            predictor,
            row,
            stride,
            ..
        } = self.layout;
        let tag_len = stride - row;
        let pixel = (predictor.colors * predictor.bits).div_ceil(8);
        let count = block.len().div_ceil(stride);
        let mut batch = Batch {
            job: self,
            at: 0,
            bytes: Vec::new(),
        };
        for y in 0..count {
            let (done, rest) = block.split_at_mut(y * stride);
            let len = stride.min(rest.len());
            let (tag, current) = rest[..len].split_at_mut(tag_len);
            let above = match done.len() {
                0 => above,
                end => Some(&done[end - row..]),
            };
            if let Some(&tag) = tag.first() {
                if !unfilter::row(tag, current, above, pixel) {
                    self.bad_row.store(true, Ordering::Relaxed);
                    return None;
                }
            } else {
                predictor.apply_tiff(current);
            }
            batch.push((first + y as u64) * row as u64, current);
        }
        batch.flush();
        let start = count.checked_sub(1)? * stride + tag_len;
        Some(&block[start..])
    }
}

/// Lee en serie y va entregando hasta el final del flujo, como el inflado en
/// paralelo: lo que venga mal detrás de lo pedido es error en los dos.
/// Devuelve los bytes inflados.
fn serial(input: &[u8], job: &Job<'_>) -> Result<u64, Error> {
    let mut decoder = crate::flate::Decoder::new(input)?;
    let mut buffer = vec![0u8; 256 << 10];
    let mut pos = 0u64;
    loop {
        let read = decoder
            .read(&mut buffer)
            .map_err(|error| Error::Invalid(format!("flate: {error}")))?;
        if read == 0 {
            return Ok(pos);
        }
        job.feed(pos, &buffer[..read]);
        pos += read as u64;
    }
}

/// Infla `input`, deshace `predictor` y entrega a `sink` los primeros
/// `expected` bytes. Devuelve `false` si el flujo se queda corto.
pub(crate) fn inflate_predicted(
    input: &[u8],
    predictor: Predictor,
    expected: u64,
    sink: &Sink<'_>,
) -> Result<bool, Error> {
    let alone = input.len() < SERIAL_INPUT || crate::pool::thread_count() < 2;
    run(input, Layout::new(predictor, expected), alone, sink)
}

fn run(input: &[u8], layout: Layout, alone: bool, sink: &Sink<'_>) -> Result<bool, Error> {
    let job = Job {
        layout,
        links: Mutex::default(),
        bad_row: AtomicBool::new(false),
        sink,
    };
    let total = if alone {
        serial(input, &job)
    } else {
        crate::flate::inflate_chunks_windowed(input, None, IN_FLIGHT, AHEAD, |pos, bytes| {
            job.feed(pos, bytes);
        })
    };
    if total.is_ok() {
        job.finish();
    }
    if job.bad_row.load(Ordering::Relaxed) {
        return Err(Error::Invalid("tipo de fila PNG desconocido".into()));
    }
    Ok(total? >= job.layout.needed)
}

#[cfg(test)]
mod tests;
