//! Trazos de rectángulos alineados con los ejes, repartidos por bandas.
//!
//! Un conjunto de rectángulos disjuntos se puede cubrir rectángulo a
//! rectángulo: el área de cada uno en cada píxel es la del contorno exterior
//! menos la del interior (y la esquina redonda o cortada). El reparto previo
//! deja en cada banda solo los rectángulos que la tocan.

use super::tiny::{bevel_cut_rect, overlap, quarter_disk_rect};
use crate::geom::Matrix;
use crate::scene::{LineJoin, PathRef, Segment, StrokeStyle, VERB_CLOSE, VERB_LINE, VERB_MOVE};

/// Rectángulo en coordenadas de dispositivo, normalizado.
#[derive(Debug, Clone, Copy)]
pub(super) struct RectF {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

/// Forma de las esquinas exteriores de un trazo cerrado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Corner {
    Miter,
    Round,
    Bevel,
}

/// Trazo de rectángulos ya repartido por bandas.
pub(super) struct RectStroke {
    pub half_width: f64,
    pub corner: Corner,
    pub bands: Vec<Vec<RectF>>,
    pub(super) compact: Option<CompactGrid>,
    /// Con la rejilla girada, sesgada o reflejada: los rectángulos y el medio
    /// ancho están en coordenadas de usuario y esta es su matriz a píxeles.
    pub(super) frame: Option<Matrix>,
}

/// Fila contigua de rectángulos que comparten `(y0, y1)`.
struct GridRow {
    y0: f32,
    y1: f32,
    /// Índice del primer rectángulo dentro de `CompactGrid::spans`.
    start: u32,
    /// Número de rectángulos consecutivos en la fila.
    count: u32,
}

/// Rejilla compacta para trazos volcados por `GridSpill`: conserva los trozos
/// de `[x0, x1]` (8 bytes por rectángulo en vez de 16) sin copiarlos a bandas.
pub(super) struct CompactGrid {
    rows: Vec<GridRow>,
    spans: Vec<Vec<[f32; 2]>>,
    band_rows: Vec<Vec<u32>>,
}

impl RectStroke {
    /// Recorre los rectángulos que tocan `band` en el orden original.
    #[inline]
    pub(super) fn for_each_rect(&self, band: usize, mut f: impl FnMut(RectF)) {
        if let Some(grid) = &self.compact {
            for &row_index in &grid.band_rows[band] {
                let row = &grid.rows[row_index as usize];
                let mut left = row.count as usize;
                let mut chunk = row.start as usize / SPILL_CHUNK;
                let mut offset = row.start as usize % SPILL_CHUNK;
                while left > 0 {
                    let slice = &grid.spans[chunk][offset..];
                    let take = left.min(slice.len());
                    for &[x0, x1] in &slice[..take] {
                        f(RectF {
                            x0,
                            y0: row.y0,
                            x1,
                            y1: row.y1,
                        });
                    }
                    left -= take;
                    chunk += 1;
                    offset = 0;
                }
            }
            return;
        }
        for &rect in &self.bands[band] {
            f(rect);
        }
    }
}

