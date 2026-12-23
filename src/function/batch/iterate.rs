//! Núcleo general de iteración: el paso de un bucle enrollado, sea cual sea la
//! fórmula, como un programa de registros sobre carriles anchos.
//!
//! Cada registro guarda un `f64` por carril (los enteros caben exactos y los
//! booleanos son máscaras), y cada instrucción es una operación de
//! `Function::eval` sobre todos los carriles, en el mismo orden y sin fundir
//! sumas con productos: el resultado es el del intérprete bit a bit. Un carril
//! con un resultado no finito o un entero fuera de `i32` se entrega como
//! fallido y se recalcula punto a punto.
//!
//! El paso es determinista, así que si el estado se repite bit a bit la órbita
//! es periódica y solo queda el resto de la división por el periodo. Un punto
//! que cumple la condición de salida es el caso de periodo uno: su estado ya no
//! cambia. Los contadores (ranuras que solo se incrementan y nadie más lee) no
//! forman parte del estado: avanzan lo mismo en cada periodo. Si el paso lee el
//! número de vuelta, la ranura no es contador y no se salta nada que dependa
//! de él.

use super::compile::{IrNode, IrOp, Operand, Ty};
use crate::function::Op;

/// Carriles de un trabajador.
pub(super) const WIDTH: usize = 64;
/// Los carriles activos se redondean a múltiplos de este grupo.
const GROUP: usize = 8;
/// Pasos entre dos revisiones de los carriles.
const BLOCK_STEPS: u32 = 8;
/// Menor distancia entre dos instantáneas del estado.
const MIN_WINDOW: u32 = 16;
/// Instrucciones que como mucho tiene un paso.
const MAX_INSTS: usize = 1024;
/// Ranuras de estado que como mucho tiene un paso.
const MAX_SLOTS: usize = 32;

type Lane = [f64; WIDTH];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Code {
    Add,
    Sub,
    Mul,
    Div,
    Neg,
    Abs,
    Sqrt,
    Sin,
    Cos,
    Floor,
    Ceiling,
    Truncate,
    Round,
    Copy,
    Lt,
    Le,
    Eq,
    Ne,
    And,
    Or,
    Xor,
    Not,
    Select,
}

/// Qué hay que comprobar en el resultado de una instrucción.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    None,
    Finite,
    Int,
    /// Producto de números que quizá son enteros: ni no finito ni `-0.0`
    /// (entre enteros daría `0`).
    Product,
    /// Negación de uno de esos: ni no finito ni cero.
    Negation,
}

#[derive(Clone, Copy, Debug)]
struct Inst {
    code: Code,
    dest: usize,
    a: usize,
    b: usize,
    c: usize,
    guard: Option<usize>,
    check: Check,
}

/// Papel de una ranura del estado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    /// No cambia.
    Fixed,
    /// Decide la órbita: se compara entre vueltas.
    Core,
    /// Contador: nadie lo lee salvo para incrementarlo.
    Counter,
}

/// Paso de un bucle listo para ejecutar en carriles.
#[derive(Debug)]
pub(crate) struct Kernel {
    /// Las primeras registros son las ranuras del estado.
    roles: Vec<Role>,
    types: Vec<Ty>,
    consts: Vec<(usize, f64)>,
    code: Vec<Inst>,
    /// Registro con el valor nuevo de cada ranura que cambia; es propio de la
    /// ranura, así que se intercambia en vez de copiarse.
    next: Vec<(usize, usize)>,
    regs: usize,
}

/// Máscara de carril como `f64`: todos los bits a uno si `b`.
#[inline(always)]
fn mask(b: bool) -> f64 {
    f64::from_bits(u64::from(b).wrapping_neg())
}

fn children(op: &IrOp) -> [Option<Operand>; 3] {
    match *op {
        IrOp::Unary(_, a) => [Some(a), None, None],
        IrOp::Binary(_, a, b) => [Some(a), Some(b), None],
        IrOp::Select {
            cond,
            then_v,
            else_v,
        } => [Some(cond), Some(then_v), Some(else_v)],
        _ => [None; 3],
    }
}

/// Cómo depende un valor de una ranura candidata a contador.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dep {
    /// No depende.
    Free,
    /// Es la ranura más algo que no depende de ella.
    Shift,
    Other,
}

