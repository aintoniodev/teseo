//! Zonas en las que la cobertura se calcula en vez de estimarse.
//!
//! `1 − exp(−área)` solo vale con muchas agujas solapadas al azar. La página
//! se parte en baldosas de `TILE` píxeles y se calcula la unión exacta (regla
//! no nula) en las que tienen algún lazo que no es una aguja (tiras, cuadros),
//! en las que las agujas son pocas y en las que casi todas comparten una o dos
//! direcciones (rayas, peines, abanicos, copias). La comprobación por muestreo
//! (`check`) decide aparte, sobre toda la página, si el modelo sirve. Todos los
//! lazos son convexos y del mismo sentido, así que la unión por regla no nula
//! es la unión de sus interiores: en cada línea de muestra, un intervalo por
//! lazo.

use super::Grid;
use super::walk;
use crate::geom::Point;
use crate::pool;
use std::sync::Mutex;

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
/// Hasta este número de agujas una baldosa se calcula: no hay a qué promediar.
const SPARSE: u32 = 48;
/// Cubos de dirección en media vuelta, y cubos de una ventana (unos 17°).
const BINS: usize = 32;
const WINDOW: usize = 3;
/// Parte de las agujas de una baldosa que, en una sola ventana o en dos, delata
/// un orden. El ovillo de la arena, donde cada punto lo cruzan varios haces,
/// pasa de estas cifras en menos del 1 % de sus baldosas.
const ONE_DIRECTION: f64 = 0.8;
const TWO_DIRECTIONS: f64 = 0.92;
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
    /// Agujas que tocan cada baldosa, por dirección.
    counts: Vec<[u32; BINS]>,
}

/// Baldosas por fila y por columna.
fn tiles(grid: Grid) -> (usize, usize) {
    (grid.width.div_ceil(TILE), grid.height.div_ceil(TILE))
}

/// Llama a `f` con cada baldosa que toca el lazo convexo.
fn touched(points: &[[f32; 2]], grid: Grid, mut f: impl FnMut(usize)) {
    let (columns, rows) = tiles(grid);
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    for p in points {
        low = low.min(p[1]);
        high = high.max(p[1]);
    }
    let side = TILE as f32;
    if high <= 0.0 || low >= grid.height as f32 {
        return;
    }
    let last = ((high / side) as usize).min(rows - 1);
    for row in (low.max(0.0) / side) as usize..=last {
        let top = row as f32 * side;
        let (mut left, mut right) = (f32::INFINITY, f32::NEG_INFINITY);
        for (i, &a) in points.iter().enumerate() {
            let b = points[(i + 1) % points.len()];
            let (y0, y1) = (a[1].min(b[1]), a[1].max(b[1]));
            let (from, to) = (y0.max(top), y1.min(top + side));
            if from > to {
                continue;
            }
            let (x0, x1) = if y1 > y0 {
                let slope = (b[0] - a[0]) / (b[1] - a[1]);
                (a[0] + (from - a[1]) * slope, a[0] + (to - a[1]) * slope)
            } else {
                (a[0], b[0])
            };
            left = left.min(x0.min(x1));
            right = right.max(x0.max(x1));
        }
        if right <= 0.0 || left >= grid.width as f32 || left > right {
            continue;
        }
        let end = ((right / side) as usize).min(columns - 1);
        for column in (left.max(0.0) / side) as usize..=end {
            f(row * columns + column);
        }
    }
}

impl Loops {
    /// Anota una aguja en píxeles; `axis` va de la base a la punta.
    pub(super) fn needle(&mut self, p: &[Point; 3], axis: (f64, f64), grid: Grid) {
        if self.counts.is_empty() {
            let (columns, rows) = tiles(grid);
            self.counts = vec![[0; BINS]; columns * rows];
        }
        let v = p.map(|q| [q.x as f32, q.y as f32]);
        let counts = &mut self.counts;
        let bin = bin(axis);
        let (tip, base) = ends(p);
        walk::along(base, tip, grid, |tile| {
            counts[tile][bin] = counts[tile][bin].saturating_add(1);
        });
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

/// Punta y centro de la base de una aguja en píxeles: la base es el lado corto.
fn ends(p: &[Point; 3]) -> (Point, Point) {
    let side = |a: Point, b: Point| (b.x - a.x).powi(2) + (b.y - a.y).powi(2);
    let sides = [side(p[1], p[2]), side(p[2], p[0]), side(p[0], p[1])];
    let apex = if sides[0] <= sides[1] && sides[0] <= sides[2] {
        0
    } else if sides[1] <= sides[2] {
        1
    } else {
        2
    };
    let (a, b) = (p[(apex + 1) % 3], p[(apex + 2) % 3]);
    (p[apex], Point::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y)))
}

