//! Mandelbrot con trampas: un tramo de pasos puros y otro en el que cada paso
//! va precedido de `si sin(a·zx)·sin(b·zy) > u entonces zx = r` (grados).
//!
//! El cuerpo con trampa se reconoce por la semántica de su plantilla y se
//! ejecuta, junto con el tramo puro que lo precede, como un único bucle con
//! los contadores fuera del estado. La órbita `(zx, zy)` es determinista: si
//! se repite bit a bit (Brent, sin tolerancia), se repiten también las
//! trampas ya comprobadas y solo queda el resto de la división por el periodo.

use crate::function::Op;

use super::compile::{FixedMeta, IrOp, Operand, OuterOp, Template, match_template_mandelbrot};
use super::trap_cycle::{Cycle, find_cycle, fixed_point_cycle};

/// Carriles que avanzan a la vez.
const WIDTH: usize = 8;
/// Pasos por carril entre dos comprobaciones de disco y ciclo.
const BLOCK_STEPS: u32 = 32;
/// Margen en grados bajo el arcoseno del umbral: mucho mayor que el error de
/// redondeo del seno y de la reducción del ángulo para `|a| < ANGLE_LIMIT`.
const MARGIN_DEGREES: f64 = 0.5;
/// Ángulo a partir del cual no se usa la cota y se calcula el seno.
const ANGLE_LIMIT: f64 = 1.0e9;
/// Cota del estado tras un paso: con `|z| < 2` antes del paso y `c` y `z` de
/// entrada acotados por `STATE_LIMIT / 4`, `|z|` después no pasa de ella.
const STATE_LIMIT: f64 = 16.0;

/// Trampa de un paso.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Trap {
    pub(super) factor_x: f64,
    pub(super) factor_y: f64,
    pub(super) threshold: f64,
    target: f64,
    /// `factor / 180`: ángulo en medias vueltas por unidad de estado.
    unit_x: f64,
    unit_y: f64,
    /// Si la parte fraccionaria de las medias vueltas (en `[-0,5, 0,5]`)
    /// queda por debajo en valor absoluto, el seno no llega al umbral y el
    /// producto tampoco. Cero: no se descarta nada y se calcula el seno.
    safe_turns: f64,
}

/// Tramo puro seguido del tramo con trampa.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TrapPlan {
    plain: u32,
    trapped: u32,
    trap: Trap,
    /// Nada de lo que se ve depende de `zx` ni `zy` al final: basta con que
    /// el contador sea exacto (ver `trap_cycle`).
    state_dead: bool,
}

impl TrapPlan {
    /// Vueltas de los dos tramos.
    pub(super) fn laps(&self) -> u32 {
        self.plain.saturating_add(self.trapped)
    }
}

fn constant(template: &Template, op: Operand) -> Option<f64> {
    let Operand::Node(id) = op else {
        return None;
    };
    match template.nodes[id as usize].op {
        IrOp::ConstReal(v) => Some(v),
        IrOp::ConstInt(v) => Some(f64::from(v)),
        _ => None,
    }
}

/// Operación de un nodo sin guarda (la trampa se evalúa siempre).
fn plain_op(template: &Template, op: Operand) -> Option<&IrOp> {
    let Operand::Node(id) = op else {
        return None;
    };
    let node = &template.nodes[id as usize];
    node.guard.is_none().then_some(&node.op)
}

/// `sin(slot · factor)`, en cualquier orden del producto.
fn sine_of(template: &Template, op: Operand, slot: u32) -> Option<f64> {
    let IrOp::Unary(Op::Sin, arg) = plain_op(template, op)? else {
        return None;
    };
    let IrOp::Binary(Op::Mul, a, b) = *plain_op(template, *arg)? else {
        return None;
    };
    let factor = match (a, b) {
        (Operand::Slot(k), other) | (other, Operand::Slot(k)) if k == slot => {
            constant(template, other)?
        }
        _ => return None,
    };
    factor.is_finite().then_some(factor)
}

