//! Reparto Mariani–Silver por niveles para el negro del conjunto.
//!
//! Cada M_N (los c que no escapan en N iteraciones) tiene complemento conexo,
//! así que si todo el borde de un rectángulo está en M_N, el interior también.
//! El nivel 0 calcula todos los píxeles de una rejilla de paso `LEVELS[0]`;
//! cada nivel siguiente toma las celdas de la rejilla anterior: si todos los
//! centros de su borde son negros, rellena el interior de negro sin iterar;
//! si no, calcula las líneas de la rejilla más fina dentro de la celda. El
//! último nivel tiene paso 1 y calcula lo que quede. Los puntos que escapan se
//! calculan siempre uno a uno. Cada decisión depende solo de valores de píxel,
//! que no dependen del reparto, así que la imagen es la misma con cualquier
//! número de hilos.

use super::lanes::{Lanes, Outcome, Point, Prepass};
use super::steps::Steps;
use super::{RenderParams, color_from_count_into, in_main_components};
use crate::pool;
use crate::render::fast::layers::Paper;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// Pasos de las rejillas, de la más gruesa a la más fina (la última, 1).
/// Con más niveles (16, 4, 1 o 32, 8, 2, 1) el cálculo total no baja de forma
/// medible y cada nivel añade una barrera entre hilos.
const LEVELS: [usize; 2] = [8, 1];
/// Contadores con color precalculado.
const COLOR_TABLE: usize = 2048;
/// Filas por trozo en el pase de color.
const COLOR_ROWS: usize = 8;

const UNKNOWN: u32 = 0;
const WHITE: u32 = 1;
const BLACK: u32 = 2;
const ESCAPED: u32 = 3;

struct Grid<'a> {
    params: &'a RenderParams,
    cells: Vec<AtomicU32>,
    width: usize,
    height: usize,
}

fn on_line(v: usize, step: usize, last: usize) -> bool {
    v.is_multiple_of(step) || v == last
}

