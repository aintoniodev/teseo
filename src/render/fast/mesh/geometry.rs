//! Visibilidad de mallas: transformación de vértices a dispositivo y
//! rasterizado de triángulos en búferes de visibilidad por hilo.

use crate::geom::Matrix;
use crate::pool;
use crate::scene::ShadingId;
use crate::shading::{
    CompactVertices, CoordTable, GROUP_CELLS, MeshVertex, PACKED_VERTEX_BYTES, PackedVertices,
    SPAN, VertexSource, coord_table, raw_xy,
};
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
pub(super) fn transform_into<V: VertexSource + ?Sized>(
    vertices: &V,
    cols: usize,
    rows: usize,
    matrix: &Matrix,
    out: &mut [[f32; 2]],
) {
    let out = &mut out[..vertices.vertex_count()];
    let threads = crate::pool::thread_count().min(rows.max(1)).max(1);
    let chunk_rows = rows.div_ceil(threads).max(1);
    let chunk_vertices = chunk_rows * cols;
    if threads <= 1 || chunk_rows >= rows {
        transform_chunk(out, 0, vertices, matrix);
        return;
    }
    let chunks: Vec<_> = out.chunks_mut(chunk_vertices).map(Mutex::new).collect();
    crate::pool::parallel_chunks(chunks.len(), 1, |_, range| {
        for k in range {
            let mut dst = chunks[k].lock().unwrap();
            transform_chunk(&mut dst, k * chunk_vertices, vertices, matrix);
        }
    });
}

fn transform_chunk<V: VertexSource + ?Sized>(
    out: &mut [[f32; 2]],
    first: usize,
    vertices: &V,
    m: &Matrix,
) {
    for (k, dst) in out.iter_mut().enumerate() {
        *dst = device_point(m, vertices.vertex(first + k));
    }
}

/// Posición de dispositivo de un vértice, la misma para todos los almacenes.
#[inline(always)]
fn device_point(m: &Matrix, vertex: MeshVertex) -> [f32; 2] {
    let x = f64::from(vertex.x);
    let y = f64::from(vertex.y);
    let dx = m.a * x + m.c * y + m.e;
    let dy = m.b * x + m.d * y + m.f;
    [dx as f32, dy as f32]
}

/// Posiciones de los vértices de una malla en dispositivo, por índice.
pub(super) trait DevicePoints: Sync {
    fn point(&self, index: usize) -> [f32; 2];

    /// Amplía `bbox` con los vértices `start..start + count`.
    fn include_run(&self, start: usize, count: usize, bbox: &mut BBox) {
        for index in start..start + count {
            bbox.include(self.point(index));
        }
    }

    /// Caja de las celdas `start..end` de la rejilla.
    fn block_bbox(&self, cols: usize, cells_x: usize, start: usize, end: usize) -> BBox {
        block_cells_bbox(self, cols, cells_x, start, end)
    }

    /// Recorre las celdas `start..end` en orden inverso con sus cuatro esquinas.
    fn for_cells_rev(
        &self,
        cols: usize,
        cells_x: usize,
        start: usize,
        end: usize,
        mut f: impl FnMut(usize, CellCorners) -> bool,
    ) {
        if start >= end {
            return;
        }
        let last = end - 1;
        let mut cy = last / cells_x;
        let mut cx = last % cells_x;
        let mut right: Option<[[f32; 2]; 2]> = None;
        for t in (start..end).rev() {
            let i00 = cy * cols + cx;
            let [v10, v11] = match right {
                Some(points) => points,
                None => [self.point(i00 + 1), self.point(i00 + cols + 1)],
            };
            let v00 = self.point(i00);
            let v01 = self.point(i00 + cols);
            if !f(t, [v00, v10, v01, v11]) {
                return;
            }
            if cx == 0 {
                cy = cy.wrapping_sub(1);
                cx = cells_x - 1;
                right = None;
            } else {
                cx -= 1;
                right = Some([v00, v01]);
            }
        }
    }
}

impl DevicePoints for [[f32; 2]] {
    #[inline(always)]
    fn point(&self, index: usize) -> [f32; 2] {
        self[index]
    }
}

/// Malla empaquetada con una matriz sin giro ni cizalla: cada coordenada de
/// dispositivo depende de un solo valor crudo, así que se tabula y no hace
/// falta guardar las posiciones transformadas.
pub(super) struct AxisPoints<'a> {
    raw: &'a [[u8; PACKED_VERTEX_BYTES]],
    x: CoordTable,
    y: CoordTable,
}

