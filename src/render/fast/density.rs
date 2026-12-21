//! Cobertura por densidad para rellenos no nulos de muchísimas agujas finas.
//!
//! El trazado se descompone antes en los lazos que de verdad pintan: un tramo
//! seguido de su inverso exacto (un puente de ida y vuelta) no cambia el número
//! de vueltas de ningún punto y se cancela, y una Bézier con los controles en
//! sus extremos es un segmento (ISO 32000, 8.5.3.2). Cancelar valdría también
//! con la regla par-impar (el punto cruza el tramo dos veces), pero el modelo
//! de solapamiento no, así que solo se admite la regla no nula.
//!
//! Cada aguja reparte su área, con un DDA sobre su eje y con peso `1 − s`
//! (de la base a la punta es un triángulo), en una celda por píxel a lo largo
//! de ese eje; la cobertura de un píxel es `1 − exp(−área / área del píxel)`
//! y el color, `1 + cobertura · (tinta − 1)`: el modelo de `ref_ovillo`, sin
//! ganancia ni familias de dirección. La suma se hace en enteros para que no
//! dependa del reparto entre hilos. Lo que no encaja sigue por el camino
//! anterior.
//!
//! Procedencia: el modelo se toma de `ref_ovillo` en `medir/referencia.py`
//! de pdf-arena (líneas 231 a 244), la referencia con la que la arena juzga
//! el ovillo. Es propio el reparto con DDA, la suma en enteros, la tabla de
//! color y el descarte de lo que no encaja (README, «Procedencia»).

mod check;

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::scene::{
    Blend, FillRule, Op, Paint, PathRef, Scene, VERB_CLOSE, VERB_CUBIC, VERB_LINE, VERB_MOVE,
};
use crate::view::View;
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Mínimo de agujas: con pocas, el modelo estadístico no tiene sentido.
const MIN_NEEDLES: usize = 4096;
/// Tamaño de página a partir del que las rejillas por hilo ocupan demasiado.
const MAX_PIXELS: usize = 1 << 22;
/// Base máxima de una aguja en píxeles: el área va entera a una celda.
const MAX_BASE: f64 = 0.5;
/// Lado en píxeles bajo el que un triángulo no se dibuja.
const MIN_LENGTH: f64 = 0.05;
/// Una aguja es delgada si su base no pasa de esta fracción del largo.
const MAX_WIDTH_RATIO: f64 = 0.1;
/// Parte máxima de las agujas en un mismo octavo de direcciones: un haz casi
/// paralelo no se solapa al azar y Poisson lo dibujaría mal.
const MAX_DOMINANCE: f64 = 0.4;
/// Unidades por píxel cuadrado en las celdas.
const UNIT: f32 = 16384.0;
/// Desplazamiento de una celda a su índice en la tabla de color.
const LEVEL_SHIFT: u32 = 3;
/// Entradas de la tabla por píxel cuadrado de área.
const LEVELS_PER_AREA: f32 = UNIT / (1 << LEVEL_SHIFT) as f32;
/// Verbos por tanda de trabajo, redondeados al subtrazado siguiente.
const JOB: usize = 8192;
/// Huecos para las rejillas de los hilos.
const SLOTS: usize = 64;

/// Escena reconocida, con la densidad ya acumulada.
pub struct Density {
    width: u32,
    height: u32,
    sheets: Vec<Sheets>,
    color: [f32; 3],
}

#[derive(Clone, Copy)]
struct Grid {
    width: usize,
    height: usize,
}

/// Las dos rejillas de un hilo: por filas para las agujas tumbadas y por
/// columnas para las empinadas, así ambas recorren memoria contigua.
struct Sheets {
    flat: Vec<u32>,
    tall: Vec<u32>,
}

struct Worker {
    sheets: Sheets,
    sign: i8,
    octants: [u32; 8],
    needles: usize,
    triangles: usize,
    samples: check::Samples,
    /// Camino abierto de la descomposición, reutilizado entre subtrazados.
    stack: Vec<Point>,
}

/// Una tanda de subtrazados enteros: dónde empieza en verbos y en puntos.
#[derive(Clone, Copy)]
struct Job {
    verb: usize,
    point: usize,
}