/// Cubo de una dirección sin sentido, con el pseudoángulo del rombo.
fn bin((mut dx, mut dy): (f64, f64)) -> usize {
    if dy < 0.0 {
        (dx, dy) = (-dx, -dy);
    }
    let turn = 1.0 - dx / (dx.abs() + dy).max(f64::MIN_POSITIVE);
    ((turn * (BINS / 2) as f64) as usize).min(BINS - 1)
}

/// Casi todas las agujas de la baldosa van en una o dos direcciones.
fn ordered(bins: &[u32; BINS]) -> bool {
    let total: f64 = bins.iter().map(|&n| f64::from(n)).sum();
    let window = |from: usize| -> f64 {
        (from..from + WINDOW)
            .map(|i| f64::from(bins[i % BINS]))
            .sum()
    };
    let best = (0..BINS).fold(0, |a, b| if window(b) > window(a) { b } else { a });
    let one = window(best);
    let other = (WINDOW..=BINS - WINDOW)
        .map(|step| window(best + step))
        .fold(0.0, f64::max);
    one > ONE_DIRECTION * total || one + other > TWO_DIRECTIONS * total
}

/// Cobertura calculada de las baldosas que no se estiman.
pub(super) struct Exact {
    columns: usize,
    /// Índice en `levels` de cada baldosa, o `u32::MAX` si se estima.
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

/// Agujas de cada baldosa y si hay que calcularla por ellas: son pocas o van
/// en orden.
fn judge(loops: &[Loops], count: usize) -> (Vec<u32>, Vec<bool>) {
    let mut bins = vec![[0u32; BINS]; count];
    for part in loops {
        for (total, mine) in bins.iter_mut().zip(&part.counts) {
            for (a, &b) in total.iter_mut().zip(mine) {
                *a = a.saturating_add(b);
            }
        }
    }
    bins.iter()
        .map(|b| {
            let n = b.iter().fold(0u32, |a, &b| a.saturating_add(b));
            (n, n > 0 && (n <= SPARSE || ordered(b)))
        })
        .unzip()
}

/// Calcula las baldosas dudosas: las que tienen lazos que no son agujas y las
/// que señala `judge`. `None` si salen demasiado caras.
pub(super) fn resolve(loops: &[Loops], grid: Grid) -> Option<Exact> {
    let (columns, rows) = tiles(grid);
    let count = columns * rows;
    let (needles, mut wanted) = judge(loops, count);
    let mut entries = 0usize;
    for part in loops {
        for shape in part.shapes() {
            touched(shape, grid, |t| {
                wanted[t] = true;
                entries += 1;
            });
            // Dentro del bucle: un lazo grande toca miles de baldosas.
            if entries > MAX_ENTRIES {
                return None;
            }
        }
    }
    entries += (0..count)
        .filter(|&t| wanted[t])
        .map(|t| needles[t] as usize)
        .sum::<usize>();
    if entries > MAX_ENTRIES {
        return None;
    }
    let mut slot = vec![u32::MAX; count];
    let chosen: Vec<usize> = (0..count).filter(|&t| wanted[t]).collect();
    for (i, &t) in chosen.iter().enumerate() {
        slot[t] = u32::try_from(i).ok()?;
    }
    let lists = gather(loops, grid, &slot, chosen.len());
    Some(Exact {
        columns,
        levels: draw(loops, &chosen, &lists, columns),
        slot,
    })
}

/// Los lazos que tocan cada baldosa elegida.
fn gather(loops: &[Loops], grid: Grid, slot: &[u32], chosen: usize) -> Vec<Vec<Entry>> {
    let lists: Vec<Mutex<Vec<Entry>>> = (0..chosen).map(|_| Mutex::new(Vec::new())).collect();
    if chosen == 0 {
        return Vec::new();
    }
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
            touched(shape, grid, |t| add(t, entry));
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
    let near = Near::new(grid, slot, chosen);
    pool::parallel_chunks(jobs.len(), 1, |_, range| {
        for &(worker, from) in &jobs[range] {
            let needles = &loops[usize::from(worker)].needles;
            let to = needles.len().min(from + CHUNK);
            for (i, n) in needles[from..to].iter().enumerate() {
                let v = [[n[0], n[1]], [n[2], n[3]], [n[4], n[5]]];
                // La mayoría no toca ninguna baldosa elegida: se ve con el eje.
                if !near.reaches(&v) {
                    continue;
                }
                let entry = Entry {
                    worker,
                    shape: false,
                    index: (from + i) as u32,
                };
                touched(&v, grid, |t| add(t, entry));
            }
        }
    });
    lists
        .into_iter()
        .map(|l| l.into_inner().unwrap_or_default())
        .collect()
}

/// Baldosas elegidas hasta las que se prueba cada una; con más, sale antes
/// recorrer el eje.
const FEW: usize = 16;

/// Con qué descartar las agujas que no llegan a ninguna baldosa elegida.
struct Near<'a> {
    grid: Grid,
    slot: &'a [u32],
    /// Centros de las baldosas elegidas, si son pocas.
    centers: Option<Vec<Point>>,
}

