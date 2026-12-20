//! Certificados de los puntos cuya órbita converge a un ciclo atractor de
//! `z² + c`: discos alrededor de los puntos del ciclo que el paso en coma
//! flotante no abandona y donde la trampa, o bien nunca salta, o bien salta
//! siempre.
//!
//! Una órbita que entra en el sistema de discos ya no sale de él: la fase en
//! que está avanza un paso por iteración, así que se sabe en qué iteración
//! saltará la trampa (a lo sumo en `period` pasos tras empezar el tramo con
//! trampa) o que no saltará, sin dar los pasos que faltan.

use super::trap::Trap;

/// Mayor periodo que se certifica.
pub(super) const MAX_PERIOD: usize = 8;
/// Holgura que cubre el redondeo de un paso y del propio residuo, con
/// `|z| < 2` y `|c| < 2`.
const ROUNDING: f64 = 1.0e-14;
/// Multiplicador a partir del cual la órbita converge demasiado despacio.
const SLOPE_LIMIT: f64 = 0.999;
/// Radio mínimo: por debajo, el redondeo no deja probar la invarianza.
const MIN_RADIUS: f64 = 1.0e-9;
/// Holgura de las cotas del seno frente al umbral.
const MARGIN: f64 = 1.0e-9;
/// Holgura en grados de los ángulos, contra el redondeo de la reducción.
const ANGLE_SLACK: f64 = 1.0e-6;
/// Distancia bajo la que una órbita se da por cercana a su ciclo para
/// afinarlo con Newton.
const CLOSE: f64 = 1.0e-2;
/// Grados de la trampa que abarca como mucho el radio inicial.
const ANGLE_SPAN: f64 = 30.0;
/// Radio con el que se comprueba que la trampa se puede decidir.
const PRECHECK: f64 = 1.0e-6;

/// Sistema de discos invariantes de un ciclo atractor.
#[derive(Clone, Copy, Debug)]
pub(super) struct Cycle {
    pub period: usize,
    x: [f64; MAX_PERIOD],
    y: [f64; MAX_PERIOD],
    r2: [f64; MAX_PERIOD],
    /// La trampa salta en todo el disco de la fase, en vez de en ninguno.
    fires: [bool; MAX_PERIOD],
    /// Solo con un punto fijo: pendiente `2|ẑ|` y residuo de un paso.
    slope: f64,
    residual: f64,
}

/// Qué pasa con una órbita que está dentro del sistema de discos.
pub(super) struct Inside {
    /// Punto del ciclo de la fase en que está.
    pub phase: usize,
}

impl Cycle {
    /// Fase del disco que contiene `(zx, zy)`, si alguno.
    pub(super) fn locate(&self, zx: f64, zy: f64) -> Option<Inside> {
        (0..self.period)
            .find(|&j| {
                let (dx, dy) = (zx - self.x[j], zy - self.y[j]);
                dx * dx + dy * dy <= self.r2[j]
            })
            .map(|phase| Inside { phase })
    }

    /// Pasos que da una órbita en la fase `phase` antes de que salte la
    /// trampa: el primero `t < period` cuya fase salta.
    pub(super) fn steps_to_fire(&self, phase: usize) -> Option<usize> {
        (0..self.period).find(|&t| self.fires[(phase + t) % self.period])
    }

    /// Para un punto fijo: si una órbita a distancia `distance` de `ẑ` está,
    /// tras `steps` pasos más, dentro del disco de la fase 0.
    ///
    /// Con `R` algo mayor que `distance` y `a = s + R`, un paso cumple
    /// `e' <= e·a + residuo`: si `a·R + residuo <= R` el disco `D(ẑ, R)` es
    /// invariante y tras `m` pasos `e <= a^m·R + residuo/(1 - a)`.
    pub(super) fn reaches_disk(&self, distance: f64, steps: u32) -> bool {
        if self.period != 1 {
            return false;
        }
        let radius = (distance * (1.0 + 1.0e-9) + 1.0e-13).max(1.0e-9);
        let a = self.slope + radius;
        // Negado para que un NaN también descarte.
        if a.is_nan() || a * radius + self.residual > radius || a >= 1.0 {
            return false;
        }
        let bound = a.powi(steps as i32) * radius + self.residual / (1.0 - a);
        bound * (1.0 + 1.0e-9) <= self.r2[0].sqrt()
    }

    /// Punto del ciclo de la fase `phase`.
    pub(super) fn center(&self, phase: usize) -> (f64, f64) {
        (self.x[phase], self.y[phase])
    }
}

/// Cota por arriba de `sin y` para `y` en `[0, π/2]` (serie alternada
/// cortada tras un término positivo).
fn sin_upper(y: f64) -> f64 {
    let y2 = y * y;
    y * (1.0 - y2 * (1.0 / 6.0 - y2 * (1.0 / 120.0)))
}

