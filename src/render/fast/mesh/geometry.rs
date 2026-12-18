//! Visibilidad de mallas: transformación de vértices a dispositivo y
//! rasterizado de triángulos en búferes de visibilidad por hilo.

use crate::geom::Matrix;
use crate::pool;
use crate::scene::ShadingId;
use crate::shading::MeshVertex;
use std::sync::Mutex;

/// Identificador de malla y matriz de dispositivo que la lleva a píxeles.
#[derive(Clone)]
pub(super) struct GeomSpec {
    pub shading: ShadingId,
    pub device: Matrix,
    pub inv_device: Matrix,
    pub cols: usize,
    pub rows: usize,
}

/// Transforma los vértices de la malla al espacio de dispositivo en `f32`,
/// escribiendo en un vector reutilizado.
pub(super) fn transform_into(
    vertices: &[MeshVertex],
    cols: usize,
    rows: usize,
    matrix: &Matrix,
    out: &mut [[f32; 2]],
) {
    let out = &mut out[..vertices.len()];
    let threads = crate::pool::thread_count().min(rows.max(1)).max(1);
    let chunk_rows = rows.div_ceil(threads).max(1);
    let chunk_vertices = chunk_rows * cols;
    if threads <= 1 || chunk_rows >= rows {
        transform_chunk(out, vertices, matrix);
        return;
    }
    std::thread::scope(|scope| {
        for (dst, src) in out
            .chunks_mut(chunk_vertices)
            .zip(vertices.chunks(chunk_vertices))
        {
            scope.spawn(move || transform_chunk(dst, src, matrix));
        }
    });
}

fn transform_chunk(out: &mut [[f32; 2]], vertices: &[MeshVertex], m: &Matrix) {
    let (a, b, c, d, e, f) = (m.a, m.b, m.c, m.d, m.e, m.f);
    for (dst, vertex) in out.iter_mut().zip(vertices) {
        let x = f64::from(vertex.x);
        let y = f64::from(vertex.y);
        let dx = a * x + c * y + e;
        let dy = b * x + d * y + f;
        *dst = [dx as f32, dy as f32];
    }
}

/// Celdas por bloque base y abanico de la jerarquía lineal de bloques.
const BLOCK_CELLS: usize = 16;
const BLOCK_FAN: usize = 8;
/// Lado máximo de las teselas de pantalla y lado efectivo configurable.
const TILE_MAX: usize = 64;
fn tile_side() -> usize {
    static SIDE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *SIDE.get_or_init(|| {
        std::env::var("TESEO_TILE")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| (1..=TILE_MAX).contains(v))
            .unwrap_or(64)
    })
}

/// Jerarquía sobre rangos contiguos de celdas en orden de índice: el hijo
/// derecho contiene claves mayores que el izquierdo, así que un recorrido
/// derecho-primero visita los triángulos de índice mayor a menor.
pub(super) struct MeshBlocks {
    cols: usize,
    cells_x: usize,
    cells_y: usize,
    levels: Vec<Vec<BBox>>,
}

impl MeshBlocks {
    pub(super) fn build(device: &[[f32; 2]], cols: usize, rows: usize) -> Self {
        let cells_x = cols - 1;
        let cells_y = rows - 1;
        let total = cells_x * cells_y;
        let base_count = total.div_ceil(BLOCK_CELLS);
        let base = Mutex::new(vec![BBox::empty(); base_count]);
        let chunk = base_count.div_ceil(pool::thread_count() * 8).max(1);
        pool::parallel_chunks(base_count, chunk, |_worker, range| {
            let mut local = Vec::with_capacity(range.end - range.start);
            for bi in range.clone() {
                local.push(block_cells_bbox(
                    device,
                    cols,
                    cells_x,
                    bi * BLOCK_CELLS,
                    ((bi + 1) * BLOCK_CELLS).min(total),
                ));
            }
            base.lock().unwrap()[range.start..range.end].copy_from_slice(&local);
        });
        let mut levels = vec![base.into_inner().unwrap()];
        loop {
            let prev = levels.last().unwrap();
            if prev.len() <= 1 {
                break;
            }
            let count = prev.len().div_ceil(BLOCK_FAN);
            let mut next = vec![BBox::empty(); count];
            for (i, slot) in next.iter_mut().enumerate() {
                let start = i * BLOCK_FAN;
                let end = (start + BLOCK_FAN).min(prev.len());
                let mut bbox = BBox::empty();
                for child in &prev[start..end] {
                    bbox.union(child);
                }
                *slot = bbox;
            }
            levels.push(next);
        }
        Self {
            cols,
            cells_x,
            cells_y,
            levels,
        }
    }

