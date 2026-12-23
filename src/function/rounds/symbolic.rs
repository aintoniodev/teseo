//! Ejecución simbólica de un programa en busca de rondas modulares.

use super::super::{Instr, Op, STACK_CAP, Value};
use super::LIMIT;

/// `lin·átomo + sq·átomo²`, con un átomo (un valor ya calculado).
#[derive(Clone, Copy, Debug)]
struct Term {
    atom: u32,
    lin: i64,
    sq: i64,
}

/// Entero `k` más dos términos como mucho, de átomos distintos y con
/// coeficientes no negativos.
#[derive(Clone, Copy, Debug)]
struct Poly {
    terms: [Option<Term>; 2],
    k: i64,
}

impl Poly {
    fn constant(k: i64) -> Self {
        Self {
            terms: [None; 2],
            k,
        }
    }

    fn atom(atom: u32) -> Self {
        let term = Term {
            atom,
            lin: 1,
            sq: 0,
        };
        Self {
            terms: [Some(term), None],
            k: 0,
        }
    }

    fn as_constant(self) -> Option<i64> {
        self.terms[0].is_none().then_some(self.k)
    }

    fn as_atom(self) -> Option<u32> {
        match self.terms {
            [Some(t), None] if self.k == 0 && t.lin == 1 && t.sq == 0 => Some(t.atom),
            _ => None,
        }
    }

    fn sum(self, other: Self) -> Option<Self> {
        let mut out = self;
        out.k = self.k.checked_add(other.k)?;
        for term in other.terms.into_iter().flatten() {
            let slot = out
                .terms
                .iter_mut()
                .find(|s| s.is_none_or(|t| t.atom == term.atom))?;
            *slot = Some(match *slot {
                None => term,
                Some(t) => Term {
                    atom: t.atom,
                    lin: t.lin.checked_add(term.lin)?,
                    sq: t.sq.checked_add(term.sq)?,
                },
            });
        }
        Some(out)
    }

    /// Producto por una constante no negativa.
    fn scaled(self, factor: i64) -> Option<Self> {
        if factor == 0 {
            return Some(Self::constant(0));
        }
        if factor < 0 && self.terms[0].is_some() {
            return None;
        }
        let mut out = Self::constant(self.k.checked_mul(factor)?);
        for (slot, term) in out.terms.iter_mut().zip(self.terms) {
            if let Some(t) = term {
                *slot = Some(Term {
                    atom: t.atom,
                    lin: t.lin.checked_mul(factor)?,
                    sq: t.sq.checked_mul(factor)?,
                });
            }
        }
        Some(out)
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
    /// `xor` u `or` de dos valores, a falta del resto que cierra la ronda.
    Mixed(Mix, Poly, Poly),
}

/// Cómo se mezcla `x` con la función de `y`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mix {
    Add,
    Xor,
    Or,
}

/// Cómo se recorta la mezcla. Los dividendos no son negativos, así que un
/// `mod` por una potencia de dos es una máscara.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rest {
    /// Módulo que no es potencia de dos.
    Modulo(i64),
    /// `and` con una constante cualquiera.
    Mask(i64),
}

impl Rest {
    /// Mayor valor que puede dar.
    pub(super) fn max(self) -> i64 {
        match self {
            Self::Modulo(m) => m - 1,
            Self::Mask(mask) => mask,
        }
    }
}

/// Qué va en cada hueco de la pila tras las rondas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Exit {
    /// El penúltimo resultado.
    First,
    /// El último resultado.
    Second,
    Constant(i32),
}

/// Ronda reconocida: `(x, y) → (y, resto(mezcla(x, a·y² + c·y + k)))`.
pub(super) struct Round {
    pub(super) x: u32,
    pub(super) y: u32,
    pub(super) a: i64,
    pub(super) c: i64,
    pub(super) k: i64,
    pub(super) mix: Mix,
    pub(super) rest: Rest,
}

