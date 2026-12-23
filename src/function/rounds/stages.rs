//! Las rondas repartidas en tramos, cada uno con su núcleo.
//!
//! - Modular: `add` y `mod` por un número que no es potencia de dos. Al núcleo
//!   llegan `a`, `c` y `k` reducidos a `[-m/2, m/2]`: el resto es el mismo y
//!   las sumas no crecen. Con un solo módulo se guarda además cada valor
//!   desplazado, `u = t + d (mod m)`, con un `d` por ronda que se calcula una
//!   vez y que absorbe la constante: el núcleo hace `u = u_x + u_y (a u_y +
//!   c')` y al final se resta `d`.
//! - Máscara: `add` o `xor` y el mismo resto `2^n - 1`, con `n ≤ 16`, en todo
//!   el tramo. Los bits bajos del resultado solo dependen de los bits bajos de
//!   los operandos, así que basta aritmética de 16 bits, el doble de carriles,
//!   sin reducción y recortando solo al final.
//! - General: cualquier combinación, en 32 bits y sin saltos por ronda. Sirve
//!   también para las rachas demasiado cortas para un tramo propio.

use super::LIMIT;
use super::symbolic::{Mix, Rest, Round};
use crate::sys;

/// Rondas seguidas del mismo núcleo por debajo de las cuales van al general:
/// cambiar de núcleo cuesta cargar y guardar todos los carriles.
const MIN_RUN: usize = 32;

/// Rondas seguidas que comparten núcleo, ya en la forma que este lee.
#[derive(PartialEq)]
pub(super) enum Stage {
    Modular {
        /// Por ronda: `[k, c, a, m]`.
        table: Vec<[i32; 4]>,
        /// Por ronda: `round(2^31 / m)`.
        inverses: Vec<i32>,
        /// Con un solo módulo y coeficientes pequeños basta reducir a la mitad
        /// del rango y ajustar al final; si no, cada ronda deja el resto en
        /// `[0, m)`.
        exact: bool,
        /// Desplazamiento `d` de cada uno de los dos valores finales.
        shift: [i32; 2],
    },
    /// Por ronda: [`sys::MaskRound`].
    Mask(Vec<sys::MaskRound>),
    /// Por ronda: [`sys::GeneralRound`].
    General(Vec<sys::GeneralRound>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Modular,
    /// Con la máscara del tramo.
    Mask(i64),
    General,
}

fn kind(round: &Round) -> Kind {
    match (round.mix, round.rest) {
        (Mix::Add, Rest::Modulo(_)) => Kind::Modular,
        (Mix::Add | Mix::Xor, Rest::Mask(mask))
            if mask < 1 << 16 && (mask + 1).count_ones() == 1 =>
        {
            Kind::Mask(mask)
        }
        _ => Kind::General,
    }
}

/// Reparte las rondas en tramos. `top` es el mayor valor de entrada.
pub(super) fn build(rounds: &[Round], top: i64) -> Vec<Stage> {
    let mut runs: Vec<(Kind, usize)> = Vec::new();
    for run in rounds.chunk_by(|a, b| kind(a) == kind(b)) {
        let found = if run.len() < MIN_RUN {
            Kind::General
        } else {
            kind(&run[0])
        };
        match runs.last_mut() {
            Some((last, len)) if *last == found => *len += run.len(),
            _ => runs.push((found, run.len())),
        }
    }
    let (mut left, mut top) = (rounds, top);
    runs.into_iter()
        .map(|(kind, len)| {
            let (run, rest) = left.split_at(len);
            left = rest;
            let stage = Stage::new(kind, run, top);
            // Los dos valores que entran en el tramo siguiente. Tras un tramo
            // de una sola ronda, uno de ellos ya entraba en este.
            let last = run.iter().rev().take(2).map(|r| r.rest.max());
            let kept = if run.len() < 2 { top } else { 0 };
            top = last.fold(kept, i64::max);
            stage
        })
        .collect()
}

impl Stage {
    fn new(kind: Kind, run: &[Round], top: i64) -> Self {
        match kind {
            Kind::Modular => Self::modular(run, top),
            Kind::Mask(_) => Self::Mask(run.iter().map(mask_entry).collect()),
            Kind::General => Self::General(run.iter().map(general_entry).collect()),
        }
    }

    fn modular(run: &[Round], top: i64) -> Self {
        let mut table: Vec<[i32; 4]> = run.iter().map(reduced).collect();
        let inverses = table.iter().map(|&[.., m]| inverse(m)).collect();
        let exact = needs_exact(&table, top);
        // En las de `y² + k` el desplazamiento cambiaría una suma por otra.
        let shift = if exact || sys::squares_only(&table) {
            [0, 0]
        } else {
            absorb_constants(&mut table)
        };
        Self::Modular {
            table,
            inverses,
            exact,
            shift,
        }
    }

    /// Aplica el tramo en el sitio. Las longitudes son iguales y múltiplos de
    /// [`sys::ROUND_LANES`].
    pub(super) fn run(&self, a: &mut [i32], b: &mut [i32]) {
        match self {
            Self::Modular {
                table,
                inverses,
                exact,
                ..
            } => sys::modular_rounds(table, inverses, *exact, a, b),
            Self::Mask(table) => sys::mask_rounds(table, a, b),
            Self::General(table) => sys::general_rounds(table, a, b),
        }
    }

