//! Unión de muchísimas agujas finas en rellenos no nulos.
//!
//! El trazado se descompone antes en los lazos que de verdad pintan: un tramo
//! seguido de su inverso exacto (un puente de ida y vuelta) no cambia el número
//! de vueltas de ningún punto y se cancela, y una Bézier con los controles en
//! sus extremos es un segmento (ISO 32000, 8.5.3.2). Si todos los lazos son
//! convexos y del mismo sentido, la regla no nula pinta la unión de sus
//! interiores (8.5.3.3.2), y lo repetido no pinta dos veces.
//!
//! Las agujas se juntan con líneas de muestreo (`union`) y los demás lazos,
//! con una muestra de 8×8 por píxel en sus baldosas (`zones`). No se guarda
//! ninguna lista de cortes, solo los mapas de bits de cada banda. Lo que no
//! encaja (otro sentido, par-impar, lazos no convexos) sigue por el camino
//! anterior.

mod union;
mod zones;

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::render::fast::layers::Paper;
use crate::scene::{
    Blend, ClipId, FillRule, Op, Paint, PathRef, Scene, VERB_CLOSE, VERB_CUBIC, VERB_LINE,
    VERB_MOVE,
};
use crate::view::View;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

/// Mínimo de agujas: con pocas, el camino general va sobrado.
const MIN_NEEDLES: usize = 4096;
/// Tamaño de página a partir del que las rejillas ocupan demasiado.
const MAX_PIXELS: usize = 1 << 22;
/// Base máxima de una aguja en píxeles: con más, tres líneas por píxel no
/// bastan para sus bordes.
const MAX_BASE: f64 = 0.5;
/// Lado en píxeles bajo el que un triángulo no se dibuja.
const MIN_LENGTH: f64 = 0.05;
/// Una aguja es delgada si su base no pasa de esta fracción del largo.
const MAX_WIDTH_RATIO: f64 = 0.1;
/// Coordenada máxima en píxeles: el corte va en `f32`, que más lejos ya salta
/// de décimas en décimas de píxel.
const MAX_COORDINATE: f64 = 1e6;
/// Área, en píxeles cuadrados, que pueden sumar los triángulos que por
/// diminutos no se dibujan; con más, se notan.
const MAX_HIDDEN: f64 = 1.0;
/// Unidades por píxel cuadrado de esa suma, en enteros para que no dependa del
/// reparto entre hilos.
const HIDDEN_UNIT: f64 = 1_048_576.0;
/// Verbos por tanda de trabajo, redondeados al subtrazado siguiente.
const JOB: usize = 8192;
/// Hilos que acumulan lazos a la vez como mucho.
const SLOTS: usize = 6;

/// Escena reconocida, con la cobertura de las agujas ya calculada.
pub struct Density {
    width: u32,
    height: u32,
    /// Cobertura de cada píxel, de 0 a `union::FULL`.
    levels: Vec<u16>,
    exact: zones::Exact,
    color: [f32; 3],
}

/// Lo que hay debajo: un color liso o un dibujo.
#[derive(Clone, Copy)]
enum Under<'a> {
    Color([f32; 3]),
    Image(&'a [u8]),
}

#[derive(Clone, Copy)]
struct Grid {
    width: usize,
    height: usize,
}

#[derive(Default)]
struct Worker {
    sign: i8,
    needles: usize,
    /// Área de lo que no se dibuja por diminuto, en `HIDDEN_UNIT`.
    hidden: u64,
    loops: zones::Loops,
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
    let loops = accumulate(&path_ref, &matrix)?;
    let exact = zones::resolve(&loops, grid)?;
    Some(Density {
        width: view.width,
        height: view.height,
        levels: union::cover(loops.iter().flat_map(|l| &l.needles), grid)?,
        exact,
        color,
    })
}

/// `None` si algún punto queda fuera de lo que el corte en `f32` resuelve.
fn within_reach(points: &[Point]) -> Option<()> {
    points
        .iter()
        .all(|p| p.x.abs() <= MAX_COORDINATE && p.y.abs() <= MAX_COORDINATE)
        .then_some(())
}

