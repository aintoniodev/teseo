//! Compilación de un mosaico anidado a celdas con casillas.
//!
//! Cada mosaico cuyas celdas se llenan con rectángulos lisos, trazos de
//! rectángulo y mosaicos hijos periódicos se convierte en una cuadrícula de
//! casillas con la capa visible de cada una. El color medio de la celda sale de
//! las áreas de esa cuadrícula y de la media de sus hijos, de dentro hacia
//! fuera. Si algo no encaja (curvas, rotaciones, transparencia, huecos) se
//! devuelve `None` y la página sigue por el camino general.

use super::leaf::{MAX_TABLES, Table, TableKey};
use super::pieces::{Piece, pieces};
use super::raster::{Rasters, TEXTURED_CELLS};
use super::scales::scales;
use super::shapes::{self, Layouts, Outline, Trapezoid};
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{
    Blend, FillRule, LineJoin, MatrixId, NodeId, Op, Paint, PathId, Scene, Segment, StateId,
    StrokeId, Tiling, TilingId,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

/// Niveles de mosaico dentro de mosaico que se aceptan.
const MAX_DEPTH: usize = 128;
/// Cortes por eje que se aceptan en una celda.
const MAX_CUTS: usize = 256;
/// Operaciones que se gastan como mucho en las celdas con figuras de todo el
/// modelo: pasado, las que falten van por el camino general.
const SHAPE_WORK: usize = 1 << 24;

/// Contenido visible de una casilla de la cuadrícula.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Slot {
    Solid([f32; 3]),
    Child(u32),
    /// Casilla atravesada por un borde inclinado: sus trapecios.
    Mixed(u32),
}

/// Mosaico hijo: de las coordenadas de la celda a las de su patrón.
pub(super) struct Child {
    pub cell: u32,
    pub inv: Matrix,
    pub det_abs: f64,
    /// Color medio de la celda child_cell.
    pub mean: [f32; 3],
    /// Área de píxel (en la celda madre) a partir de la cual la muestra para
    /// en la child_cell con su color medio.
    pub stop_area: f64,
}

/// Fracción de celda (en área) a partir de la cual un píxel usa el color medio:
/// un lado de 6 celdas, el `corte` 600 de la referencia sobre celdas de 100.
pub(super) const STOP_AREA: f64 = 36.0;

/// Búsqueda rápida del intervalo de un eje: una tabla por tramos de igual
/// ancho da un índice de partida y unos pocos cortes lo afinan.
pub(super) struct Axis {
    lo: f64,
    scale: f64,
    lut: Vec<u16>,
    /// Cortes interiores y un infinito al final.
    inner: Vec<f64>,
}

const LUT_SIZE: usize = 512;
/// Marca de un tramo de la tabla que contiene algún corte.
const AMBIGUOUS: u16 = 0x8000;

impl Axis {
    fn new(cuts: &[f64]) -> Self {
        let (lo, hi) = (cuts[0], cuts[cuts.len() - 1]);
        let scale = LUT_SIZE as f64 / (hi - lo);
        let width = 1.0 / scale;
        let margin = width * 1e-6;
        let mut inner: Vec<f64> = cuts[1..cuts.len() - 1].to_vec();
        let (mut below, mut upto) = (0, 0);
        let lut = (0..LUT_SIZE)
            .map(|bucket| {
                let from = lo + bucket as f64 * width - margin;
                let to = lo + (bucket + 1) as f64 * width + margin;
                while below < inner.len() && inner[below] <= from {
                    below += 1;
                }
                upto = upto.max(below);
                while upto < inner.len() && inner[upto] <= to {
                    upto += 1;
                }
                if upto > below {
                    below as u16 | AMBIGUOUS
                } else {
                    below as u16
                }
            })
            .collect();
        inner.push(f64::INFINITY);
        Self {
            lo,
            scale,
            lut,
            inner,
        }
    }

    /// Intervalo que contiene `value`, acotado a los extremos.
    #[inline(always)]
    pub fn index(&self, value: f64) -> usize {
        let bucket = (((value - self.lo) * self.scale) as usize).min(LUT_SIZE - 1);
        let entry = self.lut[bucket];
        if entry & AMBIGUOUS == 0 {
            return usize::from(entry);
        }
        let mut index = usize::from(entry & !AMBIGUOUS);
        while value >= self.inner[index] {
            index += 1;
        }
        index
    }
}

