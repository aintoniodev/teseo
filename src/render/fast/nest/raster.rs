//! Textura de una celda, en sumas por filas.
//!
//! Cada celda se dibuja una vez en `SIDE × HEIGHT` téxeles exactos (los hijos,
//! desde su propia textura) y se guardan las sumas acumuladas de cada fila. La
//! media sobre una huella convexa es entonces, fila a fila, una resta: ya no
//! depende de cuántas piezas ni de cuántas celdas hijas cubra.
//!
//! La idea de la textura de celda con un número entero de téxeles es la de
//! Galgo y PDFinitivo (MIT).

use super::area::{MAX_VERTICES, Polygon};
use super::model::{Cell, Piece, Slot};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Téxeles a lo ancho de la textura de una celda, filas del nivel más fino y
/// filas del más reducido.
const SIDE: usize = 128;
const HEIGHT: usize = 64;
const SMALLEST: usize = 16;
/// Filas, y vueltas a lo ancho de la celda, que recorre como mucho una huella:
/// una /Matrix muy anisótropa conserva el área y la alarga millones de filas.
const MAX_ROWS: f32 = 1024.0;
const MAX_TURNS: f32 = 64.0;
/// Filas por debajo de las cuales la textura emborrona una huella aplastada.
const MIN_ROWS: f32 = 2.0;
/// Téxeles por lado de huella, como poco, del nivel que la resuelve.
const TEXELS: f64 = 6.0;
/// Huella, en fracción de celda (lado del cuadrado de igual área), desde la
/// que la textura la resuelve: 16 téxeles.
pub(super) const MIN_SPAN: f64 = 1.0 / 8.0;
/// Texturas que hace un modelo como mucho: con 230 KiB cada una, 32 MiB. Pasado
/// el tope, las huellas siguen por el recorte de piezas. Un fichero que pida más
/// no garantiza los mismos bytes con distinto número de hilos: depende de cuáles
/// lleguen antes.
pub(super) const BUDGET: usize = 140;
/// Una textura deja de resolver sus hijos antes que un píxel suelto: como si
/// este fuera `DETAIL` veces mayor. Lo que se pierde queda por debajo del téxel.
const DETAIL: f64 = 9.0;
/// Niveles de detalle: huellas de menos de 1/4 de celda de lado, y las demás.
const LEVELS: usize = 2;

/// Texturas de una celda, una por nivel de detalle.
pub(super) struct Rasters {
    levels: [OnceLock<Option<Box<Raster>>>; LEVELS],
    /// Texturas que le quedan al modelo.
    left: Arc<AtomicUsize>,
}

impl Rasters {
    pub fn new(left: Arc<AtomicUsize>) -> Self {
        Self {
            levels: Default::default(),
            left,
        }
    }

    /// La textura para un píxel de área `area`, en unidades de la celda, si
    /// quedaba presupuesto cuando se pidió por primera vez.
    pub fn get(&self, cells: &[Cell], cell: &Cell, area: f64) -> Option<&Raster> {
        let level = usize::from(area >= cell.area / 16.0);
        let raster = self.levels[level].get_or_init(|| {
            let take = |left: usize| left.checked_sub(1);
            self.left
                .try_update(Ordering::Relaxed, Ordering::Relaxed, take)
                .ok()?;
            // El área que decide qué hijos se ven depende solo del nivel: la
            // textura es la misma la pida quien la pida.
            let share = [1.0 / 64.0, 0.25][level];
            Some(Box::new(Raster::new(
                cells,
                cell,
                cell.area * share * DETAIL,
            )))
        });
        raster.as_deref()
    }
}

/// Un nivel de la textura: `height` filas de `SIDE` téxeles en sumas
/// acumuladas; `rows[y * STRIDE + x]` es la de los `x` primeros de la fila `y`.
struct Mip {
    height: usize,
    rows: Vec<[f32; 4]>,
}

const STRIDE: usize = SIDE + 1;

impl Mip {
    fn new(texels: &[[f32; 4]]) -> Self {
        let height = texels.len() / SIDE;
        let mut rows = Vec::with_capacity(height * STRIDE);
        for row in texels.chunks(SIDE) {
            let mut sum = [0.0f32; 4];
            rows.push(sum);
            for texel in row {
                for (total, value) in sum.iter_mut().zip(texel) {
                    *total += value;
                }
                rows.push(sum);
            }
        }
        Self { height, rows }
    }

    /// Suma acumulada de la fila `row` hasta `x` téxeles, con la fila repetida
    /// a ambos lados.
    #[inline(always)]
    fn upto(row: &[[f32; 4]; STRIDE], x: f32) -> [f32; 4] {
        let turns = (x * (1.0 / SIDE as f32)).floor();
        let at = x - turns * SIDE as f32;
        let index = (at as usize).min(SIDE - 1);
        let part = at - index as f32;
        let (low, high, total) = (row[index], row[index + 1], row[SIDE]);
        std::array::from_fn(|k| turns * total[k] + low[k] + part * (high[k] - low[k]))
    }

