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

impl GeomSpec {
    pub fn cells_x(&self) -> usize {
        self.cols - 1
    }
}

/// Presupuesto de memoria para los búferes privados de un rasterizado.
const MAX_RASTER_BUFFER_BYTES: usize = 40 << 20;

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

/// Reparte el trabajo en `workers` tareas con un búfer privado de visibilidad
/// y otro de píxeles tocados por tarea, y los combina por máximo y OR.
fn parallel_vis_and_touch(
    vis_len: usize,
    pixel_len: usize,
    workers: usize,
    f: impl Fn(&mut [u32], &mut [u64], usize, usize) + Sync,
) -> (Vec<u32>, Vec<u64>) {
    let words = pixel_len.div_ceil(64);
    let workers = workers.max(1);
    let free: Mutex<Vec<(Vec<u32>, Vec<u64>)>> = Mutex::new(
        (0..workers)
            .map(|_| (vec![0u32; vis_len], vec![0u64; words]))
            .collect(),
    );
    let done: Mutex<Vec<(Vec<u32>, Vec<u64>)>> = Mutex::new(Vec::with_capacity(workers));
    crate::pool::parallel_chunks(workers, 1, |_worker, range| {
        let task = range.start;
        let (mut vis, mut touched) = free.lock().unwrap().pop().expect("búfer libre");
        f(&mut vis, &mut touched, task, workers);
        done.lock().unwrap().push((vis, touched));
    });
    let buffers = done.into_inner().unwrap();
    let mut iter = buffers.into_iter();
    let (mut vis_result, mut touch_result) = iter.next().expect("al menos un resultado");
    for (vis, touched) in iter {
        for (dst, &src) in vis_result.iter_mut().zip(vis.iter()) {
            if src > *dst {
                *dst = src;
            }
        }
        for (dst, &src) in touch_result.iter_mut().zip(touched.iter()) {
            *dst |= src;
        }
    }
    (vis_result, touch_result)
}

fn worker_count(len: usize, rows: usize) -> usize {
    let by_memory = MAX_RASTER_BUFFER_BYTES / (len.max(1) * std::mem::size_of::<u32>());
    crate::pool::thread_count()
        .min(rows.max(1))
        .min(by_memory.max(1))
        .max(1)
}

