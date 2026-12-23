//! Evaluación de un mosaico anidado por cobertura de área.
//!
//! El color de un píxel es la media del dibujo sobre su cuadrado. Cada píxel
//! baja de nivel mientras mida 6 celdas o menos y, al pasar de ahí, toma el
//! color medio exacto de la celda (`model.rs`). Es el modelo de `ref_babel` en
//! `medir/referencia.py` de pdf-arena (`babel_medias`, corte 600), pero sin copiar su muestreo: sirve para cualquier referencia más fina.
//!
//! Cada fila baja por los niveles y avanza de golpe mientras la huella del píxel
//! caiga entera en las mismas casillas. Si son lisas, o ya pasó del umbral, el
//! tramo tiene un solo color. Un píxel a caballo de varias casillas sale de una tabla por fase
//! (`leaf.rs`) si su huella mide al menos 1/16 de celda de ancho. Si es más
//! estrecha, se recorta contra la celda (`area.rs`).
//!
//! Coste de un píxel, con cualquier fichero: la bajada (`common`, `row`)
//! sigue un solo hijo por nivel, así que es lineal en los niveles (128 como
//! mucho). Solo ramifica por hijo el recorte, que se hace como mucho una vez, o
//! cuatro si son nodos de una tabla, y cada uno con `PIXEL_WORK` de trabajo.
//! Con figuras son `FIGURE_WORK`, y los píxeles de un tramo de fila comparten
//! el trabajo que les toca de `PAGE_WORK`.

use super::area::{
    Coverage, FIGURE_WORK, PAGE_WORK, PIXEL_WORK, Polygon, SEGMENT, SEGMENT_FLOOR, SEGMENT_WORK,
    affordable, walkable,
};
use super::leaf::{self, MIN_WIDTH, MIN_WIDTH_PERIODIC, Table};
use super::model::{Cell, Model, STOP_AREA, Slot};
use crate::geom::Matrix;
use std::sync::Arc;

/// Margen del cuadrado, por cada lado, al probar si cae en una sola casilla:
/// un borde que lo roce no lo parte.
const HULL_MARGIN: f64 = 1.0 / 256.0;
/// Huellas que un bloque tiene a mano.
const BLOCK_TABLES: usize = 32;

/// Mapa afín del dispositivo a una celda: `p = L * (d - origen) + t`.
#[derive(Clone, Copy)]
struct Frame {
    cell: u32,
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
    /// Área de un píxel en unidades de esta celda.
    area: f64,
}

impl Frame {
    #[inline(always)]
    fn point(&self, ux: f64, uy: f64) -> (f64, f64) {
        (
            self.a * ux + self.c * uy + self.tx,
            self.b * ux + self.d * uy + self.ty,
        )
    }

    /// Baja al hijo `index` de la celda desde la baldosa con desplazamiento `off`.
    fn descend(&self, child: &super::model::Child, off: (f64, f64)) -> Frame {
        let inv = child.inv;
        let (dx, dy) = (self.tx - off.0, self.ty - off.1);
        Frame {
            cell: child.cell,
            a: inv.a * self.a + inv.c * self.b,
            b: inv.b * self.a + inv.d * self.b,
            c: inv.a * self.c + inv.c * self.d,
            d: inv.b * self.c + inv.d * self.d,
            tx: inv.a * dx + inv.c * dy + inv.e,
            ty: inv.b * dx + inv.d * dy + inv.f,
            area: self.area * child.det_abs,
        }
    }
}

/// Casillas de un mismo contenido que contienen la huella de un píxel.
struct Found {
    slot: Slot,
    /// Desplazamiento de su baldosa.
    off: (f64, f64),
    /// Caja de la huella, relativa a la baldosa.
    min: (f64, f64),
    max: (f64, f64),
    /// Esquinas de las casillas.
    room: ([f64; 2], [f64; 2]),
}

impl Found {
    /// Píxeles seguidos de la fila, contando este, cuya huella sigue dentro.
    #[inline(always)]
    fn run(&self, frame: &Frame) -> i32 {
        let (low, high) = self.room;
        let steps = |step: f64, min: f64, max: f64, low: f64, high: f64| {
            if step > 0.0 {
                (high - max) / step
            } else if step < 0.0 {
                (low - min) / step
            } else {
                f64::INFINITY
            }
        };
        let more = steps(frame.a, self.min.0, self.max.0, low[0], high[0])
            .min(steps(frame.b, self.min.1, self.max.1, low[1], high[1]));
        // La conversión satura: un tramo enorme o un NaN no desbordan.
        (more.max(0.0) as i32).saturating_add(1)
    }
}

