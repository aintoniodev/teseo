//! Mosaicos de mosaicos anidados varios niveles.
//!
//! Reconoce una escena con un mosaico exterior cuyas celdas se llenan con
//! rectángulos lisos, trazos de rectángulo y mosaicos hijos. Cada celda se
//! compila a una cuadrícula de casillas con la capa superior ya resuelta, se
//! le calcula el color medio exacto y se evalúa un píxel bajando por los
//! niveles con el origen flotante. Si el periodo exterior es entero en
//! píxeles, se calcula una sola celda y se copia.

mod area;
mod compile;
mod green;
mod raster;
#[cfg(test)]
mod tests;

use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::scene::{FillRule, Scene};
use crate::view::View;

/// Lado equivalente de celda por debajo del cual vale el color medio.
const MEAN_CELL_SIDE: f64 = 0.12;
const MEAN_CELL_AREA: f64 = MEAN_CELL_SIDE * MEAN_CELL_SIDE;
const LUT_BINS: usize = 128;
const SAMPLE_SIDE: usize = 4;
const SAMPLE_OFFSETS: [f64; 4] = [0.125, 0.375, 0.625, 0.875];
const SHALLOW_DEPTH: usize = 16;
const MAX_DEPTH: usize = 256;
const WHITE: [f32; 3] = [1.0, 1.0, 1.0];

/// Rectángulo alineado con los ejes con el signo de su bobinado.
#[derive(Clone, Copy)]
pub(super) struct OrientedRect {
    pub rect: Rect,
    pub sign: f64,
}

/// Región de una capa en coordenadas de la celda o de la raíz.
#[derive(Clone)]
pub(super) struct Coverage {
    pub rects: Vec<OrientedRect>,
    pub rule: FillRule,
}

impl Coverage {
    #[inline]
    pub(super) fn contains(&self, x: f64, y: f64) -> bool {
        match self.rule {
            FillRule::NonZero => {
                let mut winding = 0.0;
                for item in &self.rects {
                    if item.rect.contains(Point::new(x, y)) {
                        winding += item.sign;
                    }
                }
                winding != 0.0
            }
            FillRule::EvenOdd => {
                let mut hits = 0usize;
                for item in &self.rects {
                    if item.rect.contains(Point::new(x, y)) {
                        hits += 1;
                    }
                }
                !hits.is_multiple_of(2)
            }
        }
    }
}

/// Geometría de repetición de un mosaico.
#[derive(Clone, Copy)]
pub(super) struct TilingGeom {
    pub bbox: Rect,
    pub x_step: f64,
    pub y_step: f64,
    pub(super) inv_x_step: f64,
    pub(super) inv_y_step: f64,
    pub(super) periodic: bool,
}

impl TilingGeom {
    pub(super) fn new(bbox: Rect, x_step: f64, y_step: f64) -> Self {
        Self {
            bbox,
            x_step,
            y_step,
            inv_x_step: 1.0 / x_step,
            inv_y_step: 1.0 / y_step,
            periodic: close(x_step, bbox.width()) && close(y_step, bbox.height()),
        }
    }

    #[inline(always)]
    fn tile_local_x(&self, point: f64) -> Option<(f64, f64)> {
        tile_local(
            point,
            self.bbox.x0(),
            self.bbox.x1(),
            self.x_step,
            self.inv_x_step,
        )
    }

    #[inline(always)]
    fn tile_local_y(&self, point: f64) -> Option<(f64, f64)> {
        tile_local(
            point,
            self.bbox.y0(),
            self.bbox.y1(),
            self.y_step,
            self.inv_y_step,
        )
    }

    pub(super) fn area(&self) -> f64 {
        self.bbox.width() * self.bbox.height()
    }

    fn tiles_fully(&self) -> bool {
        close(self.x_step, self.bbox.width()) && close(self.y_step, self.bbox.height())
    }

