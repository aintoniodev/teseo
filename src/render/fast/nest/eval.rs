//! Evaluación de un mosaico anidado con el modelo de la referencia de la arena.
//!
//! El modelo es el de `ref_babel` en `medir/referencia.py` de pdf-arena
//! (Fidelidad, `babel` y `babel_medias`): 16 muestras por píxel en
//! `((i + 0,5)/4, (j + 0,5)/4)`; cada muestra baja de nivel mientras el píxel
//! mida 0,6 celdas o menos y, al parar, toma el color medio exacto de la celda
//! de ese nivel. Aquí el color medio sale de las áreas de la propia celda
//! (`model.rs`) y la bajada sigue las matrices de los patrones de la escena.
//!
//! Un bloque de píxeles baja de golpe por los niveles mientras las cuatro
//! muestras de sus esquinas caigan en la misma baldosa y en la misma casilla.
//! Si la casilla es lisa, o el bloque ya pasó del umbral, el bloque entero
//! tiene un solo color y no hacen falta las 16 muestras de cada píxel.

use super::model::{Cell, Model, STOP_AREA, Slot};
use crate::geom::Matrix;

/// Muestras por lado de píxel: `(i + 0,5) / 4`.
const SAMPLE_OFFSETS: [f64; 4] = [0.125, 0.375, 0.625, 0.875];
/// Margen de las muestras extremas respecto al borde del píxel.
const HULL_MARGIN: f64 = 0.125;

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

    /// Color del píxel `(x, y)`: la media de sus 16 muestras.
    #[cfg(test)]
    pub fn pixel(&self, x: i32, y: i32) -> [u8; 3] {
        self.pixel_from(&self.root, x, y)
    }

    /// Escribe en `out` (filas de `stride` píxeles, con el píxel `(x_base,
    /// y_base)` en el primero) los colores del bloque `[x0, x1) × [y0, y1)`.
    pub fn render_block(&self, block: &mut Block<'_>, x0: i32, y0: i32, x1: i32, y1: i32) {
        self.block(&self.root, block, [x0, y0, x1, y1]);
    }

    fn block(&self, frame: &Frame, out: &mut Block<'_>, area: [i32; 4]) {
        let [x0, y0, x1, y1] = area;
        let mut frame = *frame;
        loop {
            let cell = &self.cells[frame.cell as usize];
            if frame.area > STOP_AREA * cell.area {
                out.fill(area, to_bytes(cell.mean.map(f64::from)));
                return;
            }
            match self.uniform(cell, &frame, area) {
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
            out.fill(area, self.pixel_from(&frame, x0, y0));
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

    /// Casilla única que contiene las muestras extremas del bloque, con el
    /// desplazamiento de su baldosa.
    fn uniform(&self, cell: &Cell, frame: &Frame, area: [i32; 4]) -> Option<(Slot, (f64, f64))> {
        let [x0, y0, x1, y1] = area;
        let lo_x = f64::from(x0) + HULL_MARGIN - self.origin.0;
        let lo_y = f64::from(y0) + HULL_MARGIN - self.origin.1;
        let (w, h) = (
            f64::from(x1 - x0) - 2.0 * HULL_MARGIN,
            f64::from(y1 - y0) - 2.0 * HULL_MARGIN,
        );
        let (bx, by) = frame.point(lo_x, lo_y);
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

    fn pixel_from(&self, frame: &Frame, x: i32, y: i32) -> [u8; 3] {
        let cell = &self.cells[frame.cell as usize];
        let ux = f64::from(x) + SAMPLE_OFFSETS[0] - self.origin.0;
        let uy = f64::from(y) + SAMPLE_OFFSETS[0] - self.origin.1;
        let (mut row_x, mut row_y) = frame.point(ux, uy);
        let (step_x, step_y) = (0.25 * frame.a, 0.25 * frame.b);
        let (next_x, next_y) = (0.25 * frame.c, 0.25 * frame.d);
        let mut sum = [0.0f64; 3];
        let mut hit = Hit::NONE;
        for _ in 0..4 {
            let (mut px, mut py) = (row_x, row_y);
            for _ in 0..4 {
                let color = match hit.get(px, py) {
                    Some(color) => color,
                    None => self.sample_first(cell, frame.area, px, py, &mut hit),
                };
                for (total, value) in sum.iter_mut().zip(color) {
                    *total += f64::from(value);
                }
                px += step_x;
                py += step_y;
            }
            row_x += next_x;
            row_y += next_y;
        }
        to_bytes(sum.map(|total| total / 16.0))
    }

    /// Primera muestra en una casilla: igual que `sample`, pero deja en `hit`
    /// la casilla si su color ya es el final, para las muestras vecinas.
    #[inline(always)]
    fn sample_first(&self, cell: &Cell, area: f64, px: f64, py: f64, hit: &mut Hit) -> [f32; 3] {
        if area > STOP_AREA * cell.area {
            return cell.mean;
        }
        let (tx, qx) = local(px, cell.bbox.x0(), cell.step_x, cell.inv_step_x);
        let (ty, qy) = local(py, cell.bbox.y0(), cell.step_y, cell.inv_step_y);
        let nx = cell.xs.len() - 1;
        let (ix, iy) = (cell.axis_x.index(qx), cell.axis_y.index(qy));
        let color = match cell.slots[iy * nx + ix] {
            Slot::Solid(color) => color,
            Slot::Child(index) => {
                let child = &cell.children[index as usize];
                if area > child.stop_area {
                    child.mean
                } else {
                    let inv = &child.inv;
                    let (cx, cy) = (
                        inv.a * qx + inv.c * qy + inv.e,
                        inv.b * qx + inv.d * qy + inv.f,
                    );
                    return self.sample(
                        &self.cells[child.cell as usize],
                        area * child.det_abs,
                        cx,
                        cy,
                    );
                }
            }
        };
        *hit = Hit {
            off: (offset(tx, cell.step_x), offset(ty, cell.step_y)),
            x: (cell.xs[ix], cell.xs[ix + 1]),
            y: (cell.ys[iy], cell.ys[iy + 1]),
            color,
        };
        color
    }

    /// Color de una muestra: baja por los hijos hasta una casilla lisa o hasta
    /// que el píxel pase del umbral.
    #[inline(always)]
    fn sample(&self, first: &Cell, first_area: f64, mut px: f64, mut py: f64) -> [f32; 3] {
        let mut area = first_area;
        let mut cell = first;
        loop {
            if area > STOP_AREA * cell.area {
                return cell.mean;
            }
            let (_, qx) = local(px, cell.bbox.x0(), cell.step_x, cell.inv_step_x);
            let (_, qy) = local(py, cell.bbox.y0(), cell.step_y, cell.inv_step_y);
            let nx = cell.xs.len() - 1;
            match cell.slots[cell.axis_y.index(qy) * nx + cell.axis_x.index(qx)] {
                Slot::Solid(color) => return color,
                Slot::Child(index) => {
                    let child = &cell.children[index as usize];
                    if area > child.stop_area {
                        return child.mean;
                    }
                    let inv = &child.inv;
                    px = inv.a * qx + inv.c * qy + inv.e;
                    py = inv.b * qx + inv.d * qy + inv.f;
                    area *= child.det_abs;
                    cell = &self.cells[child.cell as usize];
                }
            }
        }
    }
}

/// Última casilla de color final que visitó una muestra del píxel.
struct Hit {
    off: (f64, f64),
    x: (f64, f64),
    y: (f64, f64),
    color: [f32; 3],
}

impl Hit {
    const NONE: Hit = Hit {
        off: (0.0, 0.0),
        x: (0.0, 0.0),
        y: (0.0, 0.0),
        color: [0.0; 3],
    };

    /// Color si el punto cae en la casilla guardada, con la misma cuenta de
    /// coordenada local que el camino largo.
    #[inline(always)]
    fn get(&self, px: f64, py: f64) -> Option<[f32; 3]> {
        let (qx, qy) = (px - self.off.0, py - self.off.1);
        (qx >= self.x.0 && qx < self.x.1 && qy >= self.y.0 && qy < self.y.1).then_some(self.color)
    }
}

/// Destino de un bloque de colores.
pub struct Block<'a> {
    pub out: &'a mut [u8],
    pub stride: usize,
    pub x_base: i32,
    pub y_base: i32,
}

impl Block<'_> {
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

/// Baldosa y coordenada local. En la baldosa cero la resta no cambia nada
/// (`0 * paso = 0`), así que se conservan las cifras cerca del origen.
#[inline(always)]
fn local(point: f64, lo: f64, step: f64, inv_step: f64) -> (f64, f64) {
    let tile = ((point - lo) * inv_step).floor();
    (tile, point - tile * step)
}

#[inline(always)]
fn offset(tile: f64, step: f64) -> f64 {
    tile * step
}

fn to_bytes(color: [f64; 3]) -> [u8; 3] {
    color.map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8)
}
