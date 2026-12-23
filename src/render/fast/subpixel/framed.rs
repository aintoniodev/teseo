//! Figuras con la matriz completa (giro, sesgo o reflejo): anillos de
//! rectángulos y letra diminuta como polígonos, con el área exacta de cada uno
//! en cada subcelda del lote.

use super::Worker;

mod hairline;

use crate::geom::{Matrix, Point, Rect};
use crate::render::fast::flatten::Region;
use crate::render::fast::glyphs::{GlyphBBoxes, LabelPiece};
use crate::render::fast::rect_stroke::{Corner, RectF};
use crate::scene::RunGlyph;
use hairline::{HAIR_WIDTH, SPECK_SIZE};

/// Radio, en píxeles, desde el que se recortan las esquinas redondas y las
/// biseladas: el mismo de los rectángulos alineados.
const CUT_RADIUS: f64 = 0.08;
/// Tramos como mucho del arco de una esquina redonda.
const MAX_ARC_STEPS: usize = 16;
/// Puntos como mucho de un contorno: cuatro arcos y sus extremos.
const MAX_POINTS: usize = 4 * (MAX_ARC_STEPS + 1);

/// Contorno convexo en subpíxeles.
#[derive(Clone, Copy)]
pub(super) struct Contour {
    points: [Point; MAX_POINTS],
    len: usize,
}

impl Contour {
    fn new() -> Self {
        Self {
            points: [Point::new(0.0, 0.0); MAX_POINTS],
            len: 0,
        }
    }

    fn push(&mut self, p: Point) {
        if self.len < MAX_POINTS {
            self.points[self.len] = p;
            self.len += 1;
        }
    }

    /// El rectángulo `[x0, x1] × [y0, y1]` llevado por `m`.
    fn quad(m: &Matrix, x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        let mut out = Self::new();
        for p in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
            out.push(m.apply(Point::new(p.0, p.1)));
        }
        out
    }

    fn points(&self) -> &[Point] {
        &self.points[..self.len]
    }

    /// El doble del área con signo.
    fn signed_area(&self) -> f64 {
        let p = self.points();
        let mut sum = 0.0;
        let mut previous = p[p.len() - 1];
        for &next in p {
            sum += (previous.x - p[0].x) * (next.y - p[0].y)
                - (next.x - p[0].x) * (previous.y - p[0].y);
            previous = next;
        }
        sum
    }
}

/// Rejilla de trabajo de la cobertura de un polígono con hueco.
#[derive(Default)]
pub(super) struct Accumulator {
    /// Diferencias de cobertura entre subceldas seguidas, por subfila.
    delta: Vec<f32>,
    ox: i32,
    oy: i32,
    width: usize,
    height: usize,
}