    fn coverage_fraction(&self) -> f64 {
        ((self.bbox.width() / self.x_step) * (self.bbox.height() / self.y_step)).clamp(0.0, 1.0)
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-12 * (1.0 + a.abs() + b.abs())
}

#[inline(always)]
fn tile_local(point: f64, b0: f64, b1: f64, step: f64, inv_step: f64) -> Option<(f64, f64)> {
    let tile = ((point - b0) * inv_step).floor();
    if !tile.is_finite() {
        return None;
    }
    let offset = if tile == 0.0 { 0.0 } else { tile * step };
    let local = if tile == 0.0 { point } else { point - offset };
    if local < b0 || local > b1 {
        return None;
    }
    Some((tile, local))
}

/// Referencia a un mosaico hijo y a su celda compilada.
#[derive(Clone, Copy)]
pub(super) struct ChildRef {
    pub cell: u32,
    pub forward: Matrix,
    pub inv: Matrix,
    pub det_abs: f64,
    pub inv_det_abs: f64,
    pub geom: TilingGeom,
}

/// Descomposición compacta de una celda en fondo y correcciones superpuestas.
pub(super) struct Compact {
    pub base: Vec<(Rect, [f32; 3])>,
    pub overlays: Vec<(Rect, [f32; 3])>,
    pub children: Vec<(u32, u32)>,
}

/// Entrada de una pila de capas dentro de una casilla.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum StackEntry {
    Solid([f32; 3]),
    Child(u32),
}

/// Rectángulo de la partición visible de una celda con su casilla.
#[derive(Clone, Copy)]
pub(super) struct VisRect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub slot: Slot,
}

/// Contenido resuelto de una casilla de la cuadrícula.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Slot {
    Empty,
    Solid([f32; 3]),
    Child(u32),
    Stack(u32),
}

/// Prefijo y color de una casilla plana, con un cuarto canal de relleno.
#[derive(Clone, Copy)]
pub(super) struct FlatCell {
    pub prefix: [f64; 4],
    pub color: [f64; 4],
}

/// Coeficientes para integrar un mosaico plano periódico por bandas.
pub(super) struct FlatBand {
    pub c2: Vec<[f64; 3]>,
    pub c1: Vec<[f64; 3]>,
    pub c0: Vec<[f64; 3]>,
    pub q: Vec<[f64; 3]>,
    pub s: Vec<[f64; 3]>,
    pub x0: f64,
    pub y0: f64,
    pub step_x: f64,
    pub step_y: f64,
    pub inv_step_x: f64,
    pub inv_step_y: f64,
    pub lut_scale_x: f64,
    pub lut_scale_y: f64,
    pub table_scale: f64,
    pub usable: bool,
    pub big: Vec<[f32; 4]>,
    pub big_stride: usize,
    pub window_max: f64,
    pub max_color: f64,
}

/// Celda compilada de un mosaico.
pub(super) struct Cell {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    pub x_lut: Vec<u16>,
    pub y_lut: Vec<u16>,
    pub x_inv_span: f64,
    pub y_inv_span: f64,
    pub slots: Vec<Slot>,
    pub slot_rect: Vec<u16>,
    pub rects: Vec<VisRect>,
    pub compact: Option<Compact>,
    pub children: Vec<ChildRef>,
    pub stacks: Vec<Vec<StackEntry>>,
    pub flat_colors: Vec<[f64; 3]>,
    pub flat_prefix: Vec<[f64; 3]>,
    pub flat_cell: Vec<FlatCell>,
    pub flat_run: Vec<[f64; 4]>,
    pub flat_band: std::sync::OnceLock<FlatBand>,
    pub flat_ok: bool,
    pub flat_max_scale: f64,
    pub phase_max_scale: f64,
    pub phases: [std::sync::OnceLock<green::PhaseTable>; 8],
    pub mean_scale: f64,
    pub mean: [f32; 3],
    pub coverage: f64,
    pub opaque: bool,
    pub area: f64,
}

impl Cell {
    #[inline(always)]
    pub(super) fn x_index(&self, value: f64) -> Option<usize> {
        grid_index(&self.xs, &self.x_lut, self.x_inv_span, value)
    }

