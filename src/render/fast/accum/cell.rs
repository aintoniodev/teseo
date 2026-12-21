//! Cobertura exacta de una celda donde se cruzan varios trozos de contorno.
//!
//! La acumulación da en cada celda el promedio del número de vueltas, que
//! solo es la cobertura si dentro del píxel hay a lo sumo dos valores. Aquí
//! se resuelve una celda suelta con los tramos que la tocan: se recortan a la
//! celda, se corta esta en franjas horizontales donde los tramos no se
//! cruzan y cada trapecio entre dos tramos vecinos recibe su número de
//! vueltas relativo `k`. El número de vueltas real es `c + k`, con `c` un
//! entero que sale del promedio: `c = promedio − ∫k`.
//!
//! El borde izquierdo de la celda lleva el valor de partida de cada franja:
//! cambia solo donde un trozo de contorno lo cruza o lo toca, y eso lo dicen
//! los extremos de los tramos recortados. Un extremo sobre el borde izquierdo
//! cuenta como cruce (el borde pertenece al exterior). Un tramo horizontal se
//! trata como inclinado hacia abajo una cantidad infinitesimal.

use super::super::flatten::Line;
use crate::scene::FillRule;

/// Tramos que se resuelven en una celda como máximo.
pub(super) const MAX_LINES: usize = 16;

/// Distancia por debajo de la cual dos alturas son la misma.
const EPS: f64 = 1.0e-12;

/// Tolerancia del promedio respecto del entero más cercano.
const INTEGER_TOLERANCE: f64 = 1.0e-3;

/// Trozo de tramo recortado a la celda, de arriba abajo.
#[derive(Clone, Copy, Default)]
struct Piece {
    top: f64,
    bottom: f64,
    /// x en `top`.
    x: f64,
    /// dx/dy.
    slope: f64,
    /// +1 si el contorno baja, -1 si sube.
    dir: i32,
}

/// Cambio del valor en el borde izquierdo al pasar por la altura `y`.
#[derive(Clone, Copy, Default)]
struct Step {
    y: f64,
    delta: i32,
}

/// Piezas, saltos y alturas de corte de una celda.
struct Cell {
    pieces: [Piece; MAX_LINES],
    n: usize,
    steps: [Step; 2 * MAX_LINES],
    steps_n: usize,
}

impl Cell {
    fn new() -> Self {
        Self {
            pieces: [Piece::default(); MAX_LINES],
            n: 0,
            steps: [Step::default(); 2 * MAX_LINES],
            steps_n: 0,
        }
    }

    fn step(&mut self, y: f64, delta: i32) {
        self.steps[self.steps_n] = Step { y, delta };
        self.steps_n += 1;
    }

    /// Recorta un tramo a la celda `[0,1]²` (coordenadas relativas a su
    /// esquina) y apunta la pieza y los saltos del borde izquierdo.
    fn add(&mut self, p: (f64, f64), q: (f64, f64)) {
        if p.1 == q.1 {
            self.add_horizontal(p, q);
            return;
        }
        let (dir, a, b) = if p.1 < q.1 { (1, p, q) } else { (-1, q, p) };
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let mut lo = ((0.0 - a.1) / dy).max(0.0);
        let mut hi = ((1.0 - a.1) / dy).min(1.0);
        // Límites del lado izquierdo y del derecho en t; `left` es el valor
        // de t donde la recta pasa por x = 0.
        let left = if dx != 0.0 {
            let (t_left, t_right) = ((0.0 - a.0) / dx, (1.0 - a.0) / dx);
            if dx > 0.0 {
                lo = lo.max(t_left);
                hi = hi.min(t_right);
            } else {
                lo = lo.max(t_right);
                hi = hi.min(t_left);
            }
            Some(t_left)
        } else if a.0 > 0.0 && a.0 < 1.0 {
            None
        } else {
            return;
        };
        if hi <= lo {
            return;
        }
        let (top, bottom) = (a.1 + lo * dy, a.1 + hi * dy);
        let x = (a.0 + lo * dx).clamp(0.0, 1.0);
        if self.n == MAX_LINES {
            return;
        }
        self.pieces[self.n] = Piece {
            top: top.clamp(0.0, 1.0),
            bottom: bottom.clamp(0.0, 1.0),
            x,
            slope: dx / dy,
            dir,
        };
        self.n += 1;
        if let Some(t_left) = left {
            // Con dx > 0 el borde izquierdo está en el extremo de arriba;
            // con dx < 0, en el de abajo.
            if dx > 0.0 && t_left >= lo {
                self.step(top.clamp(0.0, 1.0), -dir);
            } else if dx < 0.0 && t_left <= hi {
                self.step(bottom.clamp(0.0, 1.0), dir);
            }
        }
    }

    /// Un tramo horizontal solo mueve el borde izquierdo si lo cruza.
    fn add_horizontal(&mut self, p: (f64, f64), q: (f64, f64)) {
        let v = p.1;
        if v <= 0.0 || v >= 1.0 {
            return;
        }
        if p.0 < q.0 {
            if p.0 <= 0.0 && q.0 > 0.0 {
                self.step(v, -1);
            }
        } else if q.0 <= 0.0 && p.0 > 0.0 {
            self.step(v, 1);
        }
    }
}

