//! Zonas en las que la cobertura se calcula en vez de estimarse.
//!
//! La unión de las agujas se hace con tres líneas por píxel (`union`), que no
//! bastan para los bordes de otros lazos (tiras, cuadros). Las baldosas de
//! `TILE` píxeles que tocan alguno se calculan aquí, con sus agujas incluidas:
//! la unión exacta (regla no nula) de 8×8 muestras por píxel. Todos los lazos
//! son convexos y del mismo sentido, así que la unión por regla no nula es la
//! unión de sus interiores: en cada línea de muestra, un intervalo por lazo.

use super::Grid;
use crate::geom::Point;
use crate::pool;
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Lado de una baldosa en píxeles.
pub(super) const TILE: usize = 16;
/// Muestras por píxel en cada eje.
const SUB: usize = 8;
/// Muestras por lado de una baldosa: caben en una máscara de 128 bits.
const SAMPLES: usize = TILE * SUB;
/// Nivel de cobertura plena de un píxel.
pub(super) const FULL: u32 = (SUB * SUB) as u32;
/// Vértices como mucho de un lazo.
pub(super) const MAX_SIDES: usize = 8;
/// Lazos anotados en baldosas como mucho: acota la memoria y el tiempo.
const MAX_ENTRIES: usize = 1 << 22;

/// Lazos de un hilo: agujas, para el modelo, y lo demás, que solo se calcula.
#[derive(Default)]
pub(super) struct Loops {
    pub(super) needles: Vec<[f32; 6]>,
    /// Vértices de los lazos que no son agujas.
    pub(super) corners: Vec<[f32; 2]>,
    /// Final, en `corners`, de cada uno de esos lazos.
    pub(super) ends: Vec<u32>,
}

/// Baldosas por fila y por columna.
fn tiles(grid: Grid) -> (usize, usize) {
    (grid.width.div_ceil(TILE), grid.height.div_ceil(TILE))
}

/// Una arista con lo que no cambia de una fila de baldosas a otra.
#[derive(Clone, Copy, Default)]
struct Edge {
    y0: f32,
    y1: f32,
    /// Extremo de partida, y la `x` del otro.
    x: f32,
    y: f32,
    other: f32,
    slope: f32,
}

impl Edge {
    fn new(a: [f32; 2], b: [f32; 2]) -> Self {
        let (y0, y1) = (a[1].min(b[1]), a[1].max(b[1]));
        Edge {
            y0,
            y1,
            x: a[0],
            y: a[1],
            other: b[0],
            slope: if y1 > y0 {
                (b[0] - a[0]) / (b[1] - a[1])
            } else {
                0.0
            },
        }
    }
}

/// Llama a `f` con cada tramo de baldosas seguidas, uno por fila, que toca el
/// lazo convexo.
fn touched(points: &[[f32; 2]], grid: Grid, f: impl FnMut(Range<usize>)) {
    // Los triángulos, casi todos, aparte: así el compilador desenrolla.
    if let &[a, b, c] = points {
        let edges = [Edge::new(a, b), Edge::new(b, c), Edge::new(c, a)];
        rows_of(&edges, grid, f);
        return;
    }
    let mut edges = [Edge::default(); MAX_SIDES];
    let count = points.len().min(MAX_SIDES);
    for (i, edge) in edges[..count].iter_mut().enumerate() {
        *edge = Edge::new(points[i], points[(i + 1) % count]);
    }
    rows_of(&edges[..count], grid, f);
}

#[inline(always)]
fn rows_of(edges: &[Edge], grid: Grid, mut f: impl FnMut(Range<usize>)) {
    let (columns, rows) = tiles(grid);
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    for edge in edges {
        low = low.min(edge.y);
        high = high.max(edge.y);
    }
    let side = TILE as f32;
    if high <= 0.0 || low >= grid.height as f32 {
        return;
    }
    let last = ((high / side) as usize).min(rows - 1);
    for row in (low.max(0.0) / side) as usize..=last {
        let top = row as f32 * side;
        let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
        for e in edges {
            let (from, to) = (e.y0.max(top), e.y1.min(top + side));
            if from > to {
                continue;
            }
            let (x0, x1) = if e.y1 > e.y0 {
                (e.x + (from - e.y) * e.slope, e.x + (to - e.y) * e.slope)
            } else {
                (e.x, e.other)
            };
            left = left.min(x0.min(x1));
            right = right.max(x0.max(x1));
        }
        if right <= 0.0 || left >= grid.width as f32 || left > right {
            continue;
        }
        let end = ((right / side) as usize).min(columns - 1);
        let start = (left.max(0.0) / side) as usize;
        f(row * columns + start..row * columns + end + 1);
    }
}

