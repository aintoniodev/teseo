//! Rondas modulares con enteros: `(x, y) → (y, (x + a·y² + c·y + k) mod m)`.
//!
//! Se reconocen ejecutando el programa en simbólico, así que no importa cómo
//! estén escritas (`exch add` o `add`, `k sub` o `-k add`, `0 index` o
//! `dup`): solo cuenta el valor que queda en la pila. Las entradas tienen que
//! pasar por `cvi` y todos los valores intermedios quedan por debajo de 2^24,
//! así que la aritmética entera del núcleo vectorial es la del programa. Lo
//! que sigue a la última ronda se ejecuta con el intérprete, punto a punto.
//!
//! Al núcleo llegan `a`, `c` y `k` reducidos a `[-m/2, m/2]`: el resto es el
//! mismo y las sumas no crecen. Con un solo módulo y rondas mezcladas se
//! guarda además cada valor desplazado, `u = t + d (mod m)`, con un `d` por
//! ronda que se calcula una vez y que absorbe la constante: el núcleo hace
//! `u = u_x + u_y (a u_y + c')` y al final se resta `d`.

use super::{Function, FunctionKind, Instr, STACK_CAP, Value, finish_type4, run_code};
use crate::sys;
use std::sync::{Arc, OnceLock};
use symbolic::{Exit, Machine, Round};

mod symbolic;
mod table;
#[cfg(test)]
mod tests;

/// Cota de todo valor entero intermedio.
const LIMIT: i64 = 1 << 24;
/// Con menos rondas el camino general ya es rápido.
const MIN_ROUNDS: usize = 64;
/// Carriles que se preparan de una vez.
const POINTS: usize = 4 * sys::ROUND_LANES;
/// Celdas recientes en las que se busca la de un punto.
const LOOKBACK: usize = 8;
/// Celda de un punto sin color.
const NOWHERE: usize = usize::MAX;

/// Función reconocida como rondas modulares seguidas de un resto corto.
pub(crate) struct Rounds {
    /// Por ronda: `[k, c, a, m]`.
    table: Vec<[i32; 4]>,
    /// Por ronda: `round(2^31 / m)`.
    inverses: Vec<i32>,
    /// Con un solo módulo y coeficientes pequeños basta reducir a la mitad del
    /// rango y ajustar al final; si no, cada ronda deja el resto en `[0, m)`.
    exact_each_round: bool,
    /// Desplazamiento `d` de cada uno de los dos valores finales.
    shift: [i32; 2],
    /// Entradas que alimentan la primera ronda.
    start: [usize; 2],
    domain: [(f64, f64); 2],
    exit: Vec<Exit>,
    tail: Arc<[Instr]>,
    range: Vec<(f64, f64)>,
    /// Estado final de todas las celdas de entrada, si se calculó de antemano.
    states: OnceLock<table::States>,
    #[cfg(test)]
    fault: Option<table::Fault>,
}