/// Un mosaico anidado colocado en el dispositivo.
pub struct Instance<'a> {
    model: &'a Model,
    cells: &'a [Cell],
    root: Frame,
    origin: (f64, f64),
    /// Con periodo entero en píxeles solo se evalúa un periodo y se tabulan
    /// menos huellas.
    periodic: bool,
    /// Trabajo de un tramo de fila, en celdas con figuras.
    segment_work: u32,
}

impl<'a> Instance<'a> {
    /// Reparte `PAGE_WORK` entre los `pixels` píxeles de la página.
    pub fn on_page(mut self, pixels: usize) -> Self {
        let share = PAGE_WORK / pixels.max(1) * SEGMENT as usize;
        self.segment_work = share.clamp(SEGMENT_FLOOR as usize, SEGMENT_WORK as usize) as u32;
        self
    }

    /// `pattern_to_device` lleva el espacio del patrón raíz a píxeles.
    pub fn new(model: &'a Model, root: u32, pattern_to_device: &Matrix) -> Option<Self> {
        let inv = pattern_to_device.invert()?;
        let area = inv.determinant().abs();
        let mut instance = (area.is_finite() && area > 0.0).then_some(Self {
            model,
            cells: &model.cells,
            root: Frame {
                cell: root,
                a: inv.a,
                b: inv.b,
                c: inv.c,
                d: inv.d,
                tx: 0.0,
                ty: 0.0,
                area,
            },
            origin: (pattern_to_device.e, pattern_to_device.f),
            periodic: false,
            segment_work: SEGMENT_WORK,
        })?;
        instance.periodic = instance.period(pattern_to_device).is_some();
        Some(instance)
    }

    /// Periodo en píxeles si es entero en los dos ejes y no hay giro: el color
    /// del píxel `(x, y)` es entonces el de `(x mod px, y mod py)`.
    pub fn period(&self, m: &Matrix) -> Option<(usize, usize)> {
        let cell = &self.cells[self.root.cell as usize];
        let whole = |value: f64| {
            let near = value.round();
            ((value - near).abs() < 1e-9 && (1.0..=1024.0).contains(&near)).then_some(near as usize)
        };
        (m.b == 0.0 && m.c == 0.0)
            .then(|| {
                Some((
                    whole((cell.step_x * m.a).abs())?,
                    whole((cell.step_y * m.d).abs())?,
                ))
            })
            .flatten()
    }

    /// Color del píxel `(x, y)`.
    #[cfg(test)]
    pub fn pixel(&self, x: i32, y: i32) -> [u8; 3] {
        let mut kinds = Kinds::default();
        to_bytes(self.cover(&self.root, &mut kinds, self.corner(x, y)))
    }

    /// Múltiplo en píxeles del que deben ser los lados de un bloque en `x`.
    pub fn block_width(&self) -> i32 {
        if self.cells[self.root.cell as usize].figures {
            SEGMENT
        } else {
            16
        }
    }

    /// Escribe en `out` los colores del bloque `[x0, x1) × [y0, y1)`, fila a
    /// fila.
    pub fn render_block(&self, block: &mut Block<'_>, x0: i32, y0: i32, x1: i32, y1: i32) {
        let frame = self.common(x0, y0, (f64::from(x1 - x0), f64::from(y1 - y0)));
        for y in y0..y1 {
            self.row(&frame, block, y, (x0, x1));
        }
    }

    /// El nivel más hondo cuya celda hija contiene entero el rectángulo de
    /// `w × h` píxeles con esquina en `(x, y)`: con mucho aumento se bajan así
    /// decenas de niveles una sola vez.
    fn common(&self, x: i32, y: i32, (w, h): (f64, f64)) -> Frame {
        let mut frame = self.root;
        loop {
            let cell = &self.cells[frame.cell as usize];
            let found = if cell.ranges.is_empty() {
                self.uniform::<false>(cell, &frame, self.corner(x, y), (w, h), &mut 0)
            } else {
                let free = &mut { u32::MAX };
                self.uniform::<true>(cell, &frame, self.corner(x, y), (w, h), free)
            };
            match found {
                Some(Found {
                    slot: Slot::Child(index),
                    off,
                    ..
                }) if frame.area <= STOP_AREA * cell.area => {
                    frame = frame.descend(&cell.children[index as usize], off);
                }
                _ => return frame,
            }
        }
    }

