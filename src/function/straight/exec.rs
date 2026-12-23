//! Las instrucciones de enteros sobre registros de [`LANES`] carriles. Son
//! bucles sobre matrices fijas, que el compilador vectoriza.

/// Puntos que se calculan a la vez.
pub(super) const LANES: usize = 64;

pub(super) type Lanes = [i32; LANES];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Binary {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
}

/// Con una constante a la derecha, salvo `SubFrom`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Unary {
    Add,
    /// `imm - a`.
    SubFrom,
    Mul,
    And,
    Or,
    Xor,
    Shl,
    /// Desplazamiento lógico a la derecha.
    Shr,
    Abs,
}

/// Divisor constante de `mod` e `idiv`, con su inverso entero (Warren,
/// «Hacker's Delight», 10-4): exacto para todo `i32`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Divisor {
    value: i32,
    magic: i32,
    shift: u32,
}

impl Divisor {
    /// `None` si `|d| < 2` o `d` es `i32::MIN`.
    pub(super) fn new(d: i32) -> Option<Self> {
        let abs = d.checked_abs().filter(|&v| v >= 2)? as u32;
        let two31 = 1u32 << 31;
        let limit = two31 - 1 - two31 % abs;
        let mut p = 31u32;
        let (mut q1, mut r1) = (two31 / limit, two31 % limit);
        let (mut q2, mut r2) = (two31 / abs, two31 % abs);
        loop {
            p += 1;
            (q1, r1) = (q1.wrapping_mul(2), r1.wrapping_mul(2));
            if r1 >= limit {
                (q1, r1) = (q1.wrapping_add(1), r1.wrapping_sub(limit));
            }
            (q2, r2) = (q2.wrapping_mul(2), r2.wrapping_mul(2));
            if r2 >= abs {
                (q2, r2) = (q2.wrapping_add(1), r2.wrapping_sub(abs));
            }
            let delta = abs - r2;
            if !(q1 < delta || (q1 == delta && r1 == 0)) {
                break;
            }
        }
        Some(Self {
            value: d,
            magic: q2.wrapping_add(1) as i32,
            shift: p - 32,
        })
    }

    /// Cociente por `|d|`, truncado hacia cero.
    #[inline(always)]
    fn quotient(self, n: i32) -> i32 {
        let high = ((i64::from(self.magic) * i64::from(n)) >> 32) as i32;
        let high = high.wrapping_add(if self.magic < 0 { n } else { 0 });
        (high >> self.shift).wrapping_add((n as u32 >> 31) as i32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Ins {
    Binary(Binary, u16, u16, u16),
    Unary(Unary, u16, u16, i32),
    Mod(u16, u16, Divisor),
    Idiv(u16, u16, Divisor),
}

#[inline(always)]
fn map(a: &Lanes, f: impl Fn(i32) -> i32) -> Lanes {
    std::array::from_fn(|i| f(a[i]))
}

#[inline(always)]
fn zip(a: &Lanes, b: &Lanes, f: impl Fn(i32, i32) -> i32) -> Lanes {
    std::array::from_fn(|i| f(a[i], b[i]))
}

/// Las sumas y productos no desbordan: lo comprobó la compilación.
#[inline(always)]
fn binary(op: Binary, a: &Lanes, b: &Lanes) -> Lanes {
    match op {
        Binary::Add => zip(a, b, i32::wrapping_add),
        Binary::Sub => zip(a, b, i32::wrapping_sub),
        Binary::Mul => zip(a, b, i32::wrapping_mul),
        Binary::And => zip(a, b, |a, b| a & b),
        Binary::Or => zip(a, b, |a, b| a | b),
        Binary::Xor => zip(a, b, |a, b| a ^ b),
    }
}

#[inline(always)]
fn unary(op: Unary, a: &Lanes, k: i32) -> Lanes {
    match op {
        Unary::Add => map(a, |a| a.wrapping_add(k)),
        Unary::SubFrom => map(a, |a| k.wrapping_sub(a)),
        Unary::Mul => map(a, |a| a.wrapping_mul(k)),
        Unary::And => map(a, |a| a & k),
        Unary::Or => map(a, |a| a | k),
        Unary::Xor => map(a, |a| a ^ k),
        Unary::Shl => map(a, |a| a << (k & 31)),
        Unary::Shr => map(a, |a| (a as u32 >> (k & 31)) as i32),
        Unary::Abs => map(a, i32::wrapping_abs),
    }
}

/// Ejecuta `code` sobre los registros. Todos los índices son menores que
/// `registers.len()`.
pub(super) fn run(code: &[Ins], registers: &mut [Lanes]) {
    for &ins in code {
        let (dst, out) = match ins {
            Ins::Binary(op, dst, a, b) => (
                dst,
                binary(op, &registers[usize::from(a)], &registers[usize::from(b)]),
            ),
            Ins::Unary(op, dst, a, k) => (dst, unary(op, &registers[usize::from(a)], k)),
            Ins::Mod(dst, a, d) => {
                let by = d.value.wrapping_abs();
                let rest = |n: i32| n.wrapping_sub(d.quotient(n).wrapping_mul(by));
                (dst, map(&registers[usize::from(a)], rest))
            }
            Ins::Idiv(dst, a, d) => {
                let sign = d.value.signum();
                let quotient = |n: i32| d.quotient(n).wrapping_mul(sign);
                (dst, map(&registers[usize::from(a)], quotient))
            }
        };
        registers[usize::from(dst)] = out;
    }
}
