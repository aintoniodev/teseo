//! Cobertura por densidad para rellenos no nulos de muchísimas agujas finas.
//!
//! Cada aguja reparte su área, con un DDA sobre su eje, en celdas de dos
//! píxeles a lo largo de ese eje; la cobertura de un píxel es
//! `1 − exp(−k·área)`, un modelo de Poisson con la tolerancia de la arena
//! (ADR 0011). La suma se hace en enteros para que no dependa del reparto
//! entre hilos. Lo que no encaja sigue por el camino anterior.

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, FillRule, Op, Paint, PathRef, Scene, VERB_CLOSE, VERB_LINE, VERB_MOVE};
use crate::view::View;
use std::ops::Range;
use std::sync::Mutex;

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
/// poco para que la media no salga clara.
const GAIN: f32 = 1.1;
/// Unidades por píxel cuadrado en las celdas. La interpolación entre celdas
/// devuelve cuatro veces esta escala sin redondear nada, y por eso el
/// resultado no depende de cuántas rejillas se sumen.
const UNIT: f32 = 16384.0;
/// Píxeles por celda a lo largo del eje mayor.
const COARSE: usize = 2;
// Con celdas de dos píxeles los pesos de interpolación son cuartos exactos.
const _: () = assert!(COARSE == 2);
/// Triángulos por tanda de trabajo.
const CHUNK: usize = 2048;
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
}

/// Cómo encontrar los tres vértices de cada triángulo dentro del trazado.
enum Layout {
    /// Todos son `m l l h`: el triángulo `i` empieza en el punto `3i`.
    Regular,
    /// Primer punto de cada triángulo.
    Indexed(Vec<u32>),
}

/// Reconoce la forma de la escena. Devuelve `None` para el camino general.
pub fn recognize(scene: &Scene, view: &View) -> Option<Density> {
    let (path_ref, matrix, color) = single_fill(scene, view)?;
    let layout = layout(&path_ref)?;
    let count = match &layout {
        Layout::Regular => path_ref.points.len() / 3,
        Layout::Indexed(starts) => starts.len(),
    };
    if count < MIN_NEEDLES {
        return None;
    }
    if view.width as usize * view.height as usize > MAX_PIXELS {
        return None;
    }
    let grid = Grid {
        width: view.width as usize,
        height: view.height as usize,
    };
    let sheets = accumulate(path_ref.points, &layout, count, &matrix, grid)?;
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

/// Comprueba que todos los subtrazados son triángulos y dónde empiezan.
fn layout(path: &PathRef<'_>) -> Option<Layout> {
    const TRIANGLE: [u8; 4] = [VERB_MOVE, VERB_LINE, VERB_LINE, VERB_CLOSE];
    let (verbs, points) = (path.verbs, path.points);
    if verbs.len() % 4 == 0
        && points.len() == verbs.len() / 4 * 3
        && verbs.as_chunks::<4>().0.iter().all(|v| *v == TRIANGLE)
    {
        return Some(Layout::Regular);
    }
    let mut starts = Vec::new();
    let (mut vi, mut pi) = (0, 0);
    while vi < verbs.len() {
        if verbs[vi] != VERB_MOVE {
            return None;
        }
        let lines = verbs[vi + 1..]
            .iter()
            .take_while(|&&v| v == VERB_LINE)
            .count();
        // Tres vértices, o cuatro si el último repite el primero.
        let closed = lines == 3 && points.get(pi) == points.get(pi + 3);
        if lines != 2 && !closed {
            return None;
        }
        starts.push(u32::try_from(pi).ok()?);
        pi += lines + 1;
        vi += lines + 1;
        if verbs.get(vi) == Some(&VERB_CLOSE) {
            vi += 1;
        }
    }
    Some(Layout::Indexed(starts))
}

/// Deposita todas las agujas. `None` si alguna no encaja en el modelo.
fn accumulate(
    points: &[Point],
    layout: &Layout,
    count: usize,
    matrix: &Matrix,
    grid: Grid,
) -> Option<Vec<Sheets>> {
    let slots: Vec<Mutex<Option<Worker>>> = (0..SLOTS).map(|_| Mutex::new(None)).collect();
    let failed = std::sync::atomic::AtomicBool::new(false);
    pool::parallel_chunks(count, CHUNK, |index, range| {
        use std::sync::atomic::Ordering::Relaxed;
        if failed.load(Relaxed) {
            return;
        }
        let Ok(mut slot) = slots[index % SLOTS].lock() else {
            failed.store(true, Relaxed);
            return;
        };
        let worker = slot.get_or_insert_with(|| Worker {
            sheets: Sheets {
                flat: vec![0; grid.width.div_ceil(COARSE) * grid.height],
                tall: vec![0; grid.height.div_ceil(COARSE) * grid.width],
            },
            sign: 0,
            octants: [0; 8],
            needles: 0,
        });
        for i in range {
            let first = match layout {
                Layout::Regular => 3 * i,
                Layout::Indexed(starts) => starts[i] as usize,
            };
            let triangle = [first, first + 1, first + 2].map(|k| matrix.apply(points[k]));
            if worker.add(triangle, grid).is_none() {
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
                let level = (cell >> 7) as usize;
                *pixel = table[level.min(table.len() - 1)];
            }
        });
    }

    /// Convierte la densidad en píxeles.
    pub fn render(&self) -> Image {
        const STEPS: usize = 4096;
        // Una entrada por 1/512 de píxel de área; a partir de 8 todo es opaco.
        let table: Vec<[u8; 3]> = (0..STEPS)
            .map(|i| {
                let coverage = 1.0 - (-GAIN * i as f32 / 512.0).exp();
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