impl<'a> Near<'a> {
    fn new(grid: Grid, slot: &'a [u32], chosen: usize) -> Self {
        let columns = tiles(grid).0;
        let side = TILE as f64;
        let center = |t: usize| {
            let (column, row) = ((t % columns) as f64, (t / columns) as f64);
            Point::new((column + 0.5) * side, (row + 0.5) * side)
        };
        let centers = (chosen <= FEW).then(|| {
            (0..slot.len())
                .filter(|&t| slot[t] != u32::MAX)
                .map(center)
                .collect()
        });
        Near {
            grid,
            slot,
            centers,
        }
    }

    /// ¿Pasa la aguja cerca de alguna baldosa elegida?
    fn reaches(&self, v: &[[f32; 2]; 3]) -> bool {
        let p = v.map(|q| Point::new(f64::from(q[0]), f64::from(q[1])));
        let (tip, base) = ends(&p);
        if let Some(centers) = &self.centers {
            return centers.iter().any(|&c| walk::passes(base, tip, c));
        }
        let mut found = false;
        walk::along(base, tip, self.grid, |t| found |= self.slot[t] != u32::MAX);
        found
    }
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
mod tests {
    use super::*;

    /// ¿Se calcula una baldosa con estas agujas, como pares (cubo, cuántas)?
    fn computed(needles: &[(usize, u32)]) -> bool {
        let mut counts = [0; BINS];
        for &(bin, n) in needles {
            counts[bin] += n;
        }
        let part = Loops {
            counts: vec![counts],
            ..Loops::default()
        };
        judge(&[part], 1).1[0]
    }

    /// `n` agujas repartidas entre todas las direcciones.
    fn spread(n: u32) -> Vec<(usize, u32)> {
        (0..n).map(|i| (i as usize * 7 % BINS, 1)).collect()
    }

    #[test]
    fn tiles_with_few_needles_are_computed_in_any_direction() {
        assert!(!computed(&[]));
        assert!(computed(&spread(1)));
        assert!(computed(&spread(SPARSE)));
        assert!(!computed(&spread(SPARSE + 1)));
        assert!(!computed(&spread(1000)));
    }

    #[test]
    fn tiles_with_one_or_two_directions_are_computed() {
        assert!(computed(&[(5, 500)]));
        // La ventana da la vuelta: el último cubo y el primero son vecinos.
        assert!(computed(&[(BINS - 1, 300), (0, 300)]));
        assert!(computed(&[(3, 300), (19, 300)]));
        assert!(!computed(&[(3, 300), (13, 300), (23, 300)]));
    }
}