    /// Color medio de la primera fila entre `from` y `to`. De un tramo de menos
    /// de 1/16 de téxel basta el téxel de su centro: la resta de sumas en `f32`
    /// no lo distinguiría.
    fn across(&self, (from, to): (f32, f32)) -> [f64; 3] {
        let row: &[[f32; 4]; STRIDE] = self.rows.first_chunk().expect("fila entera");
        let wide = to - from;
        if wide < 1.0 / 16.0 {
            let at = (0.5 * (from + to)).rem_euclid(SIDE as f32);
            let index = (at as usize).min(SIDE - 1);
            return std::array::from_fn(|k| f64::from(row[index + 1][k] - row[index][k]));
        }
        let (a, b) = (Self::upto(row, from), Self::upto(row, to));
        std::array::from_fn(|k| f64::from((b[k] - a[k]) / wide))
    }

    /// Color medio sobre el polígono convexo de aristas `edges`, entre las
    /// alturas `y0` y `y1`. `None` si no tiene área.
    fn mean(&self, edges: &[Edge], (y0, y1): (f32, f32)) -> Option<[f64; 3]> {
        let (mut sum, mut weight) = ([0.0f32; 4], 0.0f32);
        let first = y0.floor() as i64;
        let mut index = first.rem_euclid(self.height as i64) as usize;
        for turn in first..y1.ceil() as i64 {
            let row = turn as f32;
            // La fila pesa lo que el polígono cubre de su alto y se mide por el
            // centro de ese tramo.
            let (low, high) = (row.max(y0), (row + 1.0).min(y1));
            let middle = 0.5 * (low + high);
            let (mut from, mut to) = (f32::INFINITY, f32::NEG_INFINITY);
            for edge in edges {
                if middle >= edge.low && middle < edge.high {
                    let x = edge.x + (middle - edge.low) * edge.slope;
                    (from, to) = (from.min(x), to.max(x));
                }
            }
            if to > from {
                let height = high - low;
                let texels = self.rows[index * STRIDE..]
                    .first_chunk()
                    .expect("fila entera");
                let (a, b) = (Self::upto(texels, from), Self::upto(texels, to));
                for k in 0..4 {
                    sum[k] += height * (b[k] - a[k]);
                }
                weight += height * (to - from);
            }
            index = if index + 1 == self.height {
                0
            } else {
                index + 1
            };
        }
        (weight > 0.0).then(|| std::array::from_fn(|k| f64::from(sum[k] / weight)))
    }
}

/// Arista no horizontal de un polígono: cubre las alturas `[low, high)`.
#[derive(Clone, Copy, Default)]
struct Edge {
    low: f32,
    high: f32,
    x: f32,
    slope: f32,
}

/// La textura de una celda y sus reducciones a la mitad de alto.
pub(super) struct Raster {
    mips: Vec<Mip>,
    /// La media de cada columna, en una sola fila: la de las huellas que cruzan
    /// demasiados periodos en vertical.
    profile: Mip,
}

impl Raster {
    fn new(cells: &[Cell], cell: &Cell, area: f64) -> Self {
        let mut texels = vec![[0.0f32; 4]; SIDE * HEIGHT];
        for piece in &cell.pieces {
            paint(cells, cell, area, piece, &mut texels);
        }
        let mut mips = vec![Mip::new(&texels)];
        while texels.len() > SIDE * SMALLEST {
            texels = halve(&texels);
            mips.push(Mip::new(&texels));
        }
        while texels.len() > SIDE {
            texels = halve(&texels);
        }
        let profile = Mip::new(&texels);
        Self { mips, profile }
    }

