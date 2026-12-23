//! Del programa a instrucciones sobre registros. La pila se resuelve aquí: un
//! registro dura lo que dure en ella, así que hacen falta a lo sumo tantos como
//! huecos tiene, sea cual sea el largo del programa.
//!
//! De cada valor se sabe un intervalo. Si una suma, un producto o un cambio de
//! signo pudiera salirse de `i32` (PostScript pasaría a real), no se compila.

use super::super::{Instr, Op, STACK_CAP, Value};
use super::exec::{Binary, Divisor, Ins, Unary};

/// Valor de la pila.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Slot {
    /// La entrada tal cual, un real.
    Input(u8),
    /// La entrada truncada, todavía real.
    Whole(u8),
    Const(i32),
    /// Registro y cotas de su valor.
    Reg(u16, i64, i64),
}

const INT: (i64, i64) = (i32::MIN as i64, i32::MAX as i64);

impl Slot {
    fn bounds(self) -> Option<(i64, i64)> {
        match self {
            Self::Const(v) => Some((i64::from(v), i64::from(v))),
            Self::Reg(_, lo, hi) => Some((lo, hi)),
            Self::Input(_) | Self::Whole(_) => None,
        }
    }
}

/// Las cotas si caben en `i32`.
fn exact(lo: i64, hi: i64) -> Option<(i64, i64)> {
    (lo >= INT.0 && hi <= INT.1).then_some((lo, hi))
}

fn corners(a: (i64, i64), b: (i64, i64), f: impl Fn(i64, i64) -> i64) -> Option<(i64, i64)> {
    let all = [f(a.0, b.0), f(a.0, b.1), f(a.1, b.0), f(a.1, b.1)];
    exact(*all.iter().min()?, *all.iter().max()?)
}

/// Cotas de `and`, `or` y `xor`, que nunca se salen de `i32`.
fn bitwise(op: Binary, a: (i64, i64), b: (i64, i64)) -> (i64, i64) {
    if matches!(op, Binary::And) && (a.0 >= 0 || b.0 >= 0) {
        let top = |v: (i64, i64)| if v.0 >= 0 { v.1 } else { INT.1 };
        return (0, top(a).min(top(b)));
    }
    // Todos caben en `[-2^n, 2^n)`, y el resultado también.
    let size = |v: (i64, i64)| v.1.max(-v.0 - 1).max(0) as u64;
    let top = ((size(a).max(size(b)) + 1).next_power_of_two() - 1) as i64;
    let low = if a.0 >= 0 && b.0 >= 0 { 0 } else { -top - 1 };
    (low, top)
}

fn arithmetic(op: Binary, a: (i64, i64), b: (i64, i64)) -> Option<(i64, i64)> {
    match op {
        Binary::Add => exact(a.0 + b.0, a.1 + b.1),
        Binary::Sub => exact(a.0 - b.1, a.1 - b.0),
        Binary::Mul => corners(a, b, |a, b| a * b),
        _ => Some(bitwise(op, a, b)),
    }
}

/// El operador sobre dos constantes.
fn fold(op: Binary, a: i32, b: i32) -> Option<i32> {
    match op {
        Binary::Add => a.checked_add(b),
        Binary::Sub => a.checked_sub(b),
        Binary::Mul => a.checked_mul(b),
        Binary::And => Some(a & b),
        Binary::Or => Some(a | b),
        Binary::Xor => Some(a ^ b),
    }
}

pub(super) struct Compiler {
    pub(super) stack: Vec<Slot>,
    pub(super) code: Vec<Ins>,
    /// Huecos de la pila que usan cada registro.
    uses: Vec<u32>,
    free: Vec<u16>,
    limits: [(i64, i64); 2],
}

impl Compiler {
    /// Los registros 0 y 1 son las celdas de las dos entradas.
    pub(super) fn new(limits: [(i64, i64); 2]) -> Self {
        Self {
            stack: vec![Slot::Input(0), Slot::Input(1)],
            code: Vec::new(),
            uses: vec![1, 1],
            free: Vec::new(),
            limits,
        }
    }

    pub(super) fn registers(&self) -> usize {
        self.uses.len()
    }

    fn push(&mut self, slot: Slot) -> Option<()> {
        if self.stack.len() >= STACK_CAP {
            return None;
        }
        if let Slot::Reg(r, ..) = slot {
            // Se puede volver a apilar el que se acaba de soltar.
            if self.uses[usize::from(r)] == 0 {
                self.free.retain(|&f| f != r);
            }
            self.uses[usize::from(r)] += 1;
        }
        self.stack.push(slot);
        Some(())
    }

    fn pop(&mut self) -> Option<Slot> {
        let slot = self.stack.pop()?;
        if let Slot::Reg(r, ..) = slot {
            self.uses[usize::from(r)] -= 1;
            if self.uses[usize::from(r)] == 0 {
                self.free.push(r);
            }
        }
        Some(slot)
    }