/// Celda compilada de un mosaico periódico.
pub(super) struct Cell {
    pub bbox: Rect,
    pub step_x: f64,
    pub step_y: f64,
    pub inv_step_x: f64,
    pub inv_step_y: f64,
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    pub axis_x: Axis,
    pub axis_y: Axis,
    pub slots: Vec<Slot>,
    /// La misma cuadrícula en rectángulos lo más grandes posible.
    pub pieces: Vec<Piece>,
    /// Por casilla, la pieza que la cubre.
    pub owner: Vec<u32>,
    /// Texturas ya pedidas de la celda.
    pub rasters: Rasters,
    pub children: Vec<Child>,
    /// Trapecios de las casillas mixtas, y los de cada una.
    pub trapezoids: Vec<Trapezoid>,
    pub ranges: Vec<(u32, u32)>,
    /// Si ella o alguna descendiente tiene figuras: su recorte cuesta más.
    pub figures: bool,
    /// Color medio exacto de la celda.
    pub mean: [f32; 3],
    pub area: f64,
}

/// Los mosaicos anidados de una escena, compilados, con sus celdas compartidas.
#[derive(Default)]
pub struct Model {
    pub(super) cells: Vec<Cell>,
    roots: HashMap<usize, u32>,
    /// Franjas ya evaluadas de los mosaicos de periodo entero en píxeles.
    strips: Mutex<HashMap<StripKey, Arc<Strips>>>,
    /// Tablas por fase ya pedidas, por celda y huella.
    pub(super) tables: Mutex<HashMap<TableKey, Arc<Table>>>,
}

/// Raíz y matriz (en bits) que identifican un mosaico colocado.
pub(super) type StripKey = (u32, [u64; 6]);

/// Colores de un periodo entero, en franjas de `STRIP_ROWS` filas que se
/// calculan la primera vez que alguien las pide.
pub(super) struct Strips {
    pub period: (usize, usize),
    pub rows: Vec<OnceLock<Vec<u8>>>,
}

pub(super) const STRIP_ROWS: usize = 16;

enum LayerPaint {
    Solid([f32; 3]),
    Child(u32),
}

/// Capa de una celda: unión de rectángulos con su regla de relleno.
struct Layer {
    rects: Vec<(Rect, f64)>,
    /// Los contornos de una capa que no es solo de rectángulos.
    contours: Vec<Vec<Point>>,
    rule: FillRule,
    paint: LayerPaint,
}

/// Los rectángulos de un relleno o, si no lo es, sus contornos.
#[allow(clippy::type_complexity)]
fn geometry(
    scene: &Scene,
    path: PathId,
    to_node: MatrixId,
    tolerance: f64,
) -> Option<(Vec<(Rect, f64)>, Vec<Vec<Point>>)> {
    match rect_parts(scene, path, to_node) {
        Some(rects) => Some((rects, Vec::new())),
        None => shapes::contours(scene, path, to_node, tolerance).map(|c| (Vec::new(), c)),
    }
}

/// Lo que ya pesa una celda, para parar en cuanto una con figuras pase de sus
/// topes. Las de solo rectángulos no tienen estos.
#[derive(Default)]
pub(super) struct Load {
    layers: usize,
    edges: usize,
    figures: bool,
}

impl Load {
    /// Cuenta una capa de `rects` rectángulos y contornos de `points` puntos.
    pub(super) fn add(&mut self, rects: usize, points: usize) -> Option<()> {
        self.layers += 1;
        self.edges += 2 * rects + points;
        self.figures |= points > 0;
        let heavy = self.layers > shapes::MAX_LAYERS || self.edges > shapes::MAX_EDGES;
        (!(self.figures && heavy)).then_some(())
    }
}

impl Layer {
    fn contains(&self, x: f64, y: f64) -> bool {
        let mut winding = 0.0;
        let mut hits = 0usize;
        for (rect, sign) in &self.rects {
            if x >= rect.x0() && x < rect.x1() && y >= rect.y0() && y < rect.y1() {
                winding += sign;
                hits += 1;
            }
        }
        match self.rule {
            FillRule::NonZero => winding != 0.0,
            FillRule::EvenOdd => hits % 2 == 1,
        }
    }
}