    /// Anchura y altura de la caja de toda la malla en dispositivo.
    pub(super) fn root_extent(&self) -> Option<(f64, f64)> {
        let root = *self.levels.last()?.first()?;
        if root.min_x.is_finite() && root.max_x.is_finite() {
            Some((
                f64::from(root.max_x - root.min_x).max(0.0),
                f64::from(root.max_y - root.min_y).max(0.0),
            ))
        } else {
            None
        }
    }

    /// Indica si alguna celda tiene su caja sobre el píxel `(col, row)`.
    pub(super) fn touches_pixel(
        &self,
        device: &[[f32; 2]],
        col: usize,
        row: usize,
        stack: &mut Vec<(u8, u32)>,
    ) -> bool {
        let x0 = col as f32;
        let y0 = row as f32;
        let x1 = (col + 1) as f32;
        let y1 = (row + 1) as f32;
        stack.clear();
        let top = self.levels.len() - 1;
        if !self.levels[top][0].intersects_pixel(x0, y0, x1, y1) {
            return false;
        }
        stack.push((top as u8, 0));
        while let Some((level, idx)) = stack.pop() {
            let level = level as usize;
            let bbox = self.levels[level][idx as usize];
            if !bbox.intersects_pixel(x0, y0, x1, y1) {
                continue;
            }
            if level == 0 {
                let total = self.cells_x * self.cells_y;
                let start = idx as usize * BLOCK_CELLS;
                let end = (start + BLOCK_CELLS).min(total);
                for t in start..end {
                    let cy = t / self.cells_x;
                    let cx = t % self.cells_x;
                    let i00 = cy * self.cols + cx;
                    let v = [
                        device[i00],
                        device[i00 + 1],
                        device[i00 + self.cols],
                        device[i00 + self.cols + 1],
                    ];
                    let min_x = v[0][0].min(v[1][0]).min(v[2][0]).min(v[3][0]);
                    let max_x = v[0][0].max(v[1][0]).max(v[2][0]).max(v[3][0]);
                    let min_y = v[0][1].min(v[1][1]).min(v[2][1]).min(v[3][1]);
                    let max_y = v[0][1].max(v[1][1]).max(v[2][1]).max(v[3][1]);
                    if !min_x.is_finite()
                        || !max_x.is_finite()
                        || !min_y.is_finite()
                        || !max_y.is_finite()
                    {
                        continue;
                    }
                    if max_x >= x0 && min_x < x1 && max_y >= y0 && min_y < y1 {
                        return true;
                    }
                }
                continue;
            }
            let prev_count = self.levels[level - 1].len();
            let start = idx as usize * BLOCK_FAN;
            let end = (start + BLOCK_FAN).min(prev_count);
            for child in start..end {
                stack.push((level as u8 - 1, child as u32));
            }
        }
        false
    }
}

fn block_cells_bbox(
    device: &[[f32; 2]],
    cols: usize,
    cells_x: usize,
    start: usize,
    end: usize,
) -> BBox {
    let mut bbox = BBox::empty();
    if start >= end {
        return bbox;
    }
    let mut cy = start / cells_x;
    let mut cx = start % cells_x;
    let mut t = start;
    while t < end {
        let seg = (end - t).min(cells_x - cx);
        let row0 = cy * cols + cx;
        let row1 = row0 + cols;
        for k in 0..=seg {
            bbox.include(device[row0 + k]);
            bbox.include(device[row1 + k]);
        }
        t += seg;
        cy += 1;
        cx = 0;
    }
    bbox
}

/// Estado de una tesela de esquinas de pantalla.
struct TileState {
    tc0: usize,
    tr0: usize,
    tw: usize,
    th: usize,
    rows: [u64; TILE_MAX],
    remaining: usize,
}

impl TileState {
    fn new(tc0: usize, tr0: usize, tw: usize, th: usize) -> Self {
        let mut rows = [0u64; TILE_MAX];
        let bits = if tw >= 64 { u64::MAX } else { (1u64 << tw) - 1 };
        for row in rows.iter_mut().take(th) {
            *row = bits;
        }
        Self {
            tc0,
            tr0,
            tw,
            th,
            rows,
            remaining: tw * th,
        }
    }