    /// Color medio de la huella `polygon`, en coordenadas de la celda, que
    /// mide `span` celdas de lado.
    pub fn color(&self, cell: &Cell, polygon: &Polygon, span: f64) -> Option<[f64; 3]> {
        // El nivel más reducido que aún reparte `TEXELS` en la huella.
        let mip = self
            .mips
            .iter()
            .rev()
            .find(|mip| span * mip.height as f64 >= TEXELS)
            .unwrap_or(&self.mips[0]);
        let (sx, sy) = (
            SIDE as f64 * cell.inv_step_x,
            mip.height as f64 * cell.inv_step_y,
        );
        // Relativo a la baldosa del primer vértice: en `f32` basta.
        let (lo_x, lo_y) = (cell.bbox.x0(), cell.bbox.y0());
        let first = polygon.points().first()?;
        let turn_x = ((first.0 - lo_x) * cell.inv_step_x).floor() * cell.step_x + lo_x;
        let turn_y = ((first.1 - lo_y) * cell.inv_step_y).floor() * cell.step_y + lo_y;
        let at = |(x, y): (f64, f64)| (((x - turn_x) * sx) as f32, ((y - turn_y) * sy) as f32);
        let mut edges = [Edge::default(); MAX_VERTICES];
        let mut count = 0;
        let mut span_x = (f32::INFINITY, f32::NEG_INFINITY);
        let mut span_y = (f32::INFINITY, f32::NEG_INFINITY);
        let mut from = at(*polygon.points().last()?);
        for &point in polygon.points() {
            let to = at(point);
            // `min` y `max` se tragan los NaN: se miran aquí.
            if !(to.0.is_finite() && to.1.is_finite()) {
                return None;
            }
            span_x = (span_x.0.min(to.0), span_x.1.max(to.0));
            span_y = (span_y.0.min(to.1), span_y.1.max(to.1));
            if from.1 != to.1 {
                let (a, b) = if from.1 < to.1 {
                    (from, to)
                } else {
                    (to, from)
                };
                edges[count] = Edge {
                    low: a.1,
                    high: b.1,
                    x: a.0,
                    slope: (b.0 - a.0) / (b.1 - a.1),
                };
                count += 1;
            }
            from = to;
        }
        let (wide, tall) = (span_x.1 - span_x.0, span_y.1 - span_y.0);
        if wide > MAX_TURNS * SIDE as f32 || tall < MIN_ROWS {
            return None;
        }
        if tall > MAX_ROWS {
            // Con tantos periodos la altura se promedia sola.
            return Some(self.profile.across(span_x));
        }
        mip.mean(&edges[..count], span_y)
    }
}

/// Media de cada par de filas. Solo se reduce en vertical: a lo ancho una fila
/// cuesta una resta, tenga los téxeles que tenga.
fn halve(texels: &[[f32; 4]]) -> Vec<[f32; 4]> {
    texels
        .chunks_exact(2 * SIDE)
        .flat_map(|pair| {
            let (top, bottom) = pair.split_at(SIDE);
            top.iter()
                .zip(bottom)
                .map(|(a, b)| std::array::from_fn(|c| 0.5 * (a[c] + b[c])))
        })
        .collect()
}

/// Téxeles por unidad de la celda en cada eje.
fn scale(cell: &Cell) -> (f64, f64) {
    (
        SIDE as f64 * cell.inv_step_x,
        HEIGHT as f64 * cell.inv_step_y,
    )
}

/// Pinta la pieza en los téxeles que toca, cada uno por el área que le cubre.
fn paint(cells: &[Cell], cell: &Cell, area: f64, piece: &Piece, texels: &mut [[f32; 4]]) {
    let (sx, sy) = scale(cell);
    let [x0, y0, x1, y1] = piece.rect;
    let (u0, u1) = ((x0 - cell.bbox.x0()) * sx, (x1 - cell.bbox.x0()) * sx);
    let (v0, v1) = ((y0 - cell.bbox.y0()) * sy, (y1 - cell.bbox.y0()) * sy);
    for j in (v0.max(0.0) as usize)..(v1.ceil() as usize).min(HEIGHT) {
        let (low, high) = (v0.max(j as f64), v1.min(j as f64 + 1.0));
        for i in (u0.max(0.0) as usize)..(u1.ceil() as usize).min(SIDE) {
            let (left, right) = (u0.max(i as f64), u1.min(i as f64 + 1.0));
            let cover = (right - left) * (high - low);
            if cover <= 0.0 {
                continue;
            }
            let rect = [
                cell.bbox.x0() + left / sx,
                cell.bbox.y0() + low / sy,
                cell.bbox.x0() + right / sx,
                cell.bbox.y0() + high / sy,
            ];
            let color = slot_color(cells, cell, area, piece.slot, rect);
            for (total, value) in texels[j * SIDE + i].iter_mut().zip(color) {
                *total += (value * cover) as f32;
            }
        }
    }
}

/// Color del contenido `slot` sobre el rectángulo `rect` de la celda.
fn slot_color(cells: &[Cell], cell: &Cell, area: f64, slot: Slot, rect: [f64; 4]) -> [f64; 3] {
    let index = match slot {
        Slot::Solid(color) => return color.map(f64::from),
        Slot::Child(index) => index,
    };
    let child = &cell.children[index as usize];
    if area > child.stop_area {
        return child.mean.map(f64::from);
    }
    let [x0, y0, x1, y1] = rect;
    let inv = &child.inv;
    let mut polygon = Polygon::rectangle([x0, y0, x1, y1]);
    polygon.map(|(x, y)| (inv.a * x + inv.c * y + inv.e, inv.b * x + inv.d * y + inv.f));
    // Un téxel de la madre abarca varios del hijo: su textura basta.
    let below = &cells[child.cell as usize];
    let area = area * child.det_abs;
    let texel = ((x1 - x0) * (y1 - y0) * child.det_abs / below.area).sqrt();
    if texel * SIDE as f64 > 2.0
        && let Some(raster) = below.rasters.get(cells, below, area)
        && let Some(color) = raster.color(below, &polygon, texel)
    {
        return color;
    }
    super::area::Coverage::mean(cells, child.cell, area, &polygon)
}