/// Ejecución simbólica del programa. `None` en un paso significa que la
/// instrucción no se entiende: ahí acaba el tramo.
pub(super) struct Machine {
    stack: Vec<Sym>,
    /// Máximo de cada átomo; el mínimo es cero.
    max: Vec<i64>,
    /// Átomo de cada entrada ya convertida con `cvi`.
    pub(super) inputs: [Option<u32>; 2],
    limits: [i64; 2],
    pub(super) rounds: Vec<Round>,
}

impl Machine {
    /// Las dos entradas reales en la pila y sus máximos enteros.
    pub(super) fn new(limits: [i64; 2]) -> Self {
        Self {
            stack: vec![Sym::Input(0), Sym::Input(1)],
            max: Vec::new(),
            inputs: [None; 2],
            limits,
            rounds: Vec::new(),
        }
    }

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
        let mut top = p.k.checked_abs()?;
        for t in p.terms.into_iter().flatten() {
            let max = self.max[t.atom as usize];
            let square = t.sq.checked_mul(max.checked_mul(max)?)?;
            top = top.checked_add(t.lin.checked_mul(max)?.checked_add(square)?)?;
        }
        if top >= LIMIT {
            return None;
        }
        self.stack.push(Sym::Int(p));
        Some(())
    }

    fn truncate(&mut self, v: Sym) -> Option<()> {
        match v {
            Sym::Int(p) => self.push_poly(p),
            Sym::Mixed(..) => None,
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
            b = Poly::constant(b.as_constant()?.checked_neg()?);
        }
        self.push_poly(a.sum(b)?)
    }

    /// Producto por una constante o el cuadrado de un átomo.
    fn mul(&mut self) -> Option<()> {
        let b = self.pop_int()?;
        let a = self.pop_int()?;
        if let Some(factor) = a.as_constant() {
            return self.push_poly(b.scaled(factor)?);
        }
        if let Some(factor) = b.as_constant() {
            return self.push_poly(a.scaled(factor)?);
        }
        let atom = a.as_atom()?;
        if b.as_atom() != Some(atom) {
            return None;
        }
        let term = Term {
            atom,
            lin: 0,
            sq: 1,
        };
        self.push_poly(Poly {
            terms: [Some(term), None],
            k: 0,
        })
    }

    /// `mod`: solo cierra una ronda.
    fn modulo(&mut self) -> Option<()> {
        let m = self.pop_int()?.as_constant()?;
        if m < 2 {
            return None;
        }
        let rest = if m.count_ones() == 1 {
            Rest::Mask(m - 1)
        } else {
            Rest::Modulo(m)
        };
        let value = self.pop()?;
        self.close(value, rest)
    }

    /// `and` con una constante, a cualquiera de los dos lados.
    fn mask(&mut self) -> Option<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        let constant = |v: Sym| match v {
            Sym::Int(p) => p.as_constant(),
            _ => None,
        };
        let (value, mask) = match (constant(a), constant(b)) {
            (_, Some(mask)) => (a, mask),
            (Some(mask), None) => (b, mask),
            (None, None) => return None,
        };
        if !(0..LIMIT).contains(&mask) {
            return None;
        }
        self.close(value, Rest::Mask(mask))
    }

    /// `xor` y `or`: los dos operandos ya están acotados por 2^24, y el
    /// resultado también.
    fn mix(&mut self, mix: Mix) -> Option<()> {
        let b = self.pop_int()?;
        let a = self.pop_int()?;
        self.stack.push(Sym::Mixed(mix, a, b));
        Some(())
    }

    /// Desplazamiento a la izquierda por una constante: un producto.
    fn shift(&mut self) -> Option<()> {
        let places = self.pop_int()?.as_constant()?;
        let value = self.pop_int()?;
        if !(0..24).contains(&places) {
            return None;
        }
        self.push_poly(value.scaled(1 << places)?)
    }

    /// Cierra una ronda que encadena con la anterior. Con `k` negativa el
    /// dividendo podría serlo y el resto de PostScript también.
    fn close(&mut self, value: Sym, rest: Rest) -> Option<()> {
        // Los dos operandos como `x` más la función de `y`.
        let (mix, first, second, k) = match value {
            Sym::Int(p) => {
                let [Some(first), Some(second)] = p.terms else {
                    return None;
                };
                (Mix::Add, first, second, p.k)
            }
            Sym::Mixed(mix, a, b) => {
                let ([Some(first), None], [Some(second), None]) = (a.terms, b.terms) else {
                    return None;
                };
                // La constante solo puede ir del lado de `y`.
                let plain = |p: Poly, t: Term| p.k == 0 && t.lin == 1 && t.sq == 0;
                match (plain(a, first), plain(b, second)) {
                    (true, _) => (mix, first, second, b.k),
                    (false, true) => (mix, second, first, a.k),
                    (false, false) => return None,
                }
            }
            _ => return None,
        };
        if k < 0 {
            return None;
        }
        let (x, y) = self.order(first, second, mix, k)?;
        // Los coeficientes de un átomo que solo vale cero no los acota nadie.
        if x.lin != 1 || x.sq != 0 || y.lin >= LIMIT || y.sq >= LIMIT {
            return None;
        }
        self.max.push(rest.max());
        self.rounds.push(Round {
            x: x.atom,
            y: y.atom,
            a: y.sq,
            c: y.lin,
            k,
            mix,
            rest,
        });
        self.push_poly(Poly::atom(self.max.len() as u32 - 1))
    }

    /// Cuál de los dos términos es `x` y cuál `y`.
    fn order(&mut self, first: Term, second: Term, mix: Mix, k: i64) -> Option<(Term, Term)> {
        let plain = |t: &Term| t.lin == 1 && t.sq == 0;
        let symmetric = mix == Mix::Add || k == 0;
        if self.rounds.is_empty() {
            // Con `xor` y constante, el que la lleva es `y` y ya viene segundo.
            return Some(if plain(&first) || !symmetric {
                (first, second)
            } else {
                (second, first)
            });
        }
        let new = self.max.len() as u32 - 1;
        let (x, y) = if second.atom == new || !symmetric {
            (first, second)
        } else {
            (second, first)
        };
        self.chain(x.atom, y.atom, new)?;
        Some((x, y))
    }

    /// Comprueba que una ronda sobre `(x, y)` sigue a las anteriores. En
    /// `x + y + k` no se sabe cuál es cuál hasta ver la siguiente.
    fn chain(&mut self, x: u32, y: u32, new: u32) -> Option<()> {
        let only = self.rounds.len() == 1;
        let last = self.rounds.last_mut()?;
        let symmetric = last.mix == Mix::Add || last.k == 0;
        if only && symmetric && x == last.x && (last.a, last.c) == (0, 1) {
            std::mem::swap(&mut last.x, &mut last.y);
        }
        (x == last.y && y == new).then_some(())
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
                    Sym::Mixed(..) => return None,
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
            Op::And => self.mask(),
            Op::Xor => self.mix(Mix::Xor),
            Op::Or => self.mix(Mix::Or),
            Op::Bitshift => self.shift(),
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

    pub(super) fn step(&mut self, instr: Instr) -> Option<()> {
        match instr {
            Instr::Push(Value::Int(v)) => self.push_poly(Poly::constant(i64::from(v))),
            Instr::Op(op) => self.operator(op),
            _ => None,
        }?;
        (self.stack.len() <= STACK_CAP).then_some(())
    }

    /// La pila como entrada del resto del programa, si solo tiene constantes
    /// y los dos valores de la última ronda.
    pub(super) fn exit(&self) -> Option<Vec<Exit>> {
        let new = self.max.len() as u32 - 1;
        let older = self.rounds.last()?.y;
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