/// Cobertura de una celda por el anillo de un rectángulo. `rect`, `r` y las
/// coordenadas de `px`/`py` están en las mismas unidades.
#[inline]
pub(super) fn ring_coverage(
    rect: &RectF,
    r: f64,
    corner: Corner,
    px: i32,
    py: i32,
    corner_cut: bool,
) -> f64 {
    let xo = overlap(px, f64::from(rect.x0) - r, f64::from(rect.x1) + r);
    if xo <= 0.0 {
        return 0.0;
    }
    let yo = overlap(py, f64::from(rect.y0) - r, f64::from(rect.y1) + r);
    if yo <= 0.0 {
        return 0.0;
    }
    let mut cov = xo * yo;
    let ix0 = f64::from(rect.x0) + r;
    let ix1 = f64::from(rect.x1) - r;
    let iy0 = f64::from(rect.y0) + r;
    let iy1 = f64::from(rect.y1) - r;
    if ix1 > ix0 && iy1 > iy0 {
        cov -= overlap(px, ix0, ix1) * overlap(py, iy0, iy1);
    }
    if cov <= 0.0 {
        return 0.0;
    }
    if corner_cut && corner != Corner::Miter {
        let px0 = px as f64;
        let py0 = py as f64;
        let px1 = px0 + 1.0;
        let py1 = py0 + 1.0;
        cov -= corner_cut_at(
            corner,
            r,
            f64::from(rect.x0),
            f64::from(rect.y0),
            -1.0,
            -1.0,
            px0,
            px1,
            py0,
            py1,
        );
        cov -= corner_cut_at(
            corner,
            r,
            f64::from(rect.x1),
            f64::from(rect.y0),
            1.0,
            -1.0,
            px0,
            px1,
            py0,
            py1,
        );
        cov -= corner_cut_at(
            corner,
            r,
            f64::from(rect.x0),
            f64::from(rect.y1),
            -1.0,
            1.0,
            px0,
            px1,
            py0,
            py1,
        );
        cov -= corner_cut_at(
            corner,
            r,
            f64::from(rect.x1),
            f64::from(rect.y1),
            1.0,
            1.0,
            px0,
            px1,
            py0,
            py1,
        );
    }
    cov.max(0.0)
}

/// Recorte de esquina dentro de un píxel, en coordenadas hacia fuera del
/// vértice `(cx, cy)` con signos `sx`, `sy`.
#[allow(clippy::too_many_arguments)]
#[inline]
fn corner_cut_at(
    corner: Corner,
    r: f64,
    cx: f64,
    cy: f64,
    sx: f64,
    sy: f64,
    px0: f64,
    px1: f64,
    py0: f64,
    py1: f64,
) -> f64 {
    let (u0, u1) = if sx > 0.0 {
        (px0 - cx, px1 - cx)
    } else {
        (cx - px1, cx - px0)
    };
    let (v0, v1) = if sy > 0.0 {
        (py0 - cy, py1 - cy)
    } else {
        (cy - py1, cy - py0)
    };
    if u1 <= 0.0 || u0 >= r || v1 <= 0.0 || v0 >= r {
        return 0.0;
    }
    match corner {
        Corner::Miter => 0.0,
        Corner::Round => {
            let su = (u1.min(r) - u0.max(0.0)).max(0.0);
            let sv = (v1.min(r) - v0.max(0.0)).max(0.0);
            let square = su * sv;
            if square <= 0.0 {
                return 0.0;
            }
            let disk = quarter_disk_rect(r, u0, u1, v0, v1);
            (square - disk).max(0.0)
        }
        Corner::Bevel => bevel_cut_rect(r, u0, u1, v0, v1),
    }
}

/// Forma de esquina que brota del estilo para un giro recto.
pub(super) fn corner_for(style: &StrokeStyle) -> Corner {
    match style.join {
        LineJoin::Round => Corner::Round,
        LineJoin::Bevel => Corner::Bevel,
        LineJoin::Miter => {
            let ratio = 1.0f64 / 0.5f64.sqrt();
            if ratio <= style.miter_limit {
                Corner::Miter
            } else {
                Corner::Bevel
            }
        }
    }
}

