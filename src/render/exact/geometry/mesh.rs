//! Malla de Gouraud en retícula (sombreado tipo 5) para el modo exacto.

use super::{Run, Scratch};
use crate::error::Error;
use crate::geom::Point;
use crate::shading::{MeshVertex, VertexSource};

/// Celdas por lado de un bloque base de la jerarquía implícita.
const BASE_BLOCK: usize = 2;

/// Caja envolvente en `f32`, con los extremos redondeados hacia fuera.
#[derive(Debug, Clone, Copy)]
struct BBox {
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
}

impl BBox {
    fn empty() -> Self {
        Self {
            min_x: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            min_y: f32::INFINITY,
            max_y: f32::NEG_INFINITY,
        }
    }

    #[inline]
    fn include(&mut self, x: f32, y: f32) {
        if x < self.min_x {
            self.min_x = x;
        }
        if x > self.max_x {
            self.max_x = x;
        }
        if y < self.min_y {
            self.min_y = y;
        }
        if y > self.max_y {
            self.max_y = y;
        }
    }

    fn union(&mut self, other: &BBox) {
        if other.min_x < self.min_x {
            self.min_x = other.min_x;
        }
        if other.max_x > self.max_x {
            self.max_x = other.max_x;
        }
        if other.min_y < self.min_y {
            self.min_y = other.min_y;
        }
        if other.max_y > self.max_y {
            self.max_y = other.max_y;
        }
    }

    /// Redondea los extremos en un ulp hacia fuera para que ningún vértice quede fuera.
    fn outward(mut self) -> Self {
        self.min_x = self.min_x.next_down();
        self.max_x = self.max_x.next_up();
        self.min_y = self.min_y.next_down();
        self.max_y = self.max_y.next_up();
        self
    }

    #[inline]
    fn contains(&self, p: Point) -> bool {
        p.x >= self.min_x as f64
            && p.x <= self.max_x as f64
            && p.y >= self.min_y as f64
            && p.y <= self.max_y as f64
    }
}

/// Malla de Gouraud en retícula (sombreado tipo 5).
#[derive(Debug, Clone)]
pub struct MeshShape {
    columns: usize,
    rows: usize,
    levels: Vec<Vec<BBox>>,
    dims: Vec<(usize, usize)>,
}

impl MeshShape {
    /// Construye la jerarquía implícita de cajas sobre la retícula de vértices.
    pub fn new<V: VertexSource + ?Sized>(
        columns: u32,
        rows: u32,
        vertices: &V,
    ) -> Result<Self, Error> {
        if columns < 2 || rows < 2 {
            return Err(Error::Invalid(
                "la malla necesita al menos dos filas y dos columnas".into(),
            ));
        }
        let cols = columns as usize;
        let row_count = rows as usize;
        let expected = cols
            .checked_mul(row_count)
            .ok_or_else(|| Error::Invalid("dimensiones de malla desbordadas".into()))?;
        if vertices.vertex_count() != expected {
            return Err(Error::Invalid(
                "el número de vértices no coincide con columns × rows".into(),
            ));
        }
        let cells_x = cols - 1;
        let cells_y = row_count - 1;
        let blocks_x = cells_x.div_ceil(BASE_BLOCK);
        let blocks_y = cells_y.div_ceil(BASE_BLOCK);

        let mut base = vec![BBox::empty(); blocks_x * blocks_y];
        for block_y in 0..blocks_y {
            let cell_y0 = block_y * BASE_BLOCK;
            let cell_y1 = (cell_y0 + BASE_BLOCK).min(cells_y);
            for block_x in 0..blocks_x {
                let cell_x0 = block_x * BASE_BLOCK;
                let cell_x1 = (cell_x0 + BASE_BLOCK).min(cells_x);
                let mut bbox = BBox::empty();
                for vy in cell_y0..=cell_y1 {
                    let row = vy * cols;
                    for vx in cell_x0..=cell_x1 {
                        let vertex = vertices.vertex(row + vx);
                        bbox.include(vertex.x, vertex.y);
                    }
                }
                base[block_y * blocks_x + block_x] = bbox.outward();
            }
        }

        let mut levels = vec![base];
        let mut dims = vec![(blocks_x, blocks_y)];
        loop {
            let (prev_w, prev_h) = *dims.last().expect("nivel base");
            if prev_w == 1 && prev_h == 1 {
                break;
            }
            let next_w = prev_w.div_ceil(2);
            let next_h = prev_h.div_ceil(2);
            let prev = levels.last().expect("nivel anterior");
            let mut next = vec![BBox::empty(); next_w * next_h];
            for y in 0..next_h {
                for x in 0..next_w {
                    let mut bbox = BBox::empty();
                    for dy in 0..2 {
                        let cy = y * 2 + dy;
                        if cy >= prev_h {
                            continue;
                        }
                        for dx in 0..2 {
                            let cx = x * 2 + dx;
                            if cx >= prev_w {
                                continue;
                            }
                            bbox.union(&prev[cy * prev_w + cx]);
                        }
                    }
                    next[y * next_w + x] = bbox;
                }
            }
            levels.push(next);
            dims.push((next_w, next_h));
        }

        Ok(Self {
            columns: cols,
            rows: row_count,
            levels,
            dims,
        })
    }

