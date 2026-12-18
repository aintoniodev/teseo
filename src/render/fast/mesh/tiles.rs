//! Pases por teselas de la aceleración de mallas.
//!
//! El pase base trabaja una tesela de píxeles cada vez: rasteriza la
//! visibilidad de sus esquinas en cada malla, evalúa el programa en ellas,
//! detecta pliegues y escribe los píxeles lisos. El pase de refinado vuelve a
//! las teselas con píxeles marcados y los integra con más muestras. Así los
//! vértices que la visibilidad acaba de leer siguen en la caché al evaluar el
//! color, y no hay búferes de página entera entre fases. El resultado de cada
//! esquina y de cada muestra no depende de la tesela: es el triángulo de mayor
//! índice que la cubre.

use super::accel::{PreparedGeom, SceneGeoms};
use super::geometry::{GeomSpec, RefineScratch, TILE_MAX, tile_side};
use super::program::{
    CShade, CompiledProgram, SampleScratch, evaluate, evaluate_simple, simple_flat,
};
use crate::geom::Point;
use crate::pool;
use std::sync::Mutex;
use std::time::Instant;

/// Salto máximo de celdas de la rejilla entre muestras vecinas de una zona lisa.
const FOLD_CELL_JUMP: u64 = 64;
/// Diferencia máxima, sobre 255, entre las cuatro esquinas de un píxel liso.
const CORNER_COLOR_JUMP: f32 = 24.0;

/// Tesela de píxeles; sus esquinas son `w + 1` por `h + 1`.
#[derive(Clone, Copy)]
struct Tile {
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
}

impl Tile {
    fn corners(self) -> (usize, usize, usize, usize) {
        (self.x0, self.y0, self.w + 1, self.h + 1)
    }

    fn pixels(self) -> (usize, usize, usize, usize) {
        (self.x0, self.y0, self.w, self.h)
    }
}

/// Página de mallas repartida en teselas.
pub(super) struct TilePage<'a> {
    program: &'a CompiledProgram,
    simple: Option<&'a [CShade]>,
    prepared: &'a [PreparedGeom<'a>],
    source: &'a SceneGeoms<'a>,
    /// Celdas por fila y filas de celdas de cada malla.
    cells: Vec<(usize, usize)>,
    width: usize,
    height: usize,
    side: usize,
    tiles_x: usize,
    tiles_y: usize,
}

