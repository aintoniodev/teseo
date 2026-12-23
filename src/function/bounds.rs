//! Cota de la segunda derivada de una función de dos variables sobre una caja.
//!
//! El programa Tipo 4 se ejecuta una vez sobre intervalos: cada número lleva su
//! rango y las cotas de su primera y segunda derivada respecto de un paso a lo
//! largo de la caja. Lo que no se sepa acotar (un salto que puede caer dentro,
//! un quiebro, un recorte al `Domain` o al `Range`, un operador sin regla)
//! renuncia. La cota no sale de muestras, así que no hay detalle que se le
//! escape por fino que sea.

use super::{Function, FunctionKind, Instr, Op, Program, STACK_CAP, Value};

/// Mayor magnitud de un valor intermedio para dar cota.
const LARGEST: f64 = 1e9;

/// Mayor programa que se interpreta: la cota lo recorre entero en cada bloque,
/// mientras que las muestras pueden tenerlo ya plegado.
const MOST_INSTRUCTIONS: usize = 4096;

/// Una entrada sobre la caja: su rango y cuánto cambia como mucho por cada
/// unidad de paso (un píxel).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Axis {
    pub lo: f64,
    pub hi: f64,
    pub slope: f64,
}

#[derive(Debug, Clone, Copy)]
struct Jet {
    lo: f64,
    hi: f64,
    d1: f64,
    d2: f64,
}

#[derive(Debug, Clone, Copy)]
enum Abs {
    Num(Jet),
    Bool(bool),
}

impl Jet {
    fn exact(v: f64) -> Self {
        Self {
            lo: v,
            hi: v,
            d1: 0.0,
            d2: 0.0,
        }
    }

    fn constant(self) -> Option<f64> {
        (self.lo == self.hi && self.d1 == 0.0 && self.d2 == 0.0).then_some(self.lo)
    }

    fn magnitude(self) -> f64 {
        self.lo.abs().max(self.hi.abs())
    }

    fn add(self, other: Self) -> Self {
        Self {
            lo: self.lo + other.lo,
            hi: self.hi + other.hi,
            d1: self.d1 + other.d1,
            d2: self.d2 + other.d2,
        }
    }

    fn neg(self) -> Self {
        Self {
            lo: -self.hi,
            hi: -self.lo,
            ..self
        }
    }

    fn mul(self, other: Self) -> Self {
        let ends = [
            self.lo * other.lo,
            self.lo * other.hi,
            self.hi * other.lo,
            self.hi * other.hi,
        ];
        let (a, b) = (self.magnitude(), other.magnitude());
        Self {
            lo: ends.iter().copied().fold(f64::INFINITY, f64::min),
            hi: ends.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            d1: a * other.d1 + b * self.d1,
            d2: a * other.d2 + 2.0 * self.d1 * other.d1 + b * self.d2,
        }
    }

    /// `1 / self`, si el rango no toca el cero.
    fn inverse(self) -> Option<Self> {
        if self.lo <= 0.0 && self.hi >= 0.0 {
            return None;
        }
        let least = self.lo.abs().min(self.hi.abs());
        Some(Self {
            lo: 1.0 / self.hi,
            hi: 1.0 / self.lo,
            d1: self.d1 / (least * least),
            d2: self.d2 / (least * least) + 2.0 * self.d1 * self.d1 / (least * least * least),
        })
    }

    /// `self / other`, si el divisor no toca el cero. Las derivadas son las del
    /// producto por el inverso, pero el rango sale de los cocientes: `a · (1/b)`
    /// no redondea como `a / b` (`49 · (1/49) < 1`).
    fn div(self, other: Self) -> Option<Self> {
        let bound = self.mul(other.inverse()?);
        let ends = [
            self.lo / other.lo,
            self.lo / other.hi,
            self.hi / other.lo,
            self.hi / other.hi,
        ];
        Some(Self {
            lo: ends.iter().copied().fold(f64::INFINITY, f64::min),
            hi: ends.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ..bound
        })
    }

    fn sqrt(self) -> Option<Self> {
        if self.constant() == Some(0.0) {
            return Some(self);
        }
        (self.lo > 0.0).then(|| {
            let root = self.lo.sqrt();
            Self {
                lo: root,
                hi: self.hi.sqrt(),
                d1: self.d1 / (2.0 * root),
                d2: self.d2 / (2.0 * root) + self.d1 * self.d1 / (4.0 * self.lo * root),
            }
        })
    }

    /// Seno o coseno, en grados.
    fn wave(self, op: Op) -> Self {
        if let Some(v) = self.constant() {
            let rad = v.to_radians();
            return Self::exact(if op == Op::Sin { rad.sin() } else { rad.cos() });
        }
        let d1 = self.d1.to_radians();
        Self {
            lo: -1.0,
            hi: 1.0,
            d1,
            d2: self.d2.to_radians() + d1 * d1,
        }
    }

