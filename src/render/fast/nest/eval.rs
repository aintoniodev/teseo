//! Evaluación de un mosaico anidado por cobertura de área.
//!
//! El color de un píxel es la media del dibujo sobre su cuadrado. Cada píxel
//! baja de nivel mientras mida 6 celdas o menos y, al pasar de ahí, toma el
//! color medio exacto de la celda (`model.rs`). Es el modelo de `ref_babel` en
//! `medir/referencia.py` de pdf-arena (`babel_medias`, corte 600), pero sin
//! copiar su muestreo: sirve para cualquier referencia más fina.
//!
//! Un bloque de píxeles baja de golpe por los niveles mientras su cuadrado caiga
//! entero en una casilla. Si es lisa, o ya pasó del umbral, el bloque tiene un
//! solo color. Un píxel a caballo de varias casillas sale de una tabla por fase
//! (`leaf.rs`) si su huella mide al menos 1/16 de celda de ancho y, si es más
//! estrecha, se integra por líneas (`line.rs`): exacto a lo largo de cada una.

use super::leaf::{self, MAX_TABLES, MIN_WIDTH, Table, TableKey};
use super::line::{Walk, walkable};
use super::model::{Cell, Model, STOP_AREA, Slot};
use crate::geom::Matrix;
use std::sync::Arc;

/// Margen del cuadrado, por cada lado, al probar si cae en una sola casilla:
/// un borde que lo roce no lo parte.
const HULL_MARGIN: f64 = 1.0 / 256.0;
/// Líneas al integrar un píxel o un nodo de tabla, por celda que mida el lado
/// que reparten (16 como poco).
const LINES: f64 = 16.0;
/// Tablas que un bloque tiene a mano.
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

/// Un mosaico anidado colocado en el dispositivo.
pub struct Instance<'a> {
    model: &'a Model,
    cells: &'a [Cell],
    root: Frame,
    origin: (f64, f64),
}

impl<'a> Instance<'a> {
    /// `pattern_to_device` lleva el espacio del patrón raíz a píxeles.
    pub fn new(model: &'a Model, root: u32, pattern_to_device: &Matrix) -> Option<Self> {
        let inv = pattern_to_device.invert()?;
        let area = inv.determinant().abs();
        (area.is_finite() && area > 0.0).then_some(Self {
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
        })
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
        let mut tables = Tables::default();
        to_bytes(self.cover(&self.root, &mut tables, self.corner(x, y)))
    }

    /// Escribe en `out` los colores del bloque `[x0, x1) × [y0, y1)`.
    pub fn render_block(&self, block: &mut Block<'_>, x0: i32, y0: i32, x1: i32, y1: i32) {
        self.block(&self.root, block, [x0, y0, x1, y1]);
    }

    /// Esquina del píxel `(x, y)` respecto al origen del patrón.
    #[inline(always)]
    fn corner(&self, x: i32, y: i32) -> (f64, f64) {
        (f64::from(x) - self.origin.0, f64::from(y) - self.origin.1)
    }

    fn block(&self, frame: &Frame, out: &mut Block<'_>, area: [i32; 4]) {
        let [x0, y0, x1, y1] = area;
        let mut frame = *frame;
        let size = (f64::from(x1 - x0), f64::from(y1 - y0));
        loop {
            let cell = &self.cells[frame.cell as usize];
            if frame.area > STOP_AREA * cell.area {
                out.fill(area, to_bytes(cell.mean.map(f64::from)));
                return;
            }
            match self.uniform(cell, &frame, self.corner(x0, y0), size) {
                Some((Slot::Solid(color), _)) => {
                    out.fill(area, to_bytes(color.map(f64::from)));
                    return;
                }
                Some((Slot::Child(index), off)) => {
                    frame = frame.descend(&cell.children[index as usize], off);
                }
                None => break,
            }
        }
        if x1 - x0 == 1 && y1 - y0 == 1 {
            let color = self.cover(&frame, &mut out.tables, self.corner(x0, y0));
            out.fill(area, to_bytes(color));
        } else if x1 - x0 >= y1 - y0 {
            let mid = x0 + (x1 - x0) / 2;
            self.block(&frame, out, [x0, y0, mid, y1]);
            self.block(&frame, out, [mid, y0, x1, y1]);
        } else {
            let mid = y0 + (y1 - y0) / 2;
            self.block(&frame, out, [x0, y0, x1, mid]);
            self.block(&frame, out, [x0, mid, x1, y1]);
        }
    }

