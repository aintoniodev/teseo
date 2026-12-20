//! Rondas modulares con enteros: `(a, b) → (b, (a + b² + k) mod m)`.
//!
//! Se reconocen ejecutando el programa en simbólico, así que no importa cómo
//! estén escritas (`exch add` o `add`, `k sub` o `-k add`, `0 index` o
//! `dup`): solo cuenta el valor que queda en la pila. Las entradas tienen que
//! pasar por `cvi` y todos los valores intermedios quedan por debajo de 2^24,
//! así que la aritmética entera del núcleo vectorial es la del programa. Lo
//! que sigue a la última ronda se ejecuta con el intérprete, punto a punto.

use super::{Function, FunctionKind, Instr, Op, STACK_CAP, Value, finish_type4, run_code};
use crate::sys;
use std::sync::{Arc, OnceLock};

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

/// Entero `lin + sq² + k`, con `lin` y `sq` átomos (valores ya calculados).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Poly {
    lin: Option<u32>,
    sq: Option<u32>,
    k: i64,
}

impl Poly {
    fn constant(k: i64) -> Self {
        Self {
            lin: None,
            sq: None,
            k,
        }
    }

    fn atom(atom: u32) -> Self {
        Self {
            lin: Some(atom),
            sq: None,
            k: 0,
        }
    }

    fn as_constant(self) -> Option<i64> {
        (self.lin.is_none() && self.sq.is_none()).then_some(self.k)
    }

    fn as_atom(self) -> Option<u32> {
        self.lin.filter(|_| self.sq.is_none() && self.k == 0)
    }
}

/// Valor simbólico de la pila.
#[derive(Clone, Copy, Debug)]
enum Sym {
    /// La entrada tal cual, un real.
    Input(u8),
    /// La entrada truncada, todavía real.
    Whole(u8),
    Int(Poly),
}

/// Ronda reconocida.
struct Round {
    lin: u32,
    sq: u32,
    k: i64,
    m: i64,
}

/// Ejecución simbólica del programa. `None` en un paso significa que la
/// instrucción no se entiende: ahí acaba el tramo.
struct Machine {
    stack: Vec<Sym>,
    /// Máximo de cada átomo; el mínimo es cero.
    max: Vec<i64>,
    /// Átomo de cada entrada ya convertida con `cvi`.
    inputs: [Option<u32>; 2],
    limits: [i64; 2],
    rounds: Vec<Round>,
}

impl Machine {
    fn pop(&mut self) -> Option<Sym> {
        self.stack.pop()
    }

    fn pop_int(&mut self) -> Option<Poly> {
        match self.pop()? {
            Sym::Int(p) => Some(p),
            _ => None,
        }
    }

    fn pop_count(&mut self) -> Option<usize> {
        usize::try_from(self.pop_int()?.as_constant()?).ok()
    }

    /// Apila un polinomio si no puede salirse de la cota.
    fn push_poly(&mut self, p: Poly) -> Option<()> {
        let max = |atom: Option<u32>| atom.map_or(0, |a| self.max[a as usize]);
        let sq = max(p.sq);
        let top = sq.checked_mul(sq)?.checked_add(max(p.lin))?;
        if p.k.abs() >= LIMIT || top + p.k.abs() >= LIMIT {
            return None;
        }
        self.stack.push(Sym::Int(p));
        Some(())
    }

    fn truncate(&mut self, v: Sym) -> Option<()> {
        match v {
            Sym::Int(p) => self.push_poly(p),
            Sym::Input(i) | Sym::Whole(i) => {
                let slot = usize::from(i);
                let atom = match self.inputs[slot] {
                    Some(atom) => atom,
                    None => {
                        self.max.push(self.limits[slot]);
                        let atom = self.max.len() as u32 - 1;
                        self.inputs[slot] = Some(atom);
                        atom
                    }
                };
                self.push_poly(Poly::atom(atom))
            }
        }
    }

    fn add(&mut self, negate: bool) -> Option<()> {
        let mut b = self.pop_int()?;
        let a = self.pop_int()?;
        if negate {
            b = Poly::constant(-b.as_constant()?);
        }
        if (a.lin.is_some() && b.lin.is_some()) || (a.sq.is_some() && b.sq.is_some()) {
            return None;
        }
        self.push_poly(Poly {
            lin: a.lin.or(b.lin),
            sq: a.sq.or(b.sq),
            k: a.k.checked_add(b.k)?,
        })
    }

    fn mul(&mut self) -> Option<()> {
        let b = self.pop_int()?;
        let a = self.pop_int()?;
        if let (Some(x), Some(y)) = (a.as_constant(), b.as_constant()) {
            return self.push_poly(Poly::constant(x.checked_mul(y)?));
        }
        let atom = a.as_atom()?;
        if b.as_atom() != Some(atom) {
            return None;
        }
        self.push_poly(Poly {
            lin: None,
            sq: Some(atom),
            k: 0,
        })
    }