fn match_condition(template: &Template, op: Operand, target: f64) -> Option<Trap> {
    let (threshold, product) = match *plain_op(template, op)? {
        IrOp::Binary(Op::Lt, a, b) => (a, b),
        IrOp::Binary(Op::Gt, a, b) => (b, a),
        _ => return None,
    };
    let threshold = constant(template, threshold)?;
    let IrOp::Binary(Op::Mul, a, b) = *plain_op(template, product)? else {
        return None;
    };
    let (factor_x, factor_y) = match (sine_of(template, a, 3), sine_of(template, b, 4)) {
        (Some(x), Some(y)) => (x, y),
        _ => (sine_of(template, b, 3)?, sine_of(template, a, 4)?),
    };
    // Con ángulos enormes la reducción pierde precisión: no se descarta nada.
    let small = factor_x.abs().max(factor_y.abs()) * STATE_LIMIT < ANGLE_LIMIT;
    let safe_angle = if threshold > 0.0 && threshold < 1.0 && small {
        threshold.asin().to_degrees() - MARGIN_DEGREES
    } else {
        0.0
    };
    Some(Trap {
        factor_x,
        factor_y,
        threshold,
        target,
        unit_x: factor_x / 180.0,
        unit_y: factor_y / 180.0,
        safe_turns: safe_angle / 180.0,
    })
}

fn remap(op: &mut Operand, from: Operand) {
    if *op == from {
        *op = Operand::Slot(3);
    }
}

fn remap_node(op: &mut IrOp, from: Operand) {
    match op {
        IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) => {}
        IrOp::Unary(_, a) => remap(a, from),
        IrOp::Binary(_, a, b) => {
            remap(a, from);
            remap(b, from);
        }
        IrOp::Select {
            cond,
            then_v,
            else_v,
        } => {
            for o in [cond, then_v, else_v] {
                remap(o, from);
            }
        }
        // La plantilla llega sin fundir.
        IrOp::Fused { .. } | IrOp::Fused3 { .. } => {}
    }
}

/// Marca como incapaces de fallar los nodos de la trampa: con estado finito,
/// un producto y un seno no dan error.
fn silence(template: &mut Template, op: Operand) {
    let Operand::Node(id) = op else {
        return;
    };
    let node = &mut template.nodes[id as usize];
    node.can_error = false;
    match node.op {
        IrOp::Unary(_, a) => silence(template, a),
        IrOp::Binary(_, a, b) => {
            silence(template, a);
            silence(template, b);
        }
        _ => {}
    }
}

/// Reconoce en una plantilla sin fundir `trampa; paso`: si al sustituir la
/// `zx` atrapada por la `zx` de entrada queda el paso de Mandelbrot exacto.
pub(super) fn match_body(template: &Template) -> Option<Trap> {
    let &Operand::Node(out_x) = template.outputs.get(3)? else {
        return None;
    };
    let IrOp::Select {
        else_v: trapped, ..
    } = template.nodes[out_x as usize].op
    else {
        return None;
    };
    let IrOp::Select {
        cond: test,
        then_v: target,
        else_v: Operand::Slot(3),
    } = *plain_op(template, trapped)?
    else {
        return None;
    };
    // Con `|r| >= 2` el paso que cae en la trampa no vuelve a iterar.
    let target = constant(template, target)?;
    if !(target.is_finite() && target.abs() >= 2.0) {
        return None;
    }
    let trap = match_condition(template, test, target)?;

    let mut step = template.clone();
    silence(&mut step, test);
    for node in &mut step.nodes {
        remap_node(&mut node.op, trapped);
    }
    for out in &mut step.outputs {
        remap(out, trapped);
    }
    let mut continue_outs = vec![Operand::Slot(0), Operand::Slot(1)];
    let mut cond = None;
    for slot in 2..5 {
        let &Operand::Node(id) = step.outputs.get(slot)? else {
            return None;
        };
        let IrOp::Select {
            cond: c, then_v, ..
        } = step.nodes[id as usize].op
        else {
            return None;
        };
        cond = Some(c);
        continue_outs.push(then_v);
    }
    let fixed = FixedMeta {
        cond: cond?,
        continue_outs,
    };
    match_template_mandelbrot(&step, &fixed).then_some(trap)
}