impl Accumulator {
    /// Prepara la ventana de los píxeles que toca `outer` dentro de la banda.
    fn open(&mut self, outer: &Contour, band: &Region) -> bool {
        let (mut x0, mut y0) = (f64::INFINITY, f64::INFINITY);
        let (mut x1, mut y1) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for p in outer.points() {
            (x0, y0) = (x0.min(p.x), y0.min(p.y));
            (x1, y1) = (x1.max(p.x), y1.max(p.y));
        }
        let low = |v: f64, limit: i32| (v / 4.0).floor().max(f64::from(limit)) as i32;
        let high = |v: f64, limit: i32| (v / 4.0).ceil().min(f64::from(limit)) as i32;
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return false;
        }
        let (px0, px1) = (low(x0, band.x0), high(x1, band.x1));
        let (py0, py1) = (low(y0, band.y0), high(y1, band.y1));
        if px1 <= px0 || py1 <= py0 {
            return false;
        }
        (self.ox, self.oy) = (px0 * 4, py0 * 4);
        self.width = (px1 - px0) as usize * 4;
        self.height = (py1 - py0) as usize * 4;
        self.delta.clear();
        self.delta.resize((self.width + 1) * self.height, 0.0);
        true
    }

    /// Suma el interior de `contour` (`sign` 1) o lo resta (`sign` -1), en
    /// cualquiera de los dos sentidos.
    fn add(&mut self, contour: &Contour, sign: f64) {
        let area = contour.signed_area();
        if area == 0.0 || !area.is_finite() {
            return;
        }
        let orient = (-sign * area.signum()) as f32;
        let (bx, by) = (f64::from(self.ox), f64::from(self.oy));
        let local = |p: Point| ((p.x - bx) as f32, (p.y - by) as f32);
        let points = contour.points();
        let mut previous = local(points[points.len() - 1]);
        for &point in points {
            let next = local(point);
            self.edge(previous, next, orient);
            previous = next;
        }
    }

    fn edge(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), orient: f32) {
        if y0 == y1 {
            return;
        }
        let (ymin, ymax) = (y0.min(y1), y0.max(y1));
        let top = ymin.max(0.0) as usize;
        let bottom = (ymax.ceil().max(0.0) as usize).min(self.height);
        let slope = (x1 - x0) / (y1 - y0);
        let orient = if y1 < y0 { -orient } else { orient };
        let stride = self.width + 1;
        for row in top..bottom {
            let ya = ymin.max(row as f32);
            let yb = ymax.min(row as f32 + 1.0);
            if yb <= ya {
                continue;
            }
            let xa = x0 + (ya - y0) * slope;
            let xb = x0 + (yb - y0) * slope;
            let line = &mut self.delta[row * stride..(row + 1) * stride];
            add_segment(line, xa.min(xb), xa.max(xb), (yb - ya) * orient);
        }
    }
}

/// Reparte en una subfila el área que un lado, de `lo` a `hi` en horizontal y
/// `dy` de alto, deja a su derecha en cada subcelda.
#[inline]
fn add_segment(line: &mut [f32], lo: f32, hi: f32, dy: f32) {
    let width = line.len() - 1;
    let span = hi - lo;
    let half = if span > 1e-6 { 0.5 / span } else { 0.0 };
    // Área media de `max(x - lado, 0)` a lo largo del tramo.
    let ramp = |x: f32| {
        if half == 0.0 {
            return (x - lo).max(0.0);
        }
        let d = (x - lo).max(0.0).min(span);
        d * d * half + (x - hi).max(0.0)
    };
    let first = (lo.floor().max(0.0) as usize).min(width);
    let last = (hi.ceil().max(0.0) as usize).min(width);
    let mut before = ramp(first as f32);
    // Lo que el lado cubre a la izquierda de la ventana entra en su primera
    // subcelda.
    let mut previous = 0.0f32;
    for cell in first..=last {
        let after = ramp(cell as f32 + 1.0);
        let value = after - before;
        line[cell] += dy * (value - previous);
        previous = value;
        before = after;
    }
}

impl Worker {
    /// Suma al lote la cobertura de `outer` menos `inner`, por `density`.
    pub(super) fn add_contours(&mut self, outer: &Contour, inner: Option<&Contour>, density: f32) {
        if inner.is_none() && self.add_speck(outer, density) {
            return;
        }
        let band = self.band.band_region;
        let mut acc = std::mem::take(&mut self.accumulator);
        if acc.open(outer, &band) {
            acc.add(outer, 1.0);
            if let Some(inner) = inner {
                acc.add(inner, -1.0);
            }
            self.emit(&acc, density);
        }
        self.accumulator = acc;
    }

    /// Una figura diminuta va entera a la subcelda de su centro.
    fn add_speck(&mut self, contour: &Contour, density: f32) -> bool {
        let p = contour.points();
        let small = p
            .iter()
            .all(|q| (q.x - p[0].x).abs() <= SPECK_SIZE && (q.y - p[0].y).abs() <= SPECK_SIZE);
        if !small {
            return false;
        }
        let n = p.len() as f64;
        let x = p.iter().map(|q| q.x).sum::<f64>() / n;
        let y = p.iter().map(|q| q.y).sum::<f64>() / n;
        let area = contour.signed_area().abs() * 0.5 * f64::from(density);
        if x.is_finite() && y.is_finite() && area.is_finite() {
            self.add_subcell(x.floor() as i32, y.floor() as i32, area as f32);
        }
        true
    }