/// Reconoce la forma de la escena. Devuelve `None` para el camino general.
pub fn recognize(scene: &Scene, view: &View) -> Option<Density> {
    let (path_ref, matrix, color) = single_fill(scene, view)?;
    // Cada triángulo necesita al menos tres puntos.
    if path_ref.points.len() < 3 * MIN_NEEDLES {
        return None;
    }
    if view.width as usize * view.height as usize > MAX_PIXELS {
        return None;
    }
    let grid = Grid {
        width: view.width as usize,
        height: view.height as usize,
    };
    let (sheets, samples) = accumulate(&path_ref, &matrix, grid)?;
    if !check::compare(&samples, &sheets, grid).passes() {
        return None;
    }
    Some(Density {
        width: view.width,
        height: view.height,
        sheets,
        color,
    })
}

/// La página es un único relleno opaco, no nulo y sin recorte.
fn single_fill<'a>(scene: &'a Scene, view: &View) -> Option<(PathRef<'a>, Matrix, [f32; 3])> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if root.ops.len() != 1 || root.bbox.is_some() || root.group.is_some() {
        return None;
    }
    let Op::Fill {
        path,
        to_node,
        rule: FillRule::NonZero,
        paint,
        state,
    } = root.ops[0]
    else {
        return None;
    };
    let state = scene.states.get(state.index())?;
    if state.blend != Blend::Normal
        || state.fill_alpha != 1.0
        || state.clip.is_some()
        || state.soft_mask.is_some()
    {
        return None;
    }
    let Paint::Rgb(rgb) = *scene.paints.get(paint.index())? else {
        return None;
    };
    if rgb.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let matrix = scene
        .matrices
        .get(to_node.index())?
        .then(view.page_to_pixel);
    matrix.invert()?;
    let path_ref = scene.paths.get(path)?;
    Some((path_ref, matrix, rgb.map(|v| v.clamp(0.0, 1.0))))
}

/// Reparte el trazado en tandas de subtrazados enteros. La última entrada es
/// el final. `None` si hay un verbo desconocido o no empieza con un `m`.
fn jobs(verbs: &[u8]) -> Option<Vec<Job>> {
    if verbs.first() != Some(&VERB_MOVE) {
        return None;
    }
    let mut jobs = vec![Job { verb: 0, point: 0 }];
    let (mut point, mut next) = (0, JOB);
    for (verb, &kind) in verbs.iter().enumerate() {
        if kind == VERB_MOVE && verb >= next {
            jobs.push(Job { verb, point });
            next = verb + JOB;
        }
        point += match kind {
            VERB_MOVE | VERB_LINE => 1,
            VERB_CUBIC => 3,
            VERB_CLOSE => 0,
            _ => return None,
        };
    }
    jobs.push(Job {
        verb: verbs.len(),
        point,
    });
    Some(jobs)
}

/// Deposita todas las agujas. `None` si el trazado no se descompone en agujas
/// que encajen en el modelo.
fn accumulate(
    path: &PathRef<'_>,
    matrix: &Matrix,
    grid: Grid,
) -> Option<(Vec<Sheets>, check::Samples)> {
    let jobs = jobs(path.verbs)?;
    let slots: Vec<Mutex<Option<Worker>>> = (0..SLOTS).map(|_| Mutex::new(None)).collect();
    let failed = AtomicBool::new(false);
    pool::parallel_chunks(jobs.len() - 1, 1, |index, range| {
        if failed.load(Relaxed) {
            return;
        }
        let Ok(mut slot) = slots[index % SLOTS].lock() else {
            failed.store(true, Relaxed);
            return;
        };
        let worker = slot.get_or_insert_with(|| Worker::new(grid));
        for i in range {
            let (from, to) = (jobs[i], jobs[i + 1]);
            let verbs = &path.verbs[from.verb..to.verb];
            let points = &path.points[from.point..to.point];
            if worker.decompose(verbs, points, matrix, grid).is_none() {
                failed.store(true, Relaxed);
                return;
            }
        }
    });
    if failed.into_inner() {
        return None;
    }
    let workers: Vec<Worker> = slots
        .into_iter()
        .filter_map(|s| s.into_inner().ok()?)
        .collect();
    merge(workers)
}