/// Comprueba si el trazado es una rejilla de rectángulos cerrados disjuntos
/// y, si lo es, devuelve sus rectángulos en dispositivo por banda.
///
/// `half_width` engorda la caja vertical de cada rectángulo para que cada
/// banda reciba los que la tocan; `view_width` y `view_height` recortan lo
/// que cae fuera de la imagen.
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_grid(
    path: PathRef<'_>,
    m: &Matrix,
    half_width: f64,
    band_count: usize,
    band_height: usize,
    view_width: u32,
    view_height: u32,
) -> Option<(Vec<Vec<RectF>>, Option<Matrix>)> {
    let mut bands: Vec<Vec<RectF>> = (0..band_count).map(|_| Vec::new()).collect();
    let mut parser = GridParser::new(m);
    let mut count = 0usize;
    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                if let Some(rect) = parser.finish_subpath()? {
                    push_rect(
                        &mut bands,
                        parser.device_box(rect, half_width),
                        rect,
                        band_height,
                        view_width,
                        view_height,
                    );
                    count += 1;
                }
                parser.begin(p);
            }
            Segment::Line(p) => parser.line(p)?,
            Segment::Close => parser.close()?,
            Segment::Cubic(..) => return None,
        }
    }
    if let Some(rect) = parser.finish_subpath()? {
        push_rect(
            &mut bands,
            parser.device_box(rect, half_width),
            rect,
            band_height,
            view_width,
            view_height,
        );
        count += 1;
    }
    if count == 0 {
        return None;
    }
    for band in &mut bands {
        if band.capacity() > band.len() + 16 {
            band.shrink_to_fit();
        }
    }
    Some((bands, parser.frame()))
}

/// Caja de un rectángulo llevado por una matriz cualquiera.
fn framed_box(m: &Matrix, x0: f64, y0: f64, x1: f64, y1: f64) -> [f64; 4] {
    let (w, h) = (x1 - x0, y1 - y0);
    let p = m.apply(crate::geom::Point::new(x0, y0));
    let (ax, ay, bx, by) = (m.a * w, m.b * w, m.c * h, m.d * h);
    [
        p.x + ax.min(0.0) + bx.min(0.0),
        p.y + ay.min(0.0) + by.min(0.0),
        p.x + ax.max(0.0) + bx.max(0.0),
        p.y + ay.max(0.0) + by.max(0.0),
    ]
}

/// Rectángulos por fila de una rejilla girada: una fila entera cruza muchas
/// bandas y cada una tendría que recorrerla.
const FRAMED_RUN: u32 = 32;

/// Rejilla de rectángulos de un trazado enorme leída por partes: los
/// subtrazados completos se convierten en cuanto llegan y el trazado abierto
/// no tiene que guardarse entero. Al final da lo mismo que `parse_grid`
/// sobre el trazado completo.
pub(super) struct GridSpill {
    parser: GridParser,
    /// Filas de la rejilla: `y0`, `y1` y cuántos rectángulos seguidos las
    /// comparten.
    rows: Vec<(f32, f32, u32)>,
    /// `x0` y `x1` de cada rectángulo, en trozos de tamaño fijo: crecer no
    /// copia ni duplica.
    spans: Vec<Vec<[f32; 2]>>,
    matrix: Matrix,
}

/// Rectángulos por trozo de `GridSpill`.
const SPILL_CHUNK: usize = 1 << 15;

impl GridSpill {
    pub(super) fn new(m: &Matrix) -> Self {
        Self {
            parser: GridParser::new(m),
            rows: Vec::new(),
            spans: Vec::new(),
            matrix: *m,
        }
    }

    /// Matriz de usuario a dispositivo con la que se leen los puntos.
    pub(super) fn matrix(&self) -> Matrix {
        self.matrix
    }

    fn push(&mut self, rect: RectF) {
        let longest = if self.parser.tilted.is_some() {
            FRAMED_RUN
        } else {
            u32::MAX
        };
        match self.rows.last_mut() {
            Some((y0, y1, count))
                if y0.to_bits() == rect.y0.to_bits()
                    && y1.to_bits() == rect.y1.to_bits()
                    && *count < longest =>
            {
                *count += 1;
            }
            _ => self.rows.push((rect.y0, rect.y1, 1)),
        }
        let span = [rect.x0, rect.x1];
        match self.spans.last_mut() {
            Some(chunk) if chunk.len() < SPILL_CHUNK => chunk.push(span),
            _ => {
                let mut chunk = Vec::with_capacity(SPILL_CHUNK);
                chunk.push(span);
                self.spans.push(chunk);
            }
        }
    }

