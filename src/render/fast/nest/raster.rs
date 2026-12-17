//! Rasterización de arriba abajo de un mosaico anidado.
//!
//! Recorre las celdas una vez por instancia, no una vez por píxel: cada
//! rectángulo visible de la partición de una celda se proyecta a dispositivo y
//! se recorta contra los píxeles con área exacta. Las celdas cuyo tamaño en
//! dispositivo baja del umbral aportan su color medio por su área.

use super::area::{Poly, clip_rect, clip_x, clip_y};
use super::{ChildRef, Nest, Slot};
use crate::geom::Matrix;
use crate::image::Image;
use crate::pool;

/// Banda de píxeles donde se acumula color por área.
struct Band {
    width: usize,
    y0: usize,
    y1: usize,
    acc: Vec<f32>,
}

impl Band {
    fn new(width: usize, y0: usize, y1: usize) -> Self {
        Self {
            width,
            y0,
            y1,
            acc: vec![0.0; width * (y1 - y0) * 3],
        }
    }

    #[inline(always)]
    fn add(&mut self, px: usize, py: usize, color: [f32; 3], area: f64) {
        if py < self.y0 || py >= self.y1 || px >= self.width {
            return;
        }
        let index = ((py - self.y0) * self.width + px) * 3;
        let a = area as f32;
        self.acc[index] += color[0] * a;
        self.acc[index + 1] += color[1] * a;
        self.acc[index + 2] += color[2] * a;
    }

    fn to_rows(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.acc.len());
        for value in &self.acc {
            out.push((f64::from(*value) * 255.0).round().clamp(0.0, 255.0) as u8);
        }
        out
    }
}

/// Pinta un polígono convexo de color uniforme en la banda.
#[inline(always)]
fn clip_axis_buf(
    src: &[(f64, f64); 16],
    len: usize,
    dst: &mut [(f64, f64); 16],
    x_axis: bool,
    bound: f64,
    greater: bool,
) -> usize {
    let mut out = 0usize;
    if len == 0 {
        return 0;
    }
    let coord = |p: (f64, f64)| if x_axis { p.0 } else { p.1 };
    let inside = |p: (f64, f64)| {
        let v = coord(p);
        if greater { v >= bound } else { v <= bound }
    };
    let mut prev = src[len - 1];
    let mut prev_in = inside(prev);
    for &cur in src.iter().take(len) {
        let cur_in = inside(cur);
        if cur_in != prev_in {
            let a = coord(prev);
            let b = coord(cur);
            let t = (bound - a) / (b - a);
            let point = if x_axis {
                (bound, prev.1 + t * (cur.1 - prev.1))
            } else {
                (prev.0 + t * (cur.0 - prev.0), bound)
            };
            if out < 16 {
                dst[out] = point;
                out += 1;
            }
        }
        if cur_in && out < 16 {
            dst[out] = cur;
            out += 1;
        }
        prev = cur;
        prev_in = cur_in;
    }
    out
}