    /// `out.len() == run.t.len()`. `None` donde ningún triángulo cubre la muestra.
    pub fn color<V: VertexSource + ?Sized>(
        &self,
        vertices: &V,
        run: &Run<'_>,
        scratch: &mut Scratch,
        out: &mut [Option<[f32; 3]>],
    ) {
        assert_eq!(
            out.len(),
            run.t.len(),
            "out debe tener una ranura por muestra"
        );
        for slot in out.iter_mut() {
            *slot = None;
        }
        let n = run.t.len();
        if n == 0 {
            return;
        }
        scratch.mesh_triangles.clear();
        scratch.mesh_triangles.resize(n, u32::MAX);
        for (i, slot) in scratch.mesh_triangles.iter_mut().enumerate() {
            let p = run.point(i);
            if let Some(triangle) = self.find_triangle(vertices, p, &mut scratch.mesh_heap) {
                *slot = triangle;
            }
        }
        let cells_x = self.columns - 1;
        for i in 0..n {
            let triangle = scratch.mesh_triangles[i];
            if triangle == u32::MAX {
                continue;
            }
            let p = run.point(i);
            out[i] = self.triangle_color(vertices, cells_x, triangle, p);
        }
    }

    fn find_triangle<V: VertexSource + ?Sized>(
        &self,
        vertices: &V,
        p: Point,
        heap: &mut Vec<(u32, u32, u32, u32)>,
    ) -> Option<u32> {
        let cols = self.columns;
        let cells_x = cols - 1;
        let cells_y = self.rows - 1;
        let top_level = (self.levels.len() - 1) as u32;
        let root_bbox = self.levels[top_level as usize][0];
        if !root_bbox.contains(p) {
            return None;
        }
        heap.clear();
        let root_max = triangle_index_max(cells_x, cells_y, top_level, 0, 0);
        heap_push(heap, (root_max, top_level, 0, 0));
        let mut best: Option<u32> = None;
        while let Some((max_tri, level_u32, bx_u32, by_u32)) = heap_pop(heap) {
            if let Some(current) = best
                && max_tri <= current
            {
                break;
            }
            let level = level_u32 as usize;
            let bx = bx_u32 as usize;
            let by = by_u32 as usize;
            if level == 0 {
                let cell_x0 = bx * BASE_BLOCK;
                let cell_x1 = (cell_x0 + BASE_BLOCK).min(cells_x);
                let cell_y0 = by * BASE_BLOCK;
                let cell_y1 = (cell_y0 + BASE_BLOCK).min(cells_y);
                'leaf: for cell_y in (cell_y0..cell_y1).rev() {
                    let row0 = cell_y * cols;
                    let row1 = row0 + cols;
                    for cell_x in (cell_x0..cell_x1).rev() {
                        let idx00 = row0 + cell_x;
                        let idx10 = idx00 + 1;
                        let idx01 = row1 + cell_x;
                        let idx11 = idx01 + 1;
                        let cell_index = cell_y * cells_x + cell_x;
                        let tri_a = (cell_index * 2) as u32;
                        let tri_b = tri_a + 1;
                        if tri_b <= best.unwrap_or(0) {
                            break 'leaf;
                        }
                        let v00 = vertices.vertex(idx00);
                        let v10 = vertices.vertex(idx10);
                        let v01 = vertices.vertex(idx01);
                        let v11 = vertices.vertex(idx11);
                        let min_x = v00.x.min(v10.x).min(v01.x).min(v11.x);
                        let max_x = v00.x.max(v10.x).max(v01.x).max(v11.x);
                        let min_y = v00.y.min(v10.y).min(v01.y).min(v11.y);
                        let max_y = v00.y.max(v10.y).max(v01.y).max(v11.y);
                        if p.x < min_x as f64
                            || p.x > max_x as f64
                            || p.y < min_y as f64
                            || p.y > max_y as f64
                        {
                            continue;
                        }
                        if point_in_triangle(v01, v10, v11, p) {
                            best = Some(best.map_or(tri_b, |b| b.max(tri_b)));
                            break 'leaf;
                        }
                        if point_in_triangle(v00, v01, v10, p) {
                            best = Some(best.map_or(tri_a, |b| b.max(tri_a)));
                            break 'leaf;
                        }
                    }
                }
            } else {
                let child_level = level - 1;
                let (child_w, child_h) = self.dims[child_level];
                let base_x = bx * 2;
                let base_y = by * 2;
                for dy in 0..2 {
                    let cy = base_y + dy;
                    if cy >= child_h {
                        continue;
                    }
                    for dx in 0..2 {
                        let cx = base_x + dx;
                        if cx >= child_w {
                            continue;
                        }
                        let bbox = self.levels[child_level][cy * child_w + cx];
                        if !bbox.contains(p) {
                            continue;
                        }
                        let max_tri =
                            triangle_index_max(cells_x, cells_y, child_level as u32, cx, cy);
                        heap_push(heap, (max_tri, child_level as u32, cx as u32, cy as u32));
                    }
                }
            }
        }
        best
    }

    fn triangle_color<V: VertexSource + ?Sized>(
        &self,
        vertices: &V,
        cells_x: usize,
        triangle: u32,
        p: Point,
    ) -> Option<[f32; 3]> {
        let cell = (triangle / 2) as usize;
        let second = triangle & 1 != 0;
        let cell_y = cell / cells_x;
        let cell_x = cell % cells_x;
        let cols = self.columns;
        let row0 = cell_y * cols;
        let row1 = row0 + cols;
        let idx00 = row0 + cell_x;
        let idx10 = idx00 + 1;
        let idx01 = row1 + cell_x;
        let idx11 = idx01 + 1;
        let (a, b, c) = if second {
            (
                vertices.vertex(idx01),
                vertices.vertex(idx10),
                vertices.vertex(idx11),
            )
        } else {
            (
                vertices.vertex(idx00),
                vertices.vertex(idx01),
                vertices.vertex(idx10),
            )
        };
        let ax = a.x as f64;
        let ay = a.y as f64;
        let bx = b.x as f64;
        let by = b.y as f64;
        let cx = c.x as f64;
        let cy = c.y as f64;
        let d = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
        if d == 0.0 {
            return None;
        }
        let n0 = (bx - p.x) * (cy - p.y) - (by - p.y) * (cx - p.x);
        let n1 = (cx - p.x) * (ay - p.y) - (cy - p.y) * (ax - p.x);
        let n2 = (ax - p.x) * (by - p.y) - (ay - p.y) * (bx - p.x);
        let w0 = n0 / d;
        let w1 = n1 / d;
        let w2 = n2 / d;
        let mut rgb = [0.0f32; 3];
        for channel in 0..3 {
            let c0 = a.color[channel] as f32 / 255.0;
            let c1 = b.color[channel] as f32 / 255.0;
            let c2 = c.color[channel] as f32 / 255.0;
            let value = w0 * c0 as f64 + w1 * c1 as f64 + w2 * c2 as f64;
            rgb[channel] = (value as f32).clamp(0.0, 1.0);
        }
        Some(rgb)
    }
}