    #[inline(always)]
    pub(super) fn y_index(&self, value: f64) -> Option<usize> {
        grid_index(&self.ys, &self.y_lut, self.y_inv_span, value)
    }

    #[inline(always)]
    pub(super) fn x_index_inside(&self, value: f64) -> usize {
        grid_index_inside(&self.xs, &self.x_lut, self.x_inv_span, value)
    }

    #[inline(always)]
    pub(super) fn y_index_inside(&self, value: f64) -> usize {
        grid_index_inside(&self.ys, &self.y_lut, self.y_inv_span, value)
    }
}

/// Capa de la raíz: forma y color, o forma con el mosaico exterior.
pub(super) struct RootLayer {
    pub coverage: Coverage,
    pub solid: Option<[f32; 3]>,
}

/// Mosaico exterior de la página.
pub(super) struct RootTiling {
    pub cell: u32,
    pub geom: TilingGeom,
    pub to_device: Matrix,
    pub area_scale: f64,
}

/// Todo lo necesario para evaluar la página.
pub(super) struct Root {
    pub layers: Vec<RootLayer>,
    pub tiling_layer: usize,
    pub tiling: RootTiling,
    pub pattern_map: DeviceMap,
    pub node_map: DeviceMap,
    pub fast: bool,
}

/// Mapa afín de dispositivo a patrón conservando el origen flotante.
#[derive(Clone, Copy)]
pub(super) struct DeviceMap {
    /// Parte lineal: `p = linear * (dispositivo - origen)`.
    pub linear: Matrix,
    pub origin: Point,
}

impl DeviceMap {
    pub(super) fn from_to_device(to_device: &Matrix) -> Option<Self> {
        let inv = to_device.invert()?;
        Some(Self {
            linear: Matrix::new(inv.a, inv.b, inv.c, inv.d, 0.0, 0.0),
            origin: Point::new(to_device.e, to_device.f),
        })
    }

    #[inline(always)]
    fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        let dx = x - self.origin.x;
        let dy = y - self.origin.y;
        (
            self.linear.a * dx + self.linear.c * dy,
            self.linear.b * dx + self.linear.d * dy,
        )
    }

    fn descend(&self, child: &ChildRef, offset: Point) -> Option<Self> {
        let inv = child.inv;
        let inv_linear = Matrix::new(inv.a, inv.b, inv.c, inv.d, 0.0, 0.0);
        let linear = self.linear.then(inv_linear);
        let constant = inv.apply(Point::new(-offset.x, -offset.y));
        let origin = if constant.x == 0.0 && constant.y == 0.0 {
            self.origin
        } else {
            let inverse = linear.invert()?;
            self.origin - inverse.apply_vector(constant)
        };
        Some(Self { linear, origin })
    }
}

/// Periodo entero del mosaico exterior en píxeles.
#[derive(Clone, Copy)]
pub(super) struct Period {
    pub x: u32,
    pub y: u32,
}

/// Mosaico anidado reconocido, listo para dibujar.
pub struct Nest {
    width: u32,
    height: u32,
    cells: Vec<Cell>,
    root: Root,
    period: Option<Period>,
    mean_area: f64,
    simple: bool,
}

/// Estado de partida tras saltar el túnel de hijos únicos.
#[derive(Clone, Copy)]
struct Start {
    cell: u32,
    geom: TilingGeom,
    area: f64,
    map: DeviceMap,
}

/// Reconoce un mosaico anidado en la escena. Devuelve `None` si algo no encaja.
pub fn recognize(scene: &Scene, view: &View) -> Option<Nest> {
    compile::build_nest(scene, view)
}