impl Grid<'_> {
    fn get(&self, x: usize, y: usize) -> u32 {
        self.cells[y * self.width + x].load(Ordering::Relaxed)
    }

    fn set(&self, pos: usize, value: u32) {
        self.cells[pos].store(value, Ordering::Relaxed);
    }

    fn store(&self, tag: u32, outcome: Outcome) {
        let value = match outcome {
            Outcome::Black => BLACK,
            Outcome::Escaped(n) => ESCAPED + n,
        };
        self.set(tag as usize, value);
    }

    /// Clasifica el píxel: fuera del dominio es blanco y dentro de la
    /// cardioide o del disco de periodo 2, negro; si no, lo encola.
    fn classify(&self, x: usize, y: usize, queue: &mut Vec<Point>, pre: &mut Prepass) {
        let p = self.params;
        let m = p.to_domain;
        let fx = x as f64 + 0.5;
        let fy = y as f64 + 0.5;
        let cx = m.a * fx + m.c * fy + m.e;
        let cy = m.b * fx + m.d * fy + m.f;
        let pos = y * self.width + x;
        let inside =
            cx >= p.domain[0] && cx <= p.domain[1] && cy >= p.domain[2] && cy <= p.domain[3];
        if !inside {
            self.set(pos, WHITE);
        } else if in_main_components(cx, cy) {
            self.set(pos, BLACK);
        } else {
            pre.push(
                Point::new(pos as u32, cx, cy),
                queue,
                &mut |tag, outcome| {
                    self.store(tag, outcome);
                },
            );
        }
    }

    /// Número de celdas de la rejilla de paso `step` en cada eje.
    fn tiles(&self, step: usize) -> (usize, usize) {
        let across = (self.width - 1).div_ceil(step).max(1);
        let down = (self.height - 1).div_ceil(step).max(1);
        (across, down)
    }

    /// Celda `index` de la rejilla de paso `step`: columnas y filas de su borde.
    fn tile(&self, step: usize, index: usize) -> (usize, usize, usize, usize) {
        let (across, _) = self.tiles(step);
        let x0 = (index % across) * step;
        let y0 = (index / across) * step;
        let x1 = (x0 + step).min(self.width - 1);
        let y1 = (y0 + step).min(self.height - 1);
        (x0, x1, y0, y1)
    }

    fn items(&self, level: usize) -> usize {
        if level == 0 {
            self.height.div_ceil(LEVELS[0])
        } else {
            self.tiles(LEVELS[level - 1]).1
        }
    }

    /// Encola los puntos del trabajo `item` del nivel `level`: en el nivel 0,
    /// una franja de filas; en los demás, una fila de celdas de la rejilla
    /// anterior.
    fn generate(&self, level: usize, item: usize, queue: &mut Vec<Point>) {
        let mut pre = Prepass::new(self.params.threshold);
        self.generate_into(level, item, queue, &mut pre);
        pre.flush(queue, &mut |tag, outcome| self.store(tag, outcome));
    }

    fn generate_into(&self, level: usize, item: usize, queue: &mut Vec<Point>, pre: &mut Prepass) {
        let (w_last, h_last) = (self.width - 1, self.height - 1);
        if level == 0 {
            let step = LEVELS[0];
            let y_end = ((item + 1) * step).min(self.height);
            for y in item * step..y_end {
                let full = on_line(y, step, h_last);
                for x in 0..self.width {
                    if full || on_line(x, step, w_last) {
                        self.classify(x, y, queue, pre);
                    }
                }
            }
            return;
        }
        let parent = LEVELS[level - 1];
        let across = self.tiles(parent).0;
        for index in item * across..(item + 1) * across {
            self.refine_tile(level, self.tile(parent, index), queue, pre);
        }
    }

    /// Rellena de negro la celda si todo su borde es negro; si no, encola
    /// los puntos de la rejilla del nivel dentro de ella.
    fn refine_tile(
        &self,
        level: usize,
        (x0, x1, y0, y1): (usize, usize, usize, usize),
        queue: &mut Vec<Point>,
        pre: &mut Prepass,
    ) {
        if x1 < x0 + 2 || y1 < y0 + 2 || self.get(x0 + 1, y0 + 1) != UNKNOWN {
            return;
        }
        if self.border_is_black(x0, x1, y0, y1) {
            for y in y0 + 1..y1 {
                for x in x0 + 1..x1 {
                    self.set(y * self.width + x, BLACK);
                }
            }
            return;
        }
        let step = LEVELS[level];
        let (w_last, h_last) = (self.width - 1, self.height - 1);
        for y in y0 + 1..y1 {
            let full = step == 1 || on_line(y, step, h_last);
            for x in x0 + 1..x1 {
                if full || on_line(x, step, w_last) {
                    self.classify(x, y, queue, pre);
                }
            }
        }
    }

    fn border_is_black(&self, x0: usize, x1: usize, y0: usize, y1: usize) -> bool {
        (x0..=x1).all(|x| self.get(x, y0) == BLACK && self.get(x, y1) == BLACK)
            && (y0 + 1..y1).all(|y| self.get(x0, y) == BLACK && self.get(x1, y) == BLACK)
    }

    /// Recorre todos los niveles. Entre nivel y nivel se espera a que estén
    /// hechos todos los trabajos; `false` si otro hilo murió con alguno.
    fn work(&self, steps: &Steps<{ LEVELS.len() }>) -> bool {
        let _guard = steps.abort_on_panic();
        let mut lanes = Lanes::new(self.params.threshold);
        let mut queue: Vec<Point> = Vec::new();
        for level in 0..LEVELS.len() {
            let items = self.items(level);
            let mut claimed = 0usize;
            let mut head = 0usize;
            queue.clear();
            let next = || {
                loop {
                    if let Some(&point) = queue.get(head) {
                        head += 1;
                        return Some(point);
                    }
                    let item = steps.claim(level);
                    if item >= items {
                        return None;
                    }
                    claimed += 1;
                    queue.clear();
                    head = 0;
                    self.generate(level, item, &mut queue);
                }
            };
            let done = |tag: u32, outcome: Outcome| self.store(tag, outcome);
            lanes.run(next, done);
            if !steps.finish(level, claimed, items) {
                return false;
            }
        }
        true
    }

    fn color_rows(&self, first_row: usize, out: &mut [u8], table: &[[u8; 3]], paper: Paper<'_>) {
        let start = first_row * self.width;
        match paper.uniform_bytes() {
            // Papel blanco (la página pura): el color es una constante.
            Some([255, 255, 255]) => self.color_with(start, out, table, |_| [255, 255, 255]),
            Some(flat) => self.color_with(start, out, table, |_| flat),
            None => self.color_with(start, out, table, |at| paper.bytes(at)),
        }
    }

    /// Colorea las celdas desde `start`; `white` da el color del papel en un píxel.
    fn color_with(
        &self,
        start: usize,
        out: &mut [u8],
        table: &[[u8; 3]],
        white: impl Fn(usize) -> [u8; 3],
    ) {
        let cells = &self.cells[start..start + out.len() / 3];
        for (i, (cell, rgb)) in cells.iter().zip(out.as_chunks_mut::<3>().0).enumerate() {
            let color = match cell.load(Ordering::Relaxed) {
                WHITE => white(start + i),
                UNKNOWN | BLACK => [0, 0, 0],
                v => {
                    let n = v - ESCAPED;
                    match table.get(n as usize) {
                        Some(&c) => c,
                        None => {
                            let mut c = [0u8; 3];
                            color_from_count_into(n, self.params, &mut c);
                            c
                        }
                    }
                }
            };
            *rgb = color;
        }
    }
}

/// Dibuja la imagen RGB de la función reconocida.
pub(super) fn render(params: &RenderParams, rgb: &mut [u8], paper: Paper<'_>) {
    render_with_threads(params, rgb, pool::thread_count(), paper);
}

/// Como `render`, con el número de hilos fijado.
pub(super) fn render_with_threads(
    params: &RenderParams,
    rgb: &mut [u8],
    threads: usize,
    paper: Paper<'_>,
) {
    let (width, height) = (params.width, params.height);
    let grid = Grid {
        params,
        cells: (0..width * height)
            .map(|_| AtomicU32::new(UNKNOWN))
            .collect(),
        width,
        height,
    };
    let limit = (params.threshold as usize).min(COLOR_TABLE);
    let table: Vec<[u8; 3]> = (0..limit as u32)
        .map(|n| {
            let mut c = [0u8; 3];
            color_from_count_into(n, params, &mut c);
            c
        })
        .collect();
    let steps = Steps::default();
    let threads = threads.clamp(1, height.max(1));
    let row_bytes = width * 3;
    let chunks = Mutex::new(rgb.chunks_mut(row_bytes * COLOR_ROWS).enumerate());
    let worker = || {
        if !grid.work(&steps) {
            // El pánico del otro hilo sale de `scoped`.
            return;
        }
        loop {
            let next = chunks.lock().map(|mut it| it.next());
            let Ok(Some((index, out))) = next else {
                break;
            };
            grid.color_rows(index * COLOR_ROWS, out, &table, paper);
        }
    };
    if threads == 1 {
        worker();
        return;
    }
    // Nadie espera a un hilo que no ha empezado, pero el que empieza tarde
    // puede encontrar filas por colorear.
    let late = pool::Latecomers::Run;
    pool::scoped(threads - 1, late, &|_| worker(), worker);
}