/// Cota por abajo de `sin y` para `y` en `[0, π/2]`.
fn sin_lower(y: f64) -> f64 {
    let y2 = y * y;
    y * (1.0 - y2 * (1.0 / 6.0))
}

/// Pliega un ángulo de `[0, 180]` grados a `[0, 90]` (mismo seno).
fn fold(degrees: f64) -> f64 {
    degrees.min(180.0 - degrees)
}

/// Ángulo en grados reducido a `[-90, 90]` y el signo que arrastra la
/// reducción: `sin(a - 180·k) = (-1)^k · sin(a)`.
#[derive(Clone, Copy)]
struct Axis {
    reduced: f64,
    flip: i8,
}

impl Axis {
    fn new(angle: f64) -> Self {
        let turns = (angle / 180.0).round_ties_even();
        Self {
            reduced: angle - 180.0 * turns,
            flip: if turns % 2.0 == 0.0 { 1 } else { -1 },
        }
    }

    /// Rango del seno de `angle ± spread` grados: `(mínimo, máximo, signo)`.
    /// El signo es `0` si el seno cambia de signo en el intervalo.
    fn range(self, spread: f64) -> (f64, f64, i8) {
        let spread = spread + ANGLE_SLACK;
        let (lo, hi) = (self.reduced - spread, self.reduced + spread);
        if hi > 180.0 || lo < -180.0 {
            return (0.0, 1.0, 0);
        }
        let (near, far) = (lo.abs().min(hi.abs()), lo.abs().max(hi.abs()));
        let top = if lo <= 90.0 && hi >= 90.0 || lo <= -90.0 && hi >= -90.0 {
            1.0
        } else {
            sin_upper(fold(near).max(fold(far)).to_radians())
        };
        if lo <= 0.0 && hi >= 0.0 {
            return (0.0, top, 0);
        }
        let bottom = sin_lower(fold(near).min(fold(far)).to_radians());
        (bottom, top, self.flip * if hi < 0.0 { -1 } else { 1 })
    }
}

/// `Some(true)`: la trampa salta en todo el disco; `Some(false)`: en
/// ninguno; `None`: no se sabe.
fn classify(trap: &Trap, x: Axis, y: Axis, r: f64) -> Option<bool> {
    let (min_x, max_x, sign_x) = x.range(r * trap.factor_x.abs());
    let (min_y, max_y, sign_y) = y.range(r * trap.factor_y.abs());
    // Con senos de signo contrario el producto es negativo.
    let opposite = sign_x * sign_y == -1 && trap.threshold >= 0.0;
    if opposite || max_x * max_y < trap.threshold - MARGIN {
        return Some(false);
    }
    let can_fire = trap.threshold > 0.0 && trap.threshold < 1.0;
    (can_fire && sign_x * sign_y == 1 && min_x * min_y > trap.threshold + MARGIN).then_some(true)
}

fn norm(a: f64, b: f64) -> f64 {
    (a * a + b * b).sqrt()
}

fn step(x: f64, y: f64, cx: f64, cy: f64) -> (f64, f64) {
    ((x * x - y * y) + cx, (x * y) * 2.0 + cy)
}

/// Sistema de discos de los puntos `points` (cada uno la imagen del
/// anterior, y el primero la imagen del último), si es invariante y la
/// trampa está decidida en cada uno.
///
/// Para `z` en `D(p, r)`: `|f(z) - f(p)| = |z - p|·|z + p| <= r·(2|p| + r)`,
/// así que `f(D(p, r)) ⊂ D(f(p), r·(2|p| + r) + residuo)`. Con los radios
/// encadenados, si el último no pasa del primero el sistema es invariante.
fn build(trap: &Trap, cx: f64, cy: f64, points: &[(f64, f64)]) -> Option<Cycle> {
    let q = points.len();
    let mut slopes = [0.0; MAX_PERIOD];
    let mut residuals = [0.0; MAX_PERIOD];
    for i in 0..q {
        slopes[i] = 2.0 * norm(points[i].0, points[i].1);
        let (nx, ny) = step(points[i].0, points[i].1, cx, cy);
        let next = points[(i + 1) % q];
        residuals[i] = norm(nx - next.0, ny - next.1) + ROUNDING;
    }
    let multiplier: f64 = slopes[..q].iter().product();
    // Negado para que un NaN también descarte.
    if multiplier.is_nan() || multiplier >= SLOPE_LIMIT || slopes[..q].iter().any(|s| *s > 3.8) {
        return None;
    }
    // Con un radio que abarca decenas de grados de la trampa nada se decide.
    let factor = trap.factor_x.abs().max(trap.factor_y.abs());
    let mut r0 = (0.5 * (1.0 - multiplier))
        .min(0.05)
        .min(ANGLE_SPAN / factor);
    // Si ni un radio minúsculo decide la trampa, el punto está en su borde.
    let mut axes = [(Axis::new(0.0), Axis::new(0.0)); MAX_PERIOD];
    for (axis, p) in axes.iter_mut().zip(points) {
        *axis = (
            Axis::new(p.0 * trap.factor_x),
            Axis::new(p.1 * trap.factor_y),
        );
    }
    let axes = &axes[..q];
    for attempt in 0.. {
        if r0 < MIN_RADIUS {
            return None;
        }
        if let Some(cycle) = try_radius(trap, points, axes, &slopes[..q], &residuals[..q], r0) {
            return Some(cycle);
        }
        // Si ni un radio minúsculo decide la trampa, el punto está en su borde.
        let hopeless = attempt == 2
            && axes
                .iter()
                .any(|&(x, y)| classify(trap, x, y, PRECHECK).is_none());
        if hopeless {
            return None;
        }
        r0 *= 0.5;
    }
    None
}