impl<'a> TilePage<'a> {
    pub(super) fn new(
        program: &'a CompiledProgram,
        geoms: &[GeomSpec],
        prepared: &'a [PreparedGeom<'a>],
        source: &'a SceneGeoms<'a>,
        width: usize,
        height: usize,
    ) -> Self {
        // Las esquinas de una tesela de `side` píxeles caben en una de
        // `TILE_MAX` esquinas, el ancho de las máscaras de bits.
        let side = tile_side().clamp(2, TILE_MAX) - 1;
        Self {
            program,
            simple: simple_flat(program),
            prepared,
            source,
            cells: geoms.iter().map(|g| (g.cols - 1, g.rows - 1)).collect(),
            width,
            height,
            side,
            tiles_x: width.div_ceil(side),
            tiles_y: height.div_ceil(side),
        }
    }

    fn tile(&self, index: usize) -> Tile {
        let x0 = (index % self.tiles_x) * self.side;
        let y0 = (index / self.tiles_x) * self.side;
        Tile {
            x0,
            y0,
            w: self.side.min(self.width - x0),
            h: self.side.min(self.height - y0),
        }
    }

    fn tile_count(&self) -> usize {
        self.tiles_x * self.tiles_y
    }

    #[inline]
    fn eval(
        &self,
        vis: &[Vec<u32>],
        index: usize,
        p: Point,
        scratch: &mut SampleScratch,
    ) -> [f32; 3] {
        match self.simple {
            Some(flat) => evaluate_simple(flat, vis, index, self.source, p, scratch),
            None => evaluate(self.program, vis, index, self.source, p, scratch),
        }
    }

    /// Pase base con refinado de los píxeles marcados con `offsets`.
    /// Devuelve la imagen, los píxeles marcados de cada tesela y qué fracción
    /// del tiempo fue visibilidad, composición y refinado.
    pub(super) fn base_pass(&self, offsets: &[[f32; 2]]) -> (Vec<u8>, Vec<Vec<u32>>, [f64; 3]) {
        let rgb = Mutex::new(vec![0u8; self.width * self.height * 3]);
        let flagged = Mutex::new(vec![Vec::new(); self.tile_count()]);
        let seconds = Mutex::new([0.0f64; 3]);
        let scratches: Vec<Mutex<BaseScratch>> = (0..pool::thread_count())
            .map(|_| {
                Mutex::new(BaseScratch::new(
                    self.prepared.len(),
                    self.program.geom_count,
                ))
            })
            .collect();
        pool::parallel_chunks(self.tile_count(), 1, |worker, range| {
            let mut scratch = scratches[worker].lock().unwrap();
            for index in range {
                let tile = self.tile(index);
                let mut out = self.base_tile(tile, &mut scratch);
                let start = Instant::now();
                if !out.flagged.is_empty() && !offsets.is_empty() {
                    let bytes = self.refine_tile(tile, &out.flagged, offsets, &mut scratch.refine);
                    for (&pixel, color) in out.flagged.iter().zip(bytes) {
                        let (col, row) = (pixel as usize % self.width, pixel as usize / self.width);
                        let at = ((row - tile.y0) * tile.w + col - tile.x0) * 3;
                        out.rgb[at..at + 3].copy_from_slice(&color);
                    }
                }
                out.seconds[2] = start.elapsed().as_secs_f64();
                self.store_rows(tile, &out.rgb, &rgb);
                flagged.lock().unwrap()[index] = out.flagged;
                let mut total = seconds.lock().unwrap();
                for (sum, part) in total.iter_mut().zip(out.seconds) {
                    *sum += part;
                }
            }
        });
        let seconds = seconds.into_inner().unwrap();
        let all: f64 = seconds.iter().sum();
        let shares = if all > 0.0 {
            seconds.map(|s| s / all)
        } else {
            [0.0; 3]
        };
        (
            rgb.into_inner().unwrap(),
            flagged.into_inner().unwrap(),
            shares,
        )
    }

    fn store_rows(&self, tile: Tile, local: &[u8], rgb: &Mutex<Vec<u8>>) {
        let row_bytes = tile.w * 3;
        let mut guard = rgb.lock().unwrap();
        for (k, src) in local.chunks_exact(row_bytes).enumerate() {
            let start = ((tile.y0 + k) * self.width + tile.x0) * 3;
            guard[start..start + row_bytes].copy_from_slice(src);
        }
    }

    fn base_tile(&self, tile: Tile, scratch: &mut BaseScratch) -> TileOut {
        let (cx0, cy0, cw, ch) = tile.corners();
        let size = (self.width, self.height);
        let start = Instant::now();
        for (geom, vis) in self.prepared.iter().zip(scratch.vis.iter_mut()) {
            vis.clear();
            vis.resize(cw * ch, 0);
            geom.rasterize_corners(tile.corners(), size, &mut scratch.stack, vis);
        }
        let visibility = start.elapsed().as_secs_f64();
        let start = Instant::now();
        scratch.colors.clear();
        for row in cy0..cy0 + ch {
            for col in cx0..cx0 + cw {
                let index = scratch.colors.len();
                let p = Point::new(col as f64, row as f64);
                let color = self.eval(&scratch.vis, index, p, &mut scratch.sample);
                scratch.colors.push(color);
            }
        }
        for ((vis, packed), &(cells_x, cells_y)) in scratch
            .vis
            .iter()
            .zip(scratch.packed.iter_mut())
            .zip(self.cells.iter())
        {
            packed.fill(vis, cells_x, cells_y);
        }
        let mut out = TileOut {
            rgb: Vec::with_capacity(tile.w * tile.h * 3),
            flagged: Vec::new(),
            seconds: [visibility, 0.0, 0.0],
        };
        for lr in 0..tile.h {
            self.base_row(tile, lr, scratch, &mut out);
        }
        out.seconds[1] = start.elapsed().as_secs_f64();
        out
    }

    /// Promedia las cuatro esquinas de cada píxel de la fila `lr` de la tesela
    /// y marca los que piden refinado: pliegue, borde o salto de color.
    fn base_row(&self, tile: Tile, lr: usize, scratch: &mut BaseScratch, out: &mut TileOut) {
        let cw = tile.w + 1;
        let fold = FoldView {
            packed: &scratch.packed,
            stride: cw,
            origin: (tile.x0, tile.y0),
            prepared: self.prepared,
        };
        let mut lc = 0usize;
        while lc < tile.w {
            let take = 4.min(tile.w - lc);
            let mask = if take == 4 {
                fold.fold4_mask(lc, lr)
            } else {
                (1u32 << 4) - 1
            };
            for k in 0..take {
                scratch.fold_row[lc + k] =
                    (mask >> k) & 1 != 0 && fold.pixel_is_fold(lc + k, lr, &mut scratch.stack);
            }
            lc += take;
        }
        let colors = &scratch.colors;
        for (lc, &fold) in scratch.fold_row[..tile.w].iter().enumerate() {
            let upper = lr * cw + lc;
            let lower = upper + cw;
            let corners = [
                colors[upper],
                colors[upper + 1],
                colors[lower],
                colors[lower + 1],
            ];
            let mut range = 0.0f32;
            let mut sum = [0.0f32; 3];
            for ch in 0..3 {
                let [v0, v1, v2, v3] = corners.map(|c| c[ch]);
                let hi = v0.max(v1).max(v2).max(v3);
                let lo = v0.min(v1).min(v2).min(v3);
                range = range.max(hi - lo);
                sum[ch] = v0 + v1 + v2 + v3;
            }
            if range * 255.0 > CORNER_COLOR_JUMP || fold {
                out.flagged
                    .push(((tile.y0 + lr) * self.width + tile.x0 + lc) as u32);
            }
            for value in sum {
                let avg = f64::from(value * 0.25);
                out.rgb.push((avg * 255.0).round().clamp(0.0, 255.0) as u8);
            }
        }
    }

    /// Repite el refinado de los píxeles marcados de cada tesela con
    /// `offsets` y lo escribe en `rgb`.
    pub(super) fn refine_pass(&self, flagged: &[Vec<u32>], offsets: &[[f32; 2]], rgb: &mut [u8]) {
        let active: Vec<(usize, &[u32])> = flagged
            .iter()
            .enumerate()
            .filter(|(_, pixels)| !pixels.is_empty())
            .map(|(index, pixels)| (index, &pixels[..]))
            .collect();
        if active.is_empty() || offsets.is_empty() {
            return;
        }
        let rgb = Mutex::new(rgb);
        let scratches: Vec<Mutex<RefineTileScratch>> = (0..pool::thread_count())
            .map(|_| {
                Mutex::new(RefineTileScratch::new(
                    self.prepared.len(),
                    self.program.geom_count,
                ))
            })
            .collect();
        pool::parallel_chunks(active.len(), 1, |worker, range| {
            let mut scratch = scratches[worker].lock().unwrap();
            for &(index, pixels) in &active[range] {
                let bytes = self.refine_tile(self.tile(index), pixels, offsets, &mut scratch);
                let mut guard = rgb.lock().unwrap();
                for (&pixel, color) in pixels.iter().zip(bytes) {
                    let at = pixel as usize * 3;
                    guard[at..at + 3].copy_from_slice(&color);
                }
            }
        });
    }

    fn refine_tile(
        &self,
        tile: Tile,
        pixels: &[u32],
        offsets: &[[f32; 2]],
        scratch: &mut RefineTileScratch,
    ) -> Vec<[u8; 3]> {
        let n = offsets.len();
        for (geom, vis) in self.prepared.iter().zip(scratch.vis.iter_mut()) {
            vis.clear();
            vis.resize(pixels.len() * n, 0);
            geom.refine(
                tile.pixels(),
                self.width,
                pixels,
                offsets,
                &mut scratch.tile,
                vis,
            );
        }
        let inv = 1.0 / n as f64;
        let mut out = Vec::with_capacity(pixels.len());
        for (ordinal, &pixel) in pixels.iter().enumerate() {
            let col = (pixel as usize % self.width) as f64;
            let row = (pixel as usize / self.width) as f64;
            let mut sums = [0.0f64; 3];
            for (k, offset) in offsets.iter().enumerate() {
                let p = Point::new(col + f64::from(offset[0]), row + f64::from(offset[1]));
                let color = self.eval(&scratch.vis, ordinal * n + k, p, &mut scratch.sample);
                for ch in 0..3 {
                    sums[ch] += f64::from(color[ch].clamp(0.0, 1.0)) * 255.0;
                }
            }
            out.push(sums.map(|s| (s * inv).round().clamp(0.0, 255.0) as u8));
        }
        out
    }
}

