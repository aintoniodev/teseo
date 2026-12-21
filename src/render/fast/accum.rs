//! Cobertura por acumulación de áreas con signo, para rellenos corrientes.
//!
//! Cada tramo deposita en una rejilla la parte de área que cubre en cada
//! píxel; la suma acumulada por fila da la cobertura. Es exacta para figuras
//! cuyos bordes no se cruzan dentro de un mismo píxel y cuesta unos
//! nanosegundos por píxel de borde, sin recorrer el interior. Una máscara de
//! bits por fila marca las celdas tocadas, de modo que los tramos llenos se
//! emiten de una vez. Lo que no cabe en la rejilla vuelve al rasterizador
//! exacto de `coverage.rs`.

mod cell;

use super::coverage::Coverage;
use super::flatten::{Line, Region};
use crate::scene::FillRule;

/// Tope de celdas de la rejilla (16 MB de `f32`).
const MAX_CELLS: usize = 1 << 22;

/// Por debajo de esto, un tramo se resuelve en el rasterizador exacto.
pub(super) const MIN_LINES: usize = 12;

/// Margen de ruido de la suma acumulada en `f32`: cerca de 0 o de 1 se ajusta.
const SNAP: f32 = 1.0e-4;

/// Rejilla reutilizable entre figuras.
#[derive(Default)]
pub(super) struct Accum {
    cells: Vec<f32>,
    touched: Vec<u64>,
    stride: usize,
    words: usize,
    height: usize,
    /// Por celda, primer y último tramo que la tocó (`NONE` si ninguno).
    /// Juntos para que se lean en un solo acceso a memoria.
    owner: Vec<[u32; 2]>,
    /// Por tramo: continúa al anterior (comparten extremo).
    linked: Vec<bool>,
    /// Por tramo: si es el último de una cadena cerrada, índice de su primero.
    closes: Vec<u32>,
    /// Tramo que se está depositando y sus datos de cadena.
    current: u32,
    current_linked: bool,
    current_closes: u32,
    /// Filas con alguna celda que recibió tramos que no forman una sola
    /// tirada: se dibujan con el rasterizador exacto.
    dirty: Vec<bool>,
    dirty_rows: usize,
    /// Celdas tocadas por más de una tirada de tramos, resueltas sueltas.
    entries: Vec<Entry>,
    /// Tope de celdas sueltas superado: la figura va entera al exacto.
    too_many: bool,
    /// Tramos que tocan una franja de filas sucias, para el exacto.
    strip: Vec<Line>,
    /// Figuras resueltas por acumulación y figuras rechazadas, para las pruebas.
    pub(super) accepted: u64,
    pub(super) rejected: u64,
    /// Celdas resueltas sueltas y filas que acabaron en el exacto.
    pub(super) resolved: u64,
    pub(super) exact_rows: u64,
}

/// Celda con tramos de varias tiradas: sus tiradas, para resolverla sola.
struct Entry {
    runs: [(u32, u32); MAX_RUNS],
    runs_n: u8,
    lines: u8,
    /// Demasiados tramos o tiradas: su fila va al rasterizador exacto.
    dead: bool,
}

/// Tiradas por celda que se resuelven sueltas como máximo.
const MAX_RUNS: usize = 4;

/// Celdas sueltas por figura como máximo; más y no compensa.
const MAX_ENTRIES: usize = 2048;

/// Marca en `last`: la celda tiene una entrada (el resto es su índice).
const ENTRY: u32 = 1 << 31;

/// Marca en `last`: el último tramo cerró la cadena sobre el primero; en
/// `first` queda el último tramo de la tirada anterior.
const CLOSED: u32 = 1 << 30;

/// Rasteriza una franja de filas `[r0, r1)` con el rasterizador exacto y
/// añade su cobertura (con las filas ya desplazadas) a la de salida.
pub(super) type ExactStrip<'a> = dyn FnMut(&[Line], FillRule, u32, u32, &mut Coverage) + 'a;

/// Más tiradas de filas sucias que esto: no compensa, todo al exacto.
const MAX_DIRTY_RUNS: usize = 64;

/// Sin tramo.
const NONE: u32 = u32::MAX;

impl Accum {
    /// Marca como tocadas las celdas `lo..=hi` de una fila.
    #[inline]
    fn mark(&mut self, row: usize, lo: usize, hi: usize) {
        let words = &mut self.touched[row * self.words..(row + 1) * self.words];
        let (w0, w1) = (lo >> 6, hi >> 6);
        let first = !0u64 << (lo & 63);
        let last = !0u64 >> (63 - (hi & 63));
        if w0 == w1 {
            words[w0] |= first & last;
        } else {
            words[w0] |= first;
            for word in &mut words[w0 + 1..w1] {
                *word = !0;
            }
            words[w1] |= last;
        }
    }