/// Índice máximo de triángulo (el segundo de la última celda) de un bloque.
#[inline]
fn triangle_index_max(cells_x: usize, cells_y: usize, level: u32, bx: usize, by: usize) -> u32 {
    let side = BASE_BLOCK << level;
    let last_x = ((bx + 1) * side).min(cells_x).max(1) - 1;
    let last_y = ((by + 1) * side).min(cells_y).max(1) - 1;
    let cell_index = last_y * cells_x + last_x;
    (cell_index * 2 + 1) as u32
}

/// Cola de máximo binaria sobre `(índice_max, nivel, bx, by)`.
fn heap_push(heap: &mut Vec<(u32, u32, u32, u32)>, item: (u32, u32, u32, u32)) {
    heap.push(item);
    let mut index = heap.len() - 1;
    while index > 0 {
        let parent = (index - 1) / 2;
        if heap[parent].0 >= item.0 {
            break;
        }
        heap[index] = heap[parent];
        index = parent;
    }
    heap[index] = item;
}

fn heap_pop(heap: &mut Vec<(u32, u32, u32, u32)>) -> Option<(u32, u32, u32, u32)> {
    let len = heap.len();
    if len == 0 {
        return None;
    }
    let top = heap[0];
    let last = heap.pop().expect("montículo no vacío");
    if len == 1 {
        return Some(top);
    }
    let mut index = 0usize;
    loop {
        let left = index * 2 + 1;
        if left >= heap.len() {
            break;
        }
        let right = left + 1;
        let child = if right < heap.len() && heap[right].0 > heap[left].0 {
            right
        } else {
            left
        };
        if heap[child].0 <= last.0 {
            break;
        }
        heap[index] = heap[child];
        index = child;
    }
    heap[index] = last;
    Some(top)
}

#[inline]
fn point_in_triangle(a: MeshVertex, b: MeshVertex, c: MeshVertex, p: Point) -> bool {
    let ax = a.x as f64;
    let ay = a.y as f64;
    let bx = b.x as f64;
    let by = b.y as f64;
    let cx = c.x as f64;
    let cy = c.y as f64;
    let d = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
    if d == 0.0 {
        return false;
    }
    let n0 = (bx - p.x) * (cy - p.y) - (by - p.y) * (cx - p.x);
    let n1 = (cx - p.x) * (ay - p.y) - (cy - p.y) * (ax - p.x);
    let n2 = (ax - p.x) * (by - p.y) - (ay - p.y) * (bx - p.x);
    if d > 0.0 {
        n0 >= 0.0 && n1 >= 0.0 && n2 >= 0.0
    } else {
        n0 <= 0.0 && n1 <= 0.0 && n2 <= 0.0
    }
}