/// Sustituye cada bucle con trampa (y el bucle puro que lo alimenta) por un
/// único `OuterOp::Trapped`.
pub(super) fn fuse_loops(ops: &mut Vec<OuterOp>) {
    let mut out: Vec<OuterOp> = Vec::with_capacity(ops.len());
    for op in ops.drain(..) {
        let OuterOp::Loop {
            dest,
            input_vars,
            body,
        } = &op
        else {
            out.push(op);
            continue;
        };
        let Some(trap) = body.trap else {
            out.push(op);
            continue;
        };
        let (dest, trapped) = (*dest, body.count);
        let mut input_vars = input_vars.clone();
        let mut plain = 0;
        if let Some(OuterOp::Loop {
            dest: first,
            input_vars: first_inputs,
            body: first_body,
        }) = out.last()
            && first_body.mandelbrot
            && input_vars.iter().copied().eq(*first..*first + 5)
        {
            plain = first_body.count;
            input_vars.clone_from(first_inputs);
            out.pop();
        }
        out.push(OuterOp::Trapped {
            dest,
            input_vars,
            plan: TrapPlan {
                plain,
                trapped,
                trap,
                state_dead: false,
            },
        });
    }
    *ops = out;
}

/// Marca los planes cuyas `zx`, `zy` finales no llegan a ninguna salida y
/// solo alimentan operaciones que no fallan con valores acotados.
pub(super) fn mark_dead_state(ops: &mut [OuterOp], vars: usize, output_vars: &[u32]) {
    for index in 0..ops.len() {
        let OuterOp::Trapped { dest, .. } = ops[index] else {
            continue;
        };
        let dead = state_is_dead(&ops[index + 1..], vars, output_vars, dest as usize);
        if let OuterOp::Trapped { plan, .. } = &mut ops[index] {
            plan.state_dead = dead;
        }
    }
}

fn state_is_dead(later: &[OuterOp], vars: usize, output_vars: &[u32], dest: usize) -> bool {
    let mut tainted = vec![false; vars];
    tainted[dest + 3] = true;
    tainted[dest + 4] = true;
    for op in later {
        let OuterOp::Node { dest, op, guard } = op else {
            return false;
        };
        let used = |o: &Operand| matches!(o, Operand::Node(v) if tainted[*v as usize]);
        let safe = |o: &Op| {
            matches!(
                o,
                Op::Sin | Op::Cos | Op::Add | Op::Sub | Op::Mul | Op::Lt | Op::Gt
            )
        };
        let (touched, harmless) = match op {
            IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) => (false, true),
            IrOp::Unary(o, a) => (used(a), safe(o)),
            IrOp::Binary(o, a, b) => (used(a) || used(b), safe(o)),
            IrOp::Fused {
                outer,
                inner,
                inner_a,
                inner_b,
                other,
                ..
            } => (
                used(inner_a) || used(inner_b) || used(other),
                safe(outer) && safe(inner),
            ),
            IrOp::Fused3 {
                outer,
                mid,
                inner,
                x,
                y,
                mid_other,
                outer_other,
            } => (
                used(x) || used(y) || used(mid_other) || used(outer_other),
                safe(outer) && safe(mid) && safe(inner),
            ),
            IrOp::Select {
                cond,
                then_v,
                else_v,
            } => (used(cond) || used(then_v) || used(else_v), true),
        };
        let guarded = guard.as_ref().is_some_and(used);
        if (touched || guarded) && !harmless {
            return false;
        }
        tainted[*dest as usize] = touched || guarded;
    }
    !output_vars.iter().any(|&v| tainted[v as usize])
}