    /// Deposita un tramo, con coordenadas relativas a la esquina de la rejilla.
    fn line(&mut self, line: &Line, dx: f32, dy: f32) {
        if line.y0 == line.y1 {
            self.horizontal(line, dx, dy);
            return;
        }
        let (dir, p0, p1) = if line.y0 < line.y1 {
            (
                1.0f32,
                (line.x0 - dx, line.y0 - dy),
                (line.x1 - dx, line.y1 - dy),
            )
        } else {
            (
                -1.0f32,
                (line.x1 - dx, line.y1 - dy),
                (line.x0 - dx, line.y0 - dy),
            )
        };
        // El x de cada fila sale del inicio del tramo en f64, sin acumular
        // el redondeo de f32 fila a fila.
        let dxdy = (f64::from(p1.0) - f64::from(p0.0)) / (f64::from(p1.1) - f64::from(p0.1));
        let first = p0.1.max(0.0) as usize;
        let last = (p1.1.ceil() as usize).min(self.height);
        let at = |y: f32| (f64::from(p0.0) + dxdy * (f64::from(y) - f64::from(p0.1))) as f32;
        for row in first..last {
            let top = row as f32;
            let (y_in, y_out) = (p0.1.max(top), (top + 1.0).min(p1.1));
            if y_out - y_in <= 0.0 {
                continue;
            }
            self.row_span(row, at(y_in), at(y_out), (y_out - y_in) * dir);
        }
    }

    /// Reparte el área de un trozo de tramo dentro de una fila.
    #[inline]
    fn row_span(&mut self, row: usize, x: f32, xn: f32, d: f32) {
        let max_col = (self.stride - 2) as f32;
        let (a, b) = if x < xn { (x, xn) } else { (xn, x) };
        let a = a.clamp(0.0, max_col);
        let b = b.clamp(0.0, max_col);
        let a_floor = a.floor();
        let ai = a_floor as usize;
        let bi = b.ceil() as usize;
        // Celdas cuyo interior atraviesa el tramo; una vertical sobre el borde
        // entre dos celdas no parte ninguna.
        if bi > ai {
            self.own(row, ai, bi - 1);
        }
        let cells = &mut self.cells[row * self.stride..(row + 1) * self.stride];
        if bi <= ai + 1 {
            let mid = 0.5 * (a + b) - a_floor;
            cells[ai] += d - d * mid;
            cells[ai + 1] += d * mid;
            self.mark(row, ai, ai + 1);
            return;
        }
        let s = 1.0 / (b - a);
        let af = a - a_floor;
        let a0 = 0.5 * s * (1.0 - af) * (1.0 - af);
        let bf = b - bi as f32 + 1.0;
        let am = 0.5 * s * bf * bf;
        cells[ai] += d * a0;
        if bi == ai + 2 {
            cells[ai + 1] += d * (1.0 - a0 - am);
        } else {
            let a1 = s * (1.5 - af);
            cells[ai + 1] += d * (a1 - a0);
            let step = d * s;
            for cell in &mut cells[ai + 2..bi - 1] {
                *cell += step;
            }
            let a2 = a1 + (bi - ai - 3) as f32 * s;
            cells[bi - 1] += d * (1.0 - a2 - am);
        }
        cells[bi] += d * am;
        self.mark(row, ai, bi);
    }

    /// Apunta que el tramo actual toca las celdas `lo..=hi` de una fila y
    /// comprueba que cada celda solo la toque una tirada de tramos
    /// consecutivos de una misma cadena. Entonces la cadena la parte en dos
    /// caras con índices de giro k y k±1, y el promedio es la cobertura; con
    /// otra disposición (contornos que se cruzan o se solapan dentro del
    /// píxel) puede haber tres valores y el promedio ya no lo es.
    #[inline]
    fn own(&mut self, row: usize, lo: usize, hi: usize) {
        let (k, linked) = (self.current, self.current_linked);
        let base = row * self.stride;
        for i in base + lo..=base + hi {
            let owner = &mut self.owner[i];
            let l = owner[1];
            if l == k {
                continue;
            }
            if l == NONE {
                *owner = [k, k];
            } else if l.wrapping_add(1) == k && linked {
                owner[1] = k;
            } else {
                self.conflict(row, i, k);
            }
        }
    }

    /// El tramo `k` toca una celda que ya tenía otros que no lo preceden.
    #[inline(never)]
    fn conflict(&mut self, row: usize, i: usize, k: u32) {
        let l = self.owner[i][1];
        if l & ENTRY != 0 {
            self.push_run(l & !ENTRY, row, k);
        } else if l & CLOSED != 0 {
            if l & !CLOSED != k {
                self.open_entry(row, i, k);
            }
        } else if self.current_closes != NONE && self.owner[i][0] == self.current_closes {
            // Cierre de la cadena: el último tramo enlaza con el primero.
            self.owner[i][0] = l;
            self.owner[i][1] = k | CLOSED;
        } else {
            self.open_entry(row, i, k);
        }
    }

    /// Abre la entrada de una celda con las tiradas que ya tenía y la nueva.
    fn open_entry(&mut self, row: usize, i: usize, k: u32) {
        let l = self.owner[i][1];
        let mut runs = [(0, 0); MAX_RUNS];
        let mut n = 0;
        if l & CLOSED != 0 {
            let end = l & !CLOSED;
            runs[0] = (self.closes[end as usize], self.owner[i][0]);
            runs[1] = (end, end);
            n = 2;
        } else {
            runs[0] = (self.owner[i][0], l);
            n += 1;
        }
        runs[n] = (k, k);
        n += 1;
        let lines: u32 = runs[..n].iter().map(|&(a, b)| b - a + 1).sum();
        if self.entries.len() >= MAX_ENTRIES {
            self.too_many = true;
            return;
        }
        self.owner[i][1] = ENTRY | self.entries.len() as u32;
        self.entries.push(Entry {
            runs,
            runs_n: n as u8,
            lines: lines.min(255) as u8,
            dead: false,
        });
        if lines as usize > cell::MAX_LINES {
            self.kill(row, self.entries.len() - 1);
        }
    }