impl Model {
    /// Franjas del mosaico `key`, compartidas entre hilos.
    pub(super) fn strips(&self, key: StripKey, period: (usize, usize)) -> Arc<Strips> {
        let mut map = self.strips.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(key).or_insert_with(|| {
            let rows = (0..period.1.div_ceil(STRIP_ROWS)).map(|_| OnceLock::new());
            Arc::new(Strips {
                period,
                rows: rows.collect(),
            })
        });
        Arc::clone(entry)
    }

    /// La tabla de `key`. Las `MAX_TABLES` primeras claves se comparten; las
    /// demás van en tablas de quien las pide. Dan los mismos valores, así que
    /// el dibujo no depende de qué hilo llegó antes.
    pub(super) fn table(&self, key: TableKey, make: impl FnOnce() -> Table) -> Arc<Table> {
        let mut shared = self.tables.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(table) = shared.get(&key) {
            return Arc::clone(table);
        }
        let table = Arc::new(make());
        if shared.len() < MAX_TABLES {
            shared.insert(key, Arc::clone(&table));
        }
        table
    }

    /// Compila los mosaicos de la escena que son anidados y que sabemos
    /// evaluar. Los demás se quedan fuera y siguen por el camino general.
    /// `page_to_pixel` decide lo fino que se aplanan las curvas.
    pub fn build_at(scene: &Scene, page_to_pixel: &Matrix) -> Model {
        let mut builder = Builder {
            scene,
            scales: scales(scene, page_to_pixel),
            layouts: Layouts::new(SHAPE_WORK),
            cells: Vec::new(),
            done: HashMap::new(),
            heights: Vec::new(),
            failed: HashSet::new(),
        };
        let mut roots = HashMap::new();
        for index in 0..scene.tilings.len() {
            // Un mosaico sin hijos no se compila por sí mismo: solo desde su madre.
            if nests(scene, &scene.tilings[index])
                && let Some(cell) = builder.compile(TilingId(index as u32), 0)
                && !builder.cells[cell as usize].children.is_empty()
            {
                roots.insert(index, cell);
            }
        }
        enable_textures(&mut builder.cells);
        Model {
            cells: builder.cells,
            roots,
            strips: Mutex::default(),
            tables: Mutex::default(),
        }
    }

    /// El modelo para curvas vistas a su tamaño más grande.
    #[cfg(test)]
    pub fn build(scene: &Scene) -> Model {
        Self::build_at(scene, &Matrix::identity())
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Celda raíz del mosaico `tiling`, si se compiló.
    pub(in crate::render::fast) fn root(&self, tiling: TilingId) -> Option<u32> {
        self.roots.get(&tiling.index()).copied()
    }
}

/// Si la celda del mosaico rellena con otro mosaico.
fn nests(scene: &Scene, tiling: &Tiling) -> bool {
    let ops = scene.nodes.get(tiling.cell.index()).map(|node| &node.ops);
    ops.into_iter().flatten().any(|op| match *op {
        Op::Fill { paint, .. } => matches!(scene.paints.get(paint.index()), Some(Paint::Tiling(_))),
        _ => false,
    })
}

/// Da textura a las `TEXTURED_CELLS` celdas más cercanas a las que no son hijas
/// de ninguna, por niveles. No sirve partir de los mosaicos raíz: lo es
/// cualquiera con hijos.
fn enable_textures(cells: &mut [Cell]) {
    let mut has_parent = vec![false; cells.len()];
    for child in cells.iter().flat_map(|cell| &cell.children) {
        has_parent[child.cell as usize] = true;
    }
    // Un mosaico sin hijos ni madre no es anidado: no gasta puesto.
    let mut queue: Vec<usize> = (0..cells.len())
        .filter(|&i| !has_parent[i] && !cells[i].children.is_empty())
        .collect();
    let mut queued: Vec<bool> = has_parent.iter().map(|&has| !has).collect();
    let mut next = 0;
    while next < queue.len().min(TEXTURED_CELLS) {
        let cell = &mut cells[queue[next]];
        cell.rasters.enabled = true;
        next += 1;
        for child in &cell.children {
            let index = child.cell as usize;
            if !std::mem::replace(&mut queued[index], true) {
                queue.push(index);
            }
        }
    }
}

struct Builder<'a> {
    scene: &'a Scene,
    cells: Vec<Cell>,
    done: HashMap<usize, u32>,
    /// Niveles de cada celda contando el suyo: el recorte baja recursivo, y un
    /// hijo ya compilado no pasa por el límite de `depth`.
    heights: Vec<usize>,
    failed: HashSet<usize>,
    scales: Vec<Option<f64>>,
    /// Formas de las celdas con figuras.
    layouts: Layouts,
}