/// Sentido de giro de un lazo convexo simple: 0 si no tiene área, `None` si no
/// es convexo (ni, por tanto, su relleno un intervalo en cada línea).
fn convex_sign(points: &[Point]) -> Option<i8> {
    let n = points.len();
    let (mut left, mut right, mut flips) = (false, false, 0);
    let mut heading = None;
    for i in 0..2 * n {
        let (a, b, c) = (points[i % n], points[(i + 1) % n], points[(i + 2) % n]);
        let cross = (b.x - a.x) * (c.y - b.y) - (b.y - a.y) * (c.x - b.x);
        if !cross.is_finite() {
            return None;
        }
        // Media vuelta sobre sí mismo: el lazo tiene un pincho.
        if cross == 0.0 && (b.x - a.x) * (c.x - b.x) + (b.y - a.y) * (c.y - b.y) < 0.0 {
            return None;
        }
        left |= cross > 0.0;
        right |= cross < 0.0;
        // Un lazo convexo cambia de izquierda a derecha dos veces por vuelta;
        // uno que da dos vueltas, como una estrella, más.
        if b.x != a.x {
            let now = b.x > a.x;
            if i >= n && heading != Some(now) {
                flips += 1;
            }
            heading = Some(now);
        }
    }
    match (left, right) {
        (true, true) => None,
        _ if flips > 2 => None,
        (true, false) => Some(1),
        (false, true) => Some(-1),
        (false, false) => Some(0),
    }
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

/// Los lazos del trazado. `None` si no se descompone en lazos convexos del
/// mismo sentido con bastantes agujas.
fn accumulate(path: &PathRef<'_>, matrix: &Matrix) -> Option<Vec<zones::Loops>> {
    let jobs = jobs(path.verbs)?;
    let slots: Vec<Mutex<Option<Worker>>> = (0..SLOTS).map(|_| Mutex::new(None)).collect();
    let failed = AtomicBool::new(false);
    pool::parallel_chunks(jobs.len() - 1, 1, |index, range| {
        if failed.load(Relaxed) {
            return;
        }
        let Some(mut slot) = free_slot(&slots, index) else {
            failed.store(true, Relaxed);
            return;
        };
        let worker = slot.get_or_insert_with(Worker::default);
        for i in range {
            let (from, to) = (jobs[i], jobs[i + 1]);
            let verbs = &path.verbs[from.verb..to.verb];
            let points = &path.points[from.point..to.point];
            if worker.decompose(verbs, points, matrix).is_none() {
                failed.store(true, Relaxed);
                return;
            }
        }
    });
    if failed.into_inner() {
        return None;
    }
    merge(
        slots
            .into_iter()
            .filter_map(|s| s.into_inner().ok()?)
            .collect(),
    )
}

/// El primer hueco libre; si están todos cogidos, el que toca por turno. La
/// unión no depende de qué hilo use cada uno.
fn free_slot<T>(slots: &[Mutex<T>], worker: usize) -> Option<MutexGuard<'_, T>> {
    let mine = worker % slots.len();
    (0..slots.len())
        .find_map(|i| slots[(mine + i) % slots.len()].try_lock().ok())
        .or_else(|| slots[mine].lock().ok())
}

/// Exige un solo sentido.
fn merge(workers: Vec<Worker>) -> Option<Vec<zones::Loops>> {
    let needles: usize = workers.iter().map(|w| w.needles).sum();
    if needles < MIN_NEEDLES {
        return None;
    }
    let hidden = workers
        .iter()
        .fold(0u64, |sum, w| sum.saturating_add(w.hidden));
    if hidden as f64 > MAX_HIDDEN * HIDDEN_UNIT {
        return None;
    }
    let sign = workers.iter().map(|w| w.sign).find(|&s| s != 0)?;
    if workers.iter().any(|w| w.sign != 0 && w.sign != sign) {
        return None;
    }
    Some(workers.into_iter().map(|w| w.loops).collect())
}

impl Worker {
    /// Descompone los subtrazados de `verbs` y deposita sus triángulos. `None`
    /// si queda algo que no sea un lazo convexo o una ida y vuelta.
    fn decompose(&mut self, verbs: &[u8], points: &[Point], matrix: &Matrix) -> Option<()> {
        let mut next = 0;
        let mut start = *points.first()?;
        self.stack.clear();
        for &verb in verbs {
            match verb {
                VERB_MOVE => {
                    self.finish(start, matrix)?;
                    start = *points.get(next)?;
                    self.stack.push(start);
                    next += 1;
                }
                VERB_LINE => {
                    self.visit(*points.get(next)?, matrix)?;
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
                    self.visit(end, matrix)?;
                    next += 3;
                }
                // Tras `h` solo puede venir otro `m`.
                _ => self.finish(start, matrix)?,
            }
        }
        self.finish(start, matrix)
    }