impl Nest {
    /// Dibuja el mosaico reconocido sobre la vista guardada.
    pub fn render(&self) -> Image {
        let width = self.width as usize;
        let height = self.height as usize;
        if width == 0 || height == 0 {
            return Image {
                width: self.width,
                height: self.height,
                rgb: Vec::new(),
            };
        }
        if self.simple && self.root.fast {
            if std::env::var_os("TESEO_NO_RASTER").is_none() {
                if let Some(period) = self.period {
                    return self.render_periodic_green(period);
                }
                let start = self.start_state();
                return self.render_full_green(&start);
            }
            return self.render_raster();
        }
        if let Some(period) = self.period {
            return self.render_periodic(period);
        }
        let start = self.start_state();
        self.render_full(&start)
    }

    fn render_full_green(&self, start: &Start) -> Image {
        let width = self.width as usize;
        let height = self.height as usize;
        let threads = pool::thread_count();
        let chunk = height.div_ceil(threads.saturating_mul(8).max(1)).max(1);
        let linear = start.map.linear;
        let origin = start.map.origin;
        let quad_area = (linear.a * linear.d - linear.b * linear.c).abs();
        let use_phase = width * height > 65_536;
        let fills = if use_phase {
            let t = std::time::Instant::now();
            let out = self.row_fills(start, quad_area);
            if std::env::var_os("TESEO_FILL_STATS").is_some() {
                eprintln!("row_fills {:.3} ms", t.elapsed().as_secs_f64() * 1000.0);
            }
            out
        } else {
            Vec::new()
        };
        if std::env::var_os("TESEO_FILL_STATS").is_some() {
            let filled: usize = fills
                .iter()
                .map(|r| r.iter().map(|seg| seg.end - seg.start).sum::<usize>())
                .sum();
            eprintln!("fills={} exact={}", filled, width * height - filled);
        }
        let debug_fills = std::env::var_os("TESEO_FILL_DEBUG").is_some();
        let parts = std::sync::Mutex::new(Vec::new());
        pool::parallel_chunks(height, chunk, |_worker, rows| {
            let mut local = Vec::with_capacity((rows.end - rows.start) * width * 3);
            let mut scratch = green::Scratch::default();
            scratch.approx = true;
            scratch.use_phase = use_phase;
            for row in rows.clone() {
                let dy = row as f64 - origin.y;
                let dx = -origin.x;
                let mut px = linear.a * dx + linear.c * dy;
                let mut py = linear.b * dx + linear.d * dy;
                let segments = &fills[row];
                let mut next_fill = 0usize;
                let mut col = 0usize;
                while col < width {
                    if next_fill < segments.len() {
                        let seg = &segments[next_fill];
                        if col < seg.start {
                            let quad = [
                                (px, py),
                                (px + linear.a, py + linear.b),
                                (px + linear.a + linear.c, py + linear.b + linear.d),
                                (px + linear.c, py + linear.d),
                            ];
                            let rgb =
                                self.pixel_area_green_quad(start, quad, quad_area, &mut scratch);
                            local.extend_from_slice(&rgb);
                            px += linear.a;
                            py += linear.b;
                            col += 1;
                            continue;
                        }
                        if col == seg.start {
                            let run = seg.end - seg.start;
                            local.reserve(run * 3);
                            if seg.phase {
                                for offset in 0..run {
                                    let rgb =
                                        self.fill_segment_pixel(seg, col + offset, row, &mut scratch);
                                    local.extend_from_slice(&rgb);
                                }
                            } else {
                                for offset in 0..run {
                                    local.extend_from_slice(&seg.solid);
                                    if debug_fills {
                                        let qx = px + linear.a * offset as f64;
                                        let qy = py + linear.b * offset as f64;
                                        let quad = [
                                            (qx, qy),
                                            (qx + linear.a, qy + linear.b),
                                            (qx + linear.a + linear.c, qy + linear.b + linear.d),
                                            (qx + linear.c, qy + linear.d),
                                        ];
                                        let mut s2 = green::Scratch::default();
                                        s2.approx = true;
                                        let exact = self.pixel_area_green_quad(
                                            start, quad, quad_area, &mut s2,
                                        );
                                        if exact != seg.solid {
                                            eprintln!(
                                                "solid ({},{}) fill {:?} exact {:?} area {}",
                                                col + offset,
                                                row,
                                                seg.solid,
                                                exact,
                                                quad_area
                                            );
                                        }
                                    }
                                }
                            }
                            px += linear.a * run as f64;
                            py += linear.b * run as f64;
                            col = seg.end;
                            next_fill += 1;
                            continue;
                        }
                        next_fill += 1;
                        continue;
                    }
                    let quad = [
                        (px, py),
                        (px + linear.a, py + linear.b),
                        (px + linear.a + linear.c, py + linear.b + linear.d),
                        (px + linear.c, py + linear.d),
                    ];
                    let rgb = self.pixel_area_green_quad(start, quad, quad_area, &mut scratch);
                    local.extend_from_slice(&rgb);
                    px += linear.a;
                    py += linear.b;
                    col += 1;
                }
            }
            parts.lock().unwrap().push((rows.start, local));
        });
        let mut parts = parts.into_inner().unwrap();
        parts.sort_unstable_by_key(|(start, _)| *start);
        let mut rgb = Vec::with_capacity(width * height * 3);
        for (_, part) in parts {
            rgb.extend_from_slice(&part);
        }
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }

    fn render_periodic_green(&self, period: Period) -> Image {
        let bx = period.x as usize;
        let by = period.y as usize;
        let width = self.width as usize;
        let height = self.height as usize;
        let start = self.start_state();
        let threads = pool::thread_count();
        let chunk = by.div_ceil(threads.max(1)).max(1);
        let linear = start.map.linear;
        let origin = start.map.origin;
        let quad_area = (linear.a * linear.d - linear.b * linear.c).abs();
        let parts = std::sync::Mutex::new(Vec::new());
        pool::parallel_chunks(by, chunk, |_worker, rows| {
            let mut local = Vec::with_capacity((rows.end - rows.start) * bx * 3);
            let mut scratch = green::Scratch::default();
            scratch.approx = true;
            scratch.use_phase = bx * by > 65_536;
            for row in rows.clone() {
                let dy = row as f64 - origin.y;
                let dx = -origin.x;
                let mut px = linear.a * dx + linear.c * dy;
                let mut py = linear.b * dx + linear.d * dy;
                for _ in 0..bx {
                    let quad = [
                        (px, py),
                        (px + linear.a, py + linear.b),
                        (px + linear.a + linear.c, py + linear.b + linear.d),
                        (px + linear.c, py + linear.d),
                    ];
                    let rgb = self.pixel_area_green_quad(&start, quad, quad_area, &mut scratch);
                    local.extend_from_slice(&rgb);
                    px += linear.a;
                    py += linear.b;
                }
            }
            parts.lock().unwrap().push((rows.start, local));
        });
        let mut parts = parts.into_inner().unwrap();
        parts.sort_unstable_by_key(|(start, _)| *start);
        let mut block = Vec::with_capacity(bx * by * 3);
        for (_, part) in parts {
            block.extend_from_slice(&part);
        }
        let mut rgb = vec![0u8; width * height * 3];
        for row in 0..height {
            let src_row = &block[(row % by) * bx * 3..(row % by + 1) * bx * 3];
            let dst = &mut rgb[row * width * 3..(row + 1) * width * 3];
            fill_periodic_row(dst, src_row);
        }
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }

    fn start_state(&self) -> Start {
        let mut start = Start {
            cell: self.root.tiling.cell,
            geom: self.root.tiling.geom,
            area: self.root.tiling.area_scale,
            map: self.root.pattern_map,
        };
        if !self.root.fast {
            return start;
        }
        let width = f64::from(self.width);
        let height = f64::from(self.height);
        let corners = [(0.0, 0.0), (width, 0.0), (width, height), (0.0, height)];
        let limit = self.cells.len() + 1;
        for _ in 0..limit {
            let Some(next) = self.tunnel_step(&start, &corners) else {
                break;
            };
            start = next;
        }
        start
    }