    /// Lee subtrazados en verbos y puntos crudos. `None` si alguno no es un
    /// rectángulo de la rejilla.
    pub(super) fn feed(&mut self, verbs: &[u8], points: &[crate::geom::Point]) -> Option<()> {
        let mut next = 0usize;
        for &verb in verbs {
            match verb {
                VERB_MOVE => {
                    let p = *points.get(next)?;
                    next += 1;
                    if let Some(rect) = self.parser.finish_subpath()? {
                        self.push(rect);
                    }
                    self.parser.begin(p);
                }
                VERB_LINE => {
                    let p = *points.get(next)?;
                    next += 1;
                    self.parser.line(p)?;
                }
                VERB_CLOSE => self.parser.close()?,
                _ => return None,
            }
        }
        Some(())
    }

    /// Termina con el resto del trazado y devuelve una rejilla compacta por
    /// bandas sin copiar los intervalos horizontales a `RectF`.
    pub(super) fn finish_compact(
        mut self,
        rest: PathRef<'_>,
        half_width: f64,
        band_count: usize,
        band_height: usize,
        view_height: u32,
    ) -> Option<(CompactGrid, Option<Matrix>)> {
        for segment in rest.segments() {
            match segment {
                Segment::Move(p) => {
                    if let Some(rect) = self.parser.finish_subpath()? {
                        self.push(rect);
                    }
                    self.parser.begin(p);
                }
                Segment::Line(p) => self.parser.line(p)?,
                Segment::Close => self.parser.close()?,
                Segment::Cubic(..) => return None,
            }
        }
        if let Some(rect) = self.parser.finish_subpath()? {
            self.push(rect);
        }
        if self.rows.is_empty() || band_count == 0 {
            return None;
        }
        let mut rows = Vec::with_capacity(self.rows.len());
        let mut band_rows: Vec<Vec<u32>> = (0..band_count).map(|_| Vec::new()).collect();
        let mut cursor = 0u32;
        let frame = self.parser.frame();
        for (y0, y1, count) in self.rows {
            let start = cursor;
            cursor = cursor.checked_add(count)?;
            let row_index = u32::try_from(rows.len()).ok()?;
            rows.push(GridRow {
                y0,
                y1,
                start,
                count,
            });
            let r = half_width;
            let (mut top, mut bottom) = (f64::from(y0) - r, f64::from(y1) + r);
            if let Some(m) = frame {
                // Los rectángulos de una fila van en orden: bastan el primero
                // y el último.
                let span = |i: u32| self.spans[i as usize / SPILL_CHUNK][i as usize % SPILL_CHUNK];
                let (first, last) = (span(start), span(cursor - 1));
                let x0 = f64::from(first[0].min(last[0])) - r;
                let x1 = f64::from(first[1].max(last[1])) + r;
                [_, top, _, bottom] = framed_box(&m, x0, top, x1, bottom);
            }
            if bottom <= 0.0 || top >= f64::from(view_height) {
                continue;
            }
            let py0 = top.floor().max(0.0) as usize;
            let py1_f = bottom.ceil() - 1.0;
            if py1_f < 0.0 {
                continue;
            }
            let py1 = (py1_f as usize).min(view_height as usize - 1);
            if py0 > py1 {
                continue;
            }
            let b0 = py0 / band_height;
            let b1 = (py1 / band_height).min(band_count - 1);
            for band in &mut band_rows[b0..=b1] {
                band.push(row_index);
            }
        }
        let grid = CompactGrid {
            rows,
            spans: self.spans,
            band_rows,
        };
        Some((grid, frame))
    }
}

/// Cuatro esquinas, un vértice en mitad de cada lado y la vuelta al inicio.
const MAX_VERTICES: usize = 9;

