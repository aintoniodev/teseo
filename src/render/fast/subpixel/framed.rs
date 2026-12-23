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
/// Cobertura de una subcelda hasta la que no hay tinta: es el redondeo de
/// restar el hueco.
const COVER_FLOOR: f32 = 1e-5;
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

    fn points(&self) -> &[Point] {
        &self.points[..self.len]
    }
}

/// El rectángulo `[x0, x1] × [y0, y1]` llevado por `m`.
#[inline]
fn quad(m: &Matrix, x0: f64, y0: f64, x1: f64, y1: f64) -> [Point; 4] {
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].map(|(x, y)| m.apply(Point::new(x, y)))
}

/// Caja de la parte del contorno entre las alturas `top` y `bottom`: la
/// de una figura larga e inclinada en una banda es mucho menor que la
/// suya.
fn bounds_between(points: &[Point], top: f64, bottom: f64) -> [f64; 4] {
    let mut out = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let mut previous = points[points.len() - 1];
    for &next in points {
        let (a, b) = (previous, next);
        previous = next;
        if a.y.max(b.y) < top || a.y.min(b.y) > bottom {
            continue;
        }
        // El x del lado a la altura `y`, sin salirse de sus extremos.
        let at = |y: f64| {
            let t = ((y - a.y) / (b.y - a.y)).clamp(0.0, 1.0);
            a.x + (b.x - a.x) * t
        };
        let (from, to) = if a.y == b.y {
            (a.x, b.x)
        } else {
            (at(top), at(bottom))
        };
        out[0] = out[0].min(from.min(to));
        out[1] = out[1].min(a.y.min(b.y));
        out[2] = out[2].max(from.max(to));
        out[3] = out[3].max(a.y.max(b.y));
    }
    out
}