    /// Esquina del píxel `(x, y)` respecto al origen del patrón.
    #[inline(always)]
    fn corner(&self, x: i32, y: i32) -> (f64, f64) {
        (f64::from(x) - self.origin.0, f64::from(y) - self.origin.1)
    }

    /// Píxeles `[x0, x1)` de la fila `y`, todos dentro de la celda de `frame`.
    /// Mientras la huella siga en las mismas casillas se avanza de golpe; solo
    /// los píxeles a caballo de casillas distintas se cubren uno a uno.
    fn row(&self, frame: &Frame, out: &mut Block<'_>, y: i32, run: (i32, i32)) {
        if self.cells[frame.cell as usize].ranges.is_empty() {
            self.row_in::<false>(frame, out, y, run);
        } else {
            self.row_in::<true>(frame, out, y, run);
        }
    }

    /// `row` para una celda con figuras o sin ellas: cada una con su código.
    fn row_in<const FIGURES: bool>(
        &self,
        frame: &Frame,
        out: &mut Block<'_>,
        y: i32,
        (x0, x1): (i32, i32),
    ) {
        let cell = &self.cells[frame.cell as usize];
        if frame.area > STOP_AREA * cell.area {
            out.fill_row(y, (x0, x1), to_bytes(cell.mean.map(f64::from)));
            return;
        }
        let mut x = x0;
        while x < x1 {
            let at = self.corner(x, y);
            if cell.figures && out.spent(x, y, self.segment_work) {
                let end = x1.min((x.div_euclid(SEGMENT) + 1) * SEGMENT);
                out.fill_row(y, (x, end), to_bytes(cell.mean.map(f64::from)));
                x = end;
                continue;
            }
            let found = self.uniform::<FIGURES>(cell, frame, at, (1.0, 1.0), &mut out.left);
            let Some(found) = found else {
                let color = self.straddling(frame, &mut out.kinds, at, &mut out.left);
                out.fill_row(y, (x, x + 1), to_bytes(color));
                x += 1;
                continue;
            };
            let end = x1.min(x.saturating_add(found.run(frame)));
            match found.slot {
                Slot::Solid(color) => out.fill_row(y, (x, end), to_bytes(color.map(f64::from))),
                Slot::Mixed(_) => unreachable!("una casilla mixta no es uniforme"),
                Slot::Child(index) => {
                    let child = frame.descend(&cell.children[index as usize], found.off);
                    self.row(&child, out, y, (x, end));
                }
            }
            x = end;
        }
    }

    /// Cómo se cubre un píxel a caballo de casillas en la celda de `frame`:
    /// solo depende de la celda y de la huella.
    fn kind(&self, frame: &Frame) -> Kind {
        let cell = &self.cells[frame.cell as usize];
        if !affordable(cell, (frame.a, frame.b), (frame.c, frame.d)) {
            return Kind::Mean;
        }
        let footprint = [frame.a, frame.b, frame.c, frame.d];
        // Una huella muy estrecha la emborrona la rejilla.
        let from = if self.periodic {
            MIN_WIDTH_PERIODIC
        } else {
            MIN_WIDTH
        };
        if leaf::width_squared(cell, footprint) < from * from {
            return Kind::Exact;
        }
        let key = leaf::key(frame.cell, cell, footprint);
        Kind::Table(self.model.table(key, || {
            let footprint = leaf::footprint_of(key, cell);
            Table::new(
                footprint,
                leaf::grid_for(leaf::width_squared(cell, footprint)),
            )
        }))
    }