/// Resultado del pase base en una tesela.
struct TileOut {
    rgb: Vec<u8>,
    flagged: Vec<u32>,
    /// Segundos de visibilidad, composición y refinado.
    seconds: [f64; 3],
}

/// Memoria de un hilo para el pase base.
struct BaseScratch {
    vis: Vec<Vec<u32>>,
    packed: Vec<PackedCells>,
    colors: Vec<[f32; 3]>,
    fold_row: Vec<bool>,
    sample: SampleScratch,
    stack: Vec<(u8, u32)>,
    refine: RefineTileScratch,
}

impl BaseScratch {
    fn new(geoms: usize, geom_count: usize) -> Self {
        Self {
            vis: vec![Vec::new(); geoms],
            packed: (0..geoms).map(|_| PackedCells::U32(Vec::new())).collect(),
            colors: Vec::new(),
            fold_row: vec![false; TILE_MAX],
            sample: SampleScratch::new(geom_count),
            stack: Vec::with_capacity(64),
            refine: RefineTileScratch::new(geoms, geom_count),
        }
    }
}

/// Memoria de un hilo para el pase de refinado.
struct RefineTileScratch {
    vis: Vec<Vec<u32>>,
    tile: RefineScratch,
    sample: SampleScratch,
}

impl RefineTileScratch {
    fn new(geoms: usize, geom_count: usize) -> Self {
        Self {
            vis: vec![Vec::new(); geoms],
            tile: RefineScratch::new(),
            sample: SampleScratch::new(geom_count),
        }
    }
}