/// La ranura `slot` es un contador: entera, solo se incrementa y ningún otro
/// valor del paso depende de ella.
fn is_counter(nodes: &[IrNode], outputs: &[Operand], types: &[Ty], slot: u32) -> bool {
    if types[slot as usize] != Ty::Int {
        return false;
    }
    let mut deps: Vec<Dep> = Vec::with_capacity(nodes.len());
    for node in nodes {
        let of = |o: Operand| match o {
            Operand::Slot(i) if i == slot => Dep::Shift,
            Operand::Slot(_) => Dep::Free,
            Operand::Node(i) => deps[i as usize],
        };
        if node.guard.is_some_and(|g| of(g) != Dep::Free) {
            return false;
        }
        let dep = match node.op {
            IrOp::Binary(Op::Add, a, b) => match (of(a), of(b)) {
                (Dep::Free, Dep::Free) => Dep::Free,
                (Dep::Shift, Dep::Free) | (Dep::Free, Dep::Shift) => Dep::Shift,
                _ => Dep::Other,
            },
            IrOp::Binary(Op::Sub, a, b) => match (of(a), of(b)) {
                (Dep::Free, Dep::Free) => Dep::Free,
                (Dep::Shift, Dep::Free) => Dep::Shift,
                _ => Dep::Other,
            },
            IrOp::Select {
                cond,
                then_v,
                else_v,
            } => match (of(cond), of(then_v), of(else_v)) {
                (Dep::Free, Dep::Free, Dep::Free) => Dep::Free,
                (Dep::Free, Dep::Shift, Dep::Shift) => Dep::Shift,
                _ => Dep::Other,
            },
            ref op => {
                if children(op)
                    .into_iter()
                    .flatten()
                    .all(|o| of(o) == Dep::Free)
                {
                    Dep::Free
                } else {
                    Dep::Other
                }
            }
        };
        if dep == Dep::Other {
            return false;
        }
        deps.push(dep);
    }
    outputs.iter().enumerate().all(|(i, &out)| {
        let dep = match out {
            Operand::Slot(k) if k == slot => Dep::Shift,
            Operand::Slot(_) => Dep::Free,
            Operand::Node(n) => deps[n as usize],
        };
        dep == if i == slot as usize {
            Dep::Shift
        } else {
            Dep::Free
        }
    })
}

/// Operación de carril de un nodo, o `None` si el núcleo no la tiene.
fn lower_op(node: &IrNode, ty_of: impl Fn(Operand) -> Ty) -> Option<(Code, [Operand; 3])> {
    Some(match node.op {
        IrOp::Unary(op, a) => {
            let int = ty_of(a) == Ty::Int;
            let code = match op {
                Op::Neg => Code::Neg,
                Op::Abs => Code::Abs,
                Op::Sqrt => Code::Sqrt,
                Op::Sin => Code::Sin,
                Op::Cos => Code::Cos,
                Op::Floor | Op::Ceiling | Op::Truncate | Op::Round if int => Code::Copy,
                Op::Floor => Code::Floor,
                Op::Ceiling => Code::Ceiling,
                Op::Truncate => Code::Truncate,
                Op::Round => Code::Round,
                Op::Cvr => Code::Copy,
                Op::Not if ty_of(a) == Ty::Bool => Code::Not,
                _ => return None,
            };
            (code, [a, a, a])
        }
        IrOp::Binary(op, a, b) => {
            let bools = ty_of(a) == Ty::Bool && ty_of(b) == Ty::Bool;
            let code = match op {
                Op::Add => Code::Add,
                Op::Sub => Code::Sub,
                Op::Mul => Code::Mul,
                Op::Div => Code::Div,
                Op::Lt => Code::Lt,
                Op::Le => Code::Le,
                // Entre booleanos, iguales es «no distintos» en máscara.
                Op::Eq if bools => return None,
                Op::Ne if bools => Code::Xor,
                Op::Eq => Code::Eq,
                Op::Ne => Code::Ne,
                Op::And if bools => Code::And,
                Op::Or if bools => Code::Or,
                Op::Xor if bools => Code::Xor,
                _ => return None,
            };
            (code, [a, b, b])
        }
        IrOp::Select {
            cond,
            then_v,
            else_v,
        } => (Code::Select, [cond, then_v, else_v]),
        _ => return None,
    })
}