    /// Una función escalonada: solo vale si no salta dentro del rango.
    fn step(self, f: fn(f64) -> f64) -> Option<Self> {
        let value = f(self.lo);
        (value == f(self.hi)).then(|| Self::exact(value))
    }
}

/// El redondeo de `round`: la mitad va hacia arriba.
fn round_up(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor < 0.5 { floor } else { floor + 1.0 }
}

/// Pila de la interpretación abstracta.
#[derive(Default)]
struct Machine {
    stack: Vec<Abs>,
    /// Los operadores y saltos que de verdad se han ejecutado.
    #[cfg(test)]
    executed: Vec<String>,
}

impl Machine {
    fn num(&mut self) -> Option<Jet> {
        match self.stack.pop()? {
            Abs::Num(v) => Some(v),
            Abs::Bool(_) => None,
        }
    }

    fn truth(&mut self) -> Option<bool> {
        match self.stack.pop()? {
            Abs::Bool(v) => Some(v),
            Abs::Num(_) => None,
        }
    }

    fn push(&mut self, value: Abs) -> Option<()> {
        (self.stack.len() < STACK_CAP).then(|| self.stack.push(value))
    }

    fn give(&mut self, v: Jet) -> Option<()> {
        // Con magnitudes enormes el redondeo hace escalones que no se ven aquí.
        let finite = [v.lo, v.hi, v.d1, v.d2].iter().all(|x| x.is_finite());
        (finite && v.magnitude() <= LARGEST).then_some(())?;
        self.push(Abs::Num(v))
    }

    /// Un entero exacto que el programa usa como cuenta o índice.
    fn count(&mut self) -> Option<usize> {
        let v = self.num()?.constant()?;
        (v >= 0.0 && v.fract() == 0.0 && v <= STACK_CAP as f64).then_some(v as usize)
    }

    fn run(&mut self, code: &[Instr]) -> Option<()> {
        let mut pc = 0;
        while pc < code.len() {
            let mut next = pc + 1;
            match code[pc] {
                Instr::Push(Value::Int(v)) => self.give(Jet::exact(f64::from(v)))?,
                Instr::Push(Value::Real(v)) => self.give(Jet::exact(v))?,
                Instr::Push(Value::Bool(v)) => self.push(Abs::Bool(v))?,
                Instr::Jump(target) => {
                    #[cfg(test)]
                    self.executed.push("ifelse".into());
                    next = target;
                }
                Instr::JumpIfFalse(target) => {
                    #[cfg(test)]
                    self.executed.push("if".into());
                    if !self.truth()? {
                        next = target;
                    }
                }
                Instr::Op(op) => {
                    #[cfg(test)]
                    self.executed.push(format!("{op:?}").to_lowercase());
                    self.apply(op)?;
                }
            }
            // El programa no tiene bucles: un salto hacia atrás no es suyo.
            (next > pc).then_some(())?;
            pc = next;
        }
        Some(())
    }

    fn apply(&mut self, op: Op) -> Option<()> {
        match op {
            Op::Pop | Op::Exch | Op::Dup | Op::Copy | Op::Index | Op::Roll => self.shuffle(op),
            Op::Eq | Op::Ne | Op::Gt | Op::Ge | Op::Lt | Op::Le => self.compare(op),
            Op::And | Op::Or | Op::Xor => {
                let (b, a) = (self.truth()?, self.truth()?);
                self.push(Abs::Bool(match op {
                    Op::And => a && b,
                    Op::Or => a || b,
                    _ => a != b,
                }))
            }
            Op::Not => {
                let a = self.truth()?;
                self.push(Abs::Bool(!a))
            }
            _ => self.arithmetic(op),
        }
    }

    fn arithmetic(&mut self, op: Op) -> Option<()> {
        let last = self.num()?;
        let out = match op {
            Op::Add => self.num()?.add(last),
            Op::Sub => self.num()?.add(last.neg()),
            Op::Mul => self.num()?.mul(last),
            Op::Div => self.num()?.div(last)?,
            Op::Idiv | Op::Mod => {
                let (a, b) = (self.num()?.constant()?, last.constant()?);
                (b != 0.0 && a.fract() == 0.0 && b.fract() == 0.0).then_some(())?;
                Jet::exact(if op == Op::Mod {
                    a % b
                } else {
                    (a / b).trunc()
                })
            }
            Op::Neg => last.neg(),
            Op::Abs if last.lo >= 0.0 => last,
            Op::Abs if last.hi <= 0.0 => last.neg(),
            Op::Sqrt => last.sqrt()?,
            Op::Sin | Op::Cos => last.wave(op),
            Op::Floor => last.step(f64::floor)?,
            Op::Ceiling => last.step(f64::ceil)?,
            Op::Round => last.step(round_up)?,
            Op::Truncate | Op::Cvi => last.step(f64::trunc)?,
            Op::Cvr => last,
            _ => return None,
        };
        self.give(out)
    }