/// Celda visible en cada esquina, empaquetada como `(fila, columna)`, o el
/// centinela `MAX` donde no hay malla.
enum PackedCells {
    U32(Vec<u32>),
    U64(Vec<u64>),
}

impl PackedCells {
    fn fill(&mut self, vis: &[u32], cells_x: usize, cells_y: usize) {
        let cell_of = |key: u32| {
            let cell = ((key - 1) / 2) as usize;
            (cell % cells_x, cell / cells_x)
        };
        if cells_x < 0x10000 && cells_y < 0x10000 {
            let mut out = match std::mem::replace(self, Self::U32(Vec::new())) {
                Self::U32(v) => v,
                Self::U64(_) => Vec::new(),
            };
            out.clear();
            out.extend(vis.iter().map(|&key| match key {
                0 => u32::MAX,
                _ => {
                    let (cx, cy) = cell_of(key);
                    ((cy as u32) << 16) | cx as u32
                }
            }));
            *self = Self::U32(out);
        } else {
            let mut out = match std::mem::replace(self, Self::U32(Vec::new())) {
                Self::U64(v) => v,
                Self::U32(_) => Vec::new(),
            };
            out.clear();
            out.extend(vis.iter().map(|&key| match key {
                0 => u64::MAX,
                _ => {
                    let (cx, cy) = cell_of(key);
                    ((cy as u64) << 32) | cx as u64
                }
            }));
            *self = Self::U64(out);
        }
    }
}