/// Rasteriza las muestras en las esquinas de la rejilla de píxeles
/// (`(width+1)`×`(height+1)` puntos en coordenadas enteras de dispositivo).
///
/// Devuelve, por muestra, el índice de triángulo más el uno, o cero si ninguno
/// la cubre.
pub(super) fn rasterize_corners(
    device: &[[f32; 2]],
    cols: usize,
    rows: usize,
    width: usize,
    height: usize,
) -> (Vec<u32>, Vec<u64>) {
    let cells_x = cols - 1;
    let cells_y = rows - 1;
    let sample_w = width + 1;
    let sample_h = height + 1;
    let len = sample_w * sample_h;
    let pix = width * height;
    let workers = worker_count(len, cells_y);
    let width_f = width as f32;
    let height_f = height as f32;
    parallel_vis_and_touch(len, pix, workers, |vis, touched, task, workers| {
        let cy0 = cells_y * task / workers;
        let cy1 = cells_y * (task + 1) / workers;
        for cy in cy0..cy1 {
            let row0 = cy * cols;
            let row1 = row0 + cols;
            for cx in 0..cells_x {
                let i00 = row0 + cx;
                let v00 = device[i00];
                let v10 = device[i00 + 1];
                let v01 = device[row1 + cx];
                let v11 = device[row1 + cx + 1];
                let cell = cy * cells_x + cx;
                let key0 = (cell * 2 + 2) as u32;
                raster_cell_corners(
                    [v00, v10, v01, v11],
                    key0,
                    vis,
                    touched,
                    sample_w,
                    width_f,
                    height_f,
                    width,
                );
            }
        }
    })
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn mark_touched(
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    touched: &mut [u64],
    width: usize,
    width_f: f32,
    height_f: f32,
) {
    let pix_col_lo = min_x.floor().max(0.0);
    let pix_col_hi = max_x.floor().min(width_f - 1.0);
    let pix_row_lo = min_y.floor().max(0.0);
    let pix_row_hi = max_y.floor().min(height_f - 1.0);
    if pix_col_lo > pix_col_hi || pix_row_lo > pix_row_hi {
        return;
    }
    let c0 = pix_col_lo as usize;
    let c1 = pix_col_hi as usize;
    for row in pix_row_lo as usize..=pix_row_hi as usize {
        let base = row * width;
        for col in c0..=c1 {
            let index = base + col;
            touched[index >> 6] |= 1u64 << (index & 63);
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

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn raster_cell_corners(
    v: [[f32; 2]; 4],
    key1: u32,
    vis: &mut [u32],
    touched: &mut [u64],
    sample_w: usize,
    width_f: f32,
    height_f: f32,
    width: usize,
) {
    let min_x = v[0][0].min(v[1][0]).min(v[2][0]).min(v[3][0]);
    let max_x = v[0][0].max(v[1][0]).max(v[2][0]).max(v[3][0]);
    let min_y = v[0][1].min(v[1][1]).min(v[2][1]).min(v[3][1]);
    let max_y = v[0][1].max(v[1][1]).max(v[2][1]).max(v[3][1]);
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return;
    }
    mark_touched(
        min_x, max_x, min_y, max_y, touched, width, width_f, height_f,
    );
    let col_lo = min_x.ceil().max(0.0);
    let col_hi = max_x.floor().min(width_f);
    let row_lo = min_y.ceil().max(0.0);
    let row_hi = max_y.floor().min(height_f);
    if col_lo > col_hi || row_lo > row_hi {
        return;
    }
    let col0 = col_lo as usize;
    let col1 = col_hi as usize;
    let row0 = row_lo as usize;
    let row1 = row_hi as usize;
    let (first, ok0) = edge_coeffs(v[0], v[2], v[1]);
    let (second, ok1) = edge_coeffs(v[2], v[1], v[3]);
    let key0 = key1 - 1;
    if col0 == col1 && row0 == row1 {
        let (x, y) = (col0 as f32, row0 as f32);
        let slot = &mut vis[row0 * sample_w + col0];
        if hits(&first, ok0, x, y) && key0 > *slot {
            *slot = key0;
        }
        if hits(&second, ok1, x, y) && key1 > *slot {
            *slot = key1;
        }
        return;
    }
    for row in row0..=row1 {
        let y = row as f32;
        let base = row * sample_w;
        for col in col0..=col1 {
            let x = col as f32;
            let slot = &mut vis[base + col];
            if hits(&first, ok0, x, y) && key0 > *slot {
                *slot = key0;
            }
            if hits(&second, ok1, x, y) && key1 > *slot {
                *slot = key1;
            }
        }
    }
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
    fn intersects_square(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        self.max_x >= x0 && self.min_x <= x1 && self.max_y >= y0 && self.min_y <= y1
    }
}

/// Celdas por lado de un bloque base de la jerarquía de malla.
const BASE_BLOCK: usize = 4;

struct MeshHierarchy {
    cols: usize,
    cells_x: usize,
    cells_y: usize,
    base_block: usize,
    levels: Vec<Vec<BBox>>,
    max_keys: Vec<Vec<u32>>,
    dims: Vec<(usize, usize)>,
}

#[allow(clippy::too_many_arguments)]
fn build_base_blocks(
    device: &[[f32; 2]],
    cols: usize,
    cells_x: usize,
    cells_y: usize,
    blocks_x: usize,
    blocks_y: usize,
    base_block: usize,
) -> Vec<BBox> {
    let base = Mutex::new(vec![BBox::empty(); blocks_x * blocks_y]);
    let chunk = blocks_y.div_ceil(pool::thread_count() * 4).max(1);
    pool::parallel_chunks(blocks_y, chunk, |_worker, rows| {
        let mut local = Vec::with_capacity((rows.end - rows.start) * blocks_x);
        for by in rows.clone() {
            let vy0 = by * base_block;
            let vy1 = ((by + 1) * base_block).min(cells_y);
            for bx in 0..blocks_x {
                let vx0 = bx * base_block;
                let vx1 = ((bx + 1) * base_block).min(cells_x);
                let mut bbox = BBox::empty();
                for vy in vy0..=vy1 {
                    let row = vy * cols;
                    for vx in vx0..=vx1 {
                        bbox.include(device[row + vx]);
                    }
                }
                local.push(bbox);
            }
        }
        let start = rows.start * blocks_x;
        base.lock().unwrap()[start..start + local.len()].copy_from_slice(&local);
    });
    base.into_inner().unwrap()
}

impl MeshHierarchy {
    fn build(device: &[[f32; 2]], cols: usize, rows: usize) -> Self {
        let cells_x = cols - 1;
        let cells_y = rows - 1;
        let base_block = BASE_BLOCK;
        let blocks_x = cells_x.div_ceil(base_block);
        let blocks_y = cells_y.div_ceil(base_block);
        let base = build_base_blocks(
            device, cols, cells_x, cells_y, blocks_x, blocks_y, base_block,
        );
        let mut levels = vec![base];
        let mut dims = vec![(blocks_x, blocks_y)];
        loop {
            let (pw, ph) = *dims.last().expect("nivel base");
            if pw == 1 && ph == 1 {
                break;
            }
            let nw = pw.div_ceil(2);
            let nh = ph.div_ceil(2);
            let prev = levels.last().expect("nivel anterior");
            let mut next = vec![BBox::empty(); nw * nh];
            for y in 0..nh {
                for x in 0..nw {
                    let mut bbox = BBox::empty();
                    for dy in 0..2 {
                        let cy = y * 2 + dy;
                        if cy >= ph {
                            continue;
                        }
                        for dx in 0..2 {
                            let cx = x * 2 + dx;
                            if cx >= pw {
                                continue;
                            }
                            bbox.union(&prev[cy * pw + cx]);
                        }
                    }
                    next[y * nw + x] = bbox;
                }
            }
            levels.push(next);
            dims.push((nw, nh));
        }
        let mut max_keys = Vec::with_capacity(levels.len());
        for (level, dim) in dims.iter().enumerate() {
            let side = base_block << level;
            let mut keys = Vec::with_capacity(dim.0 * dim.1);
            for by in 0..dim.1 {
                let last_y = ((by + 1) * side).min(cells_y).max(1) - 1;
                for bx in 0..dim.0 {
                    let last_x = ((bx + 1) * side).min(cells_x).max(1) - 1;
                    let cell = last_y * cells_x + last_x;
                    keys.push((cell * 2 + 2) as u32);
                }
            }
            max_keys.push(keys);
        }
        Self {
            cols,
            cells_x,
            cells_y,
            base_block,
            levels,
            max_keys,
            dims,
        }
    }

    #[inline]
    fn block_max_key(&self, level: usize, bx: usize, by: usize) -> u32 {
        self.max_keys[level][by * self.dims[level].0 + bx]
    }
}

/// Rasteriza las muestras interiores de los píxeles marcados para refinar,
/// localizando por píxel los triángulos visibles con la jerarquía de bloques.
#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_refined(
    device: &[[f32; 2]],
    cols: usize,
    rows: usize,
    width: usize,
    height: usize,
    pixels: &[u32],
    offsets: &[[f32; 2]],
) -> Vec<u32> {
    let _ = height;
    let samples_per_pixel = offsets.len();
    let hierarchy = MeshHierarchy::build(device, cols, rows);
    let out = Mutex::new(vec![0u32; pixels.len() * samples_per_pixel]);
    let chunk = 16usize;
    pool::parallel_chunks(pixels.len(), chunk, |_worker, range| {
        let mut heap: std::collections::BinaryHeap<(u32, u32, u32, u32)> =
            std::collections::BinaryHeap::new();
        let mut sample_x = vec![0.0f32; samples_per_pixel];
        let mut sample_y = vec![0.0f32; samples_per_pixel];
        let mut local_vis = vec![0u32; (range.end - range.start) * samples_per_pixel];
        for (local_index, &pixel) in pixels[range.clone()].iter().enumerate() {
            let col = pixel as usize % width;
            let row = pixel as usize / width;
            for (k, offset) in offsets.iter().enumerate() {
                sample_x[k] = col as f32 + offset[0];
                sample_y[k] = row as f32 + offset[1];
            }
            let dst = &mut local_vis
                [local_index * samples_per_pixel..(local_index + 1) * samples_per_pixel];
            locate_pixel(
                &hierarchy, device, col as f32, row as f32, &sample_x, &sample_y, &mut heap, dst,
            );
        }
        let start = range.start * samples_per_pixel;
        let end = range.end * samples_per_pixel;
        out.lock().unwrap()[start..end].copy_from_slice(&local_vis);
    });
    out.into_inner().unwrap()
}

#[allow(clippy::too_many_arguments)]
fn locate_pixel(
    hierarchy: &MeshHierarchy,
    device: &[[f32; 2]],
    col: f32,
    row: f32,
    sample_x: &[f32],
    sample_y: &[f32],
    heap: &mut std::collections::BinaryHeap<(u32, u32, u32, u32)>,
    vis: &mut [u32],
) {
    let px0 = col;
    let py0 = row;
    let px1 = col + 1.0;
    let py1 = row + 1.0;
    heap.clear();
    let top = hierarchy.levels.len() - 1;
    let root = hierarchy.levels[top][0];
    if !root.intersects_square(px0, py0, px1, py1) {
        return;
    }
    heap.push((hierarchy.block_max_key(top, 0, 0), top as u32, 0, 0));
    let mut min_vis = 0u32;
    while let Some((max_key, level_u32, bx_u32, by_u32)) = heap.pop() {
        if max_key <= min_vis {
            break;
        }
        let level = level_u32 as usize;
        let bx = bx_u32 as usize;
        let by = by_u32 as usize;
        let bbox = hierarchy.levels[level][by * hierarchy.dims[level].0 + bx];
        if !bbox.intersects_square(px0, py0, px1, py1) {
            continue;
        }
        if level == 0 {
            if let Some(new_min) = raster_leaf(
                hierarchy, device, bx, by, px0, py0, px1, py1, sample_x, sample_y, vis, min_vis,
            ) {
                min_vis = new_min;
            }
            continue;
        }
        let child_level = level - 1;
        let (cw, ch) = hierarchy.dims[child_level];
        let base_x = bx * 2;
        let base_y = by * 2;
        for dy in 0..2 {
            let cy = base_y + dy;
            if cy >= ch {
                continue;
            }
            for dx in 0..2 {
                let cx = base_x + dx;
                if cx >= cw {
                    continue;
                }
                let key = hierarchy.block_max_key(child_level, cx, cy);
                if key <= min_vis {
                    continue;
                }
                let child_bbox = hierarchy.levels[child_level][cy * cw + cx];
                if child_bbox.intersects_square(px0, py0, px1, py1) {
                    heap.push((key, child_level as u32, cx as u32, cy as u32));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_leaf(
    hierarchy: &MeshHierarchy,
    device: &[[f32; 2]],
    bx: usize,
    by: usize,
    px0: f32,
    py0: f32,
    px1: f32,
    py1: f32,
    sample_x: &[f32],
    sample_y: &[f32],
    vis: &mut [u32],
    mut min_vis: u32,
) -> Option<u32> {
    let cols = hierarchy.cols;
    let block = hierarchy.base_block;
    let cx0 = bx * block;
    let cx1 = ((bx + 1) * block).min(hierarchy.cells_x);
    let cy0 = by * block;
    let cy1 = ((by + 1) * block).min(hierarchy.cells_y);
    let mut changed = false;
    'outer: for cy in (cy0..cy1).rev() {
        let row0 = cy * cols;
        let row1 = row0 + cols;
        for cx in (cx0..cx1).rev() {
            let i00 = row0 + cx;
            let v00 = device[i00];
            let v10 = device[i00 + 1];
            let v01 = device[row1 + cx];
            let v11 = device[row1 + cx + 1];
            let cell = cy * hierarchy.cells_x + cx;
            let key0 = (cell * 2 + 1) as u32;
            let key1 = key0 + 1;
            if key1 <= min_vis {
                break 'outer;
            }
            let cell_min_x = v00[0].min(v10[0]).min(v01[0]).min(v11[0]);
            let cell_max_x = v00[0].max(v10[0]).max(v01[0]).max(v11[0]);
            let cell_min_y = v00[1].min(v10[1]).min(v01[1]).min(v11[1]);
            let cell_max_y = v00[1].max(v10[1]).max(v01[1]).max(v11[1]);
            if cell_max_x < px0 || cell_min_x > px1 || cell_max_y < py0 || cell_min_y > py1 {
                continue;
            }
            let (hit1, hit_min1) = raster_refined_triangle(
                v01, v10, v11, key1, px0, py0, px1, py1, sample_x, sample_y, vis, min_vis,
            );
            if hit1 {
                changed = true;
                if hit_min1 {
                    min_vis = vis.iter().copied().min().unwrap_or(min_vis);
                }
            }
            if key0 <= min_vis {
                break 'outer;
            }
            let (hit0, hit_min0) = raster_refined_triangle(
                v00, v01, v10, key0, px0, py0, px1, py1, sample_x, sample_y, vis, min_vis,
            );
            if hit0 {
                changed = true;
                if hit_min0 {
                    min_vis = vis.iter().copied().min().unwrap_or(min_vis);
                }
            }
        }
    }
    changed.then_some(min_vis)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn raster_refined_triangle(
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    key: u32,
    px0: f32,
    py0: f32,
    px1: f32,
    py1: f32,
    sample_x: &[f32],
    sample_y: &[f32],
    vis: &mut [u32],
    min_vis: u32,
) -> (bool, bool) {
    let (ax, ay) = (a[0], a[1]);
    let (bx, by) = (b[0], b[1]);
    let (cx, cy) = (c[0], c[1]);
    let min_x = ax.min(bx).min(cx);
    let max_x = ax.max(bx).max(cx);
    let min_y = ay.min(by).min(cy);
    let max_y = ay.max(by).max(cy);
    if max_x < px0 || min_x > px1 || max_y < py0 || min_y > py1 {
        return (false, false);
    }
    let d = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if d == 0.0 {
        return (false, false);
    }
    let sign = if d > 0.0 { 1.0f32 } else { -1.0f32 };
    let a0 = (by - cy) * sign;
    let b0 = (cx - bx) * sign;
    let c0 = (bx * cy - by * cx) * sign;
    let a1 = (cy - ay) * sign;
    let b1 = (ax - cx) * sign;
    let c1 = (cx * ay - cy * ax) * sign;
    let a2 = (ay - by) * sign;
    let b2 = (bx - ax) * sign;
    let c2 = (ax * by - ay * bx) * sign;
    if let (Ok(sx), Ok(sy)) = (
        <&[f32; 16]>::try_from(sample_x),
        <&[f32; 16]>::try_from(sample_y),
    ) && let Ok(slot) = <&mut [u32; 16]>::try_from(&mut *vis)
    {
        return test_fixed_samples(
            a0, b0, c0, a1, b1, c1, a2, b2, c2, key, min_vis, sx, sy, slot,
        );
    }
    let mut changed = false;
    let mut hit_min = false;
    for k in 0..sample_x.len() {
        let x = sample_x[k];
        let y = sample_y[k];
        let n0 = a0 * x + b0 * y + c0;
        let n1 = a1 * x + b1 * y + c1;
        let n2 = a2 * x + b2 * y + c2;
        if n0 >= 0.0 && n1 >= 0.0 && n2 >= 0.0 && key > vis[k] {
            if vis[k] == min_vis {
                hit_min = true;
            }
            vis[k] = key;
            changed = true;
        }
    }
    (changed, hit_min)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn test_fixed_samples(
    a0: f32,
    b0: f32,
    c0: f32,
    a1: f32,
    b1: f32,
    c1: f32,
    a2: f32,
    b2: f32,
    c2: f32,
    key: u32,
    min_vis: u32,
    sample_x: &[f32; 16],
    sample_y: &[f32; 16],
    vis: &mut [u32; 16],
) -> (bool, bool) {
    let mut changed = false;
    let mut hit_min = false;
    for k in 0..16 {
        let x = sample_x[k];
        let y = sample_y[k];
        let n0 = a0 * x + b0 * y + c0;
        let n1 = a1 * x + b1 * y + c1;
        let n2 = a2 * x + b2 * y + c2;
        if n0 >= 0.0 && n1 >= 0.0 && n2 >= 0.0 && key > vis[k] {
            if vis[k] == min_vis {
                hit_min = true;
            }
            vis[k] = key;
            changed = true;
        }
    }
    (changed, hit_min)
}