impl Rounds {
    /// Reconoce la función, o `None` si debe seguir el camino general.
    pub(crate) fn recognize(function: &Function) -> Option<Self> {
        let FunctionKind::Type4 {
            program,
            inputs: 2,
            outputs: 3,
            domain,
            range,
        } = &function.kind
        else {
            return None;
        };
        let domain = [domain[0], domain[1]];
        if domain
            .iter()
            .any(|&(lo, hi)| lo < 0.0 || hi >= LIMIT as f64)
        {
            return None;
        }
        let mut machine = Machine::new([domain[0].1 as i64, domain[1].1 as i64]);
        // Último punto donde se puede cortar: (segmento, índice), pila y rondas.
        let mut cut: Option<((usize, usize), Vec<Exit>, usize)> = None;
        let seg_count = program.segment_count();
        'scan: for seg_idx in 0..seg_count {
            let seg = program.segment(seg_idx);
            for (pc, &instr) in seg.iter().enumerate() {
                let before = machine.rounds.len();
                if machine.step(instr).is_none() {
                    break 'scan;
                }
                if machine.rounds.len() > before
                    && let Some(exit) = machine.exit()
                {
                    cut = Some(((seg_idx, pc + 1), exit, machine.rounds.len()));
                }
            }
        }
        let ((cut_seg, cut_pc), exit, count) = cut?;
        if count < MIN_ROUNDS {
            return None;
        }
        let jumps = |i: &Instr| matches!(i, Instr::Jump(_) | Instr::JumpIfFalse(_));
        let mut tail = Vec::new();
        for seg_idx in cut_seg..seg_count {
            let seg = program.segment(seg_idx);
            let start = if seg_idx == cut_seg { cut_pc } else { 0 };
            let slice = &seg[start..];
            if slice.iter().any(jumps) {
                return None;
            }
            tail.extend_from_slice(slice);
        }
        let rounds = &machine.rounds[..count];
        let input_of = |atom: u32| machine.inputs.iter().position(|&a| a == Some(atom));
        let mut table: Vec<[i32; 4]> = rounds.iter().map(Round::reduced).collect();
        let inverses = table
            .iter()
            .map(|&[.., m]| (((1i64 << 31) + i64::from(m) / 2) / i64::from(m)) as i32)
            .collect();
        let exact_each_round = needs_exact(&table, domain);
        // En las de `y² + k` el desplazamiento cambiaría una suma por otra.
        let shift = if exact_each_round || sys::squares_only(&table) {
            [0, 0]
        } else {
            absorb_constants(&mut table)
        };
        Some(Self {
            exact_each_round,
            shift,
            table,
            inverses,
            start: [input_of(rounds[0].x)?, input_of(rounds[0].y)?],
            domain,
            exit,
            tail: tail.into(),
            range: range.clone(),
            states: OnceLock::new(),
            #[cfg(test)]
            fault: None,
        })
    }

    /// Color de cada punto de `flat` (dos coordenadas por punto).
    pub(crate) fn eval_flat(&self, flat: &[f64], out: &mut [Option<[f32; 3]>]) {
        for (points, slots) in flat.chunks(2 * POINTS).zip(out.chunks_mut(POINTS)) {
            self.eval_block(points, slots);
        }
    }

    fn eval_block(&self, points: &[f64], out: &mut [Option<[f32; 3]>]) {
        let mut a = [0i32; POINTS];
        let mut b = [0i32; POINTS];
        // Celda entera de cada punto, o `NOWHERE`.
        let mut cell_of = [NOWHERE; POINTS];
        let mut cells = 0usize;
        for (slot, point) in cell_of.iter_mut().zip(points.as_chunks::<2>().0) {
            if point.iter().any(|v| v.is_nan()) {
                continue;
            }
            let cell = |input: usize| {
                let (lo, hi) = self.domain[input];
                point[input].clamp(lo, hi) as i32
            };
            let pair = (cell(self.start[0]), cell(self.start[1]));
            // Las muestras de un píxel suelen caer en las mismas celdas.
            let seen = (cells.saturating_sub(LOOKBACK)..cells).rfind(|&c| (a[c], b[c]) == pair);
            *slot = seen.unwrap_or_else(|| {
                (a[cells], b[cells]) = pair;
                cells += 1;
                cells - 1
            });
        }
        if let Some(states) = self.states.get() {
            for (a, b) in a.iter_mut().zip(&mut b).take(cells) {
                (*a, *b) = states.get(*a, *b);
            }
        } else {
            let used = cells.div_ceil(sys::ROUND_LANES) * sys::ROUND_LANES;
            sys::modular_rounds(
                &self.table,
                &self.inverses,
                self.exact_each_round,
                &mut a[..used],
                &mut b[..used],
            );
        }
        let mut stack = [Value::Int(0); STACK_CAP];
        let mut colors = [None; POINTS];
        for (i, color) in colors.iter_mut().enumerate().take(cells) {
            *color = self.finish(self.residues(a[i], b[i]), &mut stack);
        }
        for (slot, &cell) in out.iter_mut().zip(&cell_of) {
            *slot = colors.get(cell).copied().flatten();
        }
    }

    /// Módulos de las dos últimas rondas: el de cada uno de los dos valores
    /// que quedan.
    fn moduli(&self) -> [i32; 2] {
        [2, 1].map(|back| self.table[self.table.len() - back][3])
    }

    /// Los dos valores de la última ronda a partir de lo que deja el núcleo.
    fn residues(&self, a: i32, b: i32) -> (i32, i32) {
        let [first, second] = self.moduli();
        (
            (a - self.shift[0]).rem_euclid(first),
            (b - self.shift[1]).rem_euclid(second),
        )
    }

    /// Ejecuta el resto del programa sobre los dos valores finales.
    fn finish(&self, pair: (i32, i32), stack: &mut [Value; STACK_CAP]) -> Option<[f32; 3]> {
        for (slot, exit) in stack.iter_mut().zip(&self.exit) {
            *slot = Value::Int(match *exit {
                Exit::First => pair.0,
                Exit::Second => pair.1,
                Exit::Constant(c) => c,
            });
        }
        let mut sp = self.exit.len();
        run_code(&self.tail, stack, &mut sp).ok()?;
        let mut output = [0.0f64; 3];
        finish_type4(stack, sp, 3, &self.range, &mut output).ok()?;
        Some(output.map(|v| v as f32))
    }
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

/// Si reducir solo a la mitad del rango dejaría alguna suma fuera de la cota o
/// restos de un módulo como entrada de otro.
fn needs_exact(table: &[[i32; 4]], domain: [(f64, f64); 2]) -> bool {
    let m = table[0][3];
    // Los restos sin ajustar no pasan de 0,6 m.
    let top = (domain[0].1.max(domain[1].1) as i64).max(i64::from(m) * 3 / 5 + 1);
    table.iter().any(|&[k, c, a, modulus]| {
        let [k, c, a] = [k, c, a].map(|v| i64::from(v.unsigned_abs()));
        let square = a.saturating_mul(top).saturating_mul(top);
        modulus != m || square.saturating_add(c * top + k + top) >= LIMIT
    })
}