/// Estado de entrada o de salida de un punto.
#[derive(Clone, Copy, Debug)]
pub(crate) struct State {
    pub cx: f64,
    pub cy: f64,
    pub n: i32,
    pub zx: f64,
    pub zy: f64,
}

impl Trap {
    #[inline]
    fn may_fire(&self, zx: f64, zy: f64) -> bool {
        let far = |turns: f64| (turns - turns.round_ties_even()).abs() >= self.safe_turns;
        far(zx * self.unit_x) & far(zy * self.unit_y)
    }

    /// La misma cuenta que el camino general, bit a bit.
    fn fires(&self, zx: f64, zy: f64) -> bool {
        let sx = (zx * self.factor_x).to_radians().sin();
        let sy = (zy * self.factor_y).to_radians().sin();
        self.threshold < sx * sy
    }
}

/// Carriles en estructura de vectores: el bloque de pasos se autovectoriza.
struct Lanes {
    zx: [f64; WIDTH],
    zy: [f64; WIDTH],
    cx: [f64; WIDTH],
    cy: [f64; WIDTH],
    /// Estado guardado para Brent y pasos dados desde que se guardó.
    saved_x: [f64; WIDTH],
    saved_y: [f64; WIDTH],
    since: [u32; WIDTH],
    power: [u32; WIDTH],
    left: [u32; WIDTH],
    n: [i32; WIDTH],
    in_trap: [bool; WIDTH],
    /// Ciclo atractor certificado, si se ha encontrado, y bloques que lleva
    /// el carril desde que se cargó.
    cycle: [Option<Cycle>; WIDTH],
    blocks: [u32; WIDTH],
    point: [usize; WIDTH],
    /// Todo unos en los carriles con punto y ceros en los vacíos.
    live: [u64; WIDTH],
}

impl Lanes {
    fn new() -> Self {
        Self {
            zx: [0.0; WIDTH],
            zy: [0.0; WIDTH],
            cx: [0.0; WIDTH],
            cy: [0.0; WIDTH],
            saved_x: [f64::NAN; WIDTH],
            saved_y: [f64::NAN; WIDTH],
            since: [0; WIDTH],
            power: [1; WIDTH],
            left: [0; WIDTH],
            n: [0; WIDTH],
            in_trap: [false; WIDTH],
            cycle: [None; WIDTH],
            blocks: [0; WIDTH],
            point: [0; WIDTH],
            live: [0; WIDTH],
        }
    }

    fn restart_search(&mut self, l: usize) {
        (self.saved_x[l], self.saved_y[l]) = (self.zx[l], self.zy[l]);
        self.since[l] = 0;
        self.power[l] = 1;
    }

    /// `trapping`: el punto viene de la primera pasada y empieza el tramo
    /// con trampa.
    fn load(&mut self, l: usize, point: usize, s: State, plan: &TrapPlan, trapping: bool) {
        self.point[l] = point;
        self.live[l] = u64::MAX;
        (self.cx[l], self.cy[l], self.n[l]) = (s.cx, s.cy, s.n);
        (self.zx[l], self.zy[l]) = (s.zx, s.zy);
        self.in_trap[l] = trapping;
        (self.cycle[l], self.blocks[l]) = (None, 0);
        self.left[l] = if trapping { plan.trapped } else { plan.plain };
        self.restart_search(l);
    }

    fn state(&self, l: usize) -> State {
        State {
            cx: self.cx[l],
            cy: self.cy[l],
            n: self.n[l],
            zx: self.zx[l],
            zy: self.zy[l],
        }
    }

    /// Pasos del próximo bloque: los de los carriles vivos con menos por
    /// dar, sin pasar de `BLOCK_STEPS`. Así ningún carril necesita máscara
    /// de límite en el bucle de pasos.
    fn block_steps(&self) -> u32 {
        (0..WIDTH)
            .filter(|&l| self.live[l] != 0)
            .map(|l| self.left[l])
            .fold(BLOCK_STEPS, u32::min)
    }