    /// Añade el tramo `k` a la entrada `id`.
    fn push_run(&mut self, id: u32, row: usize, k: u32) {
        let linked = self.current_linked;
        let entry = &mut self.entries[id as usize];
        if entry.dead {
            return;
        }
        let n = entry.runs_n as usize;
        if entry.runs[n - 1].1 == k {
            return;
        }
        if entry.runs[n - 1].1 + 1 == k && linked {
            entry.runs[n - 1].1 = k;
        } else if n == MAX_RUNS {
            self.kill(row, id as usize);
            return;
        } else {
            entry.runs[n] = (k, k);
            entry.runs_n += 1;
        }
        entry.lines = entry.lines.saturating_add(1);
        if entry.lines as usize > cell::MAX_LINES {
            self.kill(row, id as usize);
        }
    }

    /// La celda no se resuelve suelta: su fila va al rasterizador exacto.
    fn kill(&mut self, row: usize, id: usize) {
        self.entries[id].dead = true;
        if !self.dirty[row] {
            self.dirty[row] = true;
            self.dirty_rows += 1;
        }
    }

    /// Tramo horizontal: no deposita área, pero parte las celdas que cruza.
    fn horizontal(&mut self, line: &Line, dx: f32, dy: f32) {
        let y = line.y0 - dy;
        if y.fract() != 0.0 && y >= 0.0 && (y as usize) < self.height {
            let max_col = (self.stride - 2) as f32;
            let a = (line.x0.min(line.x1) - dx).clamp(0.0, max_col);
            let b = (line.x0.max(line.x1) - dx).clamp(0.0, max_col);
            let lo = a as usize;
            let hi = (b.ceil() as usize).saturating_sub(1).max(lo);
            let row = y as usize;
            self.own(row, lo, hi);
            self.mark(row, lo, hi);
        }
    }

    /// Calcula, para cada tramo, si continúa al anterior y si cierra cadena.
    fn analyze(&mut self, lines: &[Line]) {
        self.linked.clear();
        self.closes.clear();
        let mut chain_first = 0usize;
        for (k, l) in lines.iter().enumerate() {
            let cont = k > 0 && lines[k - 1].x1 == l.x0 && lines[k - 1].y1 == l.y0;
            if !cont && k > 0 {
                self.close_chain(lines, chain_first, k - 1);
                chain_first = k;
            }
            self.linked.push(cont);
            self.closes.push(NONE);
        }
        if !lines.is_empty() {
            self.close_chain(lines, chain_first, lines.len() - 1);
        }
    }

    fn close_chain(&mut self, lines: &[Line], first: usize, last: usize) {
        if last > first && lines[last].x1 == lines[first].x0 && lines[last].y1 == lines[first].y0 {
            self.closes[last] = first as u32;
        }
    }

    fn dirty_runs(&self) -> usize {
        let mut runs = 0;
        let mut previous = false;
        for &d in &self.dirty {
            runs += usize::from(d && !previous);
            previous = d;
        }
        runs
    }

    /// Deja la rejilla limpia sin emitir nada.
    fn discard(&mut self) {
        for row in 0..self.height {
            for w in 0..self.words {
                let mut bits = std::mem::take(&mut self.touched[row * self.words + w]);
                while bits != 0 {
                    let col = (w << 6) + bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let i = row * self.stride + col;
                    self.cells[i] = 0.0;
                    self.owner[i][0] = NONE;
                    self.owner[i][1] = NONE;
                }
            }
        }
    }

    /// Recorre las filas, emite la cobertura y deja la rejilla a cero. Las
    /// filas sucias van al rasterizador exacto, por tiradas.
    fn emit(&mut self, ctx: &mut Emit<'_, '_>) {
        let (x0, y0) = ctx.origin;
        let mut run: Option<(u32, u32)> = None;
        for row in 0..self.height {
            let y = y0 + row as u32;
            if self.dirty[row] {
                self.reset_row(row);
                run = Some(run.map_or((y, y + 1), |(start, _)| (start, y + 1)));
                continue;
            }
            if let Some((r0, r1)) = run.take() {
                self.exact_strip(ctx, r0, r1);
            }
            if !self.emit_row(row, ctx, x0, y) {
                run = Some((y, y + 1));
            }
        }
        if let Some((r0, r1)) = run {
            self.exact_strip(ctx, r0, r1);
        }
    }

    fn reset_row(&mut self, row: usize) {
        let base = row * self.stride;
        for w in 0..self.words {
            let mut bits = std::mem::take(&mut self.touched[row * self.words + w]);
            while bits != 0 {
                let col = (w << 6) + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.cells[base + col] = 0.0;
                self.owner[base + col][0] = NONE;
                self.owner[base + col][1] = NONE;
            }
        }
    }

    fn exact_strip(&mut self, ctx: &mut Emit<'_, '_>, r0: u32, r1: u32) {
        self.exact_rows += u64::from(r1 - r0);
        self.strip.clear();
        let (top, bottom) = (r0 as f32, r1 as f32);
        for l in ctx.lines {
            if l.y0.max(l.y1) > top && l.y0.min(l.y1) < bottom {
                self.strip.push(Line {
                    x0: l.x0,
                    y0: l.y0 - top,
                    x1: l.x1,
                    y1: l.y1 - top,
                });
            }
        }
        (ctx.exact)(&self.strip, ctx.rule, r0, r1, ctx.out);
    }