    /// Tabla de la celda de `frame` para un píxel, si la huella no es tan
    /// estrecha que la rejilla la emborrone.
    fn table(&self, frame: &Frame, tables: &mut Tables) -> Option<Arc<Table>> {
        let cell = &self.cells[frame.cell as usize];
        let footprint = [frame.a, frame.b, frame.c, frame.d];
        if leaf::width_squared(cell, footprint) < MIN_WIDTH * MIN_WIDTH {
            return None;
        }
        let key = leaf::key(frame.cell, cell, footprint);
        Some(tables.get(self.model, key, || {
            let footprint = leaf::footprint_of(key, cell);
            Table::new(
                footprint,
                leaf::grid_for(leaf::width_squared(cell, footprint)),
            )
        }))
    }

    /// Casilla única que contiene el rectángulo de esquina `(ux, uy)`, con el
    /// desplazamiento de su baldosa.
    fn uniform(
        &self,
        cell: &Cell,
        frame: &Frame,
        (ux, uy): (f64, f64),
        (w, h): (f64, f64),
    ) -> Option<(Slot, (f64, f64))> {
        let margin = HULL_MARGIN * w.min(h).min(1.0);
        let (w, h) = (w - 2.0 * margin, h - 2.0 * margin);
        let (bx, by) = frame.point(ux + margin, uy + margin);
        let (ex, ey) = (frame.a * w, frame.b * w);
        let (fx, fy) = (frame.c * h, frame.d * h);
        // Las cuatro esquinas de las muestras; basta su caja y la baldosa de
        // sus extremos, porque la baldosa crece con la coordenada.
        let (min_x, max_x) = hull(bx, ex, fx);
        let (min_y, max_y) = hull(by, ey, fy);
        let (tx, ty) = (
            tile_of(min_x, cell.bbox.x0(), cell.inv_step_x),
            tile_of(min_y, cell.bbox.y0(), cell.inv_step_y),
        );
        if tx != tile_of(max_x, cell.bbox.x0(), cell.inv_step_x)
            || ty != tile_of(max_y, cell.bbox.y0(), cell.inv_step_y)
        {
            return None;
        }
        let (off_x, off_y) = (offset(tx, cell.step_x), offset(ty, cell.step_y));
        let nx = cell.xs.len() - 1;
        let (ix0, ix1) = (
            cell.axis_x.index(min_x - off_x),
            cell.axis_x.index(max_x - off_x),
        );
        let (iy0, iy1) = (
            cell.axis_y.index(min_y - off_y),
            cell.axis_y.index(max_y - off_y),
        );
        let first = cell.slots[iy0 * nx + ix0];
        for iy in iy0..=iy1 {
            for ix in ix0..=ix1 {
                if cell.slots[iy * nx + ix] != first {
                    return None;
                }
            }
        }
        Some((first, (off_x, off_y)))
    }

    /// Color del píxel de esquina `at`.
    fn cover(&self, frame: &Frame, tables: &mut Tables, at: (f64, f64)) -> [f64; 3] {
        let mut frame = *frame;
        loop {
            let cell = &self.cells[frame.cell as usize];
            // El bloque de un píxel no recorre nada: los lados se miran aquí.
            if frame.area > STOP_AREA * cell.area
                || !walkable(cell, (0.0, 0.0), (frame.a, frame.b))
                || !walkable(cell, (0.0, 0.0), (frame.c, frame.d))
            {
                return cell.mean.map(f64::from);
            }
            match self.uniform(cell, &frame, at, (1.0, 1.0)) {
                Some((Slot::Solid(color), _)) => return color.map(f64::from),
                Some((Slot::Child(index), off)) => {
                    frame = frame.descend(&cell.children[index as usize], off);
                }
                None => break,
            }
        }
        let center = frame.point(at.0 + 0.5, at.1 + 0.5);
        if let Some(table) = self.table(&frame, tables) {
            let cell = &self.cells[frame.cell as usize];
            return self
                .tabulated(&table, cell, frame.cell, center)
                .map(f64::from);
        }
        let footprint = [frame.a, frame.b, frame.c, frame.d];
        self.integrate(frame.cell, frame.area, center, footprint)
    }

