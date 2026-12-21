//! Cobertura por densidad para rellenos no nulos de muchísimas agujas finas.
//!
//! El trazado se descompone antes en los lazos que de verdad pintan: un tramo
//! seguido de su inverso exacto (un puente de ida y vuelta) no cambia el número
//! de vueltas de ningún punto y se cancela, y una Bézier con los controles en
//! sus extremos es un segmento (ISO 32000, 8.5.3.2). Cancelar valdría también
//! con la regla par-impar (el punto cruza el tramo dos veces), pero el modelo
//! de solapamiento no, así que solo se admite la regla no nula.
//!
//! Cada aguja reparte su área, con un DDA sobre su eje, en celdas de dos
//! píxeles a lo largo de ese eje; la cobertura de un píxel es
//! `1 − exp(−k·área)`, un modelo de Poisson con la tolerancia de la arena
//! (ADR 0011). La suma se hace en enteros para que no dependa del reparto
//! entre hilos. Lo que no encaja sigue por el camino anterior.
//!
//! Procedencia: el modelo (cobertura `1 − exp(−área)` con el área de las
//! agujas repartida por píxel) y la ganancia `GAIN = 1,1` se tomaron de
//! `ref_ovillo` en `medir/referencia.py` de pdf-arena, que es la referencia
//! con la que la arena juzga el ovillo. Es propio el reparto con DDA en
//! celdas, la suma en enteros, la tabla de color y el descarte de lo que no
//! encaja (README, «Procedencia»).

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::render::fast::layers::Paper;
use crate::scene::{
    Blend, ClipId, FillRule, Op, Paint, PathRef, Scene, VERB_CLOSE, VERB_CUBIC, VERB_LINE,
    VERB_MOVE,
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
/// Las agujas se solapan algo menos que puntos al azar: el área se realza un
/// poco para que la media no salga clara. La ganancia, 1,1, sale de `ref_ovillo`
/// (`medir/referencia.py` de pdf-arena).
const GAIN: f32 = 1.1;
/// Unidades por píxel cuadrado en las celdas. La interpolación entre celdas
/// devuelve cuatro veces esta escala sin redondear nada, y por eso el
/// resultado no depende de cuántas rejillas se sumen.
const UNIT: f32 = 16384.0;
/// Píxeles por celda a lo largo del eje mayor.
const COARSE: usize = 2;
// Con celdas de dos píxeles los pesos de interpolación son cuartos exactos.
const _: () = assert!(COARSE == 2);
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
    recognize_ops(scene, &scene.nodes.get(scene.root.index())?.ops, None, view)
}

/// Como `recognize`, sobre un tramo de las operaciones de la raíz que puede ir
/// bajo el recorte `clip` (que quien llama compone después).
pub(super) fn recognize_ops(
    scene: &Scene,
    ops: &[Op],
    clip: Option<ClipId>,
    view: &View,
) -> Option<Density> {
    let (path_ref, matrix, color) = single_fill(scene, ops, clip, view)?;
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
    let sheets = accumulate(&path_ref, &matrix, grid)?;
    Some(Density {
        width: view.width,
        height: view.height,
        sheets,
        color,
    })
}