    fn emit(&mut self, acc: &Accumulator, density: f32) {
        let stride = acc.width + 1;
        let (px0, py0) = (acc.ox / 4, acc.oy / 4);
        for (row, lines) in acc.delta.chunks_exact(stride * 4).enumerate() {
            let mut running = [0.0f32; 4];
            for column in 0..acc.width / 4 {
                let cells = unpack_cells(lines, stride, column * 4, &mut running, density);
                if cells.iter().any(|&a| a > 0.0) {
                    self.add_batch_cells(px0 + column as i32, py0 + row as i32, &cells);
                }
            }
        }
    }
}

/// Las 16 subceldas de un píxel a partir de sus cuatro subfilas de
/// diferencias, con la suma corrida de cada una.
#[inline]
fn unpack_cells(
    lines: &[f32],
    stride: usize,
    first: usize,
    running: &mut [f32; 4],
    density: f32,
) -> [f32; 16] {
    let mut cells = [0.0f32; 16];
    for (sub, total) in running.iter_mut().enumerate() {
        for i in 0..4 {
            *total += lines[sub * stride + first + i];
            // Por debajo es el redondeo de restar el hueco.
            let cover = total.clamp(0.0, 1.0);
            if cover > 1e-5 {
                cells[sub * 4 + i] = cover * density;
            }
        }
    }
    cells
}

/// Matriz de usuario a subpíxeles.
fn to_subpixels(m: &Matrix) -> Matrix {
    m.then(Matrix::scale(4.0, 4.0))
}

/// Contorno exterior del trazo de `rect` con medio ancho `r`, con las esquinas
/// en coordenadas de usuario: así un sesgo las deforma como pide el PDF.
fn outer_contour(m4: &Matrix, rect: &RectF, r: f64, corner: Corner, device_r: f64) -> Contour {
    let (x0, y0) = (f64::from(rect.x0), f64::from(rect.y0));
    let (x1, y1) = (f64::from(rect.x1), f64::from(rect.y1));
    if corner == Corner::Miter || device_r < CUT_RADIUS {
        return Contour::quad(m4, x0 - r, y0 - r, x1 + r, y1 + r);
    }
    let steps = match corner {
        Corner::Round => ((device_r * 8.0).sqrt().ceil() as usize).clamp(2, MAX_ARC_STEPS),
        _ => 1,
    };
    let mut out = Contour::new();
    // Las esquinas en orden, cada una con el arco que le toca.
    for (cx, cy, quarter) in [(x1, y1, 0), (x0, y1, 1), (x0, y0, 2), (x1, y0, 3)] {
        for i in 0..=steps {
            let turn = f64::from(quarter) + i as f64 / steps as f64;
            let (sin, cos) = (turn * std::f64::consts::FRAC_PI_2).sin_cos();
            out.push(m4.apply(Point::new(cx + r * cos, cy + r * sin)));
        }
    }
    out
}

/// El anillo de un trazo finísimo: sus cuatro lados como segmentos. Cada
/// par tiene su ancho en la imagen, que un sesgo hace distinto.
fn draw_hair_ring(worker: &mut Worker, m4: &Matrix, rect: &RectF, r: f64) -> bool {
    let det = m4.determinant().abs();
    let along_x = 2.0 * r * det / m4.a.hypot(m4.b);
    let along_y = 2.0 * r * det / m4.c.hypot(m4.d);
    let (x0, y0) = (f64::from(rect.x0), f64::from(rect.y0));
    let (x1, y1) = (f64::from(rect.x1), f64::from(rect.y1));
    let thin = along_x <= HAIR_WIDTH && along_y <= HAIR_WIDTH;
    if !(thin && x1 - x0 > 2.0 * r && y1 - y0 > 2.0 * r) {
        return false;
    }
    let p = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| m4.apply(Point::new(x, y)));
    for (i, width) in [along_x, along_y, along_x, along_y].into_iter().enumerate() {
        worker.add_hairline(p[i], p[(i + 1) % 4], width);
    }
    true
}