    /// Cierra el subtrazado abierto, si lo hay, y exige que no sobre nada.
    fn finish(&mut self, start: Point, matrix: &Matrix) -> Option<()> {
        if self.stack.is_empty() {
            return Some(());
        }
        self.visit(start, matrix)?;
        let closed = self.stack.len() == 1;
        self.stack.clear();
        closed.then_some(())
    }

    /// Añade el tramo hasta `to`. El último vértice de la pila es el actual:
    /// volver al anterior cancela una ida y vuelta, y volver a uno de antes
    /// cierra un lazo, que se deposita.
    #[inline]
    fn visit(&mut self, to: Point, matrix: &Matrix) -> Option<()> {
        match *self.stack.as_slice() {
            [] => return None,
            [.., last] if last == to => {}
            [.., back, _] if back == to => {
                self.stack.pop();
            }
            [.., a, b, c] if a == to => {
                self.stack.truncate(self.stack.len() - 2);
                self.add([a, b, c].map(|p| matrix.apply(p)))?;
            }
            _ => {
                let from = self.stack.len().saturating_sub(zones::MAX_SIDES);
                match self.stack[from..].iter().rposition(|&p| p == to) {
                    Some(at) => self.close_loop(from + at, matrix)?,
                    None => self.stack.push(to),
                }
            }
        }
        Some(())
    }

    /// Deposita el lazo de cuatro lados o más que empieza en `at`.
    fn close_loop(&mut self, at: usize, matrix: &Matrix) -> Option<()> {
        let mut points = [Point::new(0.0, 0.0); zones::MAX_SIDES];
        let count = self.stack.len() - at;
        for (to, &from) in points.iter_mut().zip(&self.stack[at..]) {
            *to = matrix.apply(from);
        }
        self.stack.truncate(at + 1);
        let points = &points[..count];
        within_reach(points)?;
        let sign = convex_sign(points)?;
        if sign != 0 {
            self.agree(sign)?;
            self.loops.shape(points)?;
        }
        Some(())
    }

    /// Todos los lazos giran en el mismo sentido.
    fn agree(&mut self, sign: i8) -> Option<()> {
        if self.sign == 0 {
            self.sign = sign;
        }
        (self.sign == sign).then_some(())
    }

    fn add(&mut self, p: [Point; 3]) -> Option<()> {
        within_reach(&p)?;
        let cross = (p[1].x - p[0].x) * (p[2].y - p[0].y) - (p[1].y - p[0].y) * (p[2].x - p[0].x);
        if !cross.is_finite() {
            return None;
        }
        let side = |a: Point, b: Point| (b.x - a.x).powi(2) + (b.y - a.y).powi(2);
        let sides = [side(p[1], p[2]), side(p[2], p[0]), side(p[0], p[1])];
        // Sin área no aporta nada; tan corta que no se ve, solo cuenta su área.
        // Ninguna de las dos decide el sentido.
        if cross == 0.0 {
            return Some(());
        }
        if sides.iter().all(|&s| s < MIN_LENGTH * MIN_LENGTH) {
            let area = (0.5 * cross.abs() * HIDDEN_UNIT).ceil() as u64;
            self.hidden = self.hidden.saturating_add(area);
            return Some(());
        }
        self.agree(if cross > 0.0 { 1 } else { -1 })?;
        // El lado corto es la base; el vértice opuesto, la punta.
        let apex = if sides[0] <= sides[1] && sides[0] <= sides[2] {
            0
        } else if sides[1] <= sides[2] {
            1
        } else {
            2
        };
        let (a, b) = (p[(apex + 1) % 3], p[(apex + 2) % 3]);
        let (dx, dy) = (p[apex].x - 0.5 * (a.x + b.x), p[apex].y - 0.5 * (a.y + b.y));
        let length = (dx * dx + dy * dy).sqrt();
        let width = cross.abs() / length;
        if !(length > 0.0 && width <= MAX_BASE && width <= length * MAX_WIDTH_RATIO) {
            // Un triángulo que no es una aguja se calcula por baldosas.
            return self.loops.shape(&p);
        }
        self.needles += 1;
        // La punta primero: de ella sale el eje, se escriba como se escriba.
        self.loops.needle(&[p[apex], a, b]);
        Some(())
    }
}