/// Si `b` está en mitad del lado recto y paralelo a un eje que va de `a` a
/// `c`. Ahí la unión no pinta nada (ni redonda, ni biselada, ni en inglete) y
/// el trazo es el mismo sin el vértice; los guiones se descartan antes.
#[inline]
fn mid_side(a: crate::geom::Point, b: crate::geom::Point, c: crate::geom::Point) -> bool {
    (a.y == b.y && b.y == c.y && (b.x - a.x) * (c.x - b.x) > 0.0)
        || (a.x == b.x && b.x == c.x && (b.y - a.y) * (c.y - b.y) > 0.0)
}

struct GridParser {
    a: f64,
    d: f64,
    e: f64,
    f: f64,
    active: bool,
    closed: bool,
    n: usize,
    vertices: [crate::geom::Point; MAX_VERTICES],
    first: bool,
    row_y0: f32,
    row_y1: f32,
    last_x0: f32,
    last_x1: f32,
    row_dir: i8,
    prev_y0: f32,
    prev_y1: f32,
    rows_dir: i8,
    /// La matriz completa cuando no lleva ejes a ejes: la rejilla se lee en
    /// coordenadas de usuario, desde su primer punto (`e`, `f`), para que
    /// quepan en `f32` aunque estén lejos del origen.
    tilted: Option<Matrix>,
    anchored: bool,
}

impl GridParser {
    fn new(m: &Matrix) -> Self {
        let zero = crate::geom::Point::new(0.0, 0.0);
        let tilted = (!super::plan::grid_matrix(m)).then_some(*m);
        let (a, d, e, f) = match tilted {
            Some(_) => (1.0, 1.0, 0.0, 0.0),
            None => (m.a, m.d, m.e, m.f),
        };
        Self {
            a,
            d,
            e,
            f,
            tilted,
            anchored: false,
            active: false,
            closed: false,
            n: 0,
            vertices: [zero; MAX_VERTICES],
            first: true,
            row_y0: 0.0,
            row_y1: 0.0,
            last_x0: 0.0,
            last_x1: 0.0,
            row_dir: 0,
            prev_y0: 0.0,
            prev_y1: 0.0,
            rows_dir: 0,
        }
    }

    #[inline]
    fn begin(&mut self, p: crate::geom::Point) {
        if self.tilted.is_some() && !self.anchored && p.x.is_finite() && p.y.is_finite() {
            self.anchored = true;
            (self.e, self.f) = (-p.x, -p.y);
        }
        self.active = true;
        self.closed = false;
        self.n = 1;
        self.vertices[0] = p;
    }

    /// Matriz de los rectángulos leídos a píxeles, si no están ya en ellos.
    fn frame(&self) -> Option<Matrix> {
        self.tilted
            .map(|m| Matrix::translate(-self.e, -self.f).then(m))
    }

    /// Caja en píxeles del trazo de un rectángulo leído.
    #[inline]
    fn device_box(&self, rect: RectF, r: f64) -> [f64; 4] {
        let (x0, x1) = (f64::from(rect.x0) - r, f64::from(rect.x1) + r);
        let (y0, y1) = (f64::from(rect.y0) - r, f64::from(rect.y1) + r);
        match self.frame() {
            Some(m) => framed_box(&m, x0, y0, x1, y1),
            None => [x0, y0, x1, y1],
        }
    }

    #[inline]
    fn line(&mut self, p: crate::geom::Point) -> Option<()> {
        if !self.active || self.closed {
            return None;
        }
        let last = self.vertices[self.n - 1];
        if last.x == p.x && last.y == p.y {
            return Some(());
        }
        if self.n >= 2 && mid_side(self.vertices[self.n - 2], last, p) {
            self.vertices[self.n - 1] = p;
            return Some(());
        }
        if self.n >= MAX_VERTICES {
            return None;
        }
        self.vertices[self.n] = p;
        self.n += 1;
        Some(())
    }

    #[inline]
    fn close(&mut self) -> Option<()> {
        if !self.active || self.closed {
            return None;
        }
        self.trim_closing_side();
        self.closed = true;
        Some(())
    }