/// El trazo de un rectángulo de usuario llevado por `frame`.
pub(super) fn draw_ring(worker: &mut Worker, frame: &Matrix, rect: &RectF, r: f64, corner: Corner) {
    let m4 = to_subpixels(frame);
    if draw_hair_ring(worker, &m4, rect, r) {
        return;
    }
    let device_r = r * frame.determinant().abs().sqrt();
    let outer = outer_contour(&m4, rect, r, corner, device_r);
    let (x0, y0) = (f64::from(rect.x0) + r, f64::from(rect.y0) + r);
    let (x1, y1) = (f64::from(rect.x1) - r, f64::from(rect.y1) - r);
    let inner = (x1 > x0 && y1 > y0).then(|| Contour::quad(&m4, x0, y0, x1, y1));
    worker.add_contours(&outer, inner.as_ref(), 1.0);
}

/// Píxeles por em en la línea de base.
pub(super) fn em_scale(r: &Matrix) -> f64 {
    r.a.hypot(r.b)
}

/// Un trozo de rótulo girado: el paralelogramo de su tinta con su densidad.
fn draw_piece(worker: &mut Worker, m4: &Matrix, piece: &LabelPiece) {
    let quad = Contour::quad(m4, piece.min_x, piece.min_y, piece.max_x, piece.max_y);
    let area = (piece.max_x - piece.min_x) * (piece.max_y - piece.min_y);
    worker.add_contours(&quad, None, (piece.area_em / area) as f32);
}

/// Rótulos muy diminutos con matriz no alineada: por trozos sin huecos.
pub(super) fn draw_label_run(
    worker: &mut Worker,
    tables: &GlyphBBoxes,
    items: &[RunGlyph],
    r: &Matrix,
    color: [f32; 3],
) {
    worker.ensure_batch_color(color);
    let m4 = to_subpixels(r);
    tables.label_pieces(items, em_scale(r), |piece| draw_piece(worker, &m4, piece));
}

/// Letra diminuta con matriz no alineada: la rejilla de áreas de cada glifo,
/// celda a celda.
pub(super) fn draw_tiny_glyphs(
    worker: &mut Worker,
    tables: &GlyphBBoxes,
    items: &[RunGlyph],
    r: &Matrix,
    color: [f32; 3],
) {
    worker.ensure_batch_color(color);
    let m4 = to_subpixels(r);
    let (sx, sy) = (em_scale(r), r.c.hypot(r.d));
    for &item in items {
        let Some(info) = tables.area(item.glyph) else {
            continue;
        };
        if info.area_em <= 0.0 {
            continue;
        }
        let bbox = info.bbox;
        let max_dev = (bbox.width() * sx).max(bbox.height() * sy);
        let (cells, g): (&[f32], usize) = if max_dev >= 0.45 {
            (&info.cells8, 8)
        } else if max_dev >= 0.20 {
            (&info.cells4, 4)
        } else {
            (&info.cells2, 2)
        };
        draw_glyph_cells(worker, &m4, bbox, f64::from(item.x), cells, g);
    }
}

fn draw_glyph_cells(worker: &mut Worker, m4: &Matrix, bbox: Rect, x: f64, cells: &[f32], g: usize) {
    let cw = bbox.width() / g as f64;
    let ch = bbox.height() / g as f64;
    for (i, &area_em) in cells.iter().enumerate().take(g * g) {
        if area_em <= 0.0 {
            continue;
        }
        let xa = x + bbox.x0() + (i % g) as f64 * cw;
        let ya = bbox.y0() + (i / g) as f64 * ch;
        let quad = Contour::quad(m4, xa, ya, xa + cw, ya + ch);
        worker.add_contours(&quad, None, (f64::from(area_em) / (cw * ch)) as f32);
    }
}