impl Builder<'_> {
    fn compile(&mut self, id: TilingId, depth: usize) -> Option<u32> {
        if let Some(&cell) = self.done.get(&id.index()) {
            return Some(cell);
        }
        if depth > MAX_DEPTH || self.failed.contains(&id.index()) {
            return None;
        }
        let cell = self.compile_new(id, depth);
        if cell.is_none() {
            self.failed.insert(id.index());
        }
        cell
    }

    fn compile_new(&mut self, id: TilingId, depth: usize) -> Option<u32> {
        let scene = self.scene;
        let tiling = scene.tilings.get(id.index())?;
        let bbox = tiling.bbox;
        let (w, h) = (bbox.width(), bbox.height());
        let periodic = close(tiling.x_step.abs(), w) && close(tiling.y_step.abs(), h);
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite() && periodic) {
            return None;
        }
        let side = w.max(h);
        let pixels = self.scales[id.index()].map_or(f64::INFINITY, |scale| scale * side);
        let tolerance = shapes::tolerance(side, pixels);
        let (layers, children) = self.parse_layers(tiling.cell, &bbox, depth, tolerance)?;
        let below = children.iter().map(|c| self.heights[c.cell as usize]);
        let height = 1 + below.max().unwrap_or(0);
        if height > MAX_DEPTH {
            return None;
        }
        let mut cell = self.finish_cell(bbox, layers, children)?;
        let below = |c: &Child| self.cells[c.cell as usize].figures;
        cell.figures = !cell.ranges.is_empty() || cell.children.iter().any(below);
        let index = self.cells.len() as u32;
        self.cells.push(cell);
        self.heights.push(height);
        self.done.insert(id.index(), index);
        Some(index)
    }

    fn parse_layers(
        &mut self,
        node_id: NodeId,
        bbox: &Rect,
        depth: usize,
        tolerance: f64,
    ) -> Option<(Vec<Layer>, Vec<Child>)> {
        let scene = self.scene;
        let node = scene.nodes.get(node_id.index())?;
        if node.group.is_some_and(|group| group.knockout) {
            return None;
        }
        if let Some(clip) = node.bbox
            && !(clip.x0() <= bbox.x0()
                && clip.y0() <= bbox.y0()
                && clip.x1() >= bbox.x1()
                && clip.y1() >= bbox.y1())
        {
            return None;
        }
        let mut layers = Vec::with_capacity(node.ops.len());
        let mut children: Vec<Child> = Vec::new();
        let mut load = Load::default();
        for op in &node.ops {
            match *op {
                Op::Fill {
                    path,
                    to_node,
                    rule,
                    paint,
                    state,
                } => {
                    plain_state(scene, state)?;
                    let (rects, contours) = geometry(scene, path, to_node, tolerance)?;
                    // Sin presupuesto para más figuras no se aplana ni una más.
                    if !contours.is_empty() && self.layouts.exhausted() {
                        return None;
                    }
                    let paint = match scene.paints.get(paint.index())? {
                        Paint::Rgb(color) => LayerPaint::Solid(clamp_color(color)?),
                        Paint::Tiling(tiling) => {
                            let child = self.child(*tiling, depth)?;
                            children.push(child);
                            LayerPaint::Child(children.len() as u32 - 1)
                        }
                        Paint::Mark => return None,
                    };
                    layers.push(Layer {
                        rects,
                        contours,
                        rule,
                        paint,
                    });
                }
                Op::Stroke {
                    path,
                    to_node,
                    style,
                    paint,
                    state,
                } => {
                    plain_state(scene, state)?;
                    let Paint::Rgb(color) = scene.paints.get(paint.index())? else {
                        return None;
                    };
                    let rects = stroke_rects(scene, path, to_node, style)?;
                    layers.push(Layer {
                        rects: rects.into_iter().map(|rect| (rect, 1.0)).collect(),
                        contours: Vec::new(),
                        rule: FillRule::NonZero,
                        paint: LayerPaint::Solid(clamp_color(color)?),
                    });
                }
                _ => return None,
            }
            // Antes de aplanar y copiar la capa siguiente.
            let layer = layers.last()?;
            let points = layer.contours.iter().map(Vec::len).sum();
            load.add(layer.rects.len(), points)?;
        }
        Some((layers, children))
    }

    fn child(&mut self, tiling: TilingId, depth: usize) -> Option<Child> {
        let cell = self.compile(tiling, depth + 1)?;
        let inv = self.scene.tilings.get(tiling.index())?.to_node.invert()?;
        let det_abs = inv.determinant().abs();
        let child_cell = self.cells.get(cell as usize)?;
        (det_abs.is_finite() && det_abs > 0.0).then_some(Child {
            cell,
            inv,
            det_abs,
            mean: child_cell.mean,
            stop_area: STOP_AREA * child_cell.area / det_abs,
        })
    }

    fn finish_cell(
        &mut self,
        bbox: Rect,
        layers: Vec<Layer>,
        children: Vec<Child>,
    ) -> Option<Cell> {
        if layers.iter().any(|layer| !layer.contours.is_empty()) {
            return self.finish_shapes(bbox, layers, children);
        }
        let layers = &layers;
        let xs = cuts(layers, bbox.x0(), bbox.x1(), |r| (r.x0(), r.x1()))?;
        let ys = cuts(layers, bbox.y0(), bbox.y1(), |r| (r.y0(), r.y1()))?;
        let nx = xs.len() - 1;
        let mut slots = Vec::with_capacity(nx * (ys.len() - 1));
        let mut mean = [0.0f64; 3];
        for iy in 0..ys.len() - 1 {
            for ix in 0..nx {
                let (cx, cy) = (0.5 * (xs[ix] + xs[ix + 1]), 0.5 * (ys[iy] + ys[iy + 1]));
                let layer = layers.iter().rev().find(|layer| layer.contains(cx, cy))?;
                let slot = match layer.paint {
                    LayerPaint::Solid(color) => Slot::Solid(color),
                    LayerPaint::Child(index) => Slot::Child(index),
                };
                let color = self.slot_mean(&children, slot);
                let area = (xs[ix + 1] - xs[ix]) * (ys[iy + 1] - ys[iy]);
                for (sum, value) in mean.iter_mut().zip(color) {
                    *sum += area * f64::from(value);
                }
                slots.push(slot);
            }
        }
        let area = bbox.width() * bbox.height();
        let mean = mean.map(|sum| (sum / area) as f32);
        let none = (Vec::new(), Vec::new());
        Some(cell(bbox, (xs, ys, slots), children, none, mean))
    }

    fn slot_mean(&self, children: &[Child], slot: Slot) -> [f32; 3] {
        match slot {
            Slot::Solid(color) => color,
            Slot::Child(index) => self.cells[children[index as usize].cell as usize].mean,
            Slot::Mixed(_) => unreachable!("un trapecio no es mixto"),
        }
    }

    /// Como `finish_cell`, con capas que no son solo de rectángulos.
    fn finish_shapes(
        &mut self,
        bbox: Rect,
        layers: Vec<Layer>,
        children: Vec<Child>,
    ) -> Option<Cell> {
        let paint: Vec<Slot> = layers.iter().map(Layer::slot).collect();
        let outlines: Vec<Outline> = layers.into_iter().map(Layer::outline).collect();
        let mut layouts = std::mem::replace(&mut self.layouts, Layouts::new(0));
        let grid = layouts.grid(bbox, outlines, &paint, |slot| {
            self.slot_mean(&children, slot)
        });
        self.layouts = layouts;
        let grid = grid?;
        let mean = grid.mean.map(|v| v as f32);
        let mixed = (grid.trapezoids, grid.ranges);
        let lines = (grid.xs, grid.ys, grid.slots);
        Some(cell(bbox, lines, children, mixed, mean))
    }
}