    /// Quita lo que sobra en la costura del subtrazado cerrado: el lado
    /// explícito hasta el punto inicial y los vértices en mitad del lado que
    /// cierra o del que sale del inicio.
    #[inline]
    fn trim_closing_side(&mut self) {
        let first = self.vertices[0];
        let last = self.vertices[self.n - 1];
        if self.n > 4 && last.x == first.x && last.y == first.y {
            self.n -= 1;
        }
        if self.n > 4 && mid_side(self.vertices[self.n - 2], self.vertices[self.n - 1], first) {
            self.n -= 1;
        }
        if self.n > 4 && mid_side(self.vertices[self.n - 1], first, self.vertices[1]) {
            self.vertices[0] = self.vertices[self.n - 1];
            self.n -= 1;
        }
    }

    /// Cierra el subtrazado actual y lo valida como rectángulo de la rejilla.
    #[inline]
    fn finish_subpath(&mut self) -> Option<Option<RectF>> {
        if !self.active {
            return Some(None);
        }
        if !self.closed || self.n != 4 {
            return None;
        }
        let p0 = self.vertices[0];
        let p1 = self.vertices[1];
        let p2 = self.vertices[2];
        let p3 = self.vertices[3];
        if (p0.x != p1.x && p0.y != p1.y)
            || (p1.x != p2.x && p1.y != p2.y)
            || (p2.x != p3.x && p2.y != p3.y)
            || (p3.x != p0.x && p3.y != p0.y)
        {
            return None;
        }
        // p0 y p2 son esquinas opuestas; p1 y p3 las otras dos.
        if p0.x == p2.x || p0.y == p2.y {
            return None;
        }
        if !((p1.x == p0.x && p1.y == p2.y) || (p1.x == p2.x && p1.y == p0.y)) {
            return None;
        }
        if !p0.x.is_finite() || !p0.y.is_finite() || !p2.x.is_finite() || !p2.y.is_finite() {
            return None;
        }
        let min_x = p0.x.min(p2.x);
        let max_x = p0.x.max(p2.x);
        let min_y = p0.y.min(p2.y);
        let max_y = p0.y.max(p2.y);
        let (xa, xb) = if self.a >= 0.0 {
            (self.a * min_x + self.e, self.a * max_x + self.e)
        } else {
            (self.a * max_x + self.e, self.a * min_x + self.e)
        };
        let (ya, yb) = if self.d >= 0.0 {
            (self.d * min_y + self.f, self.d * max_y + self.f)
        } else {
            (self.d * max_y + self.f, self.d * min_y + self.f)
        };
        if !(xa.is_finite()
            && xb.is_finite()
            && ya.is_finite()
            && yb.is_finite()
            && xa < xb
            && ya < yb)
        {
            return None;
        }
        let rect = RectF {
            x0: xa as f32,
            y0: ya as f32,
            x1: xb as f32,
            y1: yb as f32,
        };
        if !self.check_grid(rect) {
            return None;
        }
        self.active = false;
        self.closed = false;
        self.n = 0;
        Some(Some(rect))
    }