    /// Media de la celda `index` sobre el paralelogramo de lados `(a, b)` y
    /// `(c, d)` centrado en `(x, y)`, por líneas paralelas al primero y exacta
    /// a lo largo de cada una.
    fn integrate(
        &self,
        index: u32,
        area: f64,
        (x, y): (f64, f64),
        [a, b, c, d]: [f64; 4],
    ) -> [f64; 3] {
        let mut walk = Walk {
            cells: self.cells,
            sum: [0.0; 3],
        };
        let cell = &self.cells[index as usize];
        if !walkable(cell, (x, y), (c, d)) {
            return cell.mean.map(f64::from);
        }
        // Las líneas se reparten a lo largo de `(c, d)`. El margen evita que un
        // lado de una celda justa pida una línea de más.
        let (w, h) = (c * cell.inv_step_x, d * cell.inv_step_y);
        let side = (w * w + h * h).sqrt();
        let count = (LINES * side - 1e-6).ceil().max(LINES) as usize;
        for line in 0..count {
            let v = (line as f64 + 0.5) / count as f64 - 0.5;
            let from = (x - 0.5 * a + c * v, y - 0.5 * b + d * v);
            walk.segment(index, area, from, (a, b), 1.0 / count as f64);
        }
        walk.sum
    }

    /// Valor de la tabla de la celda `index` en `center`.
    #[inline(always)]
    fn tabulated(&self, table: &Table, cell: &Cell, index: u32, center: (f64, f64)) -> [f32; 3] {
        table.color(cell, center, |at, footprint| {
            let [a, b, c, d] = footprint;
            self.integrate(index, (a * d - b * c).abs(), at, footprint)
        })
    }
}

/// Tablas ya pedidas por un bloque, para no volver al cerrojo del modelo.
#[derive(Default)]
struct Tables(Vec<(TableKey, Arc<Table>)>);

impl Tables {
    /// Las `MAX_TABLES` primeras claves se comparten en el modelo; las demás
    /// van en tablas del bloque. Dan los mismos valores, así que el dibujo no
    /// depende de qué hilo llegó antes.
    fn get(&mut self, model: &Model, key: TableKey, make: impl FnOnce() -> Table) -> Arc<Table> {
        if let Some((_, table)) = self.0.iter().find(|(seen, _)| *seen == key) {
            return Arc::clone(table);
        }
        let mut shared = model.tables.lock().unwrap_or_else(|e| e.into_inner());
        let table = match shared.get(&key) {
            Some(table) => Arc::clone(table),
            None => {
                let table = Arc::new(make());
                if shared.len() < MAX_TABLES {
                    shared.insert(key, Arc::clone(&table));
                }
                table
            }
        };
        if self.0.len() >= BLOCK_TABLES {
            self.0.clear();
        }
        self.0.push((key, Arc::clone(&table)));
        table
    }
}

/// Destino de un bloque de colores.
pub struct Block<'a> {
    out: &'a mut [u8],
    stride: usize,
    x_base: i32,
    y_base: i32,
    tables: Tables,
}

impl<'a> Block<'a> {
    /// `out` son filas de `stride` píxeles, con `(x_base, y_base)` en el primero.
    pub fn new(out: &'a mut [u8], stride: usize, x_base: i32, y_base: i32) -> Self {
        Self {
            out,
            stride,
            x_base,
            y_base,
            tables: Tables::default(),
        }
    }

    fn fill(&mut self, area: [i32; 4], color: [u8; 3]) {
        let [x0, y0, x1, y1] = area;
        for y in y0..y1 {
            let row = (y - self.y_base) as usize * self.stride;
            let from = (row + (x0 - self.x_base) as usize) * 3;
            let to = (row + (x1 - self.x_base) as usize) * 3;
            for chunk in self.out[from..to].as_chunks_mut::<3>().0.iter_mut() {
                chunk.copy_from_slice(&color);
            }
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

fn to_bytes(color: [f64; 3]) -> [u8; 3] {
    color.map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8)
}