/// Nodos cuyo resultado hay que comprobar. Un no finito se propaga por suma,
/// resta, producto, negación y valor absoluto: si alguno de esos consume el
/// nodo bajo una guarda que cubre la suya, el error aparece en él (o más
/// allá, por inducción) y aquí no hace falta mirarlo.
fn sinks(nodes: &[IrNode]) -> Vec<bool> {
    let mut sink = vec![true; nodes.len()];
    for node in nodes {
        let passes = matches!(
            node.op,
            IrOp::Binary(Op::Add | Op::Sub | Op::Mul, _, _) | IrOp::Unary(Op::Neg | Op::Abs, _)
        ) && matches!(node.ty, Ty::Real | Ty::Num);
        for child in children(&node.op).into_iter().flatten() {
            if let Operand::Node(i) = child {
                let covers = node.guard.is_none() || node.guard == nodes[i as usize].guard;
                sink[i as usize] &= !(passes && covers);
            }
        }
    }
    sink
}

impl Kernel {
    /// Baja el paso (sin fundir) al núcleo, o `None` si usa algo que no tiene.
    /// `zero_unseen` dice que el programa no puede distinguir `-0.0` de `0`.
    pub(super) fn build(
        types: &[Ty],
        outputs: &[Operand],
        nodes: &[IrNode],
        zero_unseen: bool,
    ) -> Option<Self> {
        let slots = types.len();
        if slots == 0 || slots > MAX_SLOTS || outputs.len() != slots || nodes.len() > MAX_INSTS {
            return None;
        }
        let reg = |o: Operand| match o {
            Operand::Slot(i) => i as usize,
            Operand::Node(i) => slots + i as usize,
        };
        let ty_of = |o: Operand| match o {
            Operand::Slot(i) => types[i as usize],
            Operand::Node(i) => nodes[i as usize].ty,
        };
        let sink = sinks(nodes);
        let mut consts = Vec::new();
        let mut code = Vec::with_capacity(nodes.len());
        for (id, node) in nodes.iter().enumerate() {
            let dest = slots + id;
            match node.op {
                IrOp::ConstInt(v) => consts.push((dest, f64::from(v))),
                IrOp::ConstReal(v) => consts.push((dest, v)),
                IrOp::ConstBool(v) => consts.push((dest, mask(v))),
                _ => {
                    let (op, [a, b, c]) = lower_op(node, ty_of)?;
                    let check = match (node.ty, op) {
                        (Ty::Num, Code::Mul) if a != b && !zero_unseen => Check::Product,
                        (Ty::Num, Code::Neg) if !zero_unseen => Check::Negation,
                        (Ty::Int, _) if node.can_error => Check::Int,
                        (Ty::Real | Ty::Num, _) if node.can_error && sink[id] => Check::Finite,
                        _ => Check::None,
                    };
                    code.push(Inst {
                        code: op,
                        dest,
                        a: reg(a),
                        b: reg(b),
                        c: reg(c),
                        guard: node.guard.map(reg),
                        check,
                    });
                }
            }
        }
        let mut kernel = Kernel {
            roles: Vec::with_capacity(slots),
            types: types.to_vec(),
            consts,
            code,
            next: Vec::new(),
            regs: slots + nodes.len(),
        };
        for (i, &out) in outputs.iter().enumerate() {
            let slot = i as u32;
            let role = if out == Operand::Slot(slot) {
                Role::Fixed
            } else if is_counter(nodes, outputs, types, slot) {
                Role::Counter
            } else {
                Role::Core
            };
            kernel.roles.push(role);
            if role != Role::Fixed {
                kernel.add_next(i, reg(out));
            }
        }
        Some(kernel)
    }

    /// Da a la ranura `slot` un registro propio con su valor nuevo: si el de la
    /// salida es otra ranura, una constante o ya lo usa otra, se copia.
    fn add_next(&mut self, slot: usize, from: usize) {
        let shared = from < self.types.len()
            || self.consts.iter().any(|&(r, _)| r == from)
            || self.next.iter().any(|&(_, r)| r == from);
        let source = if shared {
            let dest = self.regs;
            self.regs += 1;
            self.code.push(Inst {
                code: Code::Copy,
                dest,
                a: from,
                b: from,
                c: from,
                guard: None,
                check: Check::None,
            });
            dest
        } else {
            from
        };
        self.next.push((slot, source));
    }

    /// El paso compara algo: tiene una condición, y su dibujo, bordes sin
    /// escala mínima.
    pub(super) fn has_condition(&self) -> bool {
        self.code
            .iter()
            .any(|i| matches!(i.code, Code::Lt | Code::Le | Code::Eq | Code::Ne))
    }