impl Loops {
    /// Anota una aguja en píxeles, con la punta primero.
    pub(super) fn needle(&mut self, p: &[Point; 3]) {
        let v = p.map(|q| [q.x as f32, q.y as f32]);
        self.needles
            .push([v[0][0], v[0][1], v[1][0], v[1][1], v[2][0], v[2][1]]);
    }

    pub(super) fn shape(&mut self, p: &[Point]) -> Option<()> {
        self.corners
            .extend(p.iter().map(|q| [q.x as f32, q.y as f32]));
        self.ends.push(u32::try_from(self.corners.len()).ok()?);
        (self.ends.len() <= MAX_ENTRIES).then_some(())
    }

    fn shapes(&self) -> impl Iterator<Item = &[[f32; 2]]> {
        let mut from = 0;
        self.ends.iter().map(move |&end| {
            let shape = &self.corners[from..end as usize];
            from = end as usize;
            shape
        })
    }
}

/// Cobertura calculada de las baldosas con lazos que no son agujas.
pub(super) struct Exact {
    columns: usize,
    /// Índice en `levels` de cada baldosa, o `u32::MAX` si basta la unión.
    slot: Vec<u32>,
    /// Muestras cubiertas de cada píxel, de 0 a `FULL`.
    levels: Vec<[u8; TILE * TILE]>,
}

impl Exact {
    /// Muestras cubiertas de los píxeles de la baldosa, si se calculó.
    pub(super) fn tile(&self, column: usize, row: usize) -> Option<&[u8; TILE * TILE]> {
        let slot = *self.slot.get(row * self.columns + column)?;
        self.levels.get(slot as usize)
    }

    /// Cuántas baldosas se calcularon.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.levels.len()
    }
}

/// Un lazo de la lista de una baldosa: de qué hilo y cuál.
#[derive(Clone, Copy)]
struct Entry {
    worker: u16,
    shape: bool,
    index: u32,
}

/// Calcula las baldosas que tocan los lazos que no son agujas. `None` si salen
/// demasiado caras.
pub(super) fn resolve(loops: &[Loops], grid: Grid) -> Option<Exact> {
    let (columns, rows) = tiles(grid);
    let count = columns * rows;
    let mut wanted = vec![false; count];
    let mut entries = 0usize;
    for part in loops {
        for shape in part.shapes() {
            touched(shape, grid, |run| {
                entries += run.len();
                wanted[run].fill(true);
            });
            // Dentro del bucle: un lazo grande toca miles de baldosas.
            if entries > MAX_ENTRIES {
                return None;
            }
        }
    }
    let mut slot = vec![u32::MAX; count];
    let chosen: Vec<usize> = (0..count).filter(|&t| wanted[t]).collect();
    for (i, &t) in chosen.iter().enumerate() {
        slot[t] = u32::try_from(i).ok()?;
    }
    let lists = gather(loops, grid, &slot, chosen.len(), MAX_ENTRIES - entries)?;
    Some(Exact {
        columns,
        levels: draw(loops, &chosen, &lists, columns),
        slot,
    })
}

/// Los lazos que tocan cada baldosa elegida.
fn gather(
    loops: &[Loops],
    grid: Grid,
    slot: &[u32],
    chosen: usize,
    room: usize,
) -> Option<Vec<Vec<Entry>>> {
    let lists: Vec<Mutex<Vec<Entry>>> = (0..chosen).map(|_| Mutex::new(Vec::new())).collect();
    if chosen == 0 {
        return Some(Vec::new());
    }
    // Agujas anotadas: al pasar del tope se deja de anotar.
    let used = AtomicUsize::new(0);
    let add = |tile: usize, entry: Entry| {
        if let Some(list) = lists.get(slot[tile] as usize)
            && let Ok(mut list) = list.lock()
        {
            list.push(entry);
        }
    };
    for (w, part) in loops.iter().enumerate() {
        for (i, shape) in part.shapes().enumerate() {
            let entry = Entry {
                worker: w as u16,
                shape: true,
                index: i as u32,
            };
            touched(shape, grid, |run| run.for_each(|t| add(t, entry)));
        }
    }
    // Las agujas de todos los hilos en una sola región.
    const CHUNK: usize = 4096;
    let jobs: Vec<(u16, usize)> = loops
        .iter()
        .enumerate()
        .flat_map(|(w, part)| {
            (0..part.needles.len())
                .step_by(CHUNK)
                .map(move |from| (w as u16, from))
        })
        .collect();
    pool::parallel_chunks(jobs.len(), 1, |_, range| {
        for &(worker, from) in &jobs[range] {
            let needles = &loops[usize::from(worker)].needles;
            let to = needles.len().min(from + CHUNK);
            for (i, n) in needles[from..to].iter().enumerate() {
                let v = [[n[0], n[1]], [n[2], n[3]], [n[4], n[5]]];
                let entry = Entry {
                    worker,
                    shape: false,
                    index: (from + i) as u32,
                };
                touched(&v, grid, |run| {
                    for t in run {
                        if slot[t] != u32::MAX && used.fetch_add(1, Relaxed) < room {
                            add(t, entry);
                        }
                    }
                });
            }
        }
    });
    (used.into_inner() <= room).then(|| {
        lists
            .into_iter()
            .map(|l| l.into_inner().unwrap_or_default())
            .collect()
    })
}