    /// Lo que hay que restar a cada valor que deja el núcleo y su módulo, si
    /// no los deja exactos.
    pub(super) fn pending(&self) -> Option<([i32; 2], [i32; 2])> {
        let Self::Modular { table, shift, .. } = self else {
            return None;
        };
        let moduli = [2, 1].map(|back| table[table.len() - back][3]);
        Some((*shift, moduli))
    }

    /// Los dos valores exactos a partir de lo que deja el núcleo.
    pub(super) fn settle(&self, a: i32, b: i32) -> (i32, i32) {
        match self.pending() {
            Some(([da, db], [ma, mb])) => ((a - da).rem_euclid(ma), (b - db).rem_euclid(mb)),
            None => (a, b),
        }
    }

    pub(super) fn settle_all(&self, a: &mut [i32], b: &mut [i32]) {
        if self.pending().is_some() {
            for (a, b) in a.iter_mut().zip(b) {
                (*a, *b) = self.settle(*a, *b);
            }
        }
    }
}

fn inverse(m: i32) -> i32 {
    (((1i64 << 31) + i64::from(m) / 2) / i64::from(m)) as i32
}

/// `[k, c, a, m]` con los coeficientes en `[-m/2, m/2]`.
fn reduced(round: &Round) -> [i32; 4] {
    let Rest::Modulo(m) = round.rest else {
        unreachable!("un tramo modular solo lleva módulos");
    };
    let centered = |v: i64| {
        let r = v % m;
        (if r > m / 2 { r - m } else { r }) as i32
    };
    [
        centered(round.k),
        centered(round.c),
        centered(round.a),
        m as i32,
    ]
}

/// `x + s = (x ^ s) + 2 (x & s)` y `x | s = (x ^ s) + (x & s)`: la mezcla es
/// cuántas veces se suma `x & s`.
fn carries(mix: Mix) -> u8 {
    match mix {
        Mix::Add => 2,
        Mix::Xor => 0,
        Mix::Or => 1,
    }
}

fn mask_entry(round: &Round) -> sys::MaskRound {
    let Rest::Mask(mask) = round.rest else {
        unreachable!("un tramo de máscara solo lleva máscaras");
    };
    let low = |v: i64| v as u16;
    let sum = if round.mix == Mix::Add { u16::MAX } else { 0 };
    let [k, c, a] = [round.k, round.c, round.a].map(low);
    [k, c, a, sum, low(mask), 0, 0, 0]
}

/// Con `and` no hay cociente: un módulo de 2^30 deja todo como está.
fn general_entry(round: &Round) -> sys::GeneralRound {
    let (m, mask) = match round.rest {
        Rest::Modulo(m) => (m as i32, -1),
        Rest::Mask(mask) => (1 << 30, mask as i32),
    };
    let [k, c, a] = [round.k, round.c, round.a].map(|v| v as i32);
    let weight = i32::from(carries(round.mix));
    [k, c, a, weight, m, inverse(m), mask, 0]
}

/// Quita las constantes de unas rondas de un solo módulo moviéndolas al
/// desplazamiento de cada valor. Deja `[0, c - 2 a d_y, a, m]` en cada ronda y
/// devuelve el desplazamiento de los dos valores finales.
///
/// El `c` nuevo puede ser mayor que el que comprobó el reconocimiento, hasta
/// `m/2`, pero solo cambia donde `a ≠ 0` y el valor ya es un resto (`≤ m - 1`).
/// Ahí se exigió `|a| (m - 1)² < LIMIT`, así que toda la suma, con los restos
/// centrados, sigue por debajo de `LIMIT`. Quien afloje esa condición tiene
/// que rehacer esta cuenta.
fn absorb_constants(table: &mut [[i32; 4]]) -> [i32; 2] {
    let (mut dx, mut dy) = (0i64, 0i64);
    for step in table {
        let [k, c, a, m] = step.map(i64::from);
        // `f(u - d) = a u² + (c - 2 a d) u + (a d² - c d)`, y `dt = dx - (a d² - c d + k)`.
        let linear = (c - 2 * a * dy).rem_euclid(m);
        let constant = (a * dy % m * dy - c * dy + k) % m;
        (dx, dy) = (dy, (dx - constant).rem_euclid(m));
        step[0] = 0;
        step[1] = (if linear > m / 2 { linear - m } else { linear }) as i32;
    }
    [dx as i32, dy as i32]
}

/// Si reducir solo a la mitad del rango dejaría alguna suma fuera de la cota, o
/// hay más de un módulo y cada ronda tiene que dejar su resto en `[0, m)`.
/// `top` es el mayor valor que puede entrar en el tramo, de cualquiera de los
/// dos carriles.
fn needs_exact(table: &[[i32; 4]], top: i64) -> bool {
    let m = table[0][3];
    // Los restos sin ajustar no pasan de 0,6 m.
    let top = top.max(i64::from(m) * 3 / 5 + 1);
    table.iter().any(|&[k, c, a, modulus]| {
        let [k, c, a] = [k, c, a].map(|v| i64::from(v.unsigned_abs()));
        let square = a.saturating_mul(top).saturating_mul(top);
        modulus != m || square.saturating_add(c * top + k + top) >= LIMIT
    })
}