    /// `steps` pasos por carril vivo. Un carril que escapa o cae en la
    /// trampa queda quieto. Devuelve los pasos dados por cada carril y los
    /// carriles cuyo estado final repite el guardado.
    ///
    /// Contadores y máscaras van en 64 bits, como el estado, para que el
    /// bucle se autovectorice.
    #[inline]
    fn block<const TRAPPING: bool>(
        &mut self,
        trap: &Trap,
        steps: u32,
    ) -> ([u64; WIDTH], [bool; WIDTH]) {
        let (mut zx, mut zy) = (self.zx, self.zy);
        let (cx, cy) = (self.cx, self.cy);
        let mut alive = self.live;
        let mut done = [0u64; WIDTH];
        for _ in 0..steps {
            if TRAPPING {
                let mut suspect = [0u64; WIDTH];
                let mut any = 0u64;
                for l in 0..WIDTH {
                    suspect[l] = alive[l] & mask(trap.may_fire(zx[l], zy[l]));
                    any |= suspect[l];
                }
                if any != 0 {
                    for l in 0..WIDTH {
                        // Con `zx = r` el paso siguiente ya no itera.
                        if suspect[l] != 0 && trap.fires(zx[l], zy[l]) {
                            zx[l] = trap.target;
                        }
                    }
                }
            }
            for l in 0..WIDTH {
                let (x2, y2) = (zx[l] * zx[l], zy[l] * zy[l]);
                let next_x = (x2 - y2) + cx[l];
                let next_y = (zx[l] * zy[l]) * 2.0 + cy[l];
                let go = alive[l] & mask(x2 + y2 < 4.0);
                zx[l] = select(go, next_x, zx[l]);
                zy[l] = select(go, next_y, zy[l]);
                done[l] = done[l].wrapping_sub(go);
                alive[l] = go;
            }
        }
        self.zx = zx;
        self.zy = zy;
        // `go` vale todo unos (-1) en cada paso dado.
        let repeat = std::array::from_fn(|l| {
            self.live[l] != 0
                && zx[l].to_bits() == self.saved_x[l].to_bits()
                && zy[l].to_bits() == self.saved_y[l].to_bits()
        });
        (done, repeat)
    }

    /// Cierra un bloque del carril `l` y dice cómo sigue su punto.
    fn settle(&mut self, l: usize, done: u32, steps: u32, repeat: bool, plan: &TrapPlan) -> Next {
        // Paró antes de lo que podía: escapó o cayó en la trampa.
        let stopped = done < steps;
        self.n[l] += done as i32;
        self.left[l] -= done;
        if !stopped {
            if let Some(next) = self.enter_cycle(l, plan) {
                return next;
            }
            self.search_cycle(l, done, repeat);
            if self.left[l] != 0 {
                return Next::Running;
            }
        }
        // Escapada o agotado el tramo: el estado queda quieto en lo que resta.
        if self.in_trap[l] {
            Next::Finished
        } else {
            Next::Trapping
        }
    }

    /// Carga en el carril `l` el siguiente punto que no se cierre nada más
    /// cargarlo. Sin más puntos, el carril queda vacío y no vuelve a avanzar.
    fn refill(
        &mut self,
        l: usize,
        plan: &TrapPlan,
        trapping: bool,
        next: &mut impl FnMut() -> Option<(usize, State)>,
        out: &mut impl FnMut(usize, State, Next),
    ) -> bool {
        while let Some((point, s)) = next() {
            self.load(l, point, s, plan, trapping);
            match self.finish_at_start(l, plan) {
                Some(outcome) => out(point, self.state(l), outcome),
                None => return true,
            }
        }
        (self.left[l], self.live[l]) = (0, 0);
        false
    }