    /// Emite una fila. Devuelve `false` si una celda suelta no se pudo
    /// resolver: la fila queda sin emitir y debe ir al rasterizador exacto.
    fn emit_row(&mut self, row: usize, ctx: &mut Emit<'_, '_>, x0: u32, y: u32) -> bool {
        let (rule, right) = (ctx.rule, ctx.right);
        let mark = ctx.out.mark();
        let base = row * self.stride;
        let mut sum = 0.0f32;
        let mut prev = 0usize;
        for w in 0..self.words {
            let mut bits = std::mem::take(&mut self.touched[row * self.words + w]);
            while bits != 0 {
                let col = (w << 6) + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let owner = std::mem::replace(&mut self.owner[base + col][1], NONE);
                let first = std::mem::replace(&mut self.owner[base + col][0], NONE);
                if x0 + col as u32 >= right {
                    self.cells[base + col] = 0.0;
                    continue;
                }
                if col > prev {
                    let a = alpha(sum, rule);
                    ctx.out
                        .push_alpha_repeat(y, x0 + prev as u32, (col - prev) as u32, a);
                }
                sum += self.cells[base + col];
                self.cells[base + col] = 0.0;
                let at = (x0 + col as u32, y);
                let Some(a) = self.cell_alpha(owner, first, ctx, at, sum) else {
                    self.reset_rest(row, w, bits);
                    ctx.out.rewind(mark);
                    return false;
                };
                ctx.out.push_alpha(y, x0 + col as u32, a);
                prev = col + 1;
            }
        }
        // Los tramos a la derecha de la región se descartaron: lo que quede
        // dentro llega hasta su borde.
        let tail = alpha(sum, rule);
        let start = x0 + prev as u32;
        if tail != 0 && right > start {
            ctx.out.push_alpha_repeat(y, start, right - start, tail);
        }
        true
    }

    /// Cobertura de una celda tocada, con `sum` el promedio de vueltas.
    /// `owner` y `first` son lo que anotó `own`. Una celda con una sola
    /// tirada de varios tramos solo es exacta si esos tramos no se cruzan
    /// entre sí: si se cruzan se resuelve como una celda suelta.
    fn cell_alpha(
        &mut self,
        owner: u32,
        first: u32,
        ctx: &Emit<'_, '_>,
        cell: (u32, u32),
        sum: f32,
    ) -> Option<u16> {
        if owner == NONE {
            return Some(alpha(sum, ctx.rule));
        }
        if owner & ENTRY != 0 {
            return self.resolve(owner & !ENTRY, ctx, cell, sum);
        }
        let mut runs = [(first, owner), (0, 0)];
        let mut n = 1;
        if owner & CLOSED != 0 {
            let end = owner & !CLOSED;
            runs = [(end, end), (self.closes[end as usize], first)];
            n = 2;
        }
        if !run_needs_solving(ctx.lines, &runs[..n], cell)? {
            return Some(alpha(sum, ctx.rule));
        }
        self.resolve_runs(&runs[..n], ctx, cell, sum)
    }

    /// Cobertura de una celda suelta, con `sum` el promedio de vueltas.
    fn resolve(&mut self, id: u32, ctx: &Emit<'_, '_>, cell: (u32, u32), sum: f32) -> Option<u16> {
        let entry = &self.entries[id as usize];
        let runs = entry.runs;
        let runs = &runs[..entry.runs_n as usize];
        self.resolve_runs(runs, ctx, cell, sum)
    }

    fn resolve_runs(
        &mut self,
        runs: &[(u32, u32)],
        ctx: &Emit<'_, '_>,
        cell: (u32, u32),
        sum: f32,
    ) -> Option<u16> {
        let origin = (f64::from(cell.0), f64::from(cell.1));
        let covered = cell::coverage(ctx.lines, runs, origin, sum, ctx.rule)?;
        self.resolved += 1;
        Some(snap(covered))
    }

    /// Deja a cero las celdas de una fila que aún no se han recorrido.
    fn reset_rest(&mut self, row: usize, word: usize, mut bits: u64) {
        let base = row * self.stride;
        for w in word..self.words {
            if w > word {
                bits = std::mem::take(&mut self.touched[row * self.words + w]);
            }
            while bits != 0 {
                let col = (w << 6) + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                self.cells[base + col] = 0.0;
                self.owner[base + col][0] = NONE;
                self.owner[base + col][1] = NONE;
            }
        }
    }
}

/// Lo que necesita `emit` además de la rejilla.
struct Emit<'a, 'b> {
    lines: &'a [Line],
    rule: FillRule,
    origin: (u32, u32),
    right: u32,
    out: &'a mut Coverage,
    exact: &'a mut ExactStrip<'b>,
}