/// El doble del área con signo.
fn signed_area(p: &[Point]) -> f64 {
    let mut sum = 0.0;
    let mut previous = p[p.len() - 1];
    for &next in p {
        sum +=
            (previous.x - p[0].x) * (next.y - p[0].y) - (next.x - p[0].x) * (previous.y - p[0].y);
        previous = next;
    }
    sum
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
    fn open(&mut self, outer: &[Point], band: &Region) -> bool {
        let (top, bottom) = (f64::from(band.y0) * 4.0, f64::from(band.y1) * 4.0);
        let [x0, y0, x1, y1] = bounds_between(outer, top, bottom);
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
    fn add(&mut self, points: &[Point], sign: f64) {
        let area = signed_area(points);
        if area == 0.0 || !area.is_finite() {
            return;
        }
        let orient = (-sign * area.signum()) as f32;
        let (bx, by) = (f64::from(self.ox), f64::from(self.oy));
        let local = |p: Point| ((p.x - bx) as f32, (p.y - by) as f32);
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
    for (cell, delta) in line.iter_mut().enumerate().take(last + 1).skip(first) {
        let after = ramp(cell as f32 + 1.0);
        let value = after - before;
        *delta += dy * (value - previous);
        previous = value;
        before = after;
    }
}

impl Worker {
    /// Suma al lote la cobertura de `outer` menos `inner`, por `density`.
    #[inline]
    pub(super) fn add_contours(&mut self, outer: &[Point], inner: Option<&[Point]>, density: f32) {
        if inner.is_none() && self.add_speck(outer, density) {
            return;
        }
        self.add_window(outer, inner, density);
    }

    /// Lo que no es una mota: con su ventana de diferencias.
    #[inline(never)]
    fn add_window(&mut self, outer: &[Point], inner: Option<&[Point]>, density: f32) {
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
    #[inline]
    fn add_speck(&mut self, p: &[Point], density: f32) -> bool {
        let small = p
            .iter()
            .all(|q| (q.x - p[0].x).abs() <= SPECK_SIZE && (q.y - p[0].y).abs() <= SPECK_SIZE);
        if !small {
            return false;
        }
        let n = p.len() as f64;
        let x = p.iter().map(|q| q.x).sum::<f64>() / n;
        let y = p.iter().map(|q| q.y).sum::<f64>() / n;
        let area = signed_area(p).abs() * 0.5 * f64::from(density);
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
                // La caja de una tira inclinada está casi toda vacía.
                if quiet(lines, stride, column * 4, &running) {
                    continue;
                }
                let cells = unpack_cells(lines, stride, column * 4, &mut running, density);
                if cells.iter().any(|&a| a > 0.0) {
                    self.add_batch_cells(px0 + column as i32, py0 + row as i32, &cells);
                }
            }
        }
    }
}

/// Si el píxel no tiene ningún lado ni le llega tinta de su izquierda.
#[inline]
fn quiet(lines: &[f32], stride: usize, first: usize, running: &[f32; 4]) -> bool {
    let mut edges = false;
    for row in lines.chunks_exact(stride) {
        for &delta in &row[first..first + 4] {
            edges |= delta != 0.0;
        }
    }
    !edges && running.iter().all(|&total| total <= COVER_FLOOR)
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
    let rows: [&[f32]; 4] = std::array::from_fn(|sub| &lines[sub * stride + first..][..4]);
    // Las cuatro subfilas avanzan a la vez: cada una suma en su orden.
    for i in 0..4 {
        for (sub, total) in running.iter_mut().enumerate() {
            *total += rows[sub][i];
            let cover = total.clamp(0.0, 1.0);
            cells[sub * 4 + i] = if cover > COVER_FLOOR {
                cover * density
            } else {
                0.0
            };
        }
    }
    cells
}

/// Matriz de usuario a subpíxeles.
fn to_subpixels(m: &Matrix) -> Matrix {
    m.then(Matrix::scale(4.0, 4.0))
}

/// Contorno exterior con las esquinas recortadas del trazo de `rect` con medio
/// ancho `r`, en coordenadas de usuario: así un sesgo las deforma como pide el PDF.
fn cut_contour(m4: &Matrix, rect: &RectF, r: f64, corner: Corner, device_r: f64) -> Contour {
    let (x0, y0) = (f64::from(rect.x0), f64::from(rect.y0));
    let (x1, y1) = (f64::from(rect.x1), f64::from(rect.y1));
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

/// Lo más que la matriz estira una longitud (su mayor valor singular): con
/// escalas muy distintas, un radio pequeño en un eje es grande en el otro.
fn max_stretch(m: &Matrix) -> f64 {
    let sum = m.a * m.a + m.b * m.b + m.c * m.c + m.d * m.d;
    let det = m.determinant();
    let gap = (sum * sum - 4.0 * det * det).max(0.0).sqrt();
    ((sum + gap) * 0.5).sqrt()
}

/// Lo que comparten los anillos de una rejilla: se calcula una vez.
pub(super) struct Rings {
    /// De usuario a subpíxeles.
    m4: Matrix,
    /// Medio ancho del trazo, en usuario.
    r: f64,
    corner: Corner,
    /// El mayor radio de esquina que resulta en píxeles.
    device_r: f64,
    /// Si el trazo es finísimo, el ancho en subceldas de los lados a lo largo
    /// de `x` y de `y`: un sesgo los hace distintos.
    hair: Option<[f64; 2]>,
}

impl Rings {
    pub(super) fn new(frame: &Matrix, r: f64, corner: Corner) -> Self {
        let m4 = to_subpixels(frame);
        let det = m4.determinant().abs();
        let along_x = 2.0 * r * det / m4.a.hypot(m4.b);
        let along_y = 2.0 * r * det / m4.c.hypot(m4.d);
        let thin = along_x <= HAIR_WIDTH && along_y <= HAIR_WIDTH;
        Self {
            m4,
            r,
            corner,
            device_r: r * max_stretch(frame),
            hair: thin.then_some([along_x, along_y]),
        }
    }
}

/// El trazo de un rectángulo de usuario.
#[inline]
pub(super) fn draw_ring(worker: &mut Worker, rings: &Rings, rect: &RectF) {
    let (m4, r) = (&rings.m4, rings.r);
    let (x0, y0) = (f64::from(rect.x0), f64::from(rect.y0));
    let (x1, y1) = (f64::from(rect.x1), f64::from(rect.y1));
    // El anillo de un trazo finísimo: sus cuatro lados como segmentos.
    if let Some(widths) = rings.hair
        && x1 - x0 > 2.0 * r
        && y1 - y0 > 2.0 * r
    {
        worker.add_hair_quad(&quad(m4, x0, y0, x1, y1), widths);
        return;
    }
    draw_wide_ring(worker, rings, rect);
}

/// El anillo como dos contornos: el exterior menos el hueco.
fn draw_wide_ring(worker: &mut Worker, rings: &Rings, rect: &RectF) {
    let (m4, r) = (&rings.m4, rings.r);
    let (x0, y0) = (f64::from(rect.x0) + r, f64::from(rect.y0) + r);
    let (x1, y1) = (f64::from(rect.x1) - r, f64::from(rect.y1) - r);
    let inner = (x1 > x0 && y1 > y0).then(|| quad(m4, x0, y0, x1, y1));
    let inner = inner.as_ref().map(|q| q.as_slice());
    if rings.corner == Corner::Miter || rings.device_r < CUT_RADIUS {
        let (x0, y0) = (f64::from(rect.x0) - r, f64::from(rect.y0) - r);
        let (x1, y1) = (f64::from(rect.x1) + r, f64::from(rect.y1) + r);
        worker.add_contours(&quad(m4, x0, y0, x1, y1), inner, 1.0);
        return;
    }
    let outer = cut_contour(m4, rect, r, rings.corner, rings.device_r);
    worker.add_contours(outer.points(), inner, 1.0);
}

/// Píxeles por em en la línea de base.
pub(super) fn em_scale(r: &Matrix) -> f64 {
    r.a.hypot(r.b)
}

/// Un trozo de rótulo girado: el paralelogramo de su tinta con su densidad.
fn draw_piece(worker: &mut Worker, m4: &Matrix, piece: &LabelPiece) {
    let quad = quad(m4, piece.min_x, piece.min_y, piece.max_x, piece.max_y);
    let area = (piece.max_x - piece.min_x) * (piece.max_y - piece.min_y);
    worker.add_contours(&quad, None, (piece.area_em / area) as f32);
}

/// Rótulos muy diminutos con matriz no alineada: por trozos sin huecos.
pub(super) fn draw_label_run(
    worker: &mut Worker,
    tables: &GlyphBBoxes,
    items: &[RunGlyph],
    r: &Matrix,
    px_per_em: f64,
    color: [f32; 3],
) {
    worker.ensure_batch_color(color);
    let m4 = to_subpixels(r);
    tables.label_pieces(items, px_per_em, |piece| draw_piece(worker, &m4, piece));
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
        let quad = quad(m4, xa, ya, xa + cw, ya + ch);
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

    fn ring(w: &mut Worker, m: &Matrix, rect: &RectF, r: f64, corner: Corner) {
        draw_ring(w, &Rings::new(m, r, corner), rect);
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
            let drawn = ink(|w| ring(w, &m, &rect(5.0, 8.0, 31.0, 30.0), 1.3, Corner::Miter));
            let area = ring_area(&m, 26.0, 22.0, 1.3);
            assert!((drawn - area).abs() < area * 1e-3, "{m:?}: {drawn} {area}");
        }
    }

    #[test]
    fn a_hair_thin_ring_keeps_its_ink() {
        for m in matrices() {
            let drawn = ink(|w| ring(w, &m, &rect(5.0, 8.0, 31.0, 30.0), 0.01, Corner::Round));
            let area = ring_area(&m, 26.0, 22.0, 0.01);
            assert!((drawn - area).abs() < area * 2e-3, "{m:?}: {drawn} {area}");
        }
    }

    #[test]
    fn a_speck_keeps_its_ink() {
        let m = matrices()[1];
        let drawn = ink(|w| {
            let m4 = to_subpixels(&m);
            w.add_contours(&quad(&m4, 10.0, 10.0, 10.2, 10.1), None, 0.5);
        });
        assert!((drawn - 0.2 * 0.1 * 0.5).abs() < 1e-6, "{drawn}");
    }

    /// Un contorno que se sale de la banda solo pinta lo de dentro.
    #[test]
    fn ink_outside_the_band_is_clipped() {
        let drawn = ink(|w| {
            let m4 = to_subpixels(&Matrix::identity());
            w.add_contours(&quad(&m4, -10.0, 60.0, 4.0, 90.0), None, 1.0);
        });
        assert!((drawn - 16.0).abs() < 1e-3, "{drawn}");
        let hair = ink(|w| w.add_hairline(Point::new(-40.0, 2.0), Point::new(400.0, 2.0), 0.1));
        assert!((hair - 256.0 * 0.1 / 16.0).abs() < 1e-3, "{hair}");
    }

    /// Una línea que sale de un fichero hostil: se recorta antes de
    /// recorrerla, así que acaba aunque mida 1e18 subceldas.
    #[test]
    fn a_hairline_with_huge_coordinates_ends() {
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let far = 4e17;
            let lines = [
                (Point::new(-far, 100.0), Point::new(far, 130.0)),
                (Point::new(30.0, -far), Point::new(31.0, far)),
                (Point::new(-far, 40.0), Point::new(far, 40.000_001)),
                (Point::new(-far, -far), Point::new(far, far)),
                (Point::new(f64::NAN, 1.0), Point::new(far, 2.0)),
                (Point::new(1.0, 1.0), Point::new(f64::INFINITY, 2.0)),
                (Point::new(-f64::MAX, 3.0), Point::new(f64::MAX, 3.0)),
            ];
            let mut inks: Vec<f64> = lines
                .iter()
                .map(|&(a, b)| ink(|w| w.add_hairline(a, b, 0.1)))
                .collect();
            let m = Matrix::new(1.0, 0.01, -0.01, 1.0, 0.0, 0.0);
            let huge = rect(-1e17, 20.0, 1e17, 40.0);
            inks.push(ink(|w| ring(w, &m, &huge, 0.0005, Corner::Miter)));
            done.send(inks).unwrap();
        });
        let inks = wait
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("la línea no acaba");
        // Nada pinta más que cruzar la banda entera con su ancho.
        assert!(inks.iter().all(|i| (0.0..4.0).contains(i)), "{inks:?}");
    }

    /// La ventana de una tira inclinada es la de su trozo en la banda, no la
    /// de la tira entera.
    #[test]
    fn a_long_thin_strip_opens_only_what_crosses_the_band() {
        let (sin, cos) = 45f64.to_radians().sin_cos();
        let m4 = to_subpixels(&Matrix::new(cos, sin, -sin, cos, 0.0, 0.0));
        let strip = quad(&m4, 0.0, 0.0, 2000.0, 1.0);
        let band = Region {
            x0: 0,
            y0: 512,
            x1: 2048,
            y1: 528,
        };
        let mut acc = Accumulator::default();
        assert!(acc.open(&strip, &band));
        assert!(acc.width <= 24 * 4, "{}", acc.width);
    }

    /// Con escalas muy distintas, una esquina redonda se recorta aunque la
    /// raíz del determinante diga que su radio no llega a un píxel.
    #[test]
    fn a_round_corner_under_a_very_uneven_scale_is_cut() {
        let m = Matrix::new(100.0, 0.0, 0.0, 0.04, 0.0, 0.0);
        let r = 0.03;
        let area = |corner| ink(|w| ring(w, &m, &rect(0.1, 300.0, 0.4, 900.0), r, corner));
        let cut = area(Corner::Miter) - area(Corner::Round);
        let expected = (4.0 - std::f64::consts::PI) * r * r * m.determinant();
        assert!((cut - expected).abs() < expected * 0.2, "{cut} {expected}");
    }

    /// Banda de filas 16 a 39 del lienzo de prueba.
    const HAIR_BAND: Region = Region {
        x0: 0,
        y0: 16,
        x1: SIDE as i32,
        y1: 40,
    };

    /// Los bits del lote de `HAIR_BAND` tras `draw` y sus píxeles apuntados.
    fn lot_bits(draw: impl FnOnce(&mut Worker)) -> (Vec<u32>, Vec<usize>) {
        let mut worker = Worker::default();
        worker.reset_region(SIDE, 16, 24);
        worker.ensure_batch_color([0.0; 3]);
        draw(&mut worker);
        let cov = worker.batch_cov.iter().map(|c| c.to_bits()).collect();
        (cov, worker.batch_touched)
    }

    /// Pinta un anillo finísimo por las dos vías, que deben coincidir bit a
    /// bit. Dice si cayó en la de dentro y si dejó tinta.
    fn both_ways(m: &Matrix, square: RectF) -> (bool, bool) {
        let rings = Rings::new(m, 0.004, Corner::Miter);
        let widths = rings.hair.expect("finísimo");
        let (x0, y0) = (f64::from(square.x0), f64::from(square.y0));
        let (x1, y1) = (f64::from(square.x1), f64::from(square.y1));
        let p = quad(&rings.m4, x0, y0, x1, y1);
        let sides = lot_bits(|w| {
            for i in 0..4 {
                w.add_hairline(p[i], p[(i + 1) % 4], widths[i % 2]);
            }
        });
        let drawn = lot_bits(|w| draw_ring(w, &rings, &square));
        assert_eq!(drawn, sides, "{m:?} {square:?}");
        (hairline::well_inside(&p, &HAIR_BAND), !sides.1.is_empty())
    }

    /// La vía de los anillos que caen enteros en la banda deja, bit a bit, lo
    /// que sus cuatro lados pintados uno a uno; también los que asoman fuera.
    #[test]
    fn a_hair_ring_is_its_four_sides_bit_for_bit() {
        // Anillos con tinta fuera y dentro de la vía sin recorte.
        let mut seen = [0usize; 2];
        let mut blank = 0;
        for m in matrices() {
            for step in 0..400 {
                let t = step as f32;
                let (x, y) = (t * 0.173 - 6.0, t * 0.119 - 4.0);
                let side = 0.6 + (step % 7) as f32 * 1.9;
                let (inside, inked) = both_ways(&m, rect(x, y, x + side, y + side * 0.7));
                seen[usize::from(inside)] += usize::from(inked);
                blank += usize::from(!inked);
            }
        }
        assert!(seen[0] > 100 && seen[1] > 100, "{seen:?}");
        // Y bastantes sin tinta en la banda.
        assert!(blank > 100, "{blank}");
    }

    /// Las esquinas a dos subceldas justas de los cuatro bordes entran en la
    /// vía sin recorte; a una más hacia fuera por cualquiera de ellos, ya no.
    #[test]
    fn a_hair_ring_two_subcells_from_the_edge_is_inside() {
        let identity = Matrix::identity();
        let edged = |v: [f32; 4]| both_ways(&identity, rect(v[0], v[1], v[2], v[3])).0;
        let exact = [0.5, 16.5, 63.5, 39.5];
        assert!(edged(exact));
        for side in 0..4 {
            let mut out = exact;
            out[side] += if side < 2 { -0.25 } else { 0.25 };
            assert!(!edged(out), "{out:?}");
            let mut within = exact;
            within[side] -= if side < 2 { -0.25 } else { 0.25 };
            assert!(edged(within), "{within:?}");
        }
    }

    /// Un lado justo en el borde de arriba o de la izquierda de la banda pinta
    /// su primera fila o columna: el anillo no está fuera.
    #[test]
    fn a_hair_ring_touching_the_band_edge_still_inks() {
        let identity = Matrix::identity();
        for square in [rect(8.0, 10.0, 20.0, 16.0), rect(-5.0, 20.0, 0.0, 30.0)] {
            let (inside, inked) = both_ways(&identity, square);
            assert!(!inside && inked, "{square:?}");
        }
    }

    /// Saltar los píxeles vacíos y sumar las subfilas a la vez da, bit a bit,
    /// la suma corrida de cada subfila sola.
    #[test]
    fn emitted_cells_are_the_running_sum_of_each_row() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let (columns, density) = (9, 0.7f32);
        let stride = columns * 4 + 1;
        let (mut skipped, mut lit) = (0, 0);
        for _ in 0..2_000 {
            // Casi todo ceros, como la caja de una tira inclinada.
            let lines: Vec<f32> = (0..stride * 4)
                .map(|_| match next() % 24 {
                    0 => (next() % 2001) as f32 / 1000.0 - 1.0,
                    _ => 0.0,
                })
                .collect();
            let mut running = [0.0f32; 4];
            let mut totals = [0.0f32; 4];
            for column in 0..columns {
                let mut want = [0u32; 16];
                for sub in 0..4 {
                    for i in 0..4 {
                        totals[sub] += lines[sub * stride + column * 4 + i];
                        let cover = totals[sub].clamp(0.0, 1.0);
                        if cover > 1e-5 {
                            want[sub * 4 + i] = (cover * density).to_bits();
                        }
                    }
                }
                let got = if quiet(&lines, stride, column * 4, &running) {
                    skipped += 1;
                    [0.0; 16]
                } else {
                    unpack_cells(&lines, stride, column * 4, &mut running, density)
                };
                assert_eq!(got.map(f32::to_bits), want);
                assert_eq!(running.map(f32::to_bits), totals.map(f32::to_bits));
                lit += usize::from(want != [0; 16]);
            }
        }
        assert!(skipped > 1000 && lit > 1000, "{skipped} {lit}");
    }
}