    /// Tras cargar un punto: si el punto fijo atractor ya lo decide, lo cierra
    /// sin dar ningún paso.
    fn finish_at_start(&mut self, l: usize, plan: &TrapPlan) -> Option<Next> {
        self.certify(l, plan);
        let cycle = self.cycle[l]?;
        if self.in_trap[l] {
            return self.finish_inside(l, &cycle, plan);
        }
        self.will_enter(l, &cycle)
            .then(|| self.finish_plain(l, &cycle, plan))
    }

    /// Calendario de los intentos de certificar el ciclo del carril: el punto
    /// fijo al llegar y, si no sirve, los ciclos de más periodo cuando la
    /// órbita ya se ha acercado a ellos.
    fn certify(&mut self, l: usize, plan: &TrapPlan) {
        if !plan.certifiable() {
            return;
        }
        let blocks = self.blocks[l];
        let (cx, cy) = (self.cx[l], self.cy[l]);
        match blocks {
            0 => self.cycle[l] = fixed_point_cycle(&plan.trap, cx, cy),
            4 | 10 | 24 if self.cycle[l].is_none() => {
                self.cycle[l] = find_cycle(&plan.trap, cx, cy, (self.zx[l], self.zy[l]));
            }
            _ => {}
        }
    }

    /// Si la órbita del carril, que está en el tramo puro, acabará dentro del
    /// disco del punto fijo cuando termine el tramo.
    fn will_enter(&self, l: usize, cycle: &Cycle) -> bool {
        let (x, y) = cycle.center(0);
        let distance = ((self.zx[l] - x).powi(2) + (self.zy[l] - y).powi(2)).sqrt();
        cycle.reaches_disk(distance, self.left[l])
    }

    /// Cierra un punto cuya órbita llegará al disco al acabar el tramo puro:
    /// ahí la trampa salta en el primer paso o no salta nunca.
    fn finish_plain(&mut self, l: usize, cycle: &Cycle, plan: &TrapPlan) -> Next {
        self.n[l] += self.left[l] as i32;
        self.left[l] = 0;
        if cycle.steps_to_fire(0).is_none() {
            self.n[l] += plan.trapped as i32;
        }
        (self.zx[l], self.zy[l]) = cycle.center(0);
        Next::Finished
    }

    /// Si el carril ha entrado en el sistema de discos de su ciclo, cierra
    /// su punto: la trampa salta en una fase conocida o no salta nunca.
    fn enter_cycle(&mut self, l: usize, plan: &TrapPlan) -> Option<Next> {
        self.blocks[l] += 1;
        self.certify(l, plan);
        let cycle = self.cycle[l]?;
        if !self.in_trap[l] && self.will_enter(l, &cycle) {
            return Some(self.finish_plain(l, &cycle, plan));
        }
        self.finish_inside(l, &cycle, plan)
    }

    /// Cierra el punto si el carril está ya dentro del sistema de discos.
    fn finish_inside(&mut self, l: usize, cycle: &Cycle, plan: &TrapPlan) -> Option<Next> {
        let inside = cycle.locate(self.zx[l], self.zy[l])?;
        let q = cycle.period as u32;
        let left = self.left[l];
        let (phase, span) = if self.in_trap[l] {
            (inside.phase, left)
        } else {
            self.n[l] += left as i32;
            (
                (inside.phase + (left % q) as usize) % cycle.period,
                plan.trapped,
            )
        };
        let taken = match cycle.steps_to_fire(phase) {
            Some(t) if (t as u32) < span => t as u32,
            _ => span,
        };
        self.n[l] += taken as i32;
        self.left[l] = 0;
        (self.zx[l], self.zy[l]) = cycle.center(phase);
        Some(Next::Finished)
    }