    #[inline]
    fn check_grid(&mut self, rect: RectF) -> bool {
        if self.first {
            self.first = false;
            self.row_y0 = rect.y0;
            self.row_y1 = rect.y1;
            self.prev_y0 = rect.y0;
            self.prev_y1 = rect.y1;
            self.last_x0 = rect.x0;
            self.last_x1 = rect.x1;
            return true;
        }
        if rect.y0 == self.row_y0 && rect.y1 == self.row_y1 {
            let direction = if rect.x0 > self.last_x1 {
                1i8
            } else if rect.x1 < self.last_x0 {
                -1i8
            } else {
                return false;
            };
            if self.row_dir != 0 && self.row_dir != direction {
                return false;
            }
            self.row_dir = direction;
            self.last_x0 = rect.x0;
            self.last_x1 = rect.x1;
            true
        } else {
            let direction = if rect.y0 > self.prev_y1 {
                1i8
            } else if rect.y1 < self.prev_y0 {
                -1i8
            } else {
                return false;
            };
            if self.rows_dir != 0 && self.rows_dir != direction {
                return false;
            }
            self.rows_dir = direction;
            self.row_y0 = rect.y0;
            self.row_y1 = rect.y1;
            self.prev_y0 = rect.y0;
            self.prev_y1 = rect.y1;
            self.row_dir = 0;
            self.last_x0 = rect.x0;
            self.last_x1 = rect.x1;
            true
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_rect(
    bands: &mut [Vec<RectF>],
    [x0, y0, x1, y1]: [f64; 4],
    rect: RectF,
    band_height: usize,
    view_width: u32,
    view_height: u32,
) {
    if y1 <= 0.0 || y0 >= view_height as f64 || x1 <= 0.0 || x0 >= view_width as f64 {
        return;
    }
    let py0 = y0.floor().max(0.0) as usize;
    let py1_f = y1.ceil() - 1.0;
    if py1_f < 0.0 {
        return;
    }
    let py1 = (py1_f as usize).min(view_height as usize - 1);
    if py0 > py1 {
        return;
    }
    let b0 = py0 / band_height;
    let b1 = (py1 / band_height).min(bands.len() - 1);
    for band in &mut bands[b0..=b1] {
        band.push(rect);
    }
}

/// Cobertura de los cuatro subpíxeles (2×2) de un píxel, sin recortes de
/// esquina. Devuelve fracciones de cada subpíxel en orden arriba-izquierda,
/// arriba-derecha, abajo-izquierda y abajo-derecha.
#[inline]
pub(super) fn ring_subcov(rect: &RectF, r: f64, px: i32, py: i32) -> [f32; 4] {
    let x = px as f64;
    let y = py as f64;
    let xo0 = overlap_range(x, x + 0.5, f64::from(rect.x0) - r, f64::from(rect.x1) + r);
    let xo1 = overlap_range(
        x + 0.5,
        x + 1.0,
        f64::from(rect.x0) - r,
        f64::from(rect.x1) + r,
    );
    let yo0 = overlap_range(y, y + 0.5, f64::from(rect.y0) - r, f64::from(rect.y1) + r);
    let yo1 = overlap_range(
        y + 0.5,
        y + 1.0,
        f64::from(rect.y0) - r,
        f64::from(rect.y1) + r,
    );
    let ix0 = f64::from(rect.x0) + r;
    let ix1 = f64::from(rect.x1) - r;
    let iy0 = f64::from(rect.y0) + r;
    let iy1 = f64::from(rect.y1) - r;
    let xi0 = overlap_range(x, x + 0.5, ix0, ix1);
    let xi1 = overlap_range(x + 0.5, x + 1.0, ix0, ix1);
    let yi0 = overlap_range(y, y + 0.5, iy0, iy1);
    let yi1 = overlap_range(y + 0.5, y + 1.0, iy0, iy1);
    [
        ((xo0 * yo0 - xi0 * yi0) * 4.0).max(0.0) as f32,
        ((xo1 * yo0 - xi1 * yi0) * 4.0).max(0.0) as f32,
        ((xo0 * yo1 - xi0 * yi1) * 4.0).max(0.0) as f32,
        ((xo1 * yo1 - xi1 * yi1) * 4.0).max(0.0) as f32,
    ]
}

/// Solapes de los cuatro subpíxeles de la columna (o fila) `p` con el borde
/// exterior y con el hueco del anillo, a lo largo de un eje: `lo`/`hi` son
/// los lados del rectángulo en ese eje.
#[inline]
pub(super) fn ring_axis(lo: f32, hi: f32, r: f64, p: i32) -> ([f64; 4], [f64; 4]) {
    let x = p as f64;
    let step = 0.25;
    let mut outer = [0.0; 4];
    let mut inner = [0.0; 4];
    for i in 0..4 {
        let a = x + i as f64 * step;
        let b = a + step;
        outer[i] = overlap_range(a, b, f64::from(lo) - r, f64::from(hi) + r);
        inner[i] = overlap_range(a, b, f64::from(lo) + r, f64::from(hi) - r);
    }
    (outer, inner)
}

/// Cobertura de los dieciséis subpíxeles a partir de los solapes por eje.
#[inline]
pub(super) fn ring_cells(x: &([f64; 4], [f64; 4]), y: &([f64; 4], [f64; 4])) -> [f32; 16] {
    let narrow = |v: &[f64; 4]| v.map(|a| a as f32);
    let (xo, xi) = (narrow(&x.0), narrow(&x.1));
    let (yo, yi) = (narrow(&y.0), narrow(&y.1));
    std::array::from_fn(|i| ((xo[i % 4] * yo[i / 4] - xi[i % 4] * yi[i / 4]) * 16.0).max(0.0))
}

#[inline]
fn overlap_range(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    let lo = a0.max(b0);
    let hi = a1.min(b1);
    if hi > lo { hi - lo } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::super::plan::build_rect_stroke;
    use super::*;
    use crate::geom::Point;
    use crate::scene::{LineCap, Op, Paint, PathBuilder, Scene, State};

    /// Rectángulos del trazado que recorre `vertices` y cierra, si el plan lo
    /// reconoce con esa unión y esos guiones.
    fn rects(vertices: &[(f64, f64)], join: LineJoin, dash: &[f64]) -> Option<Vec<[f32; 4]>> {
        let mut builder = PathBuilder::new();
        builder.move_to(Point::new(vertices[0].0, vertices[0].1));
        for &(x, y) in &vertices[1..] {
            builder.line_to(Point::new(x, y));
        }
        builder.close();
        let mut scene = Scene::default();
        let path = scene.add_path(builder.finish());
        let op = Op::Stroke {
            path,
            to_node: scene.add_matrix(Matrix::identity()),
            style: scene.add_stroke(StrokeStyle {
                width: 2.0,
                cap: LineCap::Butt,
                join,
                miter_limit: 10.0,
                dash: dash.to_vec(),
                dash_phase: 0.0,
            }),
            paint: scene.add_paint(Paint::Rgb([0.0; 3])),
            state: scene.add_state(State::default()),
        };
        let m = Matrix::identity();
        let plan = build_rect_stroke(&scene, &op, &m, false, false, 1, 100, 100, 100, None)?;
        Some(
            plan.bands[0]
                .iter()
                .map(|r| [r.x0, r.y0, r.x1, r.y1])
                .collect(),
        )
    }

    #[test]
    fn mid_side_vertices_are_dropped() {
        let plain = [(10.0, 10.0), (30.0, 10.0), (30.0, 30.0), (10.0, 30.0)];
        let split = [
            (10.0, 10.0),
            (20.0, 10.0),
            (30.0, 10.0),
            (30.0, 30.0),
            (10.0, 30.0),
            (10.0, 20.0),
        ];
        for join in [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel] {
            let expected = rects(&plain, join, &[]).unwrap();
            for start in 0..split.len() {
                let mut turned = split;
                turned.rotate_left(start);
                assert_eq!(rects(&turned, join, &[]), Some(expected.clone()), "{start}");
                turned.reverse();
                assert_eq!(rects(&turned, join, &[]), Some(expected.clone()), "{start}");
                // Con la vuelta explícita al punto inicial.
                let mut back = turned.to_vec();
                back.push(turned[0]);
                assert_eq!(rects(&back, join, &[]), Some(expected.clone()), "{start}");
            }
            assert_eq!(rects(&split, join, &[3.0, 2.0]), None);
        }
        // Un vértice en la recta del lado pero que vuelve atrás pinta otra cosa.
        let spur = [
            (10.0, 10.0),
            (40.0, 10.0),
            (30.0, 10.0),
            (30.0, 30.0),
            (10.0, 30.0),
        ];
        assert_eq!(rects(&spur, LineJoin::Round, &[]), None);
    }
}