#[cfg(test)]
mod tests {
    use super::super::Worker;
    use super::*;

    const SIDE: usize = 64;

    /// Tinta, en píxeles de área, que `draw` deja en una banda de 64 × 64.
    fn ink(draw: impl FnOnce(&mut Worker)) -> f64 {
        let mut worker = Worker::default();
        worker.reset_region(SIDE, 0, SIDE);
        worker.ensure_batch_color([0.0; 3]);
        draw(&mut worker);
        worker.batch_cov.iter().map(|&c| f64::from(c)).sum::<f64>() / 16.0
    }

    /// Giros, un reflejo y un sesgo alrededor del centro de la banda.
    fn matrices() -> Vec<Matrix> {
        let about = |m: Matrix| {
            Matrix::translate(-20.0, -20.0)
                .then(m)
                .then(Matrix::translate(32.0, 32.0))
        };
        let turn = |deg: f64| {
            let (s, c) = deg.to_radians().sin_cos();
            Matrix::new(c, s, -s, c, 0.0, 0.0)
        };
        vec![
            about(turn(0.3)),
            about(turn(17.0)),
            about(turn(45.0)),
            about(turn(90.0).then(Matrix::scale(-1.0, 1.0))),
            about(Matrix::new(1.0, 0.1, 0.4, 0.8, 0.0, 0.0)),
        ]
    }

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> RectF {
        RectF { x0, y0, x1, y1 }
    }

    /// Área del anillo en píxeles: la diferencia de los dos rectángulos por
    /// el determinante.
    fn ring_area(m: &Matrix, w: f64, h: f64, r: f64) -> f64 {
        ((w + 2.0 * r) * (h + 2.0 * r) - (w - 2.0 * r) * (h - 2.0 * r)) * m.determinant().abs()
    }

    #[test]
    fn ring_ink_is_its_area_under_any_matrix() {
        for m in matrices() {
            let drawn = ink(|w| draw_ring(w, &m, &rect(5.0, 8.0, 31.0, 30.0), 1.3, Corner::Miter));
            let area = ring_area(&m, 26.0, 22.0, 1.3);
            assert!((drawn - area).abs() < area * 1e-3, "{m:?}: {drawn} {area}");
        }
    }

    #[test]
    fn a_hair_thin_ring_keeps_its_ink() {
        for m in matrices() {
            let drawn = ink(|w| draw_ring(w, &m, &rect(5.0, 8.0, 31.0, 30.0), 0.01, Corner::Round));
            let area = ring_area(&m, 26.0, 22.0, 0.01);
            assert!((drawn - area).abs() < area * 2e-3, "{m:?}: {drawn} {area}");
        }
    }

    #[test]
    fn a_speck_keeps_its_ink() {
        let m = matrices()[1];
        let drawn = ink(|w| {
            let m4 = to_subpixels(&m);
            w.add_contours(&Contour::quad(&m4, 10.0, 10.0, 10.2, 10.1), None, 0.5);
        });
        assert!((drawn - 0.2 * 0.1 * 0.5).abs() < 1e-6, "{drawn}");
    }

    /// Un contorno que se sale de la banda solo pinta lo de dentro.
    #[test]
    fn ink_outside_the_band_is_clipped() {
        let drawn = ink(|w| {
            let m4 = to_subpixels(&Matrix::identity());
            w.add_contours(&Contour::quad(&m4, -10.0, 60.0, 4.0, 90.0), None, 1.0);
        });
        assert!((drawn - 16.0).abs() < 1e-3, "{drawn}");
        let hair = ink(|w| w.add_hairline(Point::new(-40.0, 2.0), Point::new(400.0, 2.0), 0.1));
        assert!((hair - 256.0 * 0.1 / 16.0).abs() < 1e-3, "{hair}");
    }
}