fn try_radius(
    trap: &Trap,
    points: &[(f64, f64)],
    axes: &[(Axis, Axis)],
    slopes: &[f64],
    residuals: &[f64],
    r0: f64,
) -> Option<Cycle> {
    let q = points.len();
    let mut cycle = Cycle {
        period: q,
        x: [0.0; MAX_PERIOD],
        y: [0.0; MAX_PERIOD],
        r2: [0.0; MAX_PERIOD],
        fires: [false; MAX_PERIOD],
        slope: slopes[0],
        residual: residuals[0],
    };
    let mut r = r0;
    for i in 0..q {
        (cycle.x[i], cycle.y[i], cycle.r2[i]) = (points[i].0, points[i].1, r * r);
        cycle.fires[i] = classify(trap, axes[i].0, axes[i].1, r)?;
        r = r * (slopes[i] + r) + residuals[i];
    }
    (r <= r0).then_some(cycle)
}

/// Punto fijo atractor `ẑ = (1 - sqrt(1 - 4c)) / 2`.
fn attracting_fixed_point(cx: f64, cy: f64) -> (f64, f64) {
    let (a, b) = (1.0 - 4.0 * cx, -4.0 * cy);
    let modulus = (a * a + b * b).sqrt();
    let root_x = (0.5 * (modulus + a)).max(0.0).sqrt();
    let root_y = (0.5 * (modulus - a)).max(0.0).sqrt().copysign(b);
    (0.5 * (1.0 - root_x), -0.5 * root_y)
}

/// Certificado del punto fijo atractor de `z² + c`.
pub(super) fn fixed_point_cycle(trap: &Trap, cx: f64, cy: f64) -> Option<Cycle> {
    build(trap, cx, cy, &[attracting_fixed_point(cx, cy)])
}

/// Producto complejo.
fn mul(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0)
}

/// Un paso de Newton sobre `f^q(w) - w` desde `w`: nuevo `w` y el residuo.
fn newton_step(cx: f64, cy: f64, w: (f64, f64), q: usize) -> ((f64, f64), f64) {
    let (mut z, mut deriv) = (w, (1.0, 0.0));
    for _ in 0..q {
        deriv = mul(deriv, (2.0 * z.0, 2.0 * z.1));
        z = step(z.0, z.1, cx, cy);
    }
    let (gx, gy) = (z.0 - w.0, z.1 - w.1);
    let (dx, dy) = (deriv.0 - 1.0, deriv.1);
    let denom = dx * dx + dy * dy;
    let (sx, sy) = ((gx * dx + gy * dy) / denom, (gy * dx - gx * dy) / denom);
    ((w.0 - sx, w.1 - sy), norm(gx, gy))
}

/// Ciclo atractor de periodo `q` cercano a `z`, afinado con Newton.
fn refine_cycle(trap: &Trap, cx: f64, cy: f64, z: (f64, f64), q: usize) -> Option<Cycle> {
    let mut w = z;
    for _ in 0..8 {
        let (next, residual) = newton_step(cx, cy, w, q);
        if !(next.0.is_finite() && next.1.is_finite()) {
            return None;
        }
        w = next;
        if residual < 1.0e-14 {
            break;
        }
    }
    let mut points = [(0.0, 0.0); MAX_PERIOD];
    points[0] = w;
    for i in 1..q {
        points[i] = step(points[i - 1].0, points[i - 1].1, cx, cy);
    }
    build(trap, cx, cy, &points[..q])
}

/// Busca el ciclo de periodo `2..=MAX_PERIOD` al que se acerca la órbita
/// que pasa por `z`. Si la órbita ya está en un punto fijo, no hay nada que
/// buscar: eso es cosa de `fixed_point_cycle`.
pub(super) fn find_cycle(trap: &Trap, cx: f64, cy: f64, z: (f64, f64)) -> Option<Cycle> {
    let mut orbit = z;
    for q in 1..=MAX_PERIOD {
        orbit = step(orbit.0, orbit.1, cx, cy);
        if norm(orbit.0 - z.0, orbit.1 - z.1) < CLOSE {
            return if q >= 2 {
                refine_cycle(trap, cx, cy, z, q)
            } else {
                None
            };
        }
    }
    None
}