#[inline(always)]
fn area_in_pixel(poly: &Poly, px: f64, py: f64) -> f64 {
    let mut a = [(0.0, 0.0); 16];
    let mut b = [(0.0, 0.0); 16];
    let mut len = poly.len.min(16);
    a[..len].copy_from_slice(&poly.pts[..len]);
    len = clip_axis_buf(&a, len, &mut b, true, px, true);
    len = clip_axis_buf(&b, len, &mut a, true, px + 1.0, false);
    len = clip_axis_buf(&a, len, &mut b, false, py, true);
    len = clip_axis_buf(&b, len, &mut a, false, py + 1.0, false);
    if len < 3 {
        return 0.0;
    }
    let (x0, y0) = a[0];
    let mut sum = 0.0;
    for i in 1..len - 1 {
        let (x1, y1) = a[i];
        let (x2, y2) = a[i + 1];
        sum += (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
    }
    0.5 * sum.abs()
}

fn fill_poly(band: &mut Band, poly: &Poly, color: [f32; 3]) {
    if poly.len < 3 {
        return;
    }
    let (min_x, min_y, max_x, max_y) = poly.bbox();
    let x0 = (min_x.floor() as i64).max(0);
    let x1 = (max_x.ceil() as i64).min(band.width as i64);
    let y0 = (min_y.floor() as i64).max(band.y0 as i64);
    let y1 = (max_y.ceil() as i64).min(band.y1 as i64);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    if (x1 - x0) * (y1 - y0) <= 4 {
        for py in y0..y1 {
            for px in x0..x1 {
                let area = area_in_pixel(poly, px as f64, py as f64);
                if area > 1e-9 {
                    band.add(px as usize, py as usize, color, area);
                }
            }
        }
        return;
    }
    for py in y0..y1 {
        let fy0 = py as f64;
        let strip = clip_y(&clip_y(poly, fy0, true), fy0 + 1.0, false);
        if strip.len < 3 {
            continue;
        }
        let (sx0, _, sx1, _) = strip.bbox();
        let cx0 = (sx0.floor() as i64).max(x0);
        let cx1 = (sx1.ceil() as i64).min(x1);
        if cx0 >= cx1 {
            continue;
        }
        let strip_area = strip.area();
        if cx0 + 1 == cx1 && sx0 >= cx0 as f64 && sx1 <= (cx0 + 1) as f64 {
            band.add(cx0 as usize, py as usize, color, strip_area);
            continue;
        }
        for cx in cx0..cx1 {
            let fx0 = cx as f64;
            let piece = clip_x(&clip_x(&strip, fx0, true), fx0 + 1.0, false);
            if piece.len < 3 {
                continue;
            }
            let area = piece.area();
            if area > 1e-12 {
                band.add(cx as usize, py as usize, color, area);
            }
        }
    }
}

impl Nest {
    pub(super) fn render_raster(&self) -> Image {
        let width = self.width as usize;
        let height = self.height as usize;
        if let Some(period) = self.period {
            return self.render_raster_periodic(period);
        }
        let rgb = self.raster_band(
            width,
            0,
            height,
            f64::from(self.width),
            f64::from(self.height),
        );
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }

    fn render_raster_periodic(&self, period: super::Period) -> Image {
        let bx = period.x as usize;
        let by = period.y as usize;
        let width = self.width as usize;
        let height = self.height as usize;
        let block = self.raster_band(bx, 0, by, bx as f64, by as f64);
        let mut rgb = vec![0u8; width * height * 3];
        for row in 0..height {
            let src_row = &block[(row % by) * bx * 3..(row % by + 1) * bx * 3];
            let dst = &mut rgb[row * width * 3..(row + 1) * width * 3];
            super::fill_periodic_row(dst, src_row);
        }
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }

    fn raster_band(
        &self,
        out_width: usize,
        y0: usize,
        y1: usize,
        view_w: f64,
        view_h: f64,
    ) -> Vec<u8> {
        let threads = pool::thread_count();
        let rows = y1 - y0;
        let chunk = rows.div_ceil(threads.max(1)).max(1);
        let collect = std::sync::Mutex::new(Vec::new());
        pool::parallel_chunks(rows, chunk, |_worker, range| {
            let band_start = y0 + range.start;
            let band_end = y0 + range.end;
            let mut band = Band::new(out_width, band_start, band_end);
            self.paint_view(
                &mut band,
                view_w,
                view_h,
                band_start as f64,
                band_end as f64,
            );
            collect.lock().unwrap().push((range.start, band.to_rows()));
        });
        let mut chunks = collect.into_inner().unwrap();
        chunks.sort_unstable_by_key(|(start, _)| *start);
        let mut out = Vec::new();
        for (_, bytes) in chunks {
            out.extend_from_slice(&bytes);
        }
        out
    }

    fn paint_view(&self, band: &mut Band, view_w: f64, view_h: f64, y0: f64, y1: f64) {
        let x0 = 0.0;
        let x1 = view_w;
        let _ = view_h;
        let map = self.root.tiling.to_device;
        // Región inicial: el rectángulo de la vista en coordenadas del patrón raíz.
        let inv = self.root.pattern_map;
        let mut pts = [(0.0, 0.0); 4];
        for (slot, (x, y)) in pts.iter_mut().zip([(x0, y0), (x1, y0), (x1, y1), (x0, y1)]) {
            *slot = inv.apply(x, y);
        }
        let mut poly = Poly {
            pts: [(0.0, 0.0); 16],
            len: 4,
        };
        poly.pts[..4].copy_from_slice(&pts);
        let _ = map;
        self.paint_tiling(
            self.root.tiling.cell,
            &self.root.tiling.geom,
            &poly,
            self.root.tiling.to_device,
            self.root.tiling.area_scale,
            band,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_tiling(
        &self,
        cell_id: u32,
        geom: &super::TilingGeom,
        region_pattern: &Poly,
        map_pattern: Matrix,
        area_scale: f64,
        band: &mut Band,
    ) {
        let Some(cell) = self.cells.get(cell_id as usize) else {
            return;
        };
        let region_area = region_pattern.area();
        if region_area * area_scale <= 1e-12 {
            return;
        }
        if cell.opaque && cell.area * area_scale <= self.mean_area {
            let mut device = *region_pattern;
            device = device.transform(
                map_pattern.a,
                map_pattern.b,
                map_pattern.c,
                map_pattern.d,
                map_pattern.e,
                map_pattern.f,
            );
            fill_poly(band, &device, cell.mean);
            return;
        }
        let (min_x, min_y, max_x, max_y) = region_pattern.bbox();
        let bbox = geom.bbox;
        let (tx0, tx1) = super::area::tile_range(min_x, max_x, bbox.x0(), bbox.x1(), geom.x_step);
        let (ty0, ty1) = super::area::tile_range(min_y, max_y, bbox.y0(), bbox.y1(), geom.y_step);
        for ty in ty0..=ty1 {
            let oy = if ty == 0 {
                0.0
            } else {
                ty as f64 * geom.y_step
            };
            for tx in tx0..=tx1 {
                let ox = if tx == 0 {
                    0.0
                } else {
                    tx as f64 * geom.x_step
                };
                let clipped = super::area::clip_rect(
                    region_pattern,
                    bbox.x0() + ox,
                    bbox.y0() + oy,
                    bbox.x1() + ox,
                    bbox.y1() + oy,
                );
                if clipped.area() * area_scale <= 1e-12 {
                    continue;
                }
                let local = clipped.translate(ox, oy);
                let map = if ox == 0.0 && oy == 0.0 {
                    map_pattern
                } else {
                    Matrix::new(
                        map_pattern.a,
                        map_pattern.b,
                        map_pattern.c,
                        map_pattern.d,
                        map_pattern.a * ox + map_pattern.c * oy + map_pattern.e,
                        map_pattern.b * ox + map_pattern.d * oy + map_pattern.f,
                    )
                };
                self.paint_cell(cell_id, map, &local, area_scale, band);
            }
        }
    }

    fn paint_cell(
        &self,
        cell_id: u32,
        map: Matrix,
        region: &Poly,
        area_scale: f64,
        band: &mut Band,
    ) {
        let Some(cell) = self.cells.get(cell_id as usize) else {
            return;
        };
        let bx0 = cell.xs[0];
        let bx1 = cell.xs[cell.xs.len() - 1];
        let by0 = cell.ys[0];
        let by1 = cell.ys[cell.ys.len() - 1];
        let q = clip_rect(region, bx0, by0, bx1, by1);
        let q_area = q.area();
        if q_area * area_scale <= 1e-12 {
            return;
        }
        if cell.opaque && cell.area * area_scale <= self.mean_area {
            fill_device(band, map, &q, cell.mean);
            return;
        }
        if let Some(compact) = &cell.compact
            && compact.children.iter().all(|&(child, child_cell_id)| {
                let reference = &cell.children[child as usize];
                let child_cell = &self.cells[child_cell_id as usize];
                child_cell.opaque
                    && child_cell.area * area_scale * reference.det_abs <= self.mean_area
            })
        {
            let full = (q_area - cell.area).abs() <= 1e-9 * cell.area.max(1.0);
            self.paint_compact(compact, map, &q, full, band);
            return;
        }
        let (min_x, min_y, max_x, max_y) = q.bbox();
        if let Some((ix0, ix1)) = super::area::grid_range(&cell.xs, min_x, max_x)
            && let Some((iy0, iy1)) = super::area::grid_range(&cell.ys, min_y, max_y)
            && ix0 == ix1
            && iy0 == iy1
            && min_x >= cell.xs[ix0]
            && max_x <= cell.xs[ix0 + 1]
            && min_y >= cell.ys[iy0]
            && max_y <= cell.ys[iy0 + 1]
        {
            let nx = cell.xs.len() - 1;
            let slot = cell.slots[iy0 * nx + ix0];
            self.paint_slot(cell, slot, map, &q, area_scale, band);
            return;
        }
        self.paint_rects(cell, map, &q, area_scale, band);
    }

    fn paint_compact(
        &self,
        compact: &super::Compact,
        map: Matrix,
        region: &Poly,
        full: bool,
        band: &mut Band,
    ) {
        let (min_x, min_y, max_x, max_y) = region.bbox();
        for (rect, color) in compact.base.iter().chain(compact.overlays.iter()) {
            let delta = color;
            if rect.x0() >= max_x || rect.x1() <= min_x || rect.y0() >= max_y || rect.y1() <= min_y
            {
                continue;
            }
            if full {
                let mut quad = Poly {
                    pts: [(0.0, 0.0); 16],
                    len: 4,
                };
                let corners = [
                    (rect.x0(), rect.y0()),
                    (rect.x1(), rect.y0()),
                    (rect.x1(), rect.y1()),
                    (rect.x0(), rect.y1()),
                ];
                for (i, (x, y)) in corners.iter().enumerate() {
                    quad.pts[i] = (map.a * x + map.c * y + map.e, map.b * x + map.d * y + map.f);
                }
                fill_poly(band, &quad, *delta);
                continue;
            }
            let piece = clip_rect(region, rect.x0(), rect.y0(), rect.x1(), rect.y1());
            if piece.len >= 3 && piece.area() > 0.0 {
                fill_device(band, map, &piece, *delta);
            }
        }
    }

    fn paint_rects(
        &self,
        cell: &super::Cell,
        map: Matrix,
        region: &Poly,
        area_scale: f64,
        band: &mut Band,
    ) {
        let (min_x, min_y, max_x, max_y) = region.bbox();
        for rect in &cell.rects {
            if rect.x0 >= max_x || rect.x1 <= min_x || rect.y0 >= max_y || rect.y1 <= min_y {
                continue;
            }
            let piece = clip_rect(region, rect.x0, rect.y0, rect.x1, rect.y1);
            if piece.area() * area_scale <= 1e-12 {
                continue;
            }
            self.paint_slot(cell, rect.slot, map, &piece, area_scale, band);
        }
    }

    fn paint_slot(
        &self,
        cell: &super::Cell,
        slot: Slot,
        map: Matrix,
        piece: &Poly,
        area_scale: f64,
        band: &mut Band,
    ) {
        match slot {
            Slot::Empty => {}
            Slot::Solid(color) => fill_device(band, map, piece, color),
            Slot::Child(index) => {
                let Some(child) = cell.children.get(index as usize) else {
                    return;
                };
                self.paint_child(child, map, piece, area_scale, band);
            }
            Slot::Stack(_) => {}
        }
    }

    fn paint_child(
        &self,
        child: &ChildRef,
        map_parent: Matrix,
        piece_parent: &Poly,
        area_scale_parent: f64,
        band: &mut Band,
    ) {
        let child_scale = area_scale_parent * child.det_abs;
        if let Some(child_cell) = self.cells.get(child.cell as usize)
            && child_cell.opaque
            && child_cell.area * child_scale <= self.mean_area
        {
            fill_device(band, map_parent, piece_parent, child_cell.mean);
            return;
        }
        let inv = child.inv;
        let mapped = piece_parent.transform(inv.a, inv.b, inv.c, inv.d, inv.e, inv.f);
        let map_base = child.forward.then(map_parent);
        let (min_x, min_y, max_x, max_y) = mapped.bbox();
        let geom = &child.geom;
        let bbox = geom.bbox;
        let (tx0, tx1) = super::area::tile_range(min_x, max_x, bbox.x0(), bbox.x1(), geom.x_step);
        let (ty0, ty1) = super::area::tile_range(min_y, max_y, bbox.y0(), bbox.y1(), geom.y_step);
        for ty in ty0..=ty1 {
            let oy = if ty == 0 {
                0.0
            } else {
                ty as f64 * geom.y_step
            };
            for tx in tx0..=tx1 {
                let ox = if tx == 0 {
                    0.0
                } else {
                    tx as f64 * geom.x_step
                };
                let clipped = clip_rect(
                    &mapped,
                    bbox.x0() + ox,
                    bbox.y0() + oy,
                    bbox.x1() + ox,
                    bbox.y1() + oy,
                );
                if clipped.area() * child_scale <= 1e-12 {
                    continue;
                }
                let local = clipped.translate(ox, oy);
                let forward = child.forward;
                let map = if ox == 0.0 && oy == 0.0 {
                    map_base
                } else {
                    let shifted = Matrix::new(
                        forward.a,
                        forward.b,
                        forward.c,
                        forward.d,
                        forward.a * ox + forward.c * oy + forward.e,
                        forward.b * ox + forward.d * oy + forward.f,
                    );
                    shifted.then(map_parent)
                };
                self.paint_cell(child.cell, map, &local, child_scale, band);
            }
        }
    }
}

fn fill_device(band: &mut Band, map: Matrix, local: &Poly, color: [f32; 3]) {
    let device = local.transform(map.a, map.b, map.c, map.d, map.e, map.f);
    fill_poly(band, &device, color);
}