impl<'a> AxisPoints<'a> {
    /// Tablas de la malla, o `None` si la matriz gira o cizalla.
    pub(super) fn new(packed: &'a PackedVertices, m: &Matrix) -> Option<Self> {
        if m.b != 0.0 || m.c != 0.0 {
            return None;
        }
        let tables = packed.tables();
        // `c·y` y `b·x` valen cero con coordenadas finitas: el mismo cálculo
        // que `device_point` sin el término nulo.
        let x = coord_table(|raw| (m.a * f64::from(tables.x[usize::from(raw)]) + m.e) as f32);
        let y = coord_table(|raw| (m.d * f64::from(tables.y[usize::from(raw)]) + m.f) as f32);
        Some(Self {
            raw: packed.raw(),
            x,
            y,
        })
    }
}

impl DevicePoints for AxisPoints<'_> {
    #[inline(always)]
    fn point(&self, index: usize) -> [f32; 2] {
        let (xr, yr) = raw_xy(&self.raw[index]);
        [self.x[usize::from(xr)], self.y[usize::from(yr)]]
    }

    /// Cada tabla es monótona en el valor crudo (composición de pasos
    /// monótonos y redondeos), así que los extremos de la caja salen de los
    /// extremos crudos sin consultar las tablas vértice a vértice.
    fn include_run(&self, start: usize, count: usize, bbox: &mut BBox) {
        let mut lo = [u16::MAX; 2];
        let mut hi = [0u16; 2];
        for raw in &self.raw[start..start + count] {
            let (xr, yr) = raw_xy(raw);
            lo = [lo[0].min(xr), lo[1].min(yr)];
            hi = [hi[0].max(xr), hi[1].max(yr)];
        }
        if count == 0 {
            return;
        }
        for (xr, yr) in [(lo[0], lo[1]), (hi[0], hi[1])] {
            bbox.include([self.x[usize::from(xr)], self.y[usize::from(yr)]]);
        }
    }
}

/// Igual que [`AxisPoints`], pero leyendo bloques delta compactos.
pub(super) struct CompactAxisPoints<'a> {
    compact: &'a CompactVertices,
    x: CoordTable,
    y: CoordTable,
}

impl<'a> CompactAxisPoints<'a> {
    pub(super) fn new(compact: &'a CompactVertices, m: &Matrix) -> Option<Self> {
        if m.b != 0.0 || m.c != 0.0 {
            return None;
        }
        let tables = compact.tables();
        let x = coord_table(|raw| (m.a * f64::from(tables.x[usize::from(raw)]) + m.e) as f32);
        let y = coord_table(|raw| (m.d * f64::from(tables.y[usize::from(raw)]) + m.f) as f32);
        Some(Self { compact, x, y })
    }
}