/// Exige un solo sentido y direcciones variadas.
fn merge(workers: Vec<Worker>) -> Option<(Vec<Sheets>, check::Samples)> {
    if workers.iter().map(|w| w.triangles).sum::<usize>() < MIN_NEEDLES {
        return None;
    }
    let sign = workers.iter().map(|w| w.sign).find(|&s| s != 0)?;
    if workers.iter().any(|w| w.sign != 0 && w.sign != sign) {
        return None;
    }
    let mut octants = [0u64; 8];
    for worker in &workers {
        for (a, b) in octants.iter_mut().zip(worker.octants) {
            *a += u64::from(b);
        }
    }
    let needles: usize = workers.iter().map(|w| w.needles).sum();
    let dominant = octants.into_iter().max().unwrap_or(0);
    if dominant as f64 > MAX_DOMINANCE * needles as f64 {
        return None;
    }
    let mut samples = check::Samples::default();
    let mut sheets = Vec::with_capacity(workers.len());
    for worker in workers {
        samples.merge(&worker.samples);
        sheets.push(worker.sheets);
    }
    Some((sheets, samples))
}

impl Worker {
    fn new(grid: Grid) -> Self {
        Worker {
            sheets: Sheets {
                flat: vec![0; grid.width * grid.height],
                tall: vec![0; grid.height * grid.width],
            },
            sign: 0,
            octants: [0; 8],
            needles: 0,
            triangles: 0,
            samples: check::Samples::default(),
            stack: Vec::new(),
        }
    }

    /// Descompone los subtrazados de `verbs` y deposita sus triángulos. `None`
    /// si queda algo que no sea un lazo de tres lados o una ida y vuelta.
    fn decompose(
        &mut self,
        verbs: &[u8],
        points: &[Point],
        matrix: &Matrix,
        grid: Grid,
    ) -> Option<()> {
        let mut next = 0;
        let mut start = *points.first()?;
        self.stack.clear();
        for &verb in verbs {
            match verb {
                VERB_MOVE => {
                    self.finish(start, matrix, grid)?;
                    start = *points.get(next)?;
                    self.stack.push(start);
                    next += 1;
                }
                VERB_LINE => {
                    self.visit(*points.get(next)?, matrix, grid)?;
                    next += 1;
                }
                VERB_CUBIC => {
                    let &[c1, c2, end] = points.get(next..next + 3)? else {
                        return None;
                    };
                    let from = *self.stack.last()?;
                    let straight = |c: Point| c == from || c == end;
                    if !straight(c1) || !straight(c2) {
                        return None;
                    }
                    self.visit(end, matrix, grid)?;
                    next += 3;
                }
                // Tras `h` solo puede venir otro `m`.
                _ => self.finish(start, matrix, grid)?,
            }
        }
        self.finish(start, matrix, grid)
    }

    /// Cierra el subtrazado abierto, si lo hay, y exige que no sobre nada.
    fn finish(&mut self, start: Point, matrix: &Matrix, grid: Grid) -> Option<()> {
        if self.stack.is_empty() {
            return Some(());
        }
        self.visit(start, matrix, grid)?;
        let closed = self.stack.len() == 1;
        self.stack.clear();
        closed.then_some(())
    }

    /// Añade el tramo hasta `to`. El último vértice de la pila es el actual:
    /// volver al anterior cancela una ida y vuelta, y volver al de antes cierra
    /// un triángulo, que se deposita.
    #[inline]
    fn visit(&mut self, to: Point, matrix: &Matrix, grid: Grid) -> Option<()> {
        match *self.stack.as_slice() {
            [] => return None,
            [.., last] if last == to => {}
            [.., back, _] if back == to => {
                self.stack.pop();
            }
            [.., a, b, c] if a == to => {
                self.stack.truncate(self.stack.len() - 2);
                self.triangles += 1;
                self.add([a, b, c].map(|p| matrix.apply(p)), grid)?;
            }
            _ => self.stack.push(to),
        }
        Some(())
    }