    #[cfg(test)]
    pub(super) fn role(&self, slot: usize) -> Role {
        self.roles[slot]
    }
}

/// Puntos que entran y salen del núcleo.
pub(super) trait Points {
    /// Siguiente punto que hay que iterar.
    fn next_point(&mut self) -> Option<usize>;
    /// Valor inicial de una ranura.
    fn load(&self, point: usize, slot: usize) -> f64;
    /// Valor final de una ranura.
    fn store(&mut self, point: usize, slot: usize, value: f64);
    /// El punto tiene que evaluarse uno a uno.
    fn fail(&mut self, point: usize);
}

/// Estado de los carriles.
struct Lanes {
    #[expect(
        clippy::vec_box,
        reason = "cada vuelta los intercambia: mover el puntero, no el carril"
    )]
    regs: Vec<Box<Lane>>,
    /// Instantánea de cada ranura que cambia.
    snap: Vec<Lane>,
    bad: Box<[u64; WIDTH]>,
    point: [usize; WIDTH],
    /// Vueltas dadas (o saltadas) y vueltas que quedan.
    done: [u32; WIDTH],
    left: [u32; WIDTH],
    /// Vuelta de la instantánea y vuelta en que se toma la siguiente.
    snap_at: [u32; WIDTH],
    next_snap: [u32; WIDTH],
    active: usize,
}

// Índices a pelo y no adaptadores: así el bucle se vectoriza también sin LTO.
#[inline(always)]
fn map(out: &mut Lane, a: &Lane, width: usize, f: impl Fn(f64) -> f64) {
    let mut k = 0;
    while k < width.min(WIDTH) {
        out[k] = f(a[k]);
        k += 1;
    }
}

#[inline(always)]
fn zip(out: &mut Lane, a: &Lane, b: &Lane, width: usize, f: impl Fn(f64, f64) -> f64) {
    let mut k = 0;
    while k < width.min(WIDTH) {
        out[k] = f(a[k], b[k]);
        k += 1;
    }
}

#[inline(always)]
fn bits(a: f64, b: f64, f: impl Fn(u64, u64) -> u64) -> f64 {
    f64::from_bits(f(a.to_bits(), b.to_bits()))
}

fn apply(inst: &Inst, regs: &mut [Box<Lane>], width: usize) {
    let (src, rest) = regs.split_at_mut(inst.dest);
    let out: &mut Lane = &mut rest[0];
    let (a, b) = (&*src[inst.a], &*src[inst.b]);
    match inst.code {
        Code::Add => zip(out, a, b, width, |x, y| x + y),
        Code::Sub => zip(out, a, b, width, |x, y| x - y),
        Code::Mul => zip(out, a, b, width, |x, y| x * y),
        Code::Div => zip(out, a, b, width, |x, y| x / y),
        Code::Neg => map(out, a, width, |x| -x),
        Code::Abs => map(out, a, width, f64::abs),
        Code::Sqrt => map(out, a, width, f64::sqrt),
        Code::Sin => map(out, a, width, |x| x.to_radians().sin()),
        Code::Cos => map(out, a, width, |x| x.to_radians().cos()),
        Code::Floor => map(out, a, width, f64::floor),
        Code::Ceiling => map(out, a, width, f64::ceil),
        Code::Truncate => map(out, a, width, f64::trunc),
        Code::Round => map(out, a, width, |x| {
            let low = x.floor();
            if x - low < 0.5 { low } else { low + 1.0 }
        }),
        Code::Copy => out[..width].copy_from_slice(&a[..width]),
        Code::Lt => zip(out, a, b, width, |x, y| mask(x < y)),
        Code::Le => zip(out, a, b, width, |x, y| mask(x <= y)),
        Code::Eq => zip(out, a, b, width, |x, y| mask(x == y)),
        Code::Ne => zip(out, a, b, width, |x, y| mask(x != y)),
        Code::And => zip(out, a, b, width, |x, y| bits(x, y, |p, q| p & q)),
        Code::Or => zip(out, a, b, width, |x, y| bits(x, y, |p, q| p | q)),
        Code::Xor => zip(out, a, b, width, |x, y| bits(x, y, |p, q| p ^ q)),
        Code::Not => map(out, a, width, |x| f64::from_bits(!x.to_bits())),
        Code::Select => select(out, a, b, &src[inst.c], width),
    }
}