    /// Brent: si el estado repite bit a bit el guardado, los pasos dados
    /// desde entonces son múltiplo del periodo y ya están comprobados; solo
    /// queda el resto de la división.
    fn search_cycle(&mut self, l: usize, done: u32, repeat: bool) {
        self.since[l] += done;
        if repeat {
            let skipped = self.left[l] - self.left[l] % self.since[l];
            self.n[l] += skipped as i32;
            self.left[l] -= skipped;
            (self.saved_x[l], self.saved_y[l]) = (f64::NAN, f64::NAN);
            self.power[l] = u32::MAX;
        } else if self.since[l] >= self.power[l] {
            (self.saved_x[l], self.saved_y[l]) = (self.zx[l], self.zy[l]);
            self.power[l] = self.power[l].saturating_mul(2);
            self.since[l] = 0;
        }
    }
}

/// `then` donde la máscara es todo unos y `otherwise` donde es cero: así el
/// bucle se vectoriza con una selección por bits.
#[inline]
fn select(mask: u64, then: f64, otherwise: f64) -> f64 {
    f64::from_bits((then.to_bits() & mask) | (otherwise.to_bits() & !mask))
}

#[inline]
fn mask(condition: bool) -> u64 {
    0u64.wrapping_sub(u64::from(condition))
}

/// Cómo sigue un punto tras un bloque.
enum Next {
    Running,
    /// Acabó el tramo puro y le falta el tramo con trampa.
    Trapping,
    Finished,
}

/// Lleva por uno de los dos tramos todos los puntos que da `next`. Los dos
/// van en pasadas separadas para que el puro no pague la trampa.
fn run_pass<const TRAPPING: bool>(
    plan: &TrapPlan,
    mut next: impl FnMut() -> Option<(usize, State)>,
    mut out: impl FnMut(usize, State, Next),
) {
    let mut lanes = Lanes::new();
    let mut active = [false; WIDTH];
    for (l, slot) in active.iter_mut().enumerate() {
        *slot = lanes.refill(l, plan, TRAPPING, &mut next, &mut out);
    }
    while active.contains(&true) {
        let steps = lanes.block_steps();
        let (done, repeat) = lanes.block::<TRAPPING>(&plan.trap, steps);
        for (l, slot) in active.iter_mut().enumerate() {
            if !*slot {
                continue;
            }
            let outcome = lanes.settle(l, done[l] as u32, steps, repeat[l], plan);
            if matches!(outcome, Next::Running) {
                continue;
            }
            out(lanes.point[l], lanes.state(l), outcome);
            *slot = lanes.refill(l, plan, TRAPPING, &mut next, &mut out);
        }
    }
}

/// Calcula el estado final de cada punto que da `next`, y lo entrega a `done`.
/// Las entradas deben ser finitas y el contador caber con todos los pasos.
pub(super) fn run(
    plan: &TrapPlan,
    mut next: impl FnMut() -> Option<(usize, State)>,
    mut done: impl FnMut(usize, State),
) {
    let mut waiting = Vec::new();
    if plan.plain == 0 {
        waiting.extend(std::iter::from_fn(&mut next));
    } else {
        run_pass::<false>(plan, next, |point, s, outcome| match outcome {
            Next::Trapping => waiting.push((point, s)),
            _ => done(point, s),
        });
    }
    let mut waiting = waiting.into_iter();
    run_pass::<true>(plan, || waiting.next(), |point, s, _| done(point, s));
}

impl TrapPlan {
    /// Si se pueden certificar ciclos: la salida final no se ve y los
    /// ángulos son moderados.
    fn certifiable(&self) -> bool {
        let small = self.trap.factor_x.abs().max(self.trap.factor_y.abs()) < ANGLE_LIMIT;
        self.state_dead && small
    }

    /// Si el punto admite el bucle propio: estado finito y contador sin
    /// desbordar.
    pub(super) fn accepts(&self, s: &State) -> bool {
        let steps = i64::from(self.plain) + i64::from(self.trapped);
        [s.cx, s.cy, s.zx, s.zy]
            .iter()
            .all(|v| v.is_finite() && v.abs() <= 0.25 * STATE_LIMIT)
            && i64::from(s.n) + steps <= i64::from(i32::MAX)
    }
}