    fn tunnel_step(&self, start: &Start, corners: &[(f64, f64); 4]) -> Option<Start> {
        let cell = self.cells.get(start.cell as usize)?;
        let geom = start.geom;
        let mut mapped = [(0.0, 0.0); 4];
        for (slot, &(x, y)) in mapped.iter_mut().zip(corners.iter()) {
            *slot = start.map.apply(x, y);
        }
        let (ox, oy, local) = tile_region(&mapped, &geom)?;
        let min_x = local.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = local.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let min_y = local.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = local.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        let index = uniform_child(cell, min_x, max_x, min_y, max_y)?;
        let child = cell.children.get(index as usize)?;
        let map = start.map.descend(child, Point::new(ox, oy))?;
        Some(Start {
            cell: child.cell,
            geom: child.geom,
            area: start.area * child.det_abs,
            map,
        })
    }

    fn render_full(&self, start: &Start) -> Image {
        let width = self.width as usize;
        let height = self.height as usize;
        let output = std::sync::Mutex::new(vec![0u8; width * height * 3]);
        let threads = pool::thread_count();
        let chunk = height.div_ceil(threads.saturating_mul(8).max(1)).max(1);
        pool::parallel_chunks(height, chunk, |_worker, rows| {
            let mut local = Vec::with_capacity((rows.end - rows.start) * width * 3);
            for row in rows.clone() {
                for col in 0..width {
                    let rgb = if self.root.fast {
                        self.pixel_area(start, col as u32, row as u32)
                    } else {
                        self.pixel_general(col as u32, row as u32)
                    };
                    local.extend_from_slice(&rgb);
                }
            }
            let start_byte = rows.start * width * 3;
            output.lock().unwrap()[start_byte..start_byte + local.len()].copy_from_slice(&local);
        });
        Image {
            width: self.width,
            height: self.height,
            rgb: output.into_inner().unwrap(),
        }
    }

    fn render_periodic(&self, period: Period) -> Image {
        let bx = period.x as usize;
        let by = period.y as usize;
        let width = self.width as usize;
        let height = self.height as usize;
        let start = self.start_state();
        let block = std::sync::Mutex::new(vec![0u8; bx * by * 3]);
        let threads = pool::thread_count();
        let chunk = by.div_ceil(threads.max(1)).max(1);
        pool::parallel_chunks(by, chunk, |_worker, rows| {
            let mut local = Vec::with_capacity((rows.end - rows.start) * bx * 3);
            for row in rows.clone() {
                for col in 0..bx {
                    let rgb = self.pixel_area(&start, col as u32, row as u32);
                    local.extend_from_slice(&rgb);
                }
            }
            let offset = rows.start * bx * 3;
            block.lock().unwrap()[offset..offset + local.len()].copy_from_slice(&local);
        });
        let block = block.into_inner().unwrap();
        let mut rgb = vec![0u8; width * height * 3];
        for row in 0..height {
            let src_row = &block[(row % by) * bx * 3..(row % by + 1) * bx * 3];
            let dst = &mut rgb[row * width * 3..(row + 1) * width * 3];
            fill_periodic_row(dst, src_row);
        }
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }

    fn pixel_general(&self, col: u32, row: u32) -> [u8; 3] {
        let mut sums = [0.0f64; 3];
        for &oy in &SAMPLE_OFFSETS {
            let y = f64::from(row) + oy;
            for &ox in &SAMPLE_OFFSETS {
                let x = f64::from(col) + ox;
                let color = self.sample_root(x, y);
                sums[0] += f64::from(color[0]);
                sums[1] += f64::from(color[1]);
                sums[2] += f64::from(color[2]);
            }
        }
        let scale = 1.0 / (SAMPLE_SIDE * SAMPLE_SIDE) as f64;
        average_to_rgb([sums[0] * scale, sums[1] * scale, sums[2] * scale])
    }