    /// Casilla única que contiene la huella del rectángulo de `w × h` píxeles
    /// con esquina en `(ux, uy)`.
    #[inline(always)]
    fn uniform<const FIGURES: bool>(
        &self,
        cell: &Cell,
        frame: &Frame,
        (ux, uy): (f64, f64),
        (w, h): (f64, f64),
        work: &mut u32,
    ) -> Option<Found> {
        let margin = HULL_MARGIN * w.min(h).min(1.0);
        let (w, h) = (w - 2.0 * margin, h - 2.0 * margin);
        let (bx, by) = frame.point(ux + margin, uy + margin);
        // Las cuatro esquinas de la huella; basta su caja y la baldosa de sus
        // extremos, porque la baldosa crece con la coordenada.
        let (min_x, max_x) = hull(bx, frame.a * w, frame.c * h);
        let (min_y, max_y) = hull(by, frame.b * w, frame.d * h);
        let (tx, ty) = (
            tile_of(min_x, cell.bbox.x0(), cell.inv_step_x),
            tile_of(min_y, cell.bbox.y0(), cell.inv_step_y),
        );
        if tx != tile_of(max_x, cell.bbox.x0(), cell.inv_step_x)
            || ty != tile_of(max_y, cell.bbox.y0(), cell.inv_step_y)
        {
            return None;
        }
        let off = (offset(tx, cell.step_x), offset(ty, cell.step_y));
        let (min, max) = (
            (min_x - off.0, min_y - off.1),
            (max_x - off.0, max_y - off.1),
        );
        let nx = cell.xs.len() - 1;
        let (ix0, ix1) = (cell.axis_x.index(min.0), cell.axis_x.index(max.0));
        let (iy0, iy1) = (cell.axis_y.index(min.1), cell.axis_y.index(max.1));
        let (slot, room) = if !FIGURES {
            let slot = cell.slots[iy0 * nx + ix0];
            for iy in iy0..=iy1 {
                for ix in ix0..=ix1 {
                    if cell.slots[iy * nx + ix] != slot {
                        return None;
                    }
                }
            }
            let corner = [cell.xs[ix0], cell.ys[iy0]];
            (slot, (corner, [cell.xs[ix1 + 1], cell.ys[iy1 + 1]]))
        } else {
            cell.slot_over((ix0, ix1), (iy0, iy1), [min.0, min.1, max.0, max.1], work)?
        };
        Some(Found {
            slot,
            off,
            min,
            max,
            room,
        })
    }

    /// Color del píxel de esquina `at`, como lo daría `row`.
    #[cfg(test)]
    fn cover(&self, frame: &Frame, kinds: &mut Kinds, at: (f64, f64)) -> [f64; 3] {
        let mut frame = *frame;
        loop {
            let cell = &self.cells[frame.cell as usize];
            if frame.area > STOP_AREA * cell.area {
                return cell.mean.map(f64::from);
            }
            let found = if cell.ranges.is_empty() {
                self.uniform::<false>(cell, &frame, at, (1.0, 1.0), &mut 0)
            } else {
                self.uniform::<true>(cell, &frame, at, (1.0, 1.0), &mut { u32::MAX })
            };
            match found {
                Some(Found {
                    slot: Slot::Solid(color),
                    ..
                }) => return color.map(f64::from),
                Some(Found {
                    slot: Slot::Mixed(_),
                    ..
                }) => unreachable!("una casilla mixta no es uniforme"),
                Some(Found {
                    slot: Slot::Child(index),
                    off,
                    ..
                }) => frame = frame.descend(&cell.children[index as usize], off),
                None => return self.straddling(&frame, kinds, at, &mut { u32::MAX }),
            }
        }
    }

    /// Color de un píxel a caballo de varias casillas de la celda de `frame`.
    fn straddling(
        &self,
        frame: &Frame,
        kinds: &mut Kinds,
        at: (f64, f64),
        left: &mut u32,
    ) -> [f64; 3] {
        let cell = &self.cells[frame.cell as usize];
        let footprint = [frame.a, frame.b, frame.c, frame.d];
        let center = || frame.point(at.0 + 0.5, at.1 + 0.5);
        let kind = kinds
            .get(frame.cell, footprint, || self.kind(frame))
            .clone();
        match &kind {
            Kind::Mean => cell.mean.map(f64::from),
            Kind::Table(table) => self
                .tabulated(table, cell, frame.cell, center())
                .map(f64::from),
            Kind::Exact => self.integrate(frame.cell, frame.area, center(), footprint, left),
        }
    }

    /// Media de la celda `index` sobre el paralelogramo de lados `(a, b)` y
    /// `(c, d)` centrado en `(x, y)`.
    fn integrate(
        &self,
        index: u32,
        area: f64,
        (x, y): (f64, f64),
        footprint: [f64; 4],
        left: &mut u32,
    ) -> [f64; 3] {
        let cell = &self.cells[index as usize];
        if !walkable(cell, (x, y), (footprint[2], footprint[3])) {
            return cell.mean.map(f64::from);
        }
        let polygon = Polygon::parallelogram((x, y), footprint);
        if !cell.figures {
            let mut work = PIXEL_WORK;
            return Coverage::mean(self.cells, index, area, &polygon, &mut work);
        }
        let limit = FIGURE_WORK.min(*left);
        let mut work = limit;
        let color = Coverage::mean(self.cells, index, area, &polygon, &mut work);
        *left -= limit - work;
        color
    }