    fn constant(&mut self) -> Option<i32> {
        match self.pop()? {
            Slot::Const(v) => Some(v),
            _ => None,
        }
    }

    /// Emite la instrucción que escribe un registro nuevo y lo apila. Sus
    /// operandos ya se han desapilado: el destino puede ser uno de ellos.
    fn emit(&mut self, (lo, hi): (i64, i64), ins: impl Fn(u16) -> Ins) -> Option<()> {
        let dst = match self.free.pop() {
            Some(dst) => dst,
            None => {
                self.uses.push(0);
                u16::try_from(self.uses.len() - 1).ok()?
            }
        };
        self.code.push(ins(dst));
        self.push(Slot::Reg(dst, lo, hi))
    }

    fn binary(&mut self, op: Binary) -> Option<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        let (x, y) = (a.bounds()?, b.bounds()?);
        match (a, b) {
            (Slot::Const(a), Slot::Const(b)) => self.push(Slot::Const(fold(op, a, b)?)),
            (Slot::Reg(a, ..), Slot::Reg(b, ..)) => {
                self.emit(arithmetic(op, x, y)?, |d| Ins::Binary(op, d, a, b))
            }
            (Slot::Reg(r, ..), Slot::Const(k)) => {
                // `a - k` es `a + (-k)`, con la misma aritmética de 32 bits.
                let (kind, k) = match op {
                    Binary::Add => (Unary::Add, k),
                    Binary::Sub => (Unary::Add, k.wrapping_neg()),
                    Binary::Mul => (Unary::Mul, k),
                    Binary::And => (Unary::And, k),
                    Binary::Or => (Unary::Or, k),
                    Binary::Xor => (Unary::Xor, k),
                };
                self.emit(arithmetic(op, x, y)?, |d| Ins::Unary(kind, d, r, k))
            }
            (Slot::Const(k), Slot::Reg(r, ..)) => {
                let kind = match op {
                    Binary::Add => Unary::Add,
                    Binary::Sub => Unary::SubFrom,
                    Binary::Mul => Unary::Mul,
                    Binary::And => Unary::And,
                    Binary::Or => Unary::Or,
                    Binary::Xor => Unary::Xor,
                };
                self.emit(arithmetic(op, x, y)?, |d| Ins::Unary(kind, d, r, k))
            }
            _ => None,
        }
    }

    /// `mod` e `idiv` por una constante.
    fn divide(&mut self, rest: bool) -> Option<()> {
        let by = self.constant()?;
        let value = self.pop()?;
        let (lo, hi) = value.bounds()?;
        if let Slot::Const(a) = value {
            let result = match rest {
                true if by == -1 => Some(0),
                true => a.checked_rem(by),
                false => a.checked_div(by),
            };
            return self.push(Slot::Const(result?));
        }
        let Slot::Reg(a, ..) = value else {
            return None;
        };
        let Some(d) = Divisor::new(by) else {
            return match by {
                1 | -1 if rest => self.push(Slot::Const(0)),
                1 => self.push(value),
                _ => None,
            };
        };
        let m = i64::from(by).abs();
        if !rest {
            let bounds = corners((lo, hi), (i64::from(by), i64::from(by)), |a, b| a / b)?;
            return self.emit(bounds, |out| Ins::Idiv(out, a, d));
        }
        if lo >= 0 && m.count_ones() == 1 {
            let mask = (m - 1) as i32;
            return self.emit((0, hi.min(m - 1)), |out| {
                Ins::Unary(Unary::And, out, a, mask)
            });
        }
        let low = if lo >= 0 { 0 } else { -(m - 1) };
        self.emit((low, m - 1), |out| Ins::Mod(out, a, d))
    }

    /// Positivo, a la izquierda; negativo, a la derecha sin signo.
    fn shift(&mut self) -> Option<()> {
        let places = self.constant()?;
        let value = self.pop()?;
        let (lo, hi) = value.bounds()?;
        if places == 0 {
            return self.push(value);
        }
        if places <= -32 || places >= 32 {
            return self.push(Slot::Const(0));
        }
        let (kind, n) = if places > 0 {
            (Unary::Shl, places)
        } else {
            (Unary::Shr, -places)
        };
        let Slot::Reg(a, ..) = value else {
            let Slot::Const(v) = value else {
                return None;
            };
            let v = match kind {
                Unary::Shl => v << n,
                _ => (v as u32 >> n) as i32,
            };
            return self.push(Slot::Const(v));
        };
        let bounds = match kind {
            Unary::Shl if lo >= 0 && hi << n <= INT.1 => (lo << n, hi << n),
            Unary::Shl => INT,
            _ if lo >= 0 => (lo >> n, hi >> n),
            _ => (0, i64::from(u32::MAX >> n)),
        };
        self.emit(bounds, |out| Ins::Unary(kind, out, a, n))
    }

    /// `neg`, `abs` y `not`.
    fn single(&mut self, op: Op) -> Option<()> {
        let value = self.pop()?;
        let (lo, hi) = value.bounds()?;
        let (kind, k, bounds) = match op {
            Op::Neg => (Unary::SubFrom, 0, exact(-hi, -lo)?),
            Op::Not => (Unary::Xor, -1, (-hi - 1, -lo - 1)),
            _ => {
                let low = if lo <= 0 && hi >= 0 {
                    0
                } else {
                    lo.abs().min(hi.abs())
                };
                (Unary::Abs, 0, exact(low, lo.abs().max(hi.abs()))?)
            }
        };
        match value {
            Slot::Reg(a, ..) => self.emit(bounds, |out| Ins::Unary(kind, out, a, k)),
            Slot::Const(v) => self.push(Slot::Const(match op {
                Op::Neg => v.checked_neg()?,
                Op::Not => !v,
                _ => v.checked_abs()?,
            })),
            _ => None,
        }
    }

    /// `cvi`, `floor` y `truncate`: con las entradas no negativas, los tres
    /// dan la celda; `ceiling` y `round` solo se admiten sobre enteros.
    fn whole(&mut self, op: Op) -> Option<()> {
        let value = self.pop()?;
        match value {
            Slot::Const(_) | Slot::Reg(..) => self.push(value),
            Slot::Input(i) | Slot::Whole(i) => match op {
                Op::Cvi => {
                    let (lo, hi) = self.limits[usize::from(i)];
                    self.push(Slot::Reg(u16::from(i), lo, hi))
                }
                Op::Floor | Op::Truncate => self.push(Slot::Whole(i)),
                _ => None,
            },
        }
    }

    fn roll(&mut self) -> Option<()> {
        let j = self.constant()?;
        let n = usize::try_from(self.constant()?).ok()?;
        let base = self.stack.len().checked_sub(n)?;
        if n > 0 {
            self.stack[base..].rotate_right(j.rem_euclid(n as i32) as usize);
        }
        Some(())
    }

    fn operator(&mut self, op: Op) -> Option<()> {
        match op {
            Op::Add => self.binary(Binary::Add),
            Op::Sub => self.binary(Binary::Sub),
            Op::Mul => self.binary(Binary::Mul),
            Op::And => self.binary(Binary::And),
            Op::Or => self.binary(Binary::Or),
            Op::Xor => self.binary(Binary::Xor),
            Op::Mod => self.divide(true),
            Op::Idiv => self.divide(false),
            Op::Bitshift => self.shift(),
            Op::Neg | Op::Abs | Op::Not => self.single(op),
            Op::Cvi | Op::Floor | Op::Truncate | Op::Ceiling | Op::Round => self.whole(op),
            Op::Pop => self.pop().map(drop),
            Op::Dup => self.push(*self.stack.last()?),
            Op::Exch => {
                let n = self.stack.len();
                self.stack.swap(n.checked_sub(1)?, n.checked_sub(2)?);
                Some(())
            }
            Op::Index => {
                let n = usize::try_from(self.constant()?).ok()?;
                let at = self.stack.len().checked_sub(n.checked_add(1)?)?;
                self.push(self.stack[at])
            }
            Op::Copy => {
                let n = usize::try_from(self.constant()?).ok()?;
                let at = self.stack.len().checked_sub(n)?;
                (at..at + n).try_for_each(|i| self.push(self.stack[i]))
            }
            Op::Roll => self.roll(),
            _ => None,
        }
    }

    /// Si la instrucción es de las que este tramo entiende. La primera que no,
    /// lo cierra.
    pub(super) fn knows(instr: Instr) -> bool {
        matches!(
            instr,
            Instr::Push(Value::Int(_))
                | Instr::Op(
                    Op::Add
                        | Op::Sub
                        | Op::Mul
                        | Op::And
                        | Op::Or
                        | Op::Xor
                        | Op::Not
                        | Op::Neg
                        | Op::Abs
                        | Op::Mod
                        | Op::Idiv
                        | Op::Bitshift
                        | Op::Cvi
                        | Op::Floor
                        | Op::Truncate
                        | Op::Ceiling
                        | Op::Round
                        | Op::Pop
                        | Op::Dup
                        | Op::Exch
                        | Op::Index
                        | Op::Copy
                        | Op::Roll
                )
        )
    }

    /// `None` si la instrucción daría error, un real o algo que aquí no se sabe.
    pub(super) fn step(&mut self, instr: Instr) -> Option<()> {
        match instr {
            Instr::Push(Value::Int(v)) => self.push(Slot::Const(v)),
            Instr::Op(op) => self.operator(op),
            _ => None,
        }
    }
}