impl DevicePoints for CompactAxisPoints<'_> {
    #[inline(always)]
    fn point(&self, index: usize) -> [f32; 2] {
        let (xr, yr) = self.compact.raw_xy_at(index);
        [self.x[usize::from(xr)], self.y[usize::from(yr)]]
    }

    fn include_run(&self, start: usize, count: usize, bbox: &mut BBox) {
        if count == 0 {
            return;
        }
        let cols = self.compact.cols();
        let row = start / cols;
        let mut col = start % cols;
        let end_col = col + count;
        let full_end = ((cols - 1) / SPAN) * SPAN;
        let mut lo = [u16::MAX; 2];
        let mut hi = [0u16; 2];
        let mut span_buf = [(0u16, 0u16); SPAN + 1];
        while col < end_col && col < full_end {
            let span_in_row = col / SPAN;
            let k0 = col % SPAN;
            let k1 = (SPAN + 1).min(k0 + (end_col - col));
            self.compact.decode_span_xy(row, span_in_row, &mut span_buf);
            for &(xr, yr) in &span_buf[k0..k1] {
                lo = [lo[0].min(xr), lo[1].min(yr)];
                hi = [hi[0].max(xr), hi[1].max(yr)];
            }
            col = (span_in_row * SPAN + k1).max(col + 1);
        }
        while col < end_col {
            let (xr, yr) = self.compact.raw_xy_rc(row, col);
            lo = [lo[0].min(xr), lo[1].min(yr)];
            hi = [hi[0].max(xr), hi[1].max(yr)];
            col += 1;
        }
        for (xr, yr) in [(lo[0], lo[1]), (hi[0], hi[1])] {
            bbox.include([self.x[usize::from(xr)], self.y[usize::from(yr)]]);
        }
    }

    /// Un bloque alineado por fila sale de las cajas que dejó el empaquetado;
    /// solo el resto final de la fila se lee vértice a vértice.
    fn block_bbox(&self, cols: usize, cells_x: usize, start: usize, end: usize) -> BBox {
        let (row, first) = (start / cells_x, start % cells_x);
        let last = first + (end - start);
        let full = (cells_x / SPAN) * SPAN;
        if !first.is_multiple_of(GROUP_CELLS) || last > cells_x || first >= full {
            return block_cells_bbox(self, cols, cells_x, start, end);
        }
        let group = first / GROUP_CELLS;
        let upper = self.compact.group_extent(row, group);
        let lower = self.compact.group_extent(row + 1, group);
        let mut bbox = BBox::empty();
        bbox.include([
            self.x[usize::from(upper[0].min(lower[0]))],
            self.y[usize::from(upper[1].min(lower[1]))],
        ]);
        bbox.include([
            self.x[usize::from(upper[2].max(lower[2]))],
            self.y[usize::from(upper[3].max(lower[3]))],
        ]);
        if last > full {
            self.include_run(row * cols + full, last - full + 1, &mut bbox);
            self.include_run((row + 1) * cols + full, last - full + 1, &mut bbox);
        }
        bbox
    }
    fn for_cells_rev(
        &self,
        _cols: usize,
        cells_x: usize,
        start: usize,
        end: usize,
        mut f: impl FnMut(usize, CellCorners) -> bool,
    ) {
        const CHUNK: usize = 32;
        if start >= end {
            return;
        }
        let mut r0 = [[0.0f32; 2]; CHUNK + 1];
        let mut r1 = [[0.0f32; 2]; CHUNK + 1];
        let mut cur_end = end;
        while cur_end > start {
            let last = cur_end - 1;
            let cy = last / cells_x;
            let cx_end = (last % cells_x) + 1;
            let row_start = cy * cells_x;
            let seg_start = cur_end.saturating_sub(CHUNK).max(start).max(row_start);
            let count = cur_end - seg_start;
            let cx0 = cx_end - count;
            self.compact
                .decode_row_xy_f32(cy, cx0, &self.x, &self.y, &mut r0[..count + 1]);
            self.compact
                .decode_row_xy_f32(cy + 1, cx0, &self.x, &self.y, &mut r1[..count + 1]);
            for i in (0..count).rev() {
                if !f(seg_start + i, [r0[i], r0[i + 1], r1[i], r1[i + 1]]) {
                    return;
                }
            }
            cur_end = seg_start;
        }
    }
}

/// Celdas por bloque base y abanico de la jerarquía lineal de bloques.
const BLOCK_CELLS: usize = GROUP_CELLS;
const BLOCK_FAN: usize = 8;
/// Lado máximo de las teselas de pantalla y lado efectivo configurable.
pub(super) const TILE_MAX: usize = 64;
pub(super) fn tile_side() -> usize {
    static SIDE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *SIDE.get_or_init(|| {
        std::env::var("TESEO_TILE")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| (1..=TILE_MAX).contains(v))
            .unwrap_or(64)
    })
}