impl Density {
    /// Pinta `rgb` por bandas de filas.
    fn paint(&self, rgb: &mut [u8], table: &[[u8; 3]], under: Under<'_>) {
        const BAND: usize = 64;
        let (width, height) = (self.width as usize, self.height as usize);
        let bands: Vec<Mutex<&mut [u8]>> =
            rgb.chunks_mut(width * BAND * 3).map(Mutex::new).collect();
        pool::parallel_chunks(height, BAND, |_, rows| {
            let Ok(mut band) = bands[rows.start / BAND].lock() else {
                return;
            };
            let top = rows.start;
            let levels = self.levels[top * width..][..rows.len() * width]
                .iter()
                .map(|&level| usize::from(level));
            let pixels = band.as_chunks_mut::<3>().0.iter_mut();
            match under {
                Under::Color(_) => {
                    for (pixel, level) in pixels.zip(levels) {
                        *pixel = table[level];
                    }
                }
                Under::Image(under) => {
                    let under = under[rows.start * width * 3..].as_chunks::<3>().0;
                    for ((pixel, level), below) in pixels.zip(levels).zip(under) {
                        *pixel = self.over(level as f32 / union::FULL as f32, *below);
                    }
                }
            }
            self.paint_exact(&mut band, top, under);
        });
    }

    /// Sobrescribe en la banda que empieza en la fila `top` las baldosas
    /// calculadas. `under` es la imagen de debajo, o el papel liso blanco.
    fn paint_exact(&self, band: &mut [u8], top: usize, under: Under<'_>) {
        let width = self.width as usize;
        let rows = band.len() / (width * 3);
        for tile_row in top / zones::TILE..(top + rows).div_ceil(zones::TILE) {
            for column in 0..width.div_ceil(zones::TILE) {
                let Some(levels) = self.exact.tile(column, tile_row) else {
                    continue;
                };
                for (i, &level) in levels.iter().enumerate() {
                    let x = column * zones::TILE + i % zones::TILE;
                    let y = tile_row * zones::TILE + i / zones::TILE;
                    if x >= width || y >= top + rows {
                        continue;
                    }
                    let below = match under {
                        Under::Color(color) => color.map(|c| (c * 255.0 + 0.5) as u8),
                        Under::Image(pixels) => {
                            let at = (y * width + x) * 3;
                            [pixels[at], pixels[at + 1], pixels[at + 2]]
                        }
                    };
                    let coverage = f32::from(level) / zones::FULL as f32;
                    band[((y - top) * width + x) * 3..][..3]
                        .copy_from_slice(&self.over(coverage, below));
                }
            }
        }
    }

    /// El color con la cobertura dada sobre un píxel ya dibujado.
    fn over(&self, coverage: f32, below: [u8; 3]) -> [u8; 3] {
        let mut out = [0u8; 3];
        for ((value, paper), ink) in out.iter_mut().zip(below).zip(self.color) {
            let paper = f32::from(paper) / 255.0;
            *value = ((paper * (1.0 - coverage) + coverage * ink) * 255.0 + 0.5) as u8;
        }
        out
    }

    /// Convierte la cobertura en píxeles sobre papel blanco.
    pub fn render(&self) -> Image {
        self.render_over(Paper::WHITE)
    }

    /// Convierte la cobertura en píxeles sobre el papel dado.
    pub(super) fn render_over(&self, paper: Paper<'_>) -> Image {
        let steps = union::FULL as usize + 1;
        let table: Vec<[u8; 3]> = match paper.uniform() {
            Some(paper) => (0..steps)
                .map(|i| {
                    let coverage = i as f32 / union::FULL as f32;
                    std::array::from_fn(|ch| {
                        ((paper[ch] * (1.0 - coverage) + coverage * self.color[ch]) * 255.0 + 0.5)
                            as u8
                    })
                })
                .collect(),
            None => vec![[0; 3]; steps],
        };
        let under = match paper {
            Paper::Image(pixels) => Under::Image(pixels),
            Paper::Color(color) => Under::Color(color),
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

#[cfg(test)]
mod tests;