/// Cobertura de la celda con esquina `origin` (coordenadas de la región),
/// cuyo promedio del número de vueltas es `average`. `runs` son las tiradas
/// de tramos consecutivos que la tocan. `None` si el promedio no encaja con
/// los tramos: la fila va entonces al rasterizador exacto.
pub(super) fn coverage(
    lines: &[Line],
    runs: &[(u32, u32)],
    origin: (f64, f64),
    average: f32,
    rule: FillRule,
) -> Option<f32> {
    let mut cell = Cell::new();
    for &(first, last) in runs {
        for line in &lines[first as usize..=last as usize] {
            let p = (f64::from(line.x0) - origin.0, f64::from(line.y0) - origin.1);
            let q = (f64::from(line.x1) - origin.0, f64::from(line.y1) - origin.1);
            cell.add(p, q);
        }
    }
    let mut cuts = [0.0f64; 2 + 2 * MAX_LINES + MAX_LINES * (MAX_LINES - 1) / 2 + MAX_LINES];
    let cuts_n = collect_cuts(&cell, &mut cuts);
    let cuts = &cuts[..cuts_n];
    for i in 1..cell.steps_n {
        let step = cell.steps[i];
        let mut at = i;
        while at > 0 && cell.steps[at - 1].y > step.y {
            cell.steps[at] = cell.steps[at - 1];
            at -= 1;
        }
        cell.steps[at] = step;
    }
    let mut area = [0.0f64; 4 * MAX_LINES + 1];
    let (low, high) = sweep(&cell, cuts, &mut area);
    // Promedio de k y entero de partida.
    let offset = 2 * MAX_LINES as i32;
    let mut local = 0.0f64;
    for (i, a) in area[low..=high].iter().enumerate() {
        local += f64::from((low + i) as i32 - offset) * a;
    }
    let base = f64::from(average) - local;
    let c = base.round();
    if (base - c).abs() > INTEGER_TOLERANCE {
        return None;
    }
    let c = c as i32;
    let mut covered = 0.0f64;
    for (i, a) in area[low..=high].iter().enumerate() {
        let w = c + (low + i) as i32 - offset;
        let inside = match rule {
            FillRule::NonZero => w != 0,
            FillRule::EvenOdd => w & 1 != 0,
        };
        if inside {
            covered += a;
        }
    }
    Some(covered as f32)
}

/// Alturas donde la celda se corta: bordes, extremos de las piezas, saltos
/// del borde izquierdo y cruces entre piezas. Devuelve las ordenadas sin
/// repetir.
fn collect_cuts(cell: &Cell, cuts: &mut [f64]) -> usize {
    let mut n = 0;
    cuts[0] = 0.0;
    cuts[1] = 1.0;
    n += 2;
    for p in &cell.pieces[..cell.n] {
        cuts[n] = p.top;
        cuts[n + 1] = p.bottom;
        n += 2;
    }
    for s in &cell.steps[..cell.steps_n] {
        cuts[n] = s.y;
        n += 1;
    }
    for i in 0..cell.n {
        for j in i + 1..cell.n {
            if let Some(y) = crossing(&cell.pieces[i], &cell.pieces[j]) {
                cuts[n] = y;
                n += 1;
            }
        }
    }
    let cuts = &mut cuts[..n];
    for i in 1..n {
        let v = cuts[i];
        let mut at = i;
        while at > 0 && cuts[at - 1] > v {
            cuts[at] = cuts[at - 1];
            at -= 1;
        }
        cuts[at] = v;
    }
    let mut unique = 1;
    for i in 1..n {
        if cuts[i] - cuts[unique - 1] > EPS {
            cuts[unique] = cuts[i];
            unique += 1;
        }
    }
    unique
}

/// Altura donde se cruzan dos piezas, si es dentro de ambas.
fn crossing(a: &Piece, b: &Piece) -> Option<f64> {
    let lo = a.top.max(b.top);
    let hi = a.bottom.min(b.bottom);
    if hi - lo <= EPS {
        return None;
    }
    let (da, db) = (
        a.x + a.slope * (lo - a.top) - b.x - b.slope * (lo - b.top),
        a.x + a.slope * (hi - a.top) - b.x - b.slope * (hi - b.top),
    );
    if (da < 0.0) == (db < 0.0) || da == 0.0 || db == 0.0 {
        return None;
    }
    Some(lo + (hi - lo) * da / (da - db))
}

/// Recorre las franjas y acumula en `area[k + offset]` el área con número de
/// vueltas relativo `k`. Devuelve el rango de índices de `area` usado.
fn sweep(cell: &Cell, cuts: &[f64], area: &mut [f64]) -> (usize, usize) {
    let (mut low, mut high) = (usize::MAX, 0usize);
    let offset = 2 * MAX_LINES as i32;
    let mut step = 0;
    let mut left = 0i32;
    let mut active = [(0.0f64, 0i32); MAX_LINES];
    for pair in cuts.windows(2) {
        let (top, bottom) = (pair[0], pair[1]);
        while step < cell.steps_n && cell.steps[step].y <= top + EPS {
            left += cell.steps[step].delta;
            step += 1;
        }
        let mid = 0.5 * (top + bottom);
        let mut n = 0;
        for p in &cell.pieces[..cell.n] {
            if p.top <= top + EPS && p.bottom >= bottom - EPS {
                let item = (p.x + p.slope * (mid - p.top), p.dir);
                let mut at = n;
                while at > 0 && active[at - 1].0 > item.0 {
                    active[at] = active[at - 1];
                    at -= 1;
                }
                active[at] = item;
                n += 1;
            }
        }
        let height = bottom - top;
        let mut w = left;
        let mut x = 0.0;
        for &(xm, dir) in &active[..n] {
            let at = (w + offset) as usize;
            area[at] += height * (xm - x);
            low = low.min(at);
            high = high.max(at);
            w += dir;
            x = xm;
        }
        let at = (w + offset) as usize;
        area[at] += height * (1.0 - x);
        low = low.min(at);
        high = high.max(at);
    }
    (low, high)
}