/// Celdas `start..end` del bloque base `idx`. Con filas de al menos un bloque,
/// los bloques no cruzan filas; con filas más estrechas van seguidos.
fn block_range(cells_x: usize, cells_y: usize, idx: usize) -> (usize, usize) {
    if cells_x < BLOCK_CELLS {
        let start = idx * BLOCK_CELLS;
        return (start, (start + BLOCK_CELLS).min(cells_x * cells_y));
    }
    let per_row = cells_x.div_ceil(BLOCK_CELLS);
    let (row, column) = (idx / per_row, idx % per_row);
    let first = column * BLOCK_CELLS;
    let start = row * cells_x + first;
    (start, start + BLOCK_CELLS.min(cells_x - first))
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
    pub(super) fn build<D: DevicePoints + ?Sized>(device: &D, cols: usize, rows: usize) -> Self {
        let cells_x = cols - 1;
        let cells_y = rows - 1;
        let base_count = if cells_x < BLOCK_CELLS {
            (cells_x * cells_y).div_ceil(BLOCK_CELLS)
        } else {
            cells_x.div_ceil(BLOCK_CELLS) * cells_y
        };
        let base = Mutex::new(vec![BBox::empty(); base_count]);
        let chunk = base_count.div_ceil(pool::thread_count() * 8).max(1);
        pool::parallel_chunks(base_count, chunk, |_worker, range| {
            let mut local = Vec::with_capacity(range.end - range.start);
            for bi in range.clone() {
                let (start, end) = block_range(cells_x, cells_y, bi);
                local.push(device.block_bbox(cols, cells_x, start, end));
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

    /// Mete en `stack` los hijos del nodo `(level, idx)` que `wanted` acepta,
    /// de menor a mayor índice para que salga antes el mayor.
    #[inline(always)]
    fn push_children(
        &self,
        (level, idx): (usize, usize),
        stack: &mut Vec<(u8, u32)>,
        wanted: impl Fn(&BBox) -> bool,
    ) {
        let below = &self.levels[level - 1];
        let start = idx * BLOCK_FAN;
        let end = (start + BLOCK_FAN).min(below.len());
        for (child, bbox) in below.iter().enumerate().take(end).skip(start) {
            // Lo descubierto solo mengua: un hijo que no pasa ahora tampoco
            // pasaría al sacarlo de la pila.
            if !wanted(bbox) {
                continue;
            }
            stack.push((level as u8 - 1, child as u32));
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
    pub(super) fn touches_pixel<D: DevicePoints + ?Sized>(
        &self,
        device: &D,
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
                let (start, end) = block_range(self.cells_x, self.cells_y, idx as usize);
                for t in start..end {
                    let cy = t / self.cells_x;
                    let cx = t % self.cells_x;
                    let i00 = cy * self.cols + cx;
                    let v = [
                        device.point(i00),
                        device.point(i00 + 1),
                        device.point(i00 + self.cols),
                        device.point(i00 + self.cols + 1),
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

fn block_cells_bbox<D: DevicePoints + ?Sized>(
    device: &D,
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
        device.include_run(row0, seg + 1, &mut bbox);
        device.include_run(row0 + cols, seg + 1, &mut bbox);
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

/// Rasteriza las esquinas `(c0..c0 + tw, r0..r0 + th)` de la rejilla de
/// píxeles, recorriendo la jerarquía lineal de bloques de índice mayor a menor
/// y anotando cada esquina con el primer triángulo que la cubre, o 0. `out`
/// va por filas de `tw` y debe llegar a cero.
#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_corner_tile<D: DevicePoints + ?Sized>(
    blocks: &MeshBlocks,
    device: &D,
    (c0, r0, tw, th): (usize, usize, usize, usize),
    width: usize,
    height: usize,
    stack: &mut Vec<(u8, u32)>,
    out: &mut [u32],
) {
    let target = TileTarget {
        vis: out,
        stride: tw,
        col_base: c0,
        width,
        height,
    };
    process_tile(blocks, device, c0, r0, tw, th, target, stack);
}

/// Destino de la visibilidad de una tesela de esquinas.
struct TileTarget<'v> {
    vis: &'v mut [u32],
    stride: usize,
    col_base: usize,
    width: usize,
    height: usize,
}

#[allow(clippy::too_many_arguments)]
fn process_tile<D: DevicePoints + ?Sized>(
    blocks: &MeshBlocks,
    device: &D,
    tc0: usize,
    tr0: usize,
    tw: usize,
    th: usize,
    mut target: TileTarget,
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
            let (start, end) = block_range(blocks.cells_x, blocks.cells_y, idx);
            for_cells_rev(blocks, device, start, end, |t, corners| {
                process_cell(t, corners, &mut state, &mut remaining, &mut target);
                remaining != 0
            });
            continue;
        }
        blocks.push_children((level, idx), stack, |b| state.has_uncovered(b));
    }
}

/// Esquinas de dispositivo de una celda: `[v00, v10, v01, v11]`.
type CellCorners = [[f32; 2]; 4];

/// Recorre las celdas `start..end` de mayor a menor índice con sus cuatro
/// esquinas. Las esquinas izquierdas de una celda son las derechas de la
/// anterior en la misma fila, así que cada vértice se lee una sola vez.
/// Se detiene cuando `f` devuelve `false`.
#[inline(always)]
fn for_cells_rev<D: DevicePoints + ?Sized>(
    blocks: &MeshBlocks,
    device: &D,
    start: usize,
    end: usize,
    f: impl FnMut(usize, CellCorners) -> bool,
) {
    device.for_cells_rev(blocks.cols, blocks.cells_x, start, end, f);
}

fn process_cell(
    t: usize,
    corners: CellCorners,
    state: &mut TileState,
    remaining: &mut usize,
    target: &mut TileTarget,
) {
    let [v00, v10, v01, v11] = corners;
    let (width, height) = (target.width, target.height);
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
                target.vis[lr * target.stride + col - target.col_base] =
                    if hit1 { key1 } else { key0 };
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
pub(super) struct BBox {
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

/// Primer y último píxel de los `count` desde `first` cuyo cuadrado cerrado
/// `[p, p + 1]` toca el intervalo `[min, max]`: la misma condición que
/// `box_meets_pixel`, sin holgura. Vacío si el primero pasa del último.
#[inline(always)]
fn met_pixels(min: f32, max: f32, first: usize, count: usize) -> [i64; 2] {
    let lo = (min.ceil() as i64).saturating_sub(1);
    let hi = max.floor() as i64;
    [lo.max(first as i64), hi.min((first + count - 1) as i64)]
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
        let [lo, hi] = met_pixels(min_x, max_x, self.tc0, self.tw);
        let [rlo, rhi] = met_pixels(min_y, max_y, self.tr0, self.th);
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

/// Memoria de un hilo para refinar teselas, reutilizada entre teselas.
pub(super) struct RefineScratch {
    sx: Vec<f32>,
    sy: Vec<f32>,
    remaining: Vec<u32>,
    pix_map: Vec<u32>,
    stack: Vec<(u8, u32)>,
}

impl RefineScratch {
    pub(super) fn new() -> Self {
        Self {
            sx: Vec::new(),
            sy: Vec::new(),
            remaining: Vec::new(),
            pix_map: vec![u32::MAX; TILE_MAX * TILE_MAX],
            stack: Vec::with_capacity(64),
        }
    }
}

/// Píxeles refinados de una tesela con sus muestras y su visibilidad.
struct RefineJob<'a> {
    state: PixelTile,
    n: usize,
    active: usize,
    sx: &'a [f32],
    sy: &'a [f32],
    remaining: &'a mut [u32],
    pix_map: &'a [u32],
    vis: &'a mut [u32],
}

/// Rasteriza las muestras interiores de los píxeles refinados `pixels` (índices
/// absolutos dentro de la tesela `(c0, r0, tw, th)`), con el mismo recorrido
/// decreciente de bloques que la base. Deja en `out`, que debe llegar a cero,
/// `offsets.len()` claves por píxel en el orden de `pixels`.
#[allow(clippy::too_many_arguments)]
pub(super) fn refine_tile<D: DevicePoints + ?Sized>(
    blocks: &MeshBlocks,
    device: &D,
    (c0, r0, tw, th): (usize, usize, usize, usize),
    width: usize,
    pixels: &[u32],
    offsets: &[[f32; 2]],
    scratch: &mut RefineScratch,
    out: &mut [u32],
) {
    let n = offsets.len();
    let m = pixels.len();
    if m == 0 || n == 0 {
        return;
    }
    let mut state = PixelTile::new(c0, r0, tw, th);
    let RefineScratch {
        sx,
        sy,
        remaining,
        pix_map,
        stack,
    } = scratch;
    sx.clear();
    sy.clear();
    remaining.clear();
    remaining.resize(m, n as u32);
    for (local, &pixel) in pixels.iter().enumerate() {
        let col = pixel as usize % width;
        let row = pixel as usize / width;
        let (lc, lr) = (col - c0, row - r0);
        pix_map[lr * TILE_MAX + lc] = local as u32;
        state.rows[lr] |= 1u64 << lc;
        for offset in offsets {
            sx.push(col as f32 + offset[0]);
            sy.push(row as f32 + offset[1]);
        }
    }
    let mut job = RefineJob {
        state,
        n,
        active: m,
        sx,
        sy,
        remaining,
        pix_map,
        vis: out,
    };
    refine_traverse(blocks, device, &mut job, stack);
    for &pixel in pixels {
        let (lc, lr) = (pixel as usize % width - c0, pixel as usize / width - r0);
        pix_map[lr * TILE_MAX + lc] = u32::MAX;
    }
}

fn refine_traverse<D: DevicePoints + ?Sized>(
    blocks: &MeshBlocks,
    device: &D,
    job: &mut RefineJob,
    stack: &mut Vec<(u8, u32)>,
) {
    stack.clear();
    let top = blocks.levels.len() - 1;
    let root = &blocks.levels[top][0];
    if job
        .state
        .has_pending(root.min_x, root.min_y, root.max_x, root.max_y)
    {
        stack.push((top as u8, 0));
    }
    while let Some((level, idx)) = stack.pop() {
        if job.active == 0 {
            break;
        }
        let level = level as usize;
        let idx = idx as usize;
        let bbox = &blocks.levels[level][idx];
        if !job
            .state
            .has_pending(bbox.min_x, bbox.min_y, bbox.max_x, bbox.max_y)
        {
            continue;
        }
        if level == 0 {
            let (start, end) = block_range(blocks.cells_x, blocks.cells_y, idx);
            for_cells_rev(blocks, device, start, end, |t, corners| {
                refine_cell(t, corners, job);
                job.active != 0
            });
            continue;
        }
        let state = &job.state;
        blocks.push_children((level, idx), stack, |b| {
            state.has_pending(b.min_x, b.min_y, b.max_x, b.max_y)
        });
    }
}

/// Caja `[min_x, max_x, min_y, max_y]` de un triángulo.
#[inline(always)]
fn triangle_box(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> [f32; 4] {
    [
        a[0].min(b[0]).min(c[0]),
        a[0].max(b[0]).max(c[0]),
        a[1].min(b[1]).min(c[1]),
        a[1].max(b[1]).max(c[1]),
    ]
}

#[inline(always)]
fn box_meets_pixel(b: &[f32; 4], px0: f32, py0: f32) -> bool {
    b[1] >= px0 && b[0] <= px0 + 1.0 && b[3] >= py0 && b[2] <= py0 + 1.0
}

fn refine_cell(t: usize, corners: CellCorners, job: &mut RefineJob) {
    let [v00, v10, v01, v11] = corners;
    let cell_min_x = v00[0].min(v10[0]).min(v01[0]).min(v11[0]);
    let cell_max_x = v00[0].max(v10[0]).max(v01[0]).max(v11[0]);
    let cell_min_y = v00[1].min(v10[1]).min(v01[1]).min(v11[1]);
    let cell_max_y = v00[1].max(v10[1]).max(v01[1]).max(v11[1]);
    let state = &job.state;
    let [lo, hi] = met_pixels(cell_min_x, cell_max_x, state.tc0, state.tw);
    let [rlo, rhi] = met_pixels(cell_min_y, cell_max_y, state.tr0, state.th);
    if lo > hi || rlo > rhi {
        return;
    }
    let w = (hi - lo + 1) as u32;
    let mask: u64 = if w >= 64 {
        u64::MAX
    } else {
        ((1u64 << w) - 1) << (lo - job.state.tc0 as i64)
    };
    let (lr0, lr1) = (
        (rlo - job.state.tr0 as i64) as usize,
        (rhi - job.state.tr0 as i64) as usize,
    );
    // La mayoría de las celdas no tiene píxeles pendientes debajo: se
    // descartan antes de calcular las aristas.
    if job.state.rows[lr0..=lr1].iter().all(|row| row & mask == 0) {
        return;
    }
    let tris = [
        (edge_coeffs(v01, v10, v11), triangle_box(v01, v10, v11)),
        (edge_coeffs(v00, v01, v10), triangle_box(v00, v01, v10)),
    ];
    let key0 = (t * 2 + 1) as u32;
    let keys = [key0 + 1, key0];
    for row in rlo..=rhi {
        let lr = (row - job.state.tr0 as i64) as usize;
        let mut bits = job.state.rows[lr] & mask;
        while bits != 0 {
            let lc = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            refine_pixel(job, lr, lc, &tris, keys);
        }
    }
}

type RefineTri = (([f32; 9], bool), [f32; 4]);

#[inline(always)]
fn refine_pixel(job: &mut RefineJob, lr: usize, lc: usize, tris: &[RefineTri; 2], keys: [u32; 2]) {
    let local = job.pix_map[lr * TILE_MAX + lc] as usize;
    let n = job.n;
    let base = local * n;
    let px0 = (job.state.tc0 + lc) as f32;
    let py0 = (job.state.tr0 + lr) as f32;
    let mut hit = 0u32;
    for (k, ((coeffs, ok), tri_box)) in tris.iter().enumerate() {
        if (k == 0 || job.remaining[local] > hit) && box_meets_pixel(tri_box, px0, py0) {
            hit += test_tile_samples(
                coeffs,
                *ok,
                keys[k],
                &job.sx[base..base + n],
                &job.sy[base..base + n],
                &mut job.vis[base..base + n],
            );
        }
    }
    if hit > 0 {
        job.remaining[local] -= hit;
        if job.remaining[local] == 0 {
            job.state.rows[lr] &= !(1u64 << lc);
            job.active -= 1;
        }
    }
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

#[cfg(test)]
#[path = "block_tests.rs"]
mod block_tests;