fn select(out: &mut Lane, cond: &Lane, then_v: &Lane, else_v: &Lane, width: usize) {
    let mut k = 0;
    while k < width.min(WIDTH) {
        let m = cond[k].to_bits();
        out[k] = f64::from_bits((then_v[k].to_bits() & m) | (else_v[k].to_bits() & !m));
        k += 1;
    }
}

/// Marca los carriles cuyo resultado obliga a evaluar el punto uno a uno.
fn check(inst: &Inst, regs: &[Box<Lane>], bad: &mut [u64; WIDTH], width: usize) {
    let finite = |v: f64| v.abs() < f64::INFINITY;
    match inst.check {
        Check::None => {}
        Check::Finite => flag(inst, regs, bad, width, finite),
        Check::Int => flag(inst, regs, bad, width, |v| {
            v >= f64::from(i32::MIN) && v <= f64::from(i32::MAX)
        }),
        Check::Product => flag(inst, regs, bad, width, |v| {
            finite(v) && v.to_bits() != (-0.0f64).to_bits()
        }),
        Check::Negation => flag(inst, regs, bad, width, |v| finite(v) && v != 0.0),
    }
}

#[inline(always)]
fn flag(
    inst: &Inst,
    regs: &[Box<Lane>],
    bad: &mut [u64; WIDTH],
    width: usize,
    ok: impl Fn(f64) -> bool,
) {
    let out = &*regs[inst.dest];
    let failed = |v: f64| u64::from(!ok(v)).wrapping_neg();
    match inst.guard {
        None => {
            let mut k = 0;
            while k < width.min(WIDTH) {
                bad[k] |= failed(out[k]);
                k += 1;
            }
        }
        Some(g) => {
            let guard = &*regs[g];
            let mut k = 0;
            while k < width.min(WIDTH) {
                bad[k] |= failed(out[k]) & guard[k].to_bits();
                k += 1;
            }
        }
    }
}

impl Lanes {
    fn new(kernel: &Kernel) -> Self {
        let mut regs = vec![Box::new([0.0; WIDTH]); kernel.regs];
        for &(r, v) in &kernel.consts {
            regs[r].fill(v);
        }
        Self {
            regs,
            snap: vec![[0.0; WIDTH]; kernel.next.len()],
            bad: Box::new([0; WIDTH]),
            point: [0; WIDTH],
            done: [0; WIDTH],
            left: [0; WIDTH],
            snap_at: [0; WIDTH],
            next_snap: [0; WIDTH],
            active: 0,
        }
    }

    /// Llena los carriles libres con puntos nuevos.
    fn refill(&mut self, kernel: &Kernel, count: u32, points: &mut impl Points) {
        while self.active < WIDTH {
            let Some(point) = points.next_point() else {
                return;
            };
            let lane = self.active;
            let slots = self.regs.iter_mut().take(kernel.roles.len());
            for (slot, reg) in slots.enumerate() {
                reg[lane] = points.load(point, slot);
            }
            self.point[lane] = point;
            self.bad[lane] = 0;
            self.done[lane] = 0;
            self.left[lane] = count;
            self.take_snapshot(kernel, lane);
            self.active += 1;
        }
    }

    fn take_snapshot(&mut self, kernel: &Kernel, lane: usize) {
        for (snap, &(slot, _)) in self.snap.iter_mut().zip(&kernel.next) {
            snap[lane] = self.regs[slot][lane];
        }
        let done = self.done[lane];
        self.snap_at[lane] = done;
        self.next_snap[lane] = done.saturating_add((done / 4).max(MIN_WINDOW));
    }

    /// Da `steps` vueltas a los carriles activos. Al terminar, el registro de
    /// cada valor nuevo guarda el estado anterior a la última vuelta.
    fn run(&mut self, kernel: &Kernel, steps: u32) {
        let width = self.active.next_multiple_of(GROUP);
        for _ in 0..steps {
            for inst in &kernel.code {
                apply(inst, &mut self.regs, width);
                if inst.check != Check::None {
                    check(inst, &self.regs, &mut self.bad, width);
                }
            }
            for &(slot, next) in &kernel.next {
                self.regs.swap(slot, next);
            }
        }
        for lane in 0..self.active {
            self.done[lane] = self.done[lane].saturating_add(steps);
            self.left[lane] -= steps;
        }
    }