    /// Valor de la tabla de la celda `index` en `center`.
    #[inline(always)]
    fn tabulated(&self, table: &Table, cell: &Cell, index: u32, center: (f64, f64)) -> [f32; 3] {
        table.color(cell, center, |at, footprint| {
            let [a, b, c, d] = footprint;
            // Un nodo lo calcula quien llega antes: no gasta de ningún tramo.
            let area = (a * d - b * c).abs();
            self.integrate(index, area, at, footprint, &mut { u32::MAX })
        })
    }
}

/// Cómo se cubre un píxel a caballo de casillas.
#[derive(Clone)]
enum Kind {
    Mean,
    Exact,
    Table(Arc<Table>),
}

/// Celda y huella (en bits) de las que depende un `Kind`.
type KindKey = (u32, [u64; 4]);

/// Lo ya resuelto por un bloque, para no repetirlo en cada píxel.
#[derive(Default)]
struct Kinds {
    seen: Vec<(KindKey, Kind)>,
    last: usize,
}

impl Kinds {
    #[inline(always)]
    fn get(&mut self, cell: u32, footprint: [f64; 4], make: impl FnOnce() -> Kind) -> &Kind {
        let key = (cell, footprint.map(f64::to_bits));
        if !self.seen.get(self.last).is_some_and(|seen| seen.0 == key) {
            self.last = match self.seen.iter().position(|seen| seen.0 == key) {
                Some(found) => found,
                None => {
                    if self.seen.len() >= BLOCK_TABLES {
                        self.seen.clear();
                    }
                    self.seen.push((key, make()));
                    self.seen.len() - 1
                }
            };
        }
        &self.seen[self.last].1
    }
}

/// Destino de un bloque de colores.
pub struct Block<'a> {
    out: &'a mut [u8],
    stride: usize,
    x_base: i32,
    y_base: i32,
    kinds: Kinds,
    /// Tramo de fila en curso y trabajo que le queda.
    segment: (i32, i32),
    left: u32,
}

impl<'a> Block<'a> {
    /// `out` son filas de `stride` píxeles, con `(x_base, y_base)` en el primero.
    pub fn new(out: &'a mut [u8], stride: usize, x_base: i32, y_base: i32) -> Self {
        Self {
            out,
            stride,
            x_base,
            y_base,
            kinds: Kinds::default(),
            segment: (i32::MIN, i32::MIN),
            left: 0,
        }
    }

    /// Si el tramo de `(x, y)` ya no tiene trabajo; al cambiar de tramo se
    /// repone.
    fn spent(&mut self, x: i32, y: i32, work: u32) -> bool {
        let segment = (x.div_euclid(SEGMENT), y);
        if segment != self.segment {
            self.segment = segment;
            self.left = work;
        }
        self.left == 0
    }

    #[inline(always)]
    fn fill_row(&mut self, y: i32, (x0, x1): (i32, i32), color: [u8; 3]) {
        let row = (y - self.y_base) as usize * self.stride;
        let from = (row + (x0 - self.x_base) as usize) * 3;
        let to = (row + (x1 - self.x_base) as usize) * 3;
        for chunk in self.out[from..to].as_chunks_mut::<3>().0.iter_mut() {
            chunk.copy_from_slice(&color);
        }
    }
}

/// Mínimo y máximo de `base`, `base + e`, `base + f` y `base + e + f`.
#[inline(always)]
fn hull(base: f64, e: f64, f: f64) -> (f64, f64) {
    let (lo_e, hi_e) = (e.min(0.0), e.max(0.0));
    let (lo_f, hi_f) = (f.min(0.0), f.max(0.0));
    (base + lo_e + lo_f, base + hi_e + hi_f)
}

/// Baldosa que contiene `point`.
#[inline(always)]
fn tile_of(point: f64, lo: f64, inv_step: f64) -> f64 {
    ((point - lo) * inv_step).floor()
}

#[inline(always)]
fn offset(tile: f64, step: f64) -> f64 {
    tile * step
}

#[inline(always)]
fn to_bytes(color: [f64; 3]) -> [u8; 3] {
    // `as` satura en 0 y 255; el medio de más redondea.
    let byte = |v: f64| (v * 255.0 + 0.5) as u8;
    [byte(color[0]), byte(color[1]), byte(color[2])]
}