    #[inline]
    fn has_uncovered(&self, bbox: &BBox) -> bool {
        self.has_uncovered_raw(bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y)
    }

    #[inline]
    fn has_uncovered_raw(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> bool {
        let tc1 = (self.tc0 + self.tw - 1) as f32;
        let tr1 = (self.tr0 + self.th - 1) as f32;
        if max_x < self.tc0 as f32 || min_x > tc1 || max_y < self.tr0 as f32 || min_y > tr1 {
            return false;
        }
        let lo = (min_x.ceil() as i64).max(self.tc0 as i64);
        let hi = (max_x.floor() as i64).min(tc1 as i64);
        let rlo = (min_y.ceil() as i64).max(self.tr0 as i64);
        let rhi = (max_y.floor() as i64).min(tr1 as i64);
        if lo > hi || rlo > rhi {
            return false;
        }
        let w = (hi - lo + 1) as u32;
        let mask: u64 = if w >= 64 {
            u64::MAX
        } else {
            ((1u64 << w) - 1) << (lo - self.tc0 as i64)
        };
        let lr0 = (rlo - self.tr0 as i64) as usize;
        let lr1 = (rhi - self.tr0 as i64) as usize;
        for row in &self.rows[lr0..=lr1] {
            if row & mask != 0 {
                return true;
            }
        }
        false
    }
}

/// Rasteriza las esquinas de la rejilla de píxeles en teselas, recorriendo la
/// jerarquía lineal de bloques de índice mayor a menor y anotando cada esquina
/// con el primer triángulo que la cubre.
pub(super) fn rasterize_tiles(
    blocks: &MeshBlocks,
    device: &[[f32; 2]],
    width: usize,
    height: usize,
) -> Vec<u32> {
    let sample_w = width + 1;
    let sample_h = height + 1;
    let tile = tile_side();
    let tile_cols = sample_w.div_ceil(tile);
    let tile_rows = sample_h.div_ceil(tile);
    let out = Mutex::new(vec![0u32; sample_w * sample_h]);
    pool::parallel_chunks(tile_rows, 1, |_worker, rows| {
        let mut stack = Vec::with_capacity(64);
        for tr in rows {
            let tr0 = tr * tile;
            let th = (sample_h - tr0).min(tile);
            let mut local = vec![0u32; th * sample_w];
            for tc in 0..tile_cols {
                let tc0 = tc * tile;
                let tw = (sample_w - tc0).min(tile);
                process_tile(
                    blocks, device, tc0, tr0, tw, th, &mut local, sample_w, width, height,
                    &mut stack,
                );
            }
            let start = tr0 * sample_w;
            out.lock().unwrap()[start..start + local.len()].copy_from_slice(&local);
        }
    });
    out.into_inner().unwrap()
}

#[allow(clippy::too_many_arguments)]
fn process_tile(
    blocks: &MeshBlocks,
    device: &[[f32; 2]],
    tc0: usize,
    tr0: usize,
    tw: usize,
    th: usize,
    vis: &mut [u32],
    sample_w: usize,
    width: usize,
    height: usize,
    stack: &mut Vec<(u8, u32)>,
) {
    let mut state = TileState::new(tc0, tr0, tw, th);
    let mut remaining = state.remaining;
    let top = blocks.levels.len() - 1;
    if !state.has_uncovered(&blocks.levels[top][0]) {
        return;
    }
    stack.clear();
    stack.push((top as u8, 0));
    while let Some((level, idx)) = stack.pop() {
        if remaining == 0 {
            break;
        }
        let level = level as usize;
        let idx = idx as usize;
        if !state.has_uncovered(&blocks.levels[level][idx]) {
            continue;
        }
        if level == 0 {
            let total = blocks.cells_x * blocks.cells_y;
            let start = idx * BLOCK_CELLS;
            let end = (start + BLOCK_CELLS).min(total);
            for t in (start..end).rev() {
                process_cell(
                    blocks,
                    device,
                    t,
                    &mut state,
                    &mut remaining,
                    vis,
                    sample_w,
                    width,
                    height,
                );
                if remaining == 0 {
                    break;
                }
            }
            continue;
        }
        let prev_count = blocks.levels[level - 1].len();
        let start = idx * BLOCK_FAN;
        let end = (start + BLOCK_FAN).min(prev_count);
        for child in start..end {
            stack.push((level as u8 - 1, child as u32));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_cell(
    blocks: &MeshBlocks,
    device: &[[f32; 2]],
    t: usize,
    state: &mut TileState,
    remaining: &mut usize,
    vis: &mut [u32],
    sample_w: usize,
    width: usize,
    height: usize,
) {
    let cells_x = blocks.cells_x;
    let cy = t / cells_x;
    let cx = t % cells_x;
    let cols = blocks.cols;
    let i00 = cy * cols + cx;
    let v00 = device[i00];
    let v10 = device[i00 + 1];
    let v01 = device[i00 + cols];
    let v11 = device[i00 + cols + 1];
    let min_x = v00[0].min(v10[0]).min(v01[0]).min(v11[0]);
    let max_x = v00[0].max(v10[0]).max(v01[0]).max(v11[0]);
    let min_y = v00[1].min(v10[1]).min(v01[1]).min(v11[1]);
    let max_y = v00[1].max(v10[1]).max(v01[1]).max(v11[1]);
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return;
    }
    if !state.has_uncovered_raw(min_x, min_y, max_x, max_y) {
        return;
    }
    let col_lo = (min_x.ceil().max(0.0) as i64).max(state.tc0 as i64);
    let col_hi = (max_x.floor().min(width as f32) as i64).min((state.tc0 + state.tw - 1) as i64);
    let row_lo = (min_y.ceil().max(0.0) as i64).max(state.tr0 as i64);
    let row_hi = (max_y.floor().min(height as f32) as i64).min((state.tr0 + state.th - 1) as i64);
    let (first, ok0) = edge_coeffs(v00, v01, v10);
    let (second, ok1) = edge_coeffs(v01, v10, v11);
    let key0 = (t * 2 + 1) as u32;
    let key1 = key0 + 1;
    for row in row_lo..=row_hi {
        let lr = (row - state.tr0 as i64) as usize;
        let mut bits = state.rows[lr];
        let col0 = col_lo.max(state.tc0 as i64);
        let col1 = col_hi.min((state.tc0 + state.tw - 1) as i64);
        if col0 > col1 {
            continue;
        }
        let mask: u64 = if col1 - col0 + 1 >= 64 {
            u64::MAX
        } else {
            ((1u64 << (col1 - col0 + 1)) - 1) << (col0 - state.tc0 as i64)
        };
        bits &= mask;
        let y = row as f32;
        while bits != 0 {
            let lc = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let col = state.tc0 + lc;
            let x = col as f32;
            let hit1 = hits(&second, ok1, x, y);
            if hit1 || hits(&first, ok0, x, y) {
                vis[lr * sample_w + col] = if hit1 { key1 } else { key0 };
                state.rows[lr] &= !(1u64 << lc);
                *remaining -= 1;
            }
        }
    }
}

#[inline(always)]
fn edge_coeffs(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> ([f32; 9], bool) {
    let (ax, ay) = (a[0], a[1]);
    let (bx, by) = (b[0], b[1]);
    let (cx, cy) = (c[0], c[1]);
    let d = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if d == 0.0 {
        return ([0.0; 9], false);
    }
    let sign = if d > 0.0 { 1.0f32 } else { -1.0f32 };
    let coeffs = [
        (by - cy) * sign,
        (cx - bx) * sign,
        (bx * cy - by * cx) * sign,
        (cy - ay) * sign,
        (ax - cx) * sign,
        (cx * ay - cy * ax) * sign,
        (ay - by) * sign,
        (bx - ax) * sign,
        (ax * by - ay * bx) * sign,
    ];
    (coeffs, true)
}

#[inline(always)]
fn hits(coeffs: &[f32; 9], ok: bool, x: f32, y: f32) -> bool {
    if !ok {
        return false;
    }
    coeffs[0] * x + coeffs[1] * y + coeffs[2] >= 0.0
        && coeffs[3] * x + coeffs[4] * y + coeffs[5] >= 0.0
        && coeffs[6] * x + coeffs[7] * y + coeffs[8] >= 0.0
}

/// Caja en coordenadas de dispositivo de un bloque de la jerarquía de malla.
#[derive(Clone, Copy)]
struct BBox {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl BBox {
    fn empty() -> Self {
        Self {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
        }
    }

    #[inline]
    fn include(&mut self, p: [f32; 2]) {
        if p[0] < self.min_x {
            self.min_x = p[0];
        }
        if p[0] > self.max_x {
            self.max_x = p[0];
        }
        if p[1] < self.min_y {
            self.min_y = p[1];
        }
        if p[1] > self.max_y {
            self.max_y = p[1];
        }
    }

    fn union(&mut self, other: &BBox) {
        self.min_x = self.min_x.min(other.min_x);
        self.min_y = self.min_y.min(other.min_y);
        self.max_x = self.max_x.max(other.max_x);
        self.max_y = self.max_y.max(other.max_y);
    }

    #[inline]
    fn intersects_pixel(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        self.max_x >= x0 && self.min_x < x1 && self.max_y >= y0 && self.min_y < y1
    }
}

/// Tesela de píxeles refinados: máscara de píxeles con muestras pendientes.
struct PixelTile {
    tc0: usize,
    tr0: usize,
    tw: usize,
    th: usize,
    rows: [u64; TILE_MAX],
}

impl PixelTile {
    fn new(tc0: usize, tr0: usize, tw: usize, th: usize) -> Self {
        Self {
            tc0,
            tr0,
            tw,
            th,
            rows: [0u64; TILE_MAX],
        }
    }

    #[inline]
    fn has_pending(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> bool {
        if max_x < self.tc0 as f32
            || min_x > (self.tc0 + self.tw) as f32
            || max_y < self.tr0 as f32
            || min_y > (self.tr0 + self.th) as f32
        {
            return false;
        }
        let lo = ((min_x.floor() as i64) - 1).max(self.tc0 as i64);
        let hi = (max_x.ceil() as i64).min((self.tc0 + self.tw - 1) as i64);
        let rlo = ((min_y.floor() as i64) - 1).max(self.tr0 as i64);
        let rhi = (max_y.ceil() as i64).min((self.tr0 + self.th - 1) as i64);
        if lo > hi || rlo > rhi {
            return false;
        }
        let w = (hi - lo + 1) as u32;
        let mask: u64 = if w >= 64 {
            u64::MAX
        } else {
            ((1u64 << w) - 1) << (lo - self.tc0 as i64)
        };
        let lr0 = (rlo - self.tr0 as i64) as usize;
        let lr1 = (rhi - self.tr0 as i64) as usize;
        for row in &self.rows[lr0..=lr1] {
            if row & mask != 0 {
                return true;
            }
        }
        false
    }
}

/// Rasteriza las muestras interiores de los píxeles refinados agrupadas por
/// teselas, con el mismo recorrido decreciente de bloques que la base.
#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_refined_tiles(
    blocks: &MeshBlocks,
    device: &[[f32; 2]],
    width: usize,
    pixels: &[u32],
    offsets: &[[f32; 2]],
) -> Vec<u32> {
    let n = offsets.len();
    let total_out = pixels.len() * n;
    let out = Mutex::new(vec![0u32; total_out]);
    if pixels.is_empty() || n == 0 {
        return out.into_inner().unwrap();
    }
    let tile = tile_side();
    let tile_cols = width.div_ceil(tile);
    let screen_h = pixels
        .iter()
        .map(|&p| p as usize / width)
        .max()
        .unwrap_or(0)
        + 1;
    let tile_rows = screen_h.div_ceil(tile).max(1);
    let mut buckets: Vec<Vec<(u32, u32)>> =
        (0..tile_cols * tile_rows).map(|_| Vec::new()).collect();
    for (ordinal, &pixel) in pixels.iter().enumerate() {
        let col = pixel as usize % width;
        let row = pixel as usize / width;
        let tc = col / tile;
        let tr = row / tile;
        buckets[tr * tile_cols + tc].push((pixel, ordinal as u32));
    }
    type TileBucket = (usize, usize, Vec<(u32, u32)>);
    let active: Vec<TileBucket> = buckets
        .into_iter()
        .enumerate()
        .filter(|(_, b)| !b.is_empty())
        .map(|(index, b)| (index % tile_cols, index / tile_cols, b))
        .collect();
    pool::parallel_chunks(active.len(), 1, |_worker, range| {
        let mut stack = Vec::with_capacity(64);
        let mut local_vis: Vec<u32> = Vec::new();
        let mut sx: Vec<f32> = Vec::new();
        let mut sy: Vec<f32> = Vec::new();
        let mut remaining: Vec<u32> = Vec::new();
        let mut pix_map = [u32::MAX; TILE_MAX * TILE_MAX];
        for tile_index in range {
            let (tc, tr, list) = &active[tile_index];
            let tc0 = *tc * tile;
            let tr0 = *tr * tile;
            let tw = tile.min(width.saturating_sub(tc0));
            let th = tile;
            let mut state = PixelTile::new(tc0, tr0, tw, th);
            for slot in pix_map.iter_mut() {
                *slot = u32::MAX;
            }
            let m = list.len();
            local_vis.clear();
            local_vis.resize(m * n, 0);
            sx.clear();
            sx.resize(m * n, 0.0);
            sy.clear();
            sy.resize(m * n, 0.0);
            remaining.clear();
            remaining.resize(m, n as u32);
            for (local, &(pixel, _ord)) in list.iter().enumerate() {
                let col = pixel as usize % width;
                let row = pixel as usize / width;
                let lc = col - tc0;
                let lr = row - tr0;
                pix_map[lr * TILE_MAX + lc] = local as u32;
                state.rows[lr] |= 1u64 << lc;
                let base = local * n;
                for (k, offset) in offsets.iter().enumerate() {
                    sx[base + k] = col as f32 + offset[0];
                    sy[base + k] = row as f32 + offset[1];
                }
            }
            let mut active_pixels = m;
            let top = blocks.levels.len() - 1;
            let root = &blocks.levels[top][0];
            if state.has_pending(root.min_x, root.min_y, root.max_x, root.max_y) {
                stack.clear();
                stack.push((top as u8, 0));
            }
            while let Some((level, idx)) = stack.pop() {
                if active_pixels == 0 {
                    break;
                }
                let level = level as usize;
                let idx = idx as usize;
                let bbox = &blocks.levels[level][idx];
                if !state.has_pending(bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y) {
                    continue;
                }
                if level == 0 {
                    let total = blocks.cells_x * blocks.cells_y;
                    let start = idx * BLOCK_CELLS;
                    let end = (start + BLOCK_CELLS).min(total);
                    for t in (start..end).rev() {
                        if active_pixels == 0 {
                            break;
                        }
                        let cy = t / blocks.cells_x;
                        let cx = t % blocks.cells_x;
                        let cols = blocks.cols;
                        let i00 = cy * cols + cx;
                        let v00 = device[i00];
                        let v10 = device[i00 + 1];
                        let v01 = device[i00 + cols];
                        let v11 = device[i00 + cols + 1];
                        let cell_min_x = v00[0].min(v10[0]).min(v01[0]).min(v11[0]);
                        let cell_max_x = v00[0].max(v10[0]).max(v01[0]).max(v11[0]);
                        let cell_min_y = v00[1].min(v10[1]).min(v01[1]).min(v11[1]);
                        let cell_max_y = v00[1].max(v10[1]).max(v01[1]).max(v11[1]);
                        let (first, ok0) = edge_coeffs(v00, v01, v10);
                        let (second, ok1) = edge_coeffs(v01, v10, v11);
                        let t0_min_x = v00[0].min(v01[0]).min(v10[0]);
                        let t0_max_x = v00[0].max(v01[0]).max(v10[0]);
                        let t0_min_y = v00[1].min(v01[1]).min(v10[1]);
                        let t0_max_y = v00[1].max(v01[1]).max(v10[1]);
                        let t1_min_x = v01[0].min(v10[0]).min(v11[0]);
                        let t1_max_x = v01[0].max(v10[0]).max(v11[0]);
                        let t1_min_y = v01[1].min(v10[1]).min(v11[1]);
                        let t1_max_y = v01[1].max(v10[1]).max(v11[1]);
                        let key0 = (t * 2 + 1) as u32;
                        let key1 = key0 + 1;
                        let lo = ((cell_min_x.floor() as i64) - 1).max(state.tc0 as i64);
                        let hi = (cell_max_x.ceil() as i64).min((state.tc0 + state.tw - 1) as i64);
                        let rlo = ((cell_min_y.floor() as i64) - 1).max(state.tr0 as i64);
                        let rhi = (cell_max_y.ceil() as i64).min((state.tr0 + state.th - 1) as i64);
                        if lo > hi || rlo > rhi {
                            continue;
                        }
                        for row in rlo..=rhi {
                            let lr = (row - state.tr0 as i64) as usize;
                            let mut bits = state.rows[lr];
                            let w = (hi - lo + 1) as u32;
                            let mask: u64 = if w >= 64 {
                                u64::MAX
                            } else {
                                ((1u64 << w) - 1) << (lo - state.tc0 as i64)
                            };
                            bits &= mask;
                            while bits != 0 {
                                let lc = bits.trailing_zeros() as usize;
                                bits &= bits - 1;
                                let local = pix_map[lr * TILE_MAX + lc] as usize;
                                let base = local * n;
                                let px0 = (state.tc0 + lc) as f32;
                                let py0 = (state.tr0 + lr) as f32;
                                let px1 = px0 + 1.0;
                                let py1 = py0 + 1.0;
                                let mut hit = 0u32;
                                if t1_max_x >= px0
                                    && t1_min_x <= px1
                                    && t1_max_y >= py0
                                    && t1_min_y <= py1
                                {
                                    hit += test_tile_samples(
                                        &second,
                                        ok1,
                                        key1,
                                        &sx[base..base + n],
                                        &sy[base..base + n],
                                        &mut local_vis[base..base + n],
                                    );
                                }
                                if remaining[local] > hit
                                    && t0_max_x >= px0
                                    && t0_min_x <= px1
                                    && t0_max_y >= py0
                                    && t0_min_y <= py1
                                {
                                    hit += test_tile_samples(
                                        &first,
                                        ok0,
                                        key0,
                                        &sx[base..base + n],
                                        &sy[base..base + n],
                                        &mut local_vis[base..base + n],
                                    );
                                }
                                if hit > 0 {
                                    remaining[local] -= hit;
                                    if remaining[local] == 0 {
                                        state.rows[lr] &= !(1u64 << lc);
                                        active_pixels -= 1;
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                let prev_count = blocks.levels[level - 1].len();
                let start = idx * BLOCK_FAN;
                let end = (start + BLOCK_FAN).min(prev_count);
                for child in start..end {
                    stack.push((level as u8 - 1, child as u32));
                }
            }
            let mut guard = out.lock().unwrap();
            for (local, &(_pixel, ordinal)) in list.iter().enumerate() {
                let base = local * n;
                let dst = ordinal as usize * n;
                guard[dst..dst + n].copy_from_slice(&local_vis[base..base + n]);
            }
        }
    });
    out.into_inner().unwrap()
}

#[inline]
fn test_tile_samples(
    coeffs: &[f32; 9],
    ok: bool,
    key: u32,
    sample_x: &[f32],
    sample_y: &[f32],
    vis: &mut [u32],
) -> u32 {
    if !ok {
        return 0;
    }
    let a0 = coeffs[0];
    let b0 = coeffs[1];
    let c0 = coeffs[2];
    let a1 = coeffs[3];
    let b1 = coeffs[4];
    let c1 = coeffs[5];
    let a2 = coeffs[6];
    let b2 = coeffs[7];
    let c2 = coeffs[8];
    if sample_x.len() == 16
        && let (Ok(sx), Ok(sy)) = (
            <&[f32; 16]>::try_from(sample_x),
            <&[f32; 16]>::try_from(sample_y),
        )
        && let Ok(vs) = <&mut [u32; 16]>::try_from(&mut *vis)
    {
        return test_tile_samples16([a0, b0, c0, a1, b1, c1, a2, b2, c2], key, sx, sy, vs);
    }
    let mut hits = 0u32;
    for k in 0..sample_x.len() {
        let x = sample_x[k];
        let y = sample_y[k];
        let n0 = a0 * x + b0 * y + c0;
        let n1 = a1 * x + b1 * y + c1;
        let n2 = a2 * x + b2 * y + c2;
        if n0 >= 0.0 && n1 >= 0.0 && n2 >= 0.0 && vis[k] == 0 {
            vis[k] = key;
            hits += 1;
        }
    }
    hits
}

#[inline(always)]
fn test_tile_samples16(
    c: [f32; 9],
    key: u32,
    sample_x: &[f32; 16],
    sample_y: &[f32; 16],
    vis: &mut [u32; 16],
) -> u32 {
    crate::sys::edge_hits16(&c, key, sample_x, sample_y, vis)
}