    /// Carriles cuyo estado es el de la vuelta anterior (`still`) o el de la
    /// instantánea (`again`).
    fn repeats(&self, kernel: &Kernel) -> ([bool; WIDTH], [bool; WIDTH]) {
        let mut still = [0u64; WIDTH];
        let mut again = [0u64; WIDTH];
        let width = self.active.next_multiple_of(GROUP);
        for (snap, &(slot, prev)) in self.snap.iter().zip(&kernel.next) {
            if kernel.roles[slot] != Role::Core {
                continue;
            }
            let (now, prev) = (&self.regs[slot], &self.regs[prev]);
            for k in 0..width {
                still[k] |= now[k].to_bits() ^ prev[k].to_bits();
                again[k] |= now[k].to_bits() ^ snap[k].to_bits();
            }
        }
        (still.map(|d| d == 0), again.map(|d| d == 0))
    }

    /// Salta `periods` repeticiones de un ciclo en el que cada contador avanzó
    /// desde `from` hasta su valor actual.
    fn skip(&mut self, kernel: &Kernel, lane: usize, periods: u32, still: bool) {
        for (snap, &(slot, prev)) in self.snap.iter().zip(&kernel.next) {
            if kernel.roles[slot] != Role::Counter {
                continue;
            }
            let now = self.regs[slot][lane];
            let from = if still {
                self.regs[prev][lane]
            } else {
                snap[lane]
            };
            let end = now + f64::from(periods) * (now - from);
            if !(end >= f64::from(i32::MIN) && end <= f64::from(i32::MAX)) {
                self.bad[lane] = u64::MAX;
            }
            self.regs[slot][lane] = end;
        }
    }

    /// Revisa un carril tras un bloque y dice si ha terminado.
    fn finished(&mut self, kernel: &Kernel, lane: usize, still: bool, again: bool) -> bool {
        if self.bad[lane] != 0 {
            return true;
        }
        let left = self.left[lane];
        if left == 0 {
            return true;
        }
        if still {
            self.skip(kernel, lane, left, true);
            self.left[lane] = 0;
            return true;
        }
        let period = self.done[lane] - self.snap_at[lane];
        if again && period > 0 && left >= period {
            self.skip(kernel, lane, left / period, false);
            self.left[lane] = left % period;
            self.take_snapshot(kernel, lane);
            // El resto es menor que el periodo: ya no se repite.
            self.next_snap[lane] = u32::MAX;
            return self.left[lane] == 0 || self.bad[lane] != 0;
        }
        if self.done[lane] >= self.next_snap[lane] {
            self.take_snapshot(kernel, lane);
        }
        false
    }

    /// Entrega el carril `lane` y lo ocupa con el último activo.
    fn retire(&mut self, kernel: &Kernel, lane: usize, points: &mut impl Points) {
        let point = self.point[lane];
        if self.bad[lane] != 0 {
            points.fail(point);
        } else {
            let slots = self.regs.iter().take(kernel.roles.len());
            for (slot, reg) in slots.enumerate() {
                points.store(point, slot, reg[lane]);
            }
        }
        self.active -= 1;
        let last = self.active;
        if lane == last {
            return;
        }
        for reg in self.regs.iter_mut().take(kernel.roles.len()) {
            reg[lane] = reg[last];
        }
        for snap in &mut self.snap {
            snap[lane] = snap[last];
        }
        self.bad[lane] = self.bad[last];
        self.point[lane] = self.point[last];
        self.done[lane] = self.done[last];
        self.left[lane] = self.left[last];
        self.snap_at[lane] = self.snap_at[last];
        self.next_snap[lane] = self.next_snap[last];
    }
}

/// Da `count` vueltas del paso a todos los puntos.
pub(super) fn run(kernel: &Kernel, count: u32, points: &mut impl Points) {
    let mut lanes = Lanes::new(kernel);
    loop {
        lanes.refill(kernel, count, points);
        if lanes.active == 0 {
            return;
        }
        let shortest = lanes.left[..lanes.active].iter().copied().min();
        let steps = shortest.unwrap_or(0).min(BLOCK_STEPS);
        if steps > 0 {
            lanes.run(kernel, steps);
        }
        let (still, again) = if steps > 0 {
            lanes.repeats(kernel)
        } else {
            ([false; WIDTH], [false; WIDTH])
        };
        // De atrás adelante: al retirar un carril solo se mueven los ya vistos.
        for lane in (0..lanes.active).rev() {
            if lanes.finished(kernel, lane, still[lane], again[lane]) {
                lanes.retire(kernel, lane, points);
            }
        }
    }
}