    fn compare(&mut self, op: Op) -> Option<()> {
        let (b, a) = (self.num()?, self.num()?);
        let known = |yes: bool, no: bool| (yes || no).then_some(yes);
        let value = match op {
            Op::Gt => known(a.lo > b.hi, a.hi <= b.lo),
            Op::Ge => known(a.lo >= b.hi, a.hi < b.lo),
            Op::Lt => known(a.hi < b.lo, a.lo >= b.hi),
            Op::Le => known(a.hi <= b.lo, a.lo > b.hi),
            _ => {
                let same = a.constant()? == b.constant()?;
                Some(same == (op == Op::Eq))
            }
        }?;
        self.push(Abs::Bool(value))
    }

    fn shuffle(&mut self, op: Op) -> Option<()> {
        match op {
            Op::Pop => {
                self.stack.pop()?;
            }
            Op::Dup => {
                let top = *self.stack.last()?;
                self.push(top)?;
            }
            Op::Exch => {
                let len = self.stack.len();
                (len >= 2).then(|| self.stack.swap(len - 1, len - 2))?;
            }
            Op::Index => {
                let n = self.count()?;
                let at = self.stack.len().checked_sub(n + 1)?;
                self.push(self.stack[at])?;
            }
            Op::Copy => {
                let n = self.count()?;
                let from = self.stack.len().checked_sub(n)?;
                for at in from..from + n {
                    self.push(self.stack[at])?;
                }
            }
            _ => {
                let turns = self.num()?.constant()?;
                let n = self.count()?;
                let from = self.stack.len().checked_sub(n)?;
                (turns.fract() == 0.0).then_some(())?;
                if n > 0 {
                    let right = turns.rem_euclid(n as f64) as usize;
                    self.stack[from..].rotate_right(right);
                }
            }
        }
        Some(())
    }
}

/// La cota de la segunda derivada de las salidas de un programa.
fn program_bend(
    program: &Program,
    domain: &[(f64, f64)],
    range: &[(f64, f64)],
    inputs: &[Axis; 2],
) -> Option<f64> {
    let mut machine = Machine::default();
    (domain.len() == inputs.len()).then_some(())?;
    // Cada segmento cuenta al menos uno: se deja de contar en el tope.
    (0..program.segment_count()).try_fold(MOST_INSTRUCTIONS, |left, segment| {
        left.checked_sub(program.segment(segment).len().max(1))
    })?;
    for (axis, &(lo, hi)) in inputs.iter().zip(domain) {
        (axis.lo >= lo && axis.hi <= hi).then_some(())?;
        machine.give(Jet {
            lo: axis.lo,
            hi: axis.hi,
            d1: axis.slope,
            d2: 0.0,
        })?;
    }
    for segment in 0..program.segment_count() {
        machine.run(program.segment(segment))?;
    }
    let base = machine.stack.len().checked_sub(range.len())?;
    let mut bend = 0.0f64;
    for (value, &(lo, hi)) in machine.stack[base..].iter().zip(range) {
        let Abs::Num(v) = value else {
            return None;
        };
        // Con holgura de redondeo; salirse del `Range` recorta y quiebra.
        (v.d1 == 0.0 || (v.lo >= lo - 1e-9 && v.hi <= hi + 1e-9)).then_some(())?;
        bend = bend.max(v.d2);
    }
    Some(bend)
}

impl Function {
    /// Cota de la segunda derivada de cualquier salida sobre la caja `inputs`,
    /// por unidad de paso al cuadrado; `None` si no se puede asegurar. Las
    /// funciones muestreadas y las de una entrada renuncian.
    pub(crate) fn bend_bound(&self, inputs: &[Axis; 2]) -> Option<f64> {
        match &self.kind {
            FunctionKind::Type4 {
                program,
                domain,
                range,
                ..
            } => program_bend(program, domain, range, inputs),
            FunctionKind::Array { funcs, .. } => funcs
                .iter()
                .try_fold(0.0f64, |bend, f| Some(bend.max(f.bend_bound(inputs)?))),
            FunctionKind::GrayToRgb { inner } => inner.bend_bound(inputs),
            FunctionKind::Type2 { .. }
            | FunctionKind::Extended(_)
            | FunctionKind::Converted { .. } => None,
        }
    }
}

#[cfg(test)]
#[path = "bounds_random_tests.rs"]
mod random_tests;

#[cfg(test)]
#[path = "bounds_tests.rs"]
mod tests;