/// Lo que necesita la detección de pliegues en una tesela.
struct FoldView<'a> {
    packed: &'a [PackedCells],
    stride: usize,
    origin: (usize, usize),
    prepared: &'a [PreparedGeom<'a>],
}

/// Extensión de celdas `(x, y)` de cuatro esquinas empaquetadas en `u64`.
fn span64(corners: [u64; 4]) -> (u64, u64) {
    let xs = corners.map(|c| c & 0xffff_ffff);
    let ys = corners.map(|c| c >> 32);
    let span = |v: [u64; 4]| v.iter().max().unwrap() - v.iter().min().unwrap();
    (span(xs), span(ys))
}

/// Extensión de celdas `(x, y)` de cuatro esquinas empaquetadas en `u32`.
fn span32(corners: [u32; 4]) -> (u64, u64) {
    let xs = corners.map(|c| c & 0xffff);
    let ys = corners.map(|c| c >> 16);
    let span = |v: [u32; 4]| u64::from(v.iter().max().unwrap() - v.iter().min().unwrap());
    (span(xs), span(ys))
}

impl FoldView<'_> {
    /// Marca de cuatro píxeles seguidos que necesitan la comprobación completa.
    fn fold4_mask(&self, col: usize, row: usize) -> u32 {
        let jump = FOLD_CELL_JUMP;
        let mut mask = 0u32;
        let i00 = row * self.stride + col;
        let (i10, i01) = (i00 + 1, i00 + self.stride);
        let i11 = i01 + 1;
        for cells in self.packed {
            match cells {
                PackedCells::U32(data) => {
                    let quad = |i: usize| [data[i], data[i + 1], data[i + 2], data[i + 3]];
                    let (a, b, c, d) = (quad(i00), quad(i10), quad(i01), quad(i11));
                    mask |= crate::sys::fold4_u32(a, b, c, d, jump as u32);
                }
                PackedCells::U64(data) => {
                    for k in 0..4 {
                        let corners = [data[i00 + k], data[i10 + k], data[i01 + k], data[i11 + k]];
                        if corners.contains(&u64::MAX) {
                            mask |= 1 << k;
                            continue;
                        }
                        let (sx, sy) = span64(corners);
                        if sx > jump || sy > jump {
                            mask |= 1 << k;
                        }
                    }
                }
            }
        }
        mask
    }

    /// Indica si el píxel local `(col, row)` está junto a un pliegue o a un
    /// borde de malla.
    fn pixel_is_fold(&self, col: usize, row: usize, stack: &mut Vec<(u8, u32)>) -> bool {
        let jump = FOLD_CELL_JUMP;
        let i00 = row * self.stride + col;
        let (i10, i01) = (i00 + 1, i00 + self.stride);
        let i11 = i01 + 1;
        let mut needs_touch = false;
        for packed in self.packed {
            let (background, span) = match packed {
                PackedCells::U32(data) => {
                    let corners = [data[i00], data[i10], data[i01], data[i11]];
                    let bg = corners.iter().filter(|&&v| v == u32::MAX).count();
                    (bg, (bg == 0).then(|| span32(corners)))
                }
                PackedCells::U64(data) => {
                    let corners = [data[i00], data[i10], data[i01], data[i11]];
                    let bg = corners.iter().filter(|&&v| v == u64::MAX).count();
                    (bg, (bg == 0).then(|| span64(corners)))
                }
            };
            if background > 0 {
                if background < 4 {
                    return true;
                }
                needs_touch = true;
                continue;
            }
            if let Some((sx, sy)) = span
                && (sx > jump || sy > jump)
            {
                return true;
            }
        }
        let (x, y) = (self.origin.0 + col, self.origin.1 + row);
        needs_touch && self.prepared.iter().any(|g| g.touches_pixel(x, y, stack))
    }
}
