//! Una banda: recorte vigente por subfila y acumulación de lo que ya no cambia.
//!
//! Mientras la banda tiene un solo color, un intervalo por subfila y ningún
//! recorte guardado, basta con dos vectores (`Simple`); con varios intervalos,
//! con una lista plana (`Multi`). Cualquier otra cosa pasa a tramos de color
//! por fila (`General`), y ya no vuelve.

mod multi;

use super::BAND_ROWS;
use super::polygon::{LiveBox, Relation};
use super::program::{Program, Step};
use super::shape::{SUBROWS, Shape, Spans, sample_y};
use crate::render::fast::flatten::Region;
use crate::scene::Scene;
use multi::{Multi, Scratch};

/// Tramos de color o de recorte guardados como mucho por banda (unos 30 MB).
const MAX_PIECES: usize = 1 << 21;

type Rgb = [f32; 3];
type Intervals = Vec<(f32, f32)>;

/// Color acumulado de cada píxel de la banda.
struct Pixels {
    sums: Vec<[f32; 4]>,
    width: usize,
}

impl Pixels {
    /// Suma a la subfila `row` el color entre `a` y `b`, por su longitud.
    #[inline]
    fn add(&mut self, row: usize, a: f32, b: f32, color: Rgb) {
        if b <= a {
            return;
        }
        let start = (row / SUBROWS) * self.width;
        let line = &mut self.sums[start..start + self.width];
        let color = [color[0], color[1], color[2], 0.0];
        let (first, last) = (a as usize, (b as usize).min(self.width - 1));
        let mut put = |x: usize, len: f32| {
            let sum = &mut line[x];
            for (total, channel) in sum.iter_mut().zip(color) {
                *total += channel * len;
            }
        };
        if first >= last {
            put(last, b - a);
            return;
        }
        put(first, (first + 1) as f32 - a);
        for x in first + 1..last {
            put(x, 1.0);
        }
        put(last, b - last as f32);
    }