fn draw(
    loops: &[Loops],
    chosen: &[usize],
    lists: &[Vec<Entry>],
    columns: usize,
) -> Vec<[u8; TILE * TILE]> {
    let out: Vec<Mutex<[u8; TILE * TILE]>> = chosen
        .iter()
        .map(|_| Mutex::new([0; TILE * TILE]))
        .collect();
    pool::parallel_chunks(chosen.len(), 4, |_, range| {
        for i in range {
            let origin = [
                (chosen[i] % columns * TILE) as f32,
                (chosen[i] / columns * TILE) as f32,
            ];
            let mut mask = [0u128; SAMPLES];
            for entry in &lists[i] {
                let part = &loops[usize::from(entry.worker)];
                let index = entry.index as usize;
                if entry.shape {
                    let from = index.checked_sub(1).map_or(0, |i| part.ends[i] as usize);
                    let shape = &part.corners[from..part.ends[index] as usize];
                    fill(&mut mask, shape, origin);
                } else {
                    let n = &part.needles[index];
                    let v = [[n[0], n[1]], [n[2], n[3]], [n[4], n[5]]];
                    fill(&mut mask, &v, origin);
                }
            }
            if let Ok(mut levels) = out[i].lock() {
                count(&mask, &mut levels);
            }
        }
    });
    out.into_iter()
        .map(|l| l.into_inner().unwrap_or([0; TILE * TILE]))
        .collect()
}

/// Marca las muestras de la baldosa que caen dentro del lazo convexo.
fn fill(mask: &mut [u128; SAMPLES], points: &[[f32; 2]], origin: [f32; 2]) {
    let mut local = [[0.0f32; 2]; MAX_SIDES];
    let local = &mut local[..points.len().min(MAX_SIDES)];
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    for (to, from) in local.iter_mut().zip(points) {
        *to = [
            (from[0] - origin[0]) * SUB as f32,
            (from[1] - origin[1]) * SUB as f32,
        ];
        low = low.min(to[1]);
        high = high.max(to[1]);
    }
    // Primera muestra con centro en `[low, …)`.
    let first = |v: f32| (v - 0.5).ceil().clamp(0.0, SAMPLES as f32) as usize;
    for (row, bits) in mask
        .iter_mut()
        .enumerate()
        .take(first(high))
        .skip(first(low))
    {
        let y = row as f32 + 0.5;
        let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
        for (i, &a) in local.iter().enumerate() {
            let b = local[(i + 1) % local.len()];
            if (a[1] <= y) != (b[1] <= y) {
                let x = a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
                left = left.min(x);
                right = right.max(x);
            }
        }
        if left < right {
            let (from, to) = (first(left), first(right));
            if from < to {
                *bits |= (u128::MAX >> (SAMPLES - (to - from))) << from;
            }
        }
    }
}

/// Cuenta las muestras marcadas de cada píxel.
fn count(mask: &[u128; SAMPLES], levels: &mut [u8; TILE * TILE]) {
    for (row, line) in levels.as_chunks_mut::<TILE>().0.iter_mut().enumerate() {
        for (column, level) in line.iter_mut().enumerate() {
            let bits: u32 = mask[row * SUB..][..SUB]
                .iter()
                .map(|m| ((m >> (column * SUB)) as u8).count_ones())
                .sum();
            *level = bits as u8;
        }
    }
}

#[cfg(test)]
mod touched_tests;