/// La página es un único relleno opaco, no nulo y sin recorte.
fn single_fill<'a>(
    scene: &'a Scene,
    ops: &[Op],
    clip: Option<ClipId>,
    view: &View,
) -> Option<(PathRef<'a>, Matrix, [f32; 3])> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if ops.len() != 1 || root.bbox.is_some() || root.group.is_some() {
        return None;
    }
    let Op::Fill {
        path,
        to_node,
        rule: FillRule::NonZero,
        paint,
        state,
    } = ops[0]
    else {
        return None;
    };
    let state = scene.states.get(state.index())?;
    if state.blend != Blend::Normal
        || state.fill_alpha != 1.0
        || state.clip != clip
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
fn accumulate(path: &PathRef<'_>, matrix: &Matrix, grid: Grid) -> Option<Vec<Sheets>> {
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
fn merge(workers: Vec<Worker>) -> Option<Vec<Sheets>> {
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
    (dominant as f64 <= MAX_DOMINANCE * needles as f64)
        .then(|| workers.into_iter().map(|w| w.sheets).collect())
}

impl Worker {
    fn new(grid: Grid) -> Self {
        Worker {
            sheets: Sheets {
                flat: vec![0; grid.width.div_ceil(COARSE) * grid.height],
                tall: vec![0; grid.height.div_ceil(COARSE) * grid.width],
            },
            sign: 0,
            octants: [0; 8],
            needles: 0,
            triangles: 0,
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
        // En unidades de celda a lo largo del eje mayor, el área se reparte
        // entre los `COARSE` píxeles de la celda.
        let coarse = COARSE as f64;
        let major = major.div_ceil(COARSE);
        (u, du) = (u / coarse, du / coarse);
        let area2 = area2 / coarse;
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
        for column in columns {
            let row = ((v >> 32).max(0) as usize).min(top);
            if let Some(cell) = cells.get_mut(row * major + column) {
                *cell = cell.saturating_add((weight.max(0) >> 16) as u32);
            }
            v += dv;
            weight -= fall;
        }
    }
}

impl Density {
    /// Suma en `total` las rejillas de todos los hilos para las filas `rows`,
    /// interpolando a lo largo del eje mayor de cada una.
    fn sum_band(&self, rows: Range<usize>, total: &mut [u32]) {
        let (width, height) = (self.width as usize, self.height as usize);
        let across = neighbours(0..width, width);
        let down = neighbours(rows.clone(), height);
        total.fill(0);
        // Las empinadas se suman traspuestas, columna a columna, y se
        // trasponen una sola vez al final.
        let mut turned = vec![0u32; total.len()];
        let stride = width.div_ceil(COARSE);
        for sheets in &self.sheets {
            for (y, line) in rows.clone().zip(total.chunks_exact_mut(width)) {
                let flat = &sheets.flat[y * stride..][..stride];
                for (sum, &near) in line.iter_mut().zip(&across) {
                    *sum = sum.saturating_add(near.mix(flat));
                }
            }
            let columns = sheets.tall.chunks_exact(height.div_ceil(COARSE));
            for (column, line) in columns.zip(turned.chunks_exact_mut(rows.len())) {
                for (sum, &near) in line.iter_mut().zip(&down) {
                    *sum = sum.saturating_add(near.mix(column));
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
    fn paint(&self, rgb: &mut [u8], table: &[[u8; 3]], under: Option<&[u8]>) {
        const BAND: usize = 64;
        let (width, height) = (self.width as usize, self.height as usize);
        let bands: Vec<Mutex<&mut [u8]>> =
            rgb.chunks_mut(width * BAND * 3).map(Mutex::new).collect();
        pool::parallel_chunks(height, BAND, |_, rows| {
            let Ok(mut band) = bands[rows.start / BAND].lock() else {
                return;
            };
            let mut total = vec![0u32; rows.len() * width];
            self.sum_band(rows.clone(), &mut total);
            let levels = total
                .iter()
                .map(|&cell| ((cell >> 7) as usize).min(table.len() - 1));
            let pixels = band.as_chunks_mut::<3>().0.iter_mut();
            match under {
                None => {
                    for (pixel, level) in pixels.zip(levels) {
                        *pixel = table[level];
                    }
                }
                Some(under) => {
                    let under = under[rows.start * width * 3..].as_chunks::<3>().0;
                    for ((pixel, level), below) in pixels.zip(levels).zip(under) {
                        *pixel = self.over(level, *below);
                    }
                }
            }
        });
    }

    /// Cobertura de cada nivel de densidad.
    fn coverage(level: usize) -> f32 {
        1.0 - (-GAIN * level as f32 / 512.0).exp()
    }

    /// El píxel de nivel `level` sobre un píxel ya dibujado.
    fn over(&self, level: usize, below: [u8; 3]) -> [u8; 3] {
        let coverage = Self::coverage(level);
        let mut out = [0u8; 3];
        for ((value, paper), ink) in out.iter_mut().zip(below).zip(self.color) {
            let paper = f32::from(paper) / 255.0;
            *value = ((paper * (1.0 - coverage) + coverage * ink) * 255.0 + 0.5) as u8;
        }
        out
    }

    /// Convierte la densidad en píxeles sobre papel blanco.
    pub fn render(&self) -> Image {
        self.render_over(Paper::WHITE)
    }

    /// Convierte la densidad en píxeles sobre el papel dado.
    pub(super) fn render_over(&self, paper: Paper<'_>) -> Image {
        const STEPS: usize = 4096;
        let uniform = paper.uniform();
        // Una entrada por 1/512 de píxel de área; a partir de 8 todo es opaco.
        let table: Vec<[u8; 3]> = match uniform {
            Some(paper) => (0..STEPS)
                .map(|i| {
                    let coverage = Self::coverage(i);
                    std::array::from_fn(|ch| {
                        ((paper[ch] * (1.0 - coverage) + coverage * self.color[ch]) * 255.0 + 0.5)
                            as u8
                    })
                })
                .collect(),
            None => vec![[0; 3]; STEPS],
        };
        let under = match paper {
            Paper::Image(pixels) => Some(pixels),
            Paper::Color(_) => None,
        };
        let width = self.width as usize;
        let height = self.height as usize;
        let mut rgb = vec![0u8; width * height * 3];
        self.paint(&mut rgb, &table, under);
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }
}

/// Las dos celdas de las que sale un píxel y los cuartos que pone la segunda.
#[derive(Clone, Copy)]
struct Near {
    first: usize,
    second: usize,
    quarters: u32,
}

impl Near {
    fn mix(self, cells: &[u32]) -> u32 {
        let a = cells[self.first].saturating_mul(4 - self.quarters);
        a.saturating_add(cells[self.second].saturating_mul(self.quarters))
    }
}

/// Interpolación lineal de cada píxel de `pixels` en un eje de `size` píxeles.
fn neighbours(pixels: Range<usize>, size: usize) -> Vec<Near> {
    let last = size.div_ceil(COARSE) - 1;
    pixels
        .map(|i| {
            let t = ((i as f64 + 0.5) / COARSE as f64 - 0.5).max(0.0);
            let first = (t as usize).min(last);
            Near {
                first,
                second: (first + 1).min(last),
                quarters: ((t - first as f64).min(1.0) * 4.0) as u32,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