/// Celda con su cuadrícula ya resuelta.
fn cell(
    bbox: Rect,
    (xs, ys, slots): (Vec<f64>, Vec<f64>, Vec<Slot>),
    children: Vec<Child>,
    (trapezoids, ranges): (Vec<Trapezoid>, Vec<(u32, u32)>),
    mean: [f32; 3],
) -> Cell {
    let step_x = bbox.width();
    let step_y = bbox.height();
    let (pieces, owner) = pieces(&xs, &ys, &slots);
    Cell {
        bbox,
        step_x,
        step_y,
        inv_step_x: 1.0 / step_x,
        inv_step_y: 1.0 / step_y,
        axis_x: Axis::new(&xs),
        axis_y: Axis::new(&ys),
        pieces,
        owner,
        rasters: Rasters::default(),
        xs,
        ys,
        slots,
        children,
        trapezoids,
        ranges,
        figures: false,
        mean,
        area: bbox.width() * bbox.height(),
    }
}

impl Layer {
    /// La capa como contornos, sea de rectángulos o no.
    fn outline(self) -> Outline {
        let mut contours = self.contours;
        contours.extend(self.rects.iter().map(|&(rect, sign)| {
            let (x0, y0, x1, y1) = (rect.x0(), rect.y0(), rect.x1(), rect.y1());
            let mut corners = vec![
                Point::new(x0, y0),
                Point::new(x1, y0),
                Point::new(x1, y1),
                Point::new(x0, y1),
            ];
            if sign < 0.0 {
                corners.reverse();
            }
            corners
        }));
        Outline {
            contours,
            rule: self.rule,
        }
    }