    fn add(&mut self, p: [Point; 3], grid: Grid) -> Option<()> {
        let cross = (p[1].x - p[0].x) * (p[2].y - p[0].y) - (p[1].y - p[0].y) * (p[2].x - p[0].x);
        if !cross.is_finite() {
            return None;
        }
        let side = |a: Point, b: Point| (b.x - a.x).powi(2) + (b.y - a.y).powi(2);
        let sides = [side(p[1], p[2]), side(p[2], p[0]), side(p[0], p[1])];
        // Sin área, o tan corta que no se ve: no aporta nada ni decide el sentido.
        if cross == 0.0 || sides.iter().all(|&s| s < MIN_LENGTH * MIN_LENGTH) {
            return Some(());
        }
        let sign = if cross > 0.0 { 1 } else { -1 };
        if self.sign == 0 {
            self.sign = sign;
        } else if self.sign != sign {
            return None;
        }
        // El lado corto es la base; el vértice opuesto, la punta.
        let apex = if sides[0] <= sides[1] && sides[0] <= sides[2] {
            0
        } else if sides[1] <= sides[2] {
            1
        } else {
            2
        };
        let (a, b) = (p[(apex + 1) % 3], p[(apex + 2) % 3]);
        let base = Point::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y));
        let (dx, dy) = (p[apex].x - base.x, p[apex].y - base.y);
        let length = (dx * dx + dy * dy).sqrt();
        let width = cross.abs() / length;
        if !(length > 0.0 && width <= MAX_BASE && width <= length * MAX_WIDTH_RATIO) {
            return None;
        }
        let octant = usize::from(dx.abs() > dy.abs())
            | usize::from((dx > 0.0) == (dy > 0.0)) << 1
            | usize::from(dx.abs().min(dy.abs()) > 0.414 * dx.abs().max(dy.abs())) << 2;
        self.octants[octant] += 1;
        self.needles += 1;
        self.samples.push(&p, grid);
        self.deposit(base, dx, dy, cross.abs(), grid);
        Some(())
    }

    /// Recorre el eje mayor celda a celda. El área entre `s` y `s + ds` de una
    /// aguja que se afila hasta la punta es `área2 · (1 − s) · ds`.
    fn deposit(&mut self, base: Point, dx: f64, dy: f64, area2: f64, grid: Grid) {
        let steep = dy.abs() > dx.abs();
        let (mut u, mut v, mut du, mut dv) = (base.x, base.y, dx, dy);
        let (mut major, mut minor) = (grid.width, grid.height);
        let cells = if steep {
            (u, v, du, dv) = (v, u, dv, du);
            (major, minor) = (minor, major);
            &mut self.sheets.tall
        } else {
            &mut self.sheets.flat
        };
        // Extremos ordenados a lo largo del eje mayor, recortados a la rejilla.
        let (mut u0, mut u1) = (u.min(u + du), u.max(u + du));
        u0 = u0.max(0.0);
        u1 = u1.min(major as f64);
        let slope = dv / du;
        if slope != 0.0 {
            let at0 = u + (0.0 - v) / slope;
            let at1 = u + (minor as f64 - v) / slope;
            u0 = u0.max(at0.min(at1));
            u1 = u1.min(at0.max(at1));
        } else if v < 0.0 || v >= minor as f64 {
            return;
        }
        if u1 <= u0 || u0.is_nan() || u1.is_nan() {
            return;
        }
        let per_cell = area2 / du.abs() * f64::from(UNIT);
        let line = Line {
            v: v - u * slope,
            slope,
            weight: per_cell * (1.0 + u / du),
            fall: per_cell / du,
        };
        let first = u0 as usize;
        let last = (u1.ceil() as usize).min(major);
        if last - first == 1 {
            line.partial(cells, u0, u1, first, major, minor);
            return;
        }
        line.partial(cells, u0, (first + 1) as f64, first, major, minor);
        line.run(cells, first + 1..last - 1, major, minor);
        line.partial(cells, (last - 1) as f64, u1, last - 1, major, minor);
    }
}

/// Eje de una aguja: `v(u)` y el área por celda `weight − u·fall`.
#[derive(Clone, Copy)]
struct Line {
    v: f64,
    slope: f64,
    weight: f64,
    fall: f64,
}

impl Line {
    /// Celda `column` cubierta solo en el tramo `[a, b]` del eje mayor.
    fn partial(self, cells: &mut [u32], a: f64, b: f64, column: usize, major: usize, minor: usize) {
        let mid = 0.5 * (a + b);
        let row = ((self.v + mid * self.slope).max(0.0) as usize).min(minor - 1);
        let amount = (self.weight - mid * self.fall) * (b - a);
        let cell = &mut cells[row * major + column];
        *cell = cell.saturating_add((amount + 0.5) as u32);
    }