    fn write(&self, out: &mut [u8]) {
        let scale = 255.0 / SUBROWS as f32;
        for (rgb, sum) in out.as_chunks_mut::<3>().0.iter_mut().zip(&self.sums) {
            for (channel, value) in rgb.iter_mut().zip(sum) {
                *channel = (value * scale + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Un intervalo por subfila (vacío si `lo >= hi`) y un color para todos.
struct Simple {
    lo: Vec<f32>,
    hi: Vec<f32>,
    next_lo: Vec<f32>,
    next_hi: Vec<f32>,
    color: Rgb,
    /// Caja de lo que queda vivo: columnas y subfilas.
    left: f32,
    right: f32,
    first: usize,
    end: usize,
}

impl Simple {
    fn new(count: usize, width: f32, paper: Rgb) -> Self {
        Self {
            lo: vec![0.0; count],
            hi: vec![width; count],
            next_lo: vec![0.0; count],
            next_hi: vec![0.0; count],
            color: paper,
            left: 0.0,
            right: width,
            first: 0,
            end: count,
        }
    }

    fn is_empty(&self) -> bool {
        self.first >= self.end
    }

    /// Indica si la figura contiene todo lo vivo y no puede recortar nada.
    fn covered_by(&self, shape: &Shape, top: usize) -> bool {
        let (y0, y1) = (sample_y(top, self.first), sample_y(top, self.end - 1));
        contains(shape, (self.left, self.right), (y0, y1))
    }

    /// Nuevos extremos con un círculo: un bucle sin saltos, que se vectoriza.
    fn circle_bounds(&mut self, cx: f64, cy: f64, r: f64, top: usize) {
        let (cx, r2) = (cx as f32, (r * r) as f32);
        let base = (sample_y(top, 0) - cy) as f32;
        let step = 1.0 / SUBROWS as f32;
        let range = self.first..self.end;
        let lo = &self.lo[range.clone()];
        let hi = &self.hi[range.clone()];
        let next_lo = &mut self.next_lo[range.clone()];
        let next_hi = &mut self.next_hi[range.clone()];
        for i in 0..lo.len() {
            // Por `u32` la conversión va en vectores de cuatro; desde `usize`
            // va de una en una. Las subfilas caben de sobra.
            let dy = base + (range.start + i) as u32 as f32 * step;
            let square = r2 - dy * dy;
            let half = square.max(0.0).sqrt();
            let a = lo[i].max(cx - half);
            let b = hi[i].min(cx + half);
            next_lo[i] = a;
            next_hi[i] = if square > 0.0 { b } else { a };
        }
    }

    /// Nuevos extremos a partir de intervalos ya calculados; falso si alguna
    /// subfila quedaría partida en varios trozos.
    fn span_bounds(&mut self, rows: &[Intervals]) -> bool {
        for i in self.first..self.end {
            let (lo, hi) = (self.lo[i], self.hi[i]);
            let mut pieces = rows[i].iter().filter(|s| s.1 > lo && s.0 < hi);
            let piece = pieces.next();
            if pieces.next().is_some() {
                return false;
            }
            (self.next_lo[i], self.next_hi[i]) = match piece {
                Some(&(a, b)) => (a.max(lo), b.min(hi)),
                None => (lo, lo),
            };
        }
        true
    }

    /// Aplica los extremos nuevos y acumula lo que queda fuera.
    fn commit(&mut self, pixels: &mut Pixels) {
        let (mut left, mut right) = (f32::MAX, f32::MIN);
        let (mut first, mut end) = (self.end, self.first);
        // En rebanadas del mismo tramo, sin comprobar el índice en cada subfila.
        // Sin ninguna viva, `first` queda detrás de `end`.
        let range = self.first..self.end.max(self.first);
        let now = self.lo[range.clone()]
            .iter_mut()
            .zip(&mut self.hi[range.clone()]);
        let next = self.next_lo[range.clone()]
            .iter()
            .zip(&self.next_hi[range.clone()]);
        for (i, ((lo_now, hi_now), (&a, &b))) in range.zip(now.zip(next)) {
            let (lo, hi) = (*lo_now, *hi_now);
            if lo >= hi {
                continue;
            }
            if a >= b {
                pixels.add(i, lo, hi, self.color);
                (*lo_now, *hi_now) = (0.0, 0.0);
                continue;
            }
            if a > lo {
                pixels.add(i, lo, a, self.color);
            }
            if b < hi {
                pixels.add(i, b, hi, self.color);
            }
            (*lo_now, *hi_now) = (a, b);
            left = left.min(a);
            right = right.max(b);
            first = first.min(i);
            end = i + 1;
        }
        (self.left, self.right, self.first, self.end) = (left, right, first, end);
    }
}

/// Indica si un rectángulo o un círculo contiene la caja de columnas `xs` y
/// alturas `ys`.
fn contains(shape: &Shape, (left, right): (f32, f32), (y0, y1): (f64, f64)) -> bool {
    match *shape {
        Shape::Rect {
            x0,
            y0: ry0,
            x1,
            y1: ry1,
        } => x0 <= left && x1 >= right && f64::from(ry0) <= y0 && f64::from(ry1) > y1,
        Shape::Circle { cx, cy, r } => {
            let dx = (cx - f64::from(left))
                .abs()
                .max((f64::from(right) - cx).abs());
            let dy = (cy - y0).abs().max((y1 - cy).abs());
            dx * dx + dy * dy < r * r
        }
        _ => false,
    }
}

/// Indica si un rectángulo no toca la caja viva.
fn rect_misses(shape: &Shape, live: &LiveBox) -> bool {
    matches!(*shape, Shape::Rect { x0, y0, x1, y1 }
        if x0 >= live.right || x1 <= live.left || y0 > live.bottom || y1 <= live.top)
}

struct Row {
    clip: Intervals,
    /// Tramos de color: cada uno empieza en `x` y llega hasta el siguiente.
    paint: Vec<(f32, Rgb)>,
}

struct General {
    rows: Vec<Row>,
    saved: Vec<(u32, Vec<Intervals>)>,
    scratch: Intervals,
    removed: Intervals,
}

fn intersect(a: &[(f32, f32)], b: &[(f32, f32)], out: &mut Intervals) {
    out.clear();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (lo, hi) = (a[i].0.max(b[j].0), a[i].1.min(b[j].1));
        if lo < hi {
            out.push((lo, hi));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
}

/// `a` menos `inner`, que está contenido en `a`.
fn subtract(a: &[(f32, f32)], inner: &[(f32, f32)], out: &mut Intervals) {
    out.clear();
    let mut j = 0;
    for &(lo, hi) in a {
        let mut from = lo;
        while j < inner.len() && inner[j].0 < hi {
            if inner[j].0 > from {
                out.push((from, inner[j].0));
            }
            from = inner[j].1;
            j += 1;
        }
        if from < hi {
            out.push((from, hi));
        }
    }
}

/// Posición del tramo que empieza en `x`, partiendo el que lo contiene.
fn split_at(paint: &mut Vec<(f32, Rgb)>, x: f32) -> usize {
    let i = paint.partition_point(|s| s.0 < x);
    if i == paint.len() || paint[i].0 != x {
        let color = paint[i - 1].1;
        paint.insert(i, (x, color));
    }
    i
}

fn paint_over(paint: &mut Vec<(f32, Rgb)>, a: f32, b: f32, color: Rgb, alpha: f32) {
    let end = split_at(paint, b);
    let count = paint.len();
    let start = split_at(paint, a);
    let end = end + (paint.len() - count);
    if alpha >= 1.0 {
        paint[start].1 = color;
        paint.drain(start + 1..end);
    } else {
        for segment in &mut paint[start..end] {
            for (below, above) in segment.1.iter_mut().zip(color) {
                *below += (above - *below) * alpha;
            }
        }
    }
    paint.dedup_by(|next, previous| next.1 == previous.1);
}

/// Acumula el color de la fila sobre los intervalos dados.
fn flush(pixels: &mut Pixels, row: usize, paint: &[(f32, Rgb)], pieces: &[(f32, f32)]) {
    for &(a, b) in pieces {
        let mut i = paint.partition_point(|s| s.0 <= a) - 1;
        let mut from = a;
        while from < b {
            let to = paint.get(i + 1).map_or(b, |s| s.0.min(b));
            pixels.add(row, from, to, paint[i].1);
            from = to;
            i += 1;
        }
    }
}

impl General {
    fn from_multi(multi: &Multi, count: usize) -> Self {
        let mut rows: Vec<Row> = (0..count)
            .map(|_| Row {
                clip: Vec::new(),
                paint: vec![(0.0, multi.color)],
            })
            .collect();
        for (i, lo, hi) in multi.segments() {
            rows[i].clip.push((lo, hi));
        }
        Self::with_rows(rows)
    }

    fn with_rows(rows: Vec<Row>) -> Self {
        Self {
            rows,
            saved: Vec::new(),
            scratch: Vec::new(),
            removed: Vec::new(),
        }
    }

    fn from_simple(simple: &Simple) -> Self {
        let rows = simple
            .lo
            .iter()
            .zip(&simple.hi)
            .map(|(&lo, &hi)| Row {
                clip: if lo < hi { vec![(lo, hi)] } else { Vec::new() },
                paint: vec![(0.0, simple.color)],
            })
            .collect();
        Self::with_rows(rows)
    }

    fn clip(&mut self, shape: &[Intervals], pixels: &mut Pixels) {
        for (i, (row, spans)) in self.rows.iter_mut().zip(shape).enumerate() {
            if row.clip.is_empty() {
                continue;
            }
            intersect(&row.clip, spans, &mut self.scratch);
            // Con un recorte guardado, lo que sale puede volver a pintarse.
            if self.saved.is_empty() {
                subtract(&row.clip, &self.scratch, &mut self.removed);
                flush(pixels, i, &row.paint, &self.removed);
            }
            row.clip.clone_from(&self.scratch);
        }
    }

    fn fill(&mut self, shape: &[Intervals], color: Rgb, alpha: f32) {
        for (row, spans) in self.rows.iter_mut().zip(shape) {
            if row.clip.is_empty() {
                continue;
            }
            intersect(&row.clip, spans, &mut self.scratch);
            // Sin recortes guardados, lo de fuera del recorte ya está
            // acumulado: si el relleno cubre todo lo vivo, sobran los tramos.
            if alpha >= 1.0 && self.saved.is_empty() && self.scratch == row.clip {
                row.paint.clear();
                row.paint.push((0.0, color));
                continue;
            }
            for &(a, b) in &self.scratch {
                paint_over(&mut row.paint, a, b, color, alpha);
            }
        }
    }

    fn save(&mut self, mark: u32) {
        let clips = self.rows.iter().map(|r| r.clip.clone()).collect();
        self.saved.push((mark, clips));
    }

    fn restore(&mut self, mark: u32) {
        while self.saved.last().is_some_and(|s| s.0 != mark) {
            self.saved.pop();
        }
        if let Some((_, clips)) = self.saved.last() {
            for (row, clip) in self.rows.iter_mut().zip(clips) {
                row.clip.clone_from(clip);
            }
        }
    }

    fn pieces(&self) -> usize {
        let rows: usize = self.rows.iter().map(|r| r.paint.len()).sum();
        let saved: usize = self
            .saved
            .iter()
            .map(|s| s.1.iter().map(|c| c.len() + 1).sum::<usize>())
            .sum();
        rows + saved
    }

    /// Lo que nunca salió del recorte más amplio toma su color.
    fn finish(&self, pixels: &mut Pixels) {
        for (i, row) in self.rows.iter().enumerate() {
            let clip = self.saved.first().map_or(&row.clip, |s| &s.1[i]);
            flush(pixels, i, &row.paint, clip);
        }
    }
}

struct Band<'a> {
    scene: &'a Scene,
    program: &'a Program,
    region: Region,
    pixels: Pixels,
    /// Altura de cada subfila de la banda.
    ys: [f32; BAND_ROWS * SUBROWS],
    simple: Simple,
    multi: Option<Multi>,
    general: Option<General>,
    spans: Spans,
    work: Scratch,
}

impl Band<'_> {
    /// Pasa a tramos de color por fila desde donde estuviera.
    fn general(&mut self) -> &mut General {
        let (multi, simple) = (&self.multi, &self.simple);
        self.general.get_or_insert_with(|| match multi {
            Some(multi) => General::from_multi(multi, simple.lo.len()),
            None => General::from_simple(simple),
        })
    }

    fn compute(&mut self, shape: &Shape) {
        self.spans
            .compute(self.scene, &self.program.edges, shape, &self.region);
    }

    fn clip(&mut self, shape: &Shape) {
        if self.general.is_none() {
            let done = match self.multi {
                Some(_) => self.clip_multi(shape),
                None => self.clip_simple(shape),
            };
            if done {
                return;
            }
        }
        self.compute(shape);
        self.general();
        if let Some(general) = &mut self.general {
            general.clip(&self.spans.rows, &mut self.pixels);
        }
    }

    /// Recorte sobre un intervalo por subfila; falso si hay que ir por filas.
    fn clip_simple(&mut self, shape: &Shape) -> bool {
        let top = self.region.y0 as usize;
        if self.simple.is_empty() || self.simple.covered_by(shape, top) {
            return true;
        }
        match *shape {
            Shape::Circle { cx, cy, r } => {
                self.simple.circle_bounds(cx, cy, r, top);
                self.simple.commit(&mut self.pixels);
                true
            }
            Shape::Polygon(polygon)
                if self.simple.polygon_clip(
                    &polygon,
                    &self.program.edges,
                    &self.ys,
                    &mut self.work,
                    &mut self.pixels,
                ) =>
            {
                true
            }
            _ => {
                self.compute(shape);
                if self.simple.span_bounds(&self.spans.rows) {
                    self.simple.commit(&mut self.pixels);
                    return true;
                }
                let mut multi = Multi::from_simple(&self.simple, &self.ys);
                multi.clip_rows(&self.spans.rows, &mut self.work, &mut self.pixels);
                self.multi = Some(multi);
                true
            }
        }
    }

    /// Recorte sobre la lista de tramos, que ya no vuelve a filas completas.
    fn clip_multi(&mut self, shape: &Shape) -> bool {
        let Some(multi) = &mut self.multi else {
            return false;
        };
        if let Some(live) = multi.live() {
            let ys = (f64::from(live.top), f64::from(live.bottom));
            if contains(shape, (live.left, live.right), ys) {
                return true;
            }
        }
        let edges = &self.program.edges;
        if !multi.clip(shape, edges, &mut self.work, &mut self.pixels) {
            self.spans.compute(self.scene, edges, shape, &self.region);
            multi.clip_rows(&self.spans.rows, &mut self.work, &mut self.pixels);
        }
        true
    }

    /// Relleno sobre una banda de un solo color: verdadero si se resuelve sin
    /// pasar a tramos, porque lo cubre todo o no toca nada vivo.
    #[inline]
    fn fill_uniform(&mut self, shape: &Shape, color: Rgb, alpha: f32) -> bool {
        let top = self.region.y0 as usize;
        // El caso de casi todos los rellenos, sin preparar la caja.
        if self.multi.is_none() {
            if self.simple.is_empty() {
                return true;
            }
            if alpha >= 1.0 && self.simple.covered_by(shape, top) {
                self.simple.color = color;
                return true;
            }
        }
        let live = match &self.multi {
            Some(multi) => multi.live(),
            None => (!self.simple.is_empty()).then(|| self.simple.live(&self.ys)),
        };
        let Some(live) = live else {
            return true;
        };
        let covers = match *shape {
            Shape::Polygon(polygon) => {
                match self.work.relate(&polygon, &self.program.edges, &live) {
                    Relation::Misses => return true,
                    relation => relation == Relation::Covers,
                }
            }
            _ if rect_misses(shape, &live) => return true,
            _ => match &self.multi {
                Some(_) => {
                    let ys = (f64::from(live.top), f64::from(live.bottom));
                    contains(shape, (live.left, live.right), ys)
                }
                None => self.simple.covered_by(shape, top),
            },
        };
        if !covers || alpha < 1.0 {
            return false;
        }
        match &mut self.multi {
            Some(multi) => multi.color = color,
            None => self.simple.color = color,
        }
        true
    }

    fn fill(&mut self, shape: &Shape, color: Rgb, alpha: f32) {
        if self.general.is_none() && self.fill_uniform(shape, color, alpha) {
            return;
        }
        self.compute(shape);
        self.general();
        if let Some(general) = &mut self.general {
            general.fill(&self.spans.rows, color, alpha);
        }
    }

    /// Tramos guardados, para el tope de memoria.
    fn pieces(&self) -> usize {
        match (&self.general, &self.multi) {
            (Some(general), _) => general.pieces(),
            (None, Some(multi)) => multi.len(),
            (None, None) => 0,
        }
    }

    fn finish(mut self, out: &mut [u8]) {
        match (&self.general, &self.multi) {
            (Some(general), _) => general.finish(&mut self.pixels),
            (None, Some(multi)) => {
                for (i, lo, hi) in multi.segments() {
                    self.pixels.add(i, lo, hi, multi.color);
                }
            }
            (None, None) => {
                let simple = &self.simple;
                for (i, (&lo, &hi)) in simple.lo.iter().zip(&simple.hi).enumerate() {
                    self.pixels.add(i, lo, hi, simple.color);
                }
            }
        }
        self.pixels.write(out);
    }
}

/// Dibuja la banda que empieza en la fila `top`; falso si se pasa de memoria.
pub(super) fn draw(
    scene: &Scene,
    program: &Program,
    top: usize,
    width: usize,
    out: &mut [u8],
    paper: Rgb,
) -> bool {
    let rows = (out.len() / (width * 3)).min(BAND_ROWS);
    let count = rows * SUBROWS;
    let mut band = Band {
        scene,
        program,
        region: Region {
            x0: 0,
            y0: top as i32,
            x1: width as i32,
            y1: (top + rows) as i32,
        },
        pixels: Pixels {
            sums: vec![[0.0; 4]; width * rows],
            width,
        },
        ys: std::array::from_fn(|i| sample_y(top, i) as f32),
        simple: Simple::new(count, width as f32, paper),
        multi: None,
        general: None,
        spans: Spans::default(),
        work: Scratch::default(),
    };
    for (index, step) in program.steps.iter().enumerate() {
        match *step {
            Step::Save(mark) => band.general().save(mark),
            Step::Restore(mark) => band.general().restore(mark),
            Step::Clip(shape) => band.clip(&program.shapes[shape as usize]),
            Step::Fill {
                shape,
                color,
                alpha,
            } => band.fill(&program.shapes[shape as usize], color, alpha),
        }
        if index % 1024 == 0 && band.pieces() > MAX_PIECES {
            return false;
        }
    }
    band.finish(out);
    true
}