    fn slot(&self) -> Slot {
        match self.paint {
            LayerPaint::Solid(color) => Slot::Solid(color),
            LayerPaint::Child(index) => Slot::Child(index),
        }
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-12 * (1.0 + a.abs() + b.abs())
}

/// Cortes ordenados de un eje: los bordes de la celda y los de cada capa
/// que caen dentro.
fn cuts(
    layers: &[Layer],
    lo: f64,
    hi: f64,
    edges: impl Fn(&Rect) -> (f64, f64),
) -> Option<Vec<f64>> {
    let mut out = vec![lo, hi];
    for layer in layers {
        for (rect, _) in &layer.rects {
            let (a, b) = edges(rect);
            out.extend([a, b].into_iter().filter(|v| *v > lo && *v < hi));
        }
    }
    out.sort_by(f64::total_cmp);
    out.dedup();
    (out.len() <= MAX_CUTS && out.iter().all(|v| v.is_finite())).then_some(out)
}

fn clamp_color(color: &[f32; 3]) -> Option<[f32; 3]> {
    color
        .iter()
        .all(|v| v.is_finite())
        .then(|| color.map(|v| v.clamp(0.0, 1.0)))
}

/// Estado sin transparencia, mezcla, máscara ni recorte.
fn plain_state(scene: &Scene, id: StateId) -> Option<()> {
    let state = scene.states.get(id.index())?;
    (state.blend == Blend::Normal
        && state.fill_alpha == 1.0
        && state.stroke_alpha == 1.0
        && state.soft_mask.is_none()
        && state.clip.is_none())
    .then_some(())
}

/// Rectángulos alineados con los ejes de un trazado, con el signo de su
/// bobinado, ya en las coordenadas de la celda.
fn rect_parts(scene: &Scene, path: PathId, to_node: MatrixId) -> Option<Vec<(Rect, f64)>> {
    let matrix = scene.matrices.get(to_node.index())?;
    matrix.invert()?;
    let mut out = Vec::new();
    for polygon in rect_polygons(scene, path)? {
        out.push(axis_rect(&polygon.map(|point| matrix.apply(point)))?);
    }
    (!out.is_empty()).then_some(out)
}

/// Subtrazados de cuatro vértices, sin curvas.
fn rect_polygons(scene: &Scene, path: PathId) -> Option<Vec<[Point; 4]>> {
    let data = scene.paths.get(path)?;
    let mut out = Vec::new();
    let mut current: Vec<Point> = Vec::with_capacity(4);
    let mut flush = |current: &mut Vec<Point>| -> Option<()> {
        if current.is_empty() {
            return Some(());
        }
        let points: [Point; 4] = current.as_slice().try_into().ok()?;
        out.push(points);
        current.clear();
        Some(())
    };
    for segment in data.segments() {
        match segment {
            Segment::Move(point) => {
                flush(&mut current)?;
                current.push(point);
            }
            Segment::Line(point) => {
                if current.is_empty() {
                    return None;
                }
                current.push(point);
            }
            Segment::Close => {
                if current.is_empty() {
                    return None;
                }
                flush(&mut current)?;
            }
            Segment::Cubic(..) => return None,
        }
    }
    flush(&mut current)?;
    Some(out)
}

/// El cuadrilátero como rectángulo alineado con los ejes y su bobinado.
fn axis_rect(points: &[Point; 4]) -> Option<(Rect, f64)> {
    let min_x = points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let max_x = points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let min_y = points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
    let max_y = points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
    if !(max_x > min_x && max_y > min_y) || !max_x.is_finite() || !max_y.is_finite() {
        return None;
    }
    let eps = 1e-9 * (1.0 + max_x.abs().max(max_y.abs()));
    let mut corners = [false; 4];
    for point in points {
        let on_x = (point.x - min_x).abs() <= eps || (point.x - max_x).abs() <= eps;
        let on_y = (point.y - min_y).abs() <= eps || (point.y - max_y).abs() <= eps;
        if !on_x || !on_y {
            return None;
        }
        let corner = usize::from((point.x - min_x).abs() > eps) * 2
            + usize::from((point.y - min_y).abs() > eps);
        if std::mem::replace(&mut corners[corner], true) {
            return None;
        }
    }
    let mut area2 = 0.0;
    for index in 0..4 {
        let (a, b) = (points[index], points[(index + 1) % 4]);
        area2 += a.x * b.y - b.x * a.y;
    }
    (area2 != 0.0).then(|| {
        let sign = if area2 > 0.0 { 1.0 } else { -1.0 };
        (Rect::new(min_x, min_y, max_x, max_y), sign)
    })
}

/// Las cuatro tiras de un trazo de rectángulo con unión en inglete.
fn stroke_rects(
    scene: &Scene,
    path: PathId,
    to_node: MatrixId,
    style: StrokeId,
) -> Option<Vec<Rect>> {
    let matrix = scene.matrices.get(to_node.index())?;
    matrix.invert()?;
    if !(matrix.b == 0.0 && matrix.c == 0.0) && !(matrix.a == 0.0 && matrix.d == 0.0) {
        return None;
    }
    let style = scene.strokes.get(style.index())?;
    if !style.width.is_finite()
        || style.width <= 0.0
        || style.join != LineJoin::Miter
        || !style.dash.is_empty()
        || !style.miter_limit.is_finite()
        || style.miter_limit < std::f64::consts::SQRT_2 - 1e-9
    {
        return None;
    }
    let polygons = rect_polygons(scene, path)?;
    let [polygon] = polygons.as_slice() else {
        return None;
    };
    // Un trazo abierto no pinta el cuarto lado y acaba en extremos, no en
    // ingletes: eso no son cuatro tiras.
    let closed = scene
        .paths
        .get(path)?
        .segments()
        .any(|s| matches!(s, Segment::Close));
    if !closed {
        return None;
    }
    let (rect, _) = axis_rect(polygon)?;
    let half = style.width * 0.5;
    let grown = Rect::new(
        rect.x0() - half,
        rect.y0() - half,
        rect.x1() + half,
        rect.y1() + half,
    );
    let outer = bounds(&grown, matrix)?;
    let inner = Rect::new(
        rect.x0() + half,
        rect.y0() + half,
        rect.x1() - half,
        rect.y1() - half,
    );
    if inner.width() <= 0.0 || inner.height() <= 0.0 || rect.width() <= style.width {
        return Some(vec![outer]);
    }
    Some(strips(outer, bounds(&inner, matrix)?))
}

fn bounds(rect: &Rect, matrix: &Matrix) -> Option<Rect> {
    let out = rect.transform_bbox(matrix);
    (out.width().is_finite() && out.height().is_finite()).then_some(out)
}

fn strips(outer: Rect, inner: Rect) -> Vec<Rect> {
    let mut out = Vec::with_capacity(4);
    if inner.y0() > outer.y0() {
        out.push(Rect::new(outer.x0(), outer.y0(), outer.x1(), inner.y0()));
    }
    if outer.y1() > inner.y1() {
        out.push(Rect::new(outer.x0(), inner.y1(), outer.x1(), outer.y1()));
    }
    if inner.x0() > outer.x0() {
        out.push(Rect::new(outer.x0(), inner.y0(), inner.x0(), inner.y1()));
    }
    if outer.x1() > inner.x1() {
        out.push(Rect::new(inner.x1(), inner.y0(), outer.x1(), inner.y1()));
    }
    out
}