    fn sample_root(&self, x: f64, y: f64) -> [f32; 3] {
        let (nx, ny) = self.root.node_map.apply(x, y);
        let (px, py) = self.root.pattern_map.apply(x, y);
        let mut color = WHITE;
        for (index, layer) in self.root.layers.iter().enumerate() {
            if !layer.coverage.contains(nx, ny) {
                continue;
            }
            if let Some(solid) = layer.solid {
                color = solid;
            } else if index == self.root.tiling_layer {
                let tiling = &self.root.tiling;
                if let Some(value) =
                    self.eval_cell(tiling.cell, tiling.geom, px, py, tiling.area_scale)
                {
                    color = value;
                }
            }
        }
        color
    }

    fn eval_cell(
        &self,
        cell_id: u32,
        geom: TilingGeom,
        px: f64,
        py: f64,
        area_scale: f64,
    ) -> Option<[f32; 3]> {
        self.eval_from(cell_id, geom, None, px, py, area_scale)
    }

    #[inline(always)]
    fn eval_from(
        &self,
        mut cell_id: u32,
        mut geom: TilingGeom,
        mut local: Option<(f64, f64)>,
        mut px: f64,
        mut py: f64,
        mut area_scale: f64,
    ) -> Option<[f32; 3]> {
        loop {
            let cell = self.cells.get(cell_id as usize)?;
            if cell.opaque && area_scale * cell.area < self.mean_area {
                return Some(cell.mean);
            }
            let (qx, qy) = match local.take() {
                Some(point) => point,
                None => {
                    let (_, qx) = geom.tile_local_x(px)?;
                    let (_, qy) = geom.tile_local_y(py)?;
                    (qx, qy)
                }
            };
            let ix = cell.x_index(qx)?;
            let iy = cell.y_index(qy)?;
            let nx = cell.xs.len() - 1;
            match *cell.slots.get(iy * nx + ix)? {
                Slot::Empty => return None,
                Slot::Solid(color) => return Some(color),
                Slot::Child(index) => {
                    let child = cell.children.get(index as usize)?;
                    let child_area = area_scale * child.det_abs;
                    let child_cell = self.cells.get(child.cell as usize)?;
                    if child_cell.opaque && child_area * child_cell.area < self.mean_area {
                        return Some(child_cell.mean);
                    }
                    let inv = &child.inv;
                    cell_id = child.cell;
                    geom = child.geom;
                    px = inv.a * qx + inv.c * qy + inv.e;
                    py = inv.b * qx + inv.d * qy + inv.f;
                    area_scale = child_area;
                }
                Slot::Stack(index) => {
                    for entry in cell.stacks.get(index as usize)? {
                        let value = match *entry {
                            StackEntry::Solid(color) => Some(color),
                            StackEntry::Child(child_index) => {
                                let Some(child) = cell.children.get(child_index as usize) else {
                                    continue;
                                };
                                let point = child.inv.apply(Point::new(qx, qy));
                                self.eval_cell(
                                    child.cell,
                                    child.geom,
                                    point.x,
                                    point.y,
                                    area_scale * child.det_abs,
                                )
                            }
                        };
                        if value.is_some() {
                            return value;
                        }
                    }
                    return None;
                }
            }
        }
    }
}

type LocalQuad = [(f64, f64); 4];

/// Comprueba que las cuatro esquinas caen en la misma baldosa y devuelve su desplazamiento y región local.
fn tile_region(mapped: &LocalQuad, geom: &TilingGeom) -> Option<(f64, f64, LocalQuad)> {
    let mut tile = None;
    let mut local = [(0.0, 0.0); 4];
    for (slot, &(px, py)) in local.iter_mut().zip(mapped.iter()) {
        let (tx, qx) = geom.tile_local_x(px)?;
        let (ty, qy) = geom.tile_local_y(py)?;
        match tile {
            None => tile = Some((tx, ty)),
            Some(prev) if prev != (tx, ty) => return None,
            Some(_) => {}
        }
        *slot = (qx, qy);
    }
    let (tx, ty) = tile?;
    let ox = if tx == 0.0 { 0.0 } else { tx * geom.x_step };
    let oy = if ty == 0.0 { 0.0 } else { ty * geom.y_step };
    Some((ox, oy, local))
}