/// Si la tirada de tramos de una celda con esquina `cell` no la parte en dos
/// caras: un vértice de la cadena fuera de la celda deja dos trozos sueltos
/// (que pueden dar tres valores del número de vueltas), y dos tramos no
/// consecutivos que se tocan o se cruzan también. Las tiradas van en el
/// orden de la cadena (en una cadena cerrada, el último tramo va antes que el
/// primero). `None` si son demasiados tramos para resolver la celda suelta.
fn run_needs_solving(lines: &[Line], runs: &[(u32, u32)], cell: (u32, u32)) -> Option<bool> {
    let mut idx = [0u32; cell::MAX_LINES];
    let mut n = 0;
    for &(a, b) in runs {
        let count = (b - a + 1) as usize;
        if n + count > idx.len() {
            return None;
        }
        for k in a..=b {
            idx[n] = k;
            n += 1;
        }
    }
    let (x0, y0) = (cell.0 as f32, cell.1 as f32);
    for &k in &idx[..n.saturating_sub(1)] {
        let l = &lines[k as usize];
        if l.x1 < x0 || l.x1 > x0 + 1.0 || l.y1 < y0 || l.y1 > y0 + 1.0 {
            return Some(true);
        }
    }
    for i in 0..n {
        for j in i + 2..n {
            if segments_meet(&lines[idx[i] as usize], &lines[idx[j] as usize]) {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// Los dos segmentos tienen algún punto común (con los extremos incluidos).
fn segments_meet(a: &Line, b: &Line) -> bool {
    let side = |l: &Line, x: f32, y: f32| (l.x1 - l.x0) * (y - l.y0) - (l.y1 - l.y0) * (x - l.x0);
    let (d1, d2) = (side(a, b.x0, b.y0), side(a, b.x1, b.y1));
    let (d3, d4) = (side(b, a.x0, a.y0), side(b, a.x1, a.y1));
    d1 * d2 <= 0.0 && d3 * d4 <= 0.0
}

#[inline]
fn alpha(sum: f32, rule: FillRule) -> u16 {
    let t = sum.abs();
    let c = match rule {
        FillRule::NonZero => t.min(1.0),
        FillRule::EvenOdd => {
            let f = t - 2.0 * (t * 0.5).floor();
            if f > 1.0 { 2.0 - f } else { f }
        }
    };
    snap(c)
}

/// Cobertura en `0..=1` a la escala de 16 bits, ajustando el ruido.
#[inline]
fn snap(c: f32) -> u16 {
    if c >= 1.0 - SNAP {
        super::coverage::FULL_ALPHA
    } else if c <= SNAP {
        0
    } else {
        (c * f32::from(super::coverage::FULL_ALPHA) + 0.5) as u16
    }
}

impl Accum {
    /// Rellena `lines` (relativas a `region`). Devuelve `false` si la figura no
    /// cabe en la rejilla y debe ir al rasterizador exacto.
    pub(super) fn fill(
        &mut self,
        lines: &[Line],
        rule: FillRule,
        region: &Region,
        out: &mut Coverage,
        exact: &mut ExactStrip<'_>,
    ) -> bool {
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for l in lines {
            min_x = min_x.min(l.x0.min(l.x1));
            max_x = max_x.max(l.x0.max(l.x1));
            min_y = min_y.min(l.y0.min(l.y1));
            max_y = max_y.max(l.y0.max(l.y1));
        }
        let (w, h) = (region.width() as f32, region.height() as f32);
        let x0 = min_x.floor().clamp(0.0, w);
        let y0 = min_y.floor().clamp(0.0, h);
        // Verticales sobre el borde izquierdo (o derecho) también cuentan:
        // llevan el giro de toda la fila.
        let x1 = max_x.ceil().clamp(0.0, w).max(x0 + 1.0);
        let y1 = max_y.ceil().clamp(0.0, h);
        if y1 <= y0 {
            return true;
        }
        self.stride = (x1 - x0) as usize + 2;
        self.words = self.stride.div_ceil(64);
        self.height = (y1 - y0) as usize;
        if self.stride * self.height > MAX_CELLS {
            return false;
        }
        let n = self.stride * self.height;
        self.cells.resize(self.cells.len().max(n), 0.0);
        self.touched
            .resize(self.touched.len().max(self.words * self.height), 0);
        self.owner.resize(self.owner.len().max(n), [NONE; 2]);
        self.analyze(lines);
        self.dirty.clear();
        self.dirty.resize(self.height, false);
        self.dirty_rows = 0;
        self.entries.clear();
        self.too_many = false;
        for (k, l) in lines.iter().enumerate() {
            self.current = k as u32;
            self.current_linked = self.linked[k];
            self.current_closes = self.closes[k];
            self.line(l, x0, y0);
            if self.dirty_rows * 5 > self.height * 3 || self.too_many {
                self.discard();
                self.rejected += 1;
                return false;
            }
        }
        if self.dirty_runs() > MAX_DIRTY_RUNS {
            self.discard();
            self.rejected += 1;
            return false;
        }
        self.accepted += 1;
        let mut ctx = Emit {
            lines,
            rule,
            origin: (x0 as u32, y0 as u32),
            right: region.width() as u32,
            out,
            exact,
        };
        self.emit(&mut ctx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::coverage::{FULL_ALPHA, Rasterizer};
    use super::super::flatten::flatten;
    use super::*;
    use crate::geom::{Matrix, Point};
    use crate::scene::{PathBuilder, PathStore};

    type Contour = Vec<(f64, f64)>;

    /// Polígono regular de `n` lados; `sign` -1 lo recorre al revés.
    fn ngon(center: (f64, f64), radius: f64, n: usize, sign: f64) -> Contour {
        (0..n)
            .map(|i| {
                let a = sign * i as f64 * std::f64::consts::TAU / n as f64;
                (center.0 + radius * a.cos(), center.1 + radius * a.sin())
            })
            .collect()
    }

    /// Aguja fina: triángulo largo de `len` px que parte del centro.
    fn needle(center: (f64, f64), angle: f64, len: f64) -> Contour {
        let (c, s) = (angle.cos(), angle.sin());
        let tip = (center.0 + len * c, center.1 + len * s);
        let side = (center.0 - 0.3 * s, center.1 + 0.3 * c);
        let other = (center.0 + 0.3 * s, center.1 - 0.3 * c);
        vec![side, tip, other]
    }

    fn lines_of(contours: &[Contour], region: &Region) -> Vec<Line> {
        let mut builder = PathBuilder::new();
        for contour in contours {
            for (i, &(x, y)) in contour.iter().enumerate() {
                let p = Point::new(x, y);
                if i == 0 {
                    builder.move_to(p);
                } else {
                    builder.line_to(p);
                }
            }
            builder.close();
        }
        let mut store = PathStore::new();
        let id = store.add(builder.finish());
        let mut lines = Vec::new();
        flatten(
            store.get(id).expect("trazado"),
            &Matrix::identity(),
            region,
            &mut lines,
        );
        lines
    }

    fn dense(cov: &Coverage, width: usize, height: usize) -> Vec<u16> {
        let mut out = vec![0u16; width * height];
        for span in cov.spans() {
            for i in 0..span.len {
                let a = cov.alpha_of(span, i);
                out[span.y as usize * width + (span.x + i) as usize] = a;
            }
        }
        out
    }

    /// Un nivel de 8 bits en la escala de 16 bits de la cobertura.
    const LEVEL: u16 = FULL_ALPHA / 255 + 1;

    /// Lo que hizo la acumulación con una figura.
    #[derive(Default, Clone, Copy)]
    struct Stats {
        accepted: u64,
        resolved: u64,
        exact_rows: u64,
    }

    /// Compara `fill_shape` con el rasterizador exacto.
    fn compare(contours: &[Contour], rule: FillRule, size: (i32, i32)) -> Stats {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: size.0,
            y1: size.1,
        };
        let lines = lines_of(contours, &region);
        let mut rasterizer = Rasterizer::new();
        let (mut fast, mut exact) = (Coverage::new(), Coverage::new());
        rasterizer.fill_shape(&lines, rule, &region, &mut fast);
        rasterizer.fill(&lines, rule, &region, &mut exact);
        let (w, h) = (size.0 as usize, size.1 as usize);
        let (a, b) = (dense(&fast, w, h), dense(&exact, w, h));
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert!(
                x.abs_diff(*y) <= LEVEL,
                "{rule:?} píxel ({}, {}): acumulación {x}, exacto {y}",
                i % w,
                i / w
            );
        }
        let accum = &rasterizer.accum;
        Stats {
            accepted: accum.accepted,
            resolved: accum.resolved,
            exact_rows: accum.exact_rows,
        }
    }

    /// Como `compare`; devuelve si la acumulación se usó.
    fn check(contours: &[Contour], rule: FillRule, size: (i32, i32)) -> bool {
        compare(contours, rule, size).accepted > 0
    }

    /// Reparte cada lado en `parts` tramos para que la figura pase de
    /// `MIN_LINES` y cada celda reciba varios tramos seguidos.
    fn subdivide(contour: &[(f64, f64)], parts: usize) -> Contour {
        let n = contour.len();
        let mut out = Vec::new();
        for i in 0..n {
            let (a, b) = (contour[i], contour[(i + 1) % n]);
            for j in 0..parts {
                let t = j as f64 / parts as f64;
                out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
            }
        }
        out
    }

    /// Los dos signos de regla sobre una figura que debe resolver celdas.
    fn check_both(contours: &[Contour], size: (i32, i32)) -> Stats {
        let a = compare(contours, FillRule::NonZero, size);
        let b = compare(contours, FillRule::EvenOdd, size);
        assert!(a.accepted > 0 && b.accepted > 0, "la acumulación se usa");
        Stats {
            accepted: a.accepted + b.accepted,
            resolved: a.resolved + b.resolved,
            exact_rows: a.exact_rows + b.exact_rows,
        }
    }

    #[test]
    fn simple_figure_of_500_segments_uses_accumulation() {
        let circle = ngon((20.3, 20.7), 17.4, 500, 1.0);
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            assert!(check(std::slice::from_ref(&circle), rule, (40, 40)));
        }
    }

    #[test]
    fn thin_even_odd_ring_with_same_direction_contours() {
        let ring = [
            ngon((20.0, 20.0), 12.0, 64, 1.0),
            ngon((20.0, 20.0), 11.6, 64, 1.0),
        ];
        check(&ring, FillRule::EvenOdd, (40, 40));
        check(&ring, FillRule::NonZero, (40, 40));
    }

    #[test]
    fn same_contour_twice() {
        let circle = ngon((20.3, 20.7), 15.4, 40, 1.0);
        let twice = [circle.clone(), circle];
        check(&twice, FillRule::EvenOdd, (40, 40));
        check(&twice, FillRule::NonZero, (40, 40));
    }

    #[test]
    fn overlapping_same_direction_contours_shifted_half_pixel() {
        let a = ngon((20.0, 20.0), 12.0, 48, 1.0);
        let b = ngon((20.5, 20.5), 12.0, 48, 1.0);
        check(&[a.clone(), b.clone()], FillRule::NonZero, (40, 40));
        check(&[a, b], FillRule::EvenOdd, (40, 40));
    }

    #[test]
    fn bundle_of_500_overlapping_needles() {
        let needles: Vec<Contour> = (0..500)
            .map(|i| needle((30.0, 30.0), i as f64 * 0.0127, 26.0 + (i % 7) as f64))
            .collect();
        check(&needles, FillRule::NonZero, (64, 64));
        check(&needles, FillRule::EvenOdd, (64, 64));
    }

    #[test]
    fn shape_bigger_than_the_region_on_all_sides_or_entering_from_the_right() {
        // Costa de miles de tramos que rodea la región por los cuatro lados.
        let coast: Contour = (0..3000)
            .map(|i| {
                let a = i as f64 * std::f64::consts::TAU / 3000.0;
                let r = 400.0 + 3.0 * (a * 40.0).sin();
                (10.0 + r * a.cos(), 10.0 + r * a.sin())
            })
            .collect();
        assert!(check(&[coast], FillRule::NonZero, (20, 20)));
        // Entra solo por la derecha: el contorno pasa fuera por los otros tres.
        let right: Contour = (0..3000)
            .map(|i| {
                let a = i as f64 * std::f64::consts::TAU / 3000.0;
                let r = 300.0 + 2.0 * (a * 30.0).sin();
                (310.0 + r * a.cos(), 10.0 + r * a.sin())
            })
            .collect();
        assert!(check(&[right], FillRule::NonZero, (20, 20)));
        let left: Contour = (0..3000)
            .map(|i| {
                let a = i as f64 * std::f64::consts::TAU / 3000.0;
                (-290.0 + 300.0 * a.cos(), 10.0 + 300.0 * a.sin() * 1.0001)
            })
            .collect();
        check(&[left], FillRule::EvenOdd, (20, 20));
    }

    /// Dos aspas finas del mismo sentido que se cruzan en el centro de una celda.
    fn cross(center: (f64, f64), opposite: bool) -> Vec<Contour> {
        let (cx, cy) = center;
        let a = vec![
            (cx - 8.0, cy - 8.0),
            (cx + 8.0, cy + 8.0),
            (cx + 8.0, cy + 9.0),
            (cx - 8.0, cy - 7.0),
        ];
        let mut b = vec![
            (cx + 8.0, cy - 8.0),
            (cx - 8.0, cy + 8.0),
            (cx - 8.0, cy + 9.0),
            (cx + 8.0, cy - 7.0),
        ];
        if opposite {
            b.reverse();
        }
        vec![subdivide(&a, 4), subdivide(&b, 4)]
    }

    #[test]
    fn same_direction_edges_crossing_at_cell_center() {
        let stats = check_both(&cross((10.5, 10.5), false), (24, 24));
        assert!(stats.resolved > 0);
    }

    #[test]
    fn opposite_direction_edges_crossing_make_a_figure_eight() {
        let stats = check_both(&cross((10.5, 10.5), true), (24, 24));
        assert!(stats.resolved > 0);
        // Un ocho con aspas anchas: caras 0, +1, -1, 0.
        let bowtie = subdivide(&[(2.5, 2.5), (18.5, 18.5), (18.5, 2.5), (2.5, 18.5)], 4);
        let stats = check_both(&[bowtie], (24, 24));
        assert!(stats.resolved > 0);
    }

    #[test]
    fn crossing_exactly_on_a_corner_or_on_a_side_of_a_cell() {
        let corner = subdivide(&[(2.0, 2.0), (18.0, 18.0), (18.0, 2.0), (2.0, 18.0)], 4);
        check_both(&[corner], (24, 24));
        let side = subdivide(&[(2.5, 2.0), (18.5, 18.0), (18.5, 2.0), (2.5, 18.0)], 4);
        check_both(&[side], (24, 24));
        let vertical_side = subdivide(&[(2.0, 2.5), (18.0, 18.5), (18.0, 2.5), (2.0, 18.5)], 4);
        check_both(&[vertical_side], (24, 24));
        check_both(&cross((10.0, 10.0), false), (24, 24));
        check_both(&cross((10.0, 10.5), true), (24, 24));
        check_both(&cross((10.5, 10.0), false), (24, 24));
    }

    #[test]
    fn three_chains_through_one_cell() {
        let spokes: Vec<Contour> = (0..3)
            .map(|i| {
                let a = i as f64 * std::f64::consts::PI / 3.0 + 0.1;
                let (c, s) = (a.cos(), a.sin());
                let quad = [
                    (12.5 - 9.0 * c, 12.5 - 9.0 * s),
                    (12.5 + 9.0 * c, 12.5 + 9.0 * s),
                    (12.5 + 9.0 * c - 0.5 * s, 12.5 + 9.0 * s + 0.5 * c),
                    (12.5 - 9.0 * c - 0.5 * s, 12.5 - 9.0 * s + 0.5 * c),
                ];
                subdivide(&quad, 4)
            })
            .collect();
        let stats = check_both(&spokes, (26, 26));
        assert!(stats.resolved > 0);
    }

    #[test]
    fn vertex_inside_a_dirty_cell_and_tangency_without_crossing() {
        // Dos polígonos que se tocan en un vértice común, sin cruzarse.
        let left = ngon((9.5, 12.5), 8.0, 24, 1.0);
        let right = ngon((25.5, 12.5), 8.0, 24, 1.0);
        let touching = [left.clone(), right.clone()];
        check_both(&touching, (36, 26));
        // Un vértice del segundo cae dentro de una celda con el primero.
        let inside = ngon((24.9, 12.5), 8.0, 24, 1.0);
        check_both(&[left, inside], (36, 26));
    }

    #[test]
    fn vertical_on_the_left_side_and_horizontal_on_the_bottom_side_of_a_dirty_cell() {
        let square = subdivide(&[(10.0, 4.0), (22.0, 4.0), (22.0, 20.0), (10.0, 20.0)], 6);
        let needle_a = subdivide(&[(6.5, 9.5), (14.5, 12.5), (14.5, 13.0), (6.5, 10.0)], 4);
        let needle_b = subdivide(&[(17.5, 17.5), (25.5, 22.0), (25.5, 22.5), (17.5, 18.0)], 4);
        let stats = check_both(&[square.clone(), needle_a.clone()], (30, 26));
        assert!(stats.resolved > 0);
        check_both(&[square, needle_a, needle_b], (30, 26));
    }

    /// Un borde casi vertical de un solo tramo en una banda de 128 filas: el
    /// x de cada fila no puede arrastrar el redondeo de `f32` de la anterior.
    #[test]
    fn near_vertical_edge_far_from_the_origin_in_a_tall_band() {
        for base in [1500.0, 3000.0, 30000.0] {
            let slope = 1.0 / 16384.0;
            let mut contour: Contour = Vec::new();
            for i in 0..12 {
                contour.push((base - 40.0 + 40.0 * f64::from(i) / 12.0, 0.0));
            }
            contour.push((base, 0.0));
            contour.push((base + 128.0 * slope, 128.0));
            for i in 0..12 {
                contour.push((base - 40.0 * f64::from(i) / 12.0, 128.0));
            }
            let width = base as i32 + 8;
            for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                assert!(check(&[contour.clone()], rule, (width, 128)), "{base}");
            }
        }
    }

    /// Generador congruencial fijo para los polígonos al azar.
    fn random_unit(state: &mut u64) -> f64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*state >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Un pico fino cuyo vértice queda fuera de la celda: dos tramos
    /// consecutivos la cruzan como dos trozos sueltos, no como uno.
    #[test]
    fn spike_with_the_vertex_outside_the_cell() {
        let points: Vec<(f64, f64)> = vec![
            (48.0000, 48.0000),
            (41.2767, 52.5110),
            (33.4166, 54.4532),
            (27.6867, 48.7331),
            (35.7260, 47.7727),
            (42.1624, 42.8610),
            (34.0685, 42.6591),
            (27.9482, 47.9595),
            (34.1032, 42.6994),
            (31.7757, 34.9447),
            (27.0998, 41.5544),
            (30.1177, 49.0673),
            (29.2357, 41.0191),
            (33.5334, 34.1574),
            (41.4005, 36.0705),
            (33.3113, 36.4121),
            (40.6001, 32.8871),
            (41.8895, 24.8940),
            (33.8291, 25.6575),
            (40.6898, 29.9567),
            (41.6875, 37.9914),
            (41.3051, 46.0788),
            (96.0000, 96.0000),
        ];
        compare(std::slice::from_ref(&points), FillRule::NonZero, (96, 96));
        compare(std::slice::from_ref(&points), FillRule::EvenOdd, (96, 96));
    }

    #[test]
    fn two_hundred_random_self_crossing_polygons() {
        let mut state = 0x5eed_u64;
        let (mut resolved, mut accepted) = (0, 0);
        for _ in 0..200 {
            let n = 12 + (random_unit(&mut state) * 29.0) as usize;
            let scale = 0.5 * 100f64.powf(random_unit(&mut state));
            let size = (scale * n as f64).clamp(24.0, 96.0) as i32;
            let (mut x, mut y) = (f64::from(size) / 2.0, f64::from(size) / 2.0);
            let mut points = Vec::new();
            for _ in 0..n {
                points.push((x, y));
                let a = random_unit(&mut state) * std::f64::consts::TAU;
                x += scale * a.cos();
                y += scale * a.sin();
            }
            for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                let stats = compare(std::slice::from_ref(&points), rule, (size, size));
                resolved += stats.resolved;
                accepted += stats.accepted;
            }
        }
        assert!(resolved > 100 && accepted > 100, "{resolved} {accepted}");
    }

    #[test]
    fn rosette_of_crossing_petals_sends_no_rows_to_the_exact_rasterizer() {
        let region = Region {
            x0: 0,
            y0: 0,
            x1: 120,
            y1: 120,
        };
        let mut builder = PathBuilder::new();
        let polar = |r: f64, a: f64| Point::new(60.0 + r * a.cos(), 60.0 + r * a.sin());
        let step = std::f64::consts::TAU / 80.0;
        builder.move_to(polar(30.0, 0.0));
        for i in 0..80 {
            let a = f64::from(i) * step;
            builder.cubic_to(
                polar(44.0, a + 3.0 * step),
                polar(44.0, a + 6.0 * step),
                polar(30.0, a + step),
            );
        }
        builder.close();
        let mut store = PathStore::new();
        let id = store.add(builder.finish());
        let mut lines = Vec::new();
        flatten(
            store.get(id).expect("trazado"),
            &Matrix::identity(),
            &region,
            &mut lines,
        );
        let mut rasterizer = Rasterizer::new();
        let (mut fast, mut exact) = (Coverage::new(), Coverage::new());
        rasterizer.fill_shape(&lines, FillRule::NonZero, &region, &mut fast);
        rasterizer.fill(&lines, FillRule::NonZero, &region, &mut exact);
        for (x, y) in dense(&fast, 120, 120).iter().zip(dense(&exact, 120, 120)) {
            assert!(x.abs_diff(y) <= LEVEL);
        }
        let accum = &rasterizer.accum;
        assert_eq!(accum.accepted, 1);
        assert!(accum.resolved > 20, "celdas con cruces: {}", accum.resolved);
        assert_eq!(accum.exact_rows, 0);
    }
}