    /// Celdas enteras de `columns`, en punto fijo.
    fn run(self, cells: &mut [u32], columns: Range<usize>, major: usize, minor: usize) {
        const FRAC: f64 = 4_294_967_296.0;
        let start = columns.start as f64 + 0.5;
        let mut v = ((self.v + start * self.slope) * FRAC) as i64;
        let dv = (self.slope * FRAC) as i64;
        let mut weight = (((self.weight - start * self.fall).max(0.0) + 0.5) * 65536.0) as i64;
        let fall = (self.fall * 65536.0) as i64;
        let top = minor - 1;
        // La celda cubre `v ± dv/2`: si cruza un borde de fila, el área se
        // reparte entre las dos filas en proporción al tramo de cada una.
        let half = dv.abs() >> 1;
        // `2^48 / (2 · half)`, para repartir sin dividir en cada celda.
        let recip = (1u64 << 48) / (2 * half as u64).max(1);
        let last = top as i64;
        for column in columns {
            let (low, high) = ((v - half) >> 32, (v + half) >> 32);
            let amount = weight.max(0) >> 16;
            let row = high.clamp(0, last) as usize;
            if low == high || low < 0 && high <= 0 {
                if let Some(cell) = cells.get_mut(row * major + column) {
                    *cell = cell.saturating_add(amount as u32);
                }
            } else {
                let edge = (v + half) & !0xffff_ffff;
                let share = ((v + half - edge) as u64 * recip) >> 32;
                let upper = (amount * share as i64) >> 16;
                if let Some(cell) = cells.get_mut(row * major + column) {
                    *cell = cell.saturating_add(upper as u32);
                }
                let below = low.clamp(0, last) as usize;
                if let Some(cell) = cells.get_mut(below * major + column) {
                    *cell = cell.saturating_add((amount - upper) as u32);
                }
            }
            v += dv;
            weight -= fall;
        }
    }
}

impl Density {
    /// Suma en `total` las rejillas de todos los hilos para las filas `rows`.
    fn sum_band(&self, rows: Range<usize>, total: &mut [u32]) {
        let (width, height) = (self.width as usize, self.height as usize);
        total.fill(0);
        // Las empinadas se suman traspuestas, columna a columna, y se
        // trasponen una sola vez al final.
        let mut turned = vec![0u32; total.len()];
        for sheets in &self.sheets {
            for (y, line) in rows.clone().zip(total.chunks_exact_mut(width)) {
                let flat = &sheets.flat[y * width..][..width];
                for (sum, &cell) in line.iter_mut().zip(flat) {
                    *sum = sum.saturating_add(cell);
                }
            }
            for (x, line) in turned.chunks_exact_mut(rows.len()).enumerate() {
                let column = &sheets.tall[x * height + rows.start..][..rows.len()];
                for (sum, &cell) in line.iter_mut().zip(column) {
                    *sum = sum.saturating_add(cell);
                }
            }
        }
        for (x, column) in turned.chunks_exact(rows.len()).enumerate() {
            for (line, &value) in total.chunks_exact_mut(width).zip(column) {
                line[x] = line[x].saturating_add(value);
            }
        }
    }

    /// Pinta `rgb` por bandas de filas.
    fn paint(&self, rgb: &mut [u8], table: &[[u8; 3]]) {
        const BAND: usize = 64;
        let (width, height) = (self.width as usize, self.height as usize);
        let bands: Vec<Mutex<&mut [u8]>> =
            rgb.chunks_mut(width * BAND * 3).map(Mutex::new).collect();
        pool::parallel_chunks(height, BAND, |_, rows| {
            let Ok(mut band) = bands[rows.start / BAND].lock() else {
                return;
            };
            let mut total = vec![0u32; rows.len() * width];
            self.sum_band(rows, &mut total);
            for (pixel, &cell) in band.as_chunks_mut::<3>().0.iter_mut().zip(&total) {
                let level = (cell >> LEVEL_SHIFT) as usize;
                *pixel = table[level.min(table.len() - 1)];
            }
        });
    }

    /// Convierte la densidad en píxeles.
    pub fn render(&self) -> Image {
        // A partir de 8 píxeles cuadrados de área todo es opaco.
        let steps = (8.0 * LEVELS_PER_AREA) as usize;
        let table: Vec<[u8; 3]> = (0..steps)
            .map(|i| {
                let coverage = 1.0 - (-(i as f32) / LEVELS_PER_AREA).exp();
                self.color
                    .map(|c| ((1.0 - coverage + coverage * c) * 255.0 + 0.5) as u8)
            })
            .collect();
        let width = self.width as usize;
        let height = self.height as usize;
        let mut rgb = vec![0u8; width * height * 3];
        self.paint(&mut rgb, &table);
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }
}

#[cfg(test)]
mod tests;