pub(super) fn build_lut(cuts: &[f64]) -> Vec<u16> {
    let first = cuts[0];
    let last = cuts[cuts.len() - 1];
    let span = last - first;
    let intervals = cuts.len() - 1;
    let mut out = Vec::with_capacity(LUT_BINS);
    let mut index = 0usize;
    for bin in 0..LUT_BINS {
        let t = first + (bin as f64 + 0.5) * span / LUT_BINS as f64;
        while index + 1 < intervals && cuts[index + 1] <= t {
            index += 1;
        }
        out.push(index.min(intervals - 1) as u16);
    }
    out
}

pub(super) fn span_inverse(cuts: &[f64]) -> f64 {
    let span = cuts[cuts.len() - 1] - cuts[0];
    if span > 0.0 { 1.0 / span } else { 0.0 }
}

#[inline(always)]
fn grid_index_inside(cuts: &[f64], lut: &[u16], inv_span: f64, value: f64) -> usize {
    let intervals = cuts.len() - 1;
    if intervals <= 1 {
        return 0;
    }
    let scaled = ((value - cuts[0]) * inv_span) * LUT_BINS as f64;
    let bin = if scaled >= LUT_BINS as f64 {
        LUT_BINS - 1
    } else {
        (scaled as usize).min(LUT_BINS - 1)
    };
    let mut index = lut[bin] as usize;
    while index + 1 < cuts.len() && cuts[index + 1] <= value {
        index += 1;
    }
    while index > 0 && cuts[index] > value {
        index -= 1;
    }
    index.min(intervals - 1)
}

fn grid_index(cuts: &[f64], lut: &[u16], inv_span: f64, value: f64) -> Option<usize> {
    let first = *cuts.first()?;
    let last = *cuts.last()?;
    if value < first || value > last {
        return None;
    }
    let intervals = cuts.len() - 1;
    if intervals <= 1 {
        return Some(0);
    }
    let scaled = ((value - first) * inv_span) * LUT_BINS as f64;
    let bin = if scaled >= LUT_BINS as f64 {
        LUT_BINS - 1
    } else {
        (scaled as usize).min(LUT_BINS - 1)
    };
    let mut index = lut[bin] as usize;
    while index + 1 < cuts.len() && cuts[index + 1] <= value {
        index += 1;
    }
    while index > 0 && cuts[index] > value {
        index -= 1;
    }
    Some(index.min(intervals - 1))
}

fn uniform_child(cell: &Cell, min_x: f64, max_x: f64, min_y: f64, max_y: f64) -> Option<u32> {
    let ix0 = cell.x_index(min_x)?;
    let ix1 = cell.x_index(max_x)?;
    let iy0 = cell.y_index(min_y)?;
    let iy1 = cell.y_index(max_y)?;
    let nx = cell.xs.len() - 1;
    let first = *cell.slots.get(iy0 * nx + ix0)?;
    let Slot::Child(index) = first else {
        return None;
    };
    for iy in iy0..=iy1 {
        for ix in ix0..=ix1 {
            if cell.slots.get(iy * nx + ix) != Some(&first) {
                return None;
            }
        }
    }
    Some(index)
}

fn fill_periodic_row(dst: &mut [u8], src: &[u8]) {
    if src.is_empty() || dst.len() < src.len() {
        return;
    }
    dst[..src.len()].copy_from_slice(src);
    let mut filled = src.len();
    while filled < dst.len() {
        let take = (dst.len() - filled).min(filled);
        dst.copy_within(0..take, filled);
        filled += take;
    }
}

fn average_to_rgb(color: [f64; 3]) -> [u8; 3] {
    [to_byte(color[0]), to_byte(color[1]), to_byte(color[2])]
}

fn to_byte(value: f64) -> u8 {
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