    /// `mod`: solo cierra una ronda que encadena con la anterior. Con `k`
    /// negativa el dividendo podría serlo y el resto de PostScript también.
    fn modulo(&mut self) -> Option<()> {
        let m = self.pop_int()?.as_constant()?;
        let p = self.pop_int()?;
        let (lin, sq) = (p.lin?, p.sq?);
        if m < 2 || p.k < 0 {
            return None;
        }
        if let Some(last) = self.rounds.last() {
            let new = self.max.len() as u32 - 1;
            if lin != last.sq || sq != new {
                return None;
            }
        }
        self.max.push(m - 1);
        self.rounds.push(Round { lin, sq, k: p.k, m });
        self.push_poly(Poly::atom(self.max.len() as u32 - 1))
    }

    fn roll(&mut self) -> Option<()> {
        let j = self.pop_int()?.as_constant()?;
        let n = self.pop_count()?;
        let base = self.stack.len().checked_sub(n)?;
        if n > 0 {
            self.stack[base..].rotate_right(j.rem_euclid(n as i64) as usize);
        }
        Some(())
    }

    fn operator(&mut self, op: Op) -> Option<()> {
        match op {
            Op::Cvi => {
                let v = self.pop()?;
                self.truncate(v)
            }
            Op::Floor | Op::Truncate => {
                let v = self.pop()?;
                match v {
                    Sym::Input(i) | Sym::Whole(i) => self.stack.push(Sym::Whole(i)),
                    Sym::Int(p) => self.push_poly(p)?,
                }
                Some(())
            }
            Op::Add => self.add(false),
            Op::Sub => self.add(true),
            Op::Neg => {
                let v = self.pop_int()?.as_constant()?;
                self.push_poly(Poly::constant(-v))
            }
            Op::Mul => self.mul(),
            Op::Mod => self.modulo(),
            Op::Dup => {
                let v = *self.stack.last()?;
                self.stack.push(v);
                Some(())
            }
            Op::Exch => {
                let n = self.stack.len();
                self.stack.swap(n.checked_sub(1)?, n.checked_sub(2)?);
                Some(())
            }
            Op::Pop => self.pop().map(drop),
            Op::Index => {
                let n = self.pop_count()?;
                let at = self.stack.len().checked_sub(n.checked_add(1)?)?;
                self.stack.push(self.stack[at]);
                Some(())
            }
            Op::Copy => {
                let n = self.pop_count()?;
                let at = self.stack.len().checked_sub(n)?;
                self.stack.extend_from_within(at..);
                Some(())
            }
            Op::Roll => self.roll(),
            _ => None,
        }
    }

    fn step(&mut self, instr: Instr) -> Option<()> {
        match instr {
            Instr::Push(Value::Int(v)) => self.push_poly(Poly::constant(i64::from(v))),
            Instr::Op(op) => self.operator(op),
            _ => None,
        }?;
        (self.stack.len() <= STACK_CAP).then_some(())
    }

    /// La pila como entrada del resto del programa, si solo tiene constantes
    /// y los dos valores de la última ronda.
    fn exit(&self) -> Option<Vec<Exit>> {
        let new = self.max.len() as u32 - 1;
        let older = self.rounds.last()?.sq;
        self.stack
            .iter()
            .map(|v| match v {
                Sym::Int(p) if p.as_atom() == Some(new) => Some(Exit::Second),
                Sym::Int(p) if p.as_atom() == Some(older) => Some(Exit::First),
                Sym::Int(p) => p.as_constant().map(|c| Exit::Constant(c as i32)),
                _ => None,
            })
            .collect()
    }
}

/// Qué va en cada hueco de la pila tras las rondas.
#[derive(Clone, Copy, Debug)]
enum Exit {
    /// El penúltimo resultado.
    First,
    /// El último resultado.
    Second,
    Constant(i32),
}

/// Función reconocida como rondas modulares seguidas de un resto corto.
pub(crate) struct Rounds {
    /// Por ronda: `[k, round(2^31 / m), m, 0]`.
    table: Vec<[i32; 4]>,
    /// Con un solo módulo basta reducir a la mitad del rango y ajustar al
    /// final; si cambia, cada ronda deja el resto exacto.
    exact_each_round: bool,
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
        let mut machine = Machine {
            stack: vec![Sym::Input(0), Sym::Input(1)],
            max: Vec::new(),
            inputs: [None; 2],
            limits: [domain[0].1 as i64, domain[1].1 as i64],
            rounds: Vec::new(),
        };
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
        let table = rounds
            .iter()
            .map(|r| {
                let inverse = ((1i64 << 31) + r.m / 2) / r.m;
                [r.k as i32, inverse as i32, r.m as i32, 0]
            })
            .collect();
        Some(Self {
            table,
            exact_each_round: rounds.iter().any(|r| r.m != rounds[0].m),
            start: [input_of(rounds[0].lin)?, input_of(rounds[0].sq)?],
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
                self.exact_each_round,
                &mut a[..used],
                &mut b[..used],
            );
        }
        let m = self.table[self.table.len() - 1][2];
        let mut stack = [Value::Int(0); STACK_CAP];
        let mut colors = [None; POINTS];
        for (i, color) in colors.iter_mut().enumerate().take(cells) {
            *color = self.finish((a[i].rem_euclid(m), b[i].rem_euclid(m)), &mut stack);
        }
        for (slot, &cell) in out.iter_mut().zip(&cell_of) {
            *slot = colors.get(cell).copied().flatten();
        }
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
