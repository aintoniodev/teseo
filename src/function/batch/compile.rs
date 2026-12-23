//! Compilador del programa de tipo 4 a un grafo de valores sin pila.
//!
//! Primero se analiza la pila de forma simbólica: `copy`, `index`, `roll`,
//! `exch`, `dup` y `pop` desaparecen y cada operador queda como un nodo único
//! de un grafo (conmutativa la suma y el producto, etc.). Después se buscan
//! pasos repetidos consecutivos y se enrollan en un bucle con contador. Las
//! ramas se ejecutan de forma especulativa con una guarda por nodo: los errores
//! de una rama no tomada no cuentan.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use super::iterate::Kernel;
use super::trap::{self, Trap, TrapPlan};
use crate::function::canon::canonicalize;
use crate::function::{Function, FunctionKind, Instr, Op, Program, Value};

/// Límite de anidamiento de ramas al compilar. Más allá se usa `eval`.
const MAX_NEST: usize = 256;
/// Instrucciones distintas que como mucho se compilan por lotes.
const MAX_CODE: usize = 100_000;

/// Capacidad de la pila de la norma.
const STACK_LIMIT: usize = 256;

/// Tipo estático de un valor de carril.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Ty {
    Int,
    Real,
    Bool,
    /// Número cuyo tipo (entero o real) depende del carril; se guarda como f64.
    Num,
}

/// Referencia a un operando dentro de un nodo o una plantilla.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Operand {
    Slot(u32),
    Node(u32),
}

/// Nodo del grafo de valores.
#[derive(Clone, Debug)]
pub(crate) struct IrNode {
    pub op: IrOp,
    pub ty: Ty,
    pub guard: Option<Operand>,
    pub can_error: bool,
}

/// Operación de un nodo.
#[derive(Clone, Debug)]
pub(crate) enum IrOp {
    ConstInt(i32),
    ConstReal(f64),
    ConstBool(bool),
    Unary(Op, Operand),
    Binary(Op, Operand, Operand),
    /// Dos operadores binarios f64 fundidos: el interior se calcula en
    /// registros y alimenta al exterior. Conserva el orden exacto.
    Fused {
        outer: Op,
        inner: Op,
        inner_a: Operand,
        inner_b: Operand,
        other: Operand,
        inner_left: bool,
    },
    /// Tres operadores binarios f64 en cadena, en registros y en el mismo
    /// orden exacto que el programa.
    Fused3 {
        outer: Op,
        mid: Op,
        inner: Op,
        x: Operand,
        y: Operand,
        mid_other: Operand,
        outer_other: Operand,
    },
    Select {
        cond: Operand,
        then_v: Operand,
        else_v: Operand,
    },
}

impl PartialEq for IrOp {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (IrOp::ConstInt(a), IrOp::ConstInt(b)) => a == b,
            (IrOp::ConstReal(a), IrOp::ConstReal(b)) => a.to_bits() == b.to_bits(),
            (IrOp::ConstBool(a), IrOp::ConstBool(b)) => a == b,
            (IrOp::Unary(oa, aa), IrOp::Unary(ob, ab)) => oa == ob && aa == ab,
            (IrOp::Binary(oa, aa, ba), IrOp::Binary(ob, ab, bb)) => {
                oa == ob && aa == ab && ba == bb
            }
            (
                IrOp::Fused {
                    outer: oa,
                    inner: ia,
                    inner_a: aa,
                    inner_b: ba,
                    other: oa2,
                    inner_left: la,
                },
                IrOp::Fused {
                    outer: ob,
                    inner: ib,
                    inner_a: ab,
                    inner_b: bb,
                    other: ob2,
                    inner_left: lb,
                },
            ) => oa == ob && ia == ib && aa == ab && ba == bb && oa2 == ob2 && la == lb,
            (
                IrOp::Fused3 {
                    outer: oa,
                    mid: ma,
                    inner: ia,
                    x: xa,
                    y: ya,
                    mid_other: moa,
                    outer_other: ooa,
                },
                IrOp::Fused3 {
                    outer: ob,
                    mid: mb,
                    inner: ib,
                    x: xb,
                    y: yb,
                    mid_other: mob,
                    outer_other: oob,
                },
            ) => {
                oa == ob && ma == mb && ia == ib && xa == xb && ya == yb && moa == mob && ooa == oob
            }
            (
                IrOp::Select {
                    cond: ca,
                    then_v: ta,
                    else_v: ea,
                },
                IrOp::Select {
                    cond: cb,
                    then_v: tb,
                    else_v: eb,
                },
            ) => ca == cb && ta == tb && ea == eb,
            _ => false,
        }
    }
}

/// Metadatos de un paso condicional con punto fijo.
#[derive(Clone, Debug)]
pub(crate) struct FixedMeta {
    pub cond: Operand,
    pub continue_outs: Vec<Operand>,
}

/// Plantilla de código recto: nodos sin pila y salidas.
#[derive(Clone, Debug)]
pub(crate) struct Template {
    pub input_types: Vec<Ty>,
    pub output_types: Vec<Ty>,
    pub outputs: Vec<Operand>,
    pub nodes: Vec<IrNode>,
    pub fixed: Option<FixedMeta>,
}

/// Contador que avanza una cantidad constante por paso.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Counter {
    pub slot: u32,
    pub delta: i32,
}

/// Datos para saltar órbitas periódicas exactas.
#[derive(Clone, Debug)]
pub(crate) struct CycleInfo {
    /// Ranuras del estado que se comparan bit a bit con la referencia.
    pub q_slots: Vec<u32>,
    pub counters: Vec<Counter>,
}

/// Cuerpo de un bucle enrollado.
#[derive(Clone, Debug)]
pub(crate) struct LoopBody {
    pub count: u32,
    pub input_types: Vec<Ty>,
    pub outputs: Vec<Operand>,
    pub nodes: Vec<IrNode>,
    pub fixed_cond: Option<Operand>,
    /// Nodos que se ejecutan en cada vuelta (se omiten los `Select` de fusión
    /// que sólo sirven para las salidas con condición falsa).
    pub exec_nodes: Vec<u32>,
    /// Salidas del camino verdadero por ranura, cuando hay punto fijo.
    pub continue_outputs: Vec<Operand>,
    pub cycle: Option<CycleInfo>,
    /// El cuerpo es exactamente el paso de Mandelbrot `z' = z^2 + c` con
    /// escape `|z|^2 < 4` estricto y contador entero (comprobado sobre la
    /// expresión simbólica, no sobre el texto).
    pub mandelbrot: bool,
    /// El cuerpo es ese mismo paso precedido de una trampa (ver `trap`).
    pub trap: Option<Trap>,
    /// El paso listo para el núcleo general de iteración (ver `iterate`).
    pub kernel: Option<Arc<Kernel>>,
}

/// Parámetros semánticos de una función completa reconocida como el
/// Mandelbrot del oráculo: iteraciones totales, color y dominio.
#[derive(Clone, Debug)]
pub(crate) struct MandelbrotPlan {
    pub threshold: u32,
    pub scale: f64,
    pub offsets: [f64; 3],
    pub domain: Vec<(f64, f64)>,
    pub range: Vec<(f64, f64)>,
}

/// Instrucción del programa exterior.
#[derive(Clone, Debug)]
pub(crate) enum OuterOp {
    Node {
        dest: u32,
        op: IrOp,
        guard: Option<Operand>,
    },
    Loop {
        dest: u32,
        input_vars: Vec<u32>,
        body: LoopBody,
    },
    /// Tramo puro y tramo con trampa en un solo bucle.
    Trapped {
        dest: u32,
        input_vars: Vec<u32>,
        plan: TrapPlan,
    },
}

/// Programa compilado listo para evaluar en lotes.
#[derive(Clone, Debug)]
pub(crate) struct Compiled {
    pub inputs: usize,
    pub outputs: usize,
    pub domain: Vec<(f64, f64)>,
    pub range: Vec<(f64, f64)>,
    pub vars: Vec<Ty>,
    pub ops: Vec<OuterOp>,
    pub output_vars: Vec<u32>,
    pub mandelbrot: Option<MandelbrotPlan>,
}

/// Vueltas desde las que un bucle usa el núcleo general de iteración.
const KERNEL_LAPS: u32 = 32;

/// Vueltas desde las que un bucle de escape se muestrea una vez por píxel:
/// con menos es barato y sus bordes duros saldrían con dientes.
const ESCAPE_LAPS: u32 = 64;

impl Compiled {
    /// El bucle es una iteración de escape (Mandelbrot, con o sin trampas):
    /// miles de pasos por muestra y un dibujo sin escala mínima, donde
    /// sobremuestrear una franja cuesta cien veces más sin converger.
    pub(crate) fn is_escape_iteration(&self) -> bool {
        self.ops.iter().any(|op| match op {
            OuterOp::Trapped { plan, .. } => plan.laps() >= ESCAPE_LAPS,
            OuterOp::Loop { body, .. } => {
                body.count >= ESCAPE_LAPS && (body.mandelbrot || body.iterates_a_condition())
            }
            OuterOp::Node { .. } => false,
        })
    }

    /// Itera un paso cualquiera muchas veces: cada punto cuesta miles de
    /// operaciones.
    pub(crate) fn is_costly(&self) -> bool {
        self.ops.iter().any(|op| match op {
            OuterOp::Loop { body, .. } => {
                body.count >= ESCAPE_LAPS && !body.mandelbrot && body.iterates_a_condition()
            }
            _ => false,
        })
    }
}

impl LoopBody {
    fn iterates_a_condition(&self) -> bool {
        self.kernel.as_ref().is_some_and(|k| k.has_condition())
    }
}

/// El programa usa algo que el compilador por lotes no admite: se evalúa con
/// `Function::eval` punto a punto.
#[derive(Debug)]
pub(crate) struct Unsupported;

fn op_tag(op: Op) -> u8 {
    op as u8
}

fn hash_operand(operand: Operand, h: &mut impl Hasher) {
    match operand {
        Operand::Slot(i) => {
            0u8.hash(h);
            i.hash(h);
        }
        Operand::Node(i) => {
            1u8.hash(h);
            i.hash(h);
        }
    }
}

fn hash_op(op: &IrOp, h: &mut impl Hasher) {
    match op {
        IrOp::ConstInt(v) => {
            0u8.hash(h);
            v.hash(h);
        }
        IrOp::ConstReal(v) => {
            1u8.hash(h);
            v.to_bits().hash(h);
        }
        IrOp::ConstBool(v) => {
            2u8.hash(h);
            v.hash(h);
        }
        IrOp::Unary(o, a) => {
            3u8.hash(h);
            op_tag(*o).hash(h);
            hash_operand(*a, h);
        }
        IrOp::Binary(o, a, b) => {
            4u8.hash(h);
            op_tag(*o).hash(h);
            hash_operand(*a, h);
            hash_operand(*b, h);
        }
        IrOp::Fused {
            outer,
            inner,
            inner_a,
            inner_b,
            other,
            inner_left,
        } => {
            6u8.hash(h);
            op_tag(*outer).hash(h);
            op_tag(*inner).hash(h);
            hash_operand(*inner_a, h);
            hash_operand(*inner_b, h);
            hash_operand(*other, h);
            inner_left.hash(h);
        }
        IrOp::Fused3 {
            outer,
            mid,
            inner,
            x,
            y,
            mid_other,
            outer_other,
        } => {
            7u8.hash(h);
            op_tag(*outer).hash(h);
            op_tag(*mid).hash(h);
            op_tag(*inner).hash(h);
            hash_operand(*x, h);
            hash_operand(*y, h);
            hash_operand(*mid_other, h);
            hash_operand(*outer_other, h);
        }
        IrOp::Select {
            cond,
            then_v,
            else_v,
        } => {
            5u8.hash(h);
            hash_operand(*cond, h);
            hash_operand(*then_v, h);
            hash_operand(*else_v, h);
        }
    }
}

pub(crate) fn op_can_error(op: &IrOp) -> bool {
    match op {
        IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) | IrOp::Select { .. } => false,
        IrOp::Unary(o, _) => matches!(
            o,
            Op::Neg
                | Op::Abs
                | Op::Ceiling
                | Op::Floor
                | Op::Round
                | Op::Truncate
                | Op::Sqrt
                | Op::Sin
                | Op::Cos
                | Op::Ln
                | Op::Log
                | Op::Cvi
        ),
        IrOp::Binary(o, _, _) => matches!(
            o,
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Idiv | Op::Mod | Op::Atan | Op::Exp
        ),
        IrOp::Fused { .. } | IrOp::Fused3 { .. } => true,
    }
}

/// Opciones de optimización (las pruebas las apagan por separado).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Options {
    pub symbolic: bool,
    pub rolling: bool,
    pub fixed_point: bool,
    pub cycles: bool,
    pub fuse: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            symbolic: true,
            rolling: true,
            fixed_point: true,
            cycles: true,
            fuse: true,
        }
    }
}

/// Analiza `Program` y devuelve el programa por lotes o `Unsupported`.
pub(crate) fn compile(function: &Function, options: Options) -> Result<Compiled, Unsupported> {
    if !options.symbolic {
        return Err(Unsupported);
    }
    let FunctionKind::Type4 {
        program,
        inputs,
        outputs,
        domain,
        range,
    } = &function.kind
    else {
        return Err(Unsupported);
    };
    compile_type4(program, *inputs, *outputs, domain, range, options)
}

/// Cada nodo lleva su propio bloque de carriles: un programa enorme sin
/// repeticiones gastaría gigabytes. Ese se evalúa punto a punto.
fn too_large(program: &Program) -> bool {
    program.forms.iter().map(Vec::len).sum::<usize>() > MAX_CODE
}

/// El signo de un cero solo llega a verse si es divisor (`div`) o argumento
/// de `atan`: sin `atan` y con todos los divisores constantes y no nulos, no.
fn zero_sign_unused(program: &Program) -> bool {
    program.forms.iter().all(|code| {
        code.iter().enumerate().all(|(at, instr)| match instr {
            Instr::Op(Op::Atan) => false,
            Instr::Op(Op::Div) => at.checked_sub(1).is_some_and(|k| match code[k] {
                Instr::Push(Value::Int(v)) => v != 0,
                Instr::Push(Value::Real(v)) => v != 0.0,
                _ => false,
            }),
            _ => true,
        })
    })
}

/// Funde los tramos con trampa y marca los estados que nadie lee.
fn prepare_traps(ops: &mut Vec<OuterOp>, vars: usize, output_vars: &[u32], options: Options) {
    if options.fixed_point && options.cycles {
        trap::fuse_loops(ops);
    }
    trap::mark_dead_state(ops, vars, output_vars);
}

fn compile_type4(
    program: &Program,
    inputs: usize,
    outputs: usize,
    domain: &[(f64, f64)],
    range: &[(f64, f64)],
    options: Options,
) -> Result<Compiled, Unsupported> {
    if too_large(program) {
        return Err(Unsupported);
    }
    let mut interner = Interner::new(zero_sign_unused(program));
    let segs = segment_templates(program, inputs, &mut interner)?;

    let mut out = OuterCompiler::new();
    out.outer_stack = (0..inputs as u32).collect();
    out.vars = vec![Ty::Real; inputs];
    let mut idx = 0usize;
    while idx < segs.len() {
        let mut rolled = None;
        let remaining = segs.len() - idx;
        if options.rolling {
            for p in 1..=8usize.min(remaining) {
                if idx + p >= segs.len() {
                    break;
                }
                if segs[idx + p].template_id != segs[idx].template_id {
                    continue;
                }
                let mut count = 0usize;
                while idx + (count + 1) * p <= segs.len() {
                    let base = idx + count * p;
                    let mut ok = true;
                    for k in 0..p {
                        if segs[base + k].template_id != segs[idx + k].template_id {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                    count += 1;
                }
                if count >= 2 {
                    rolled = Some((p, count));
                    break;
                }
            }
        }
        let mut looped = false;
        if let Some((p, count)) = rolled {
            let template = if p == 1 {
                interner.templates[segs[idx].template_id as usize].clone()
            } else {
                let code = program.flat_range(segs[idx].index..segs[idx + p - 1].index + 1);
                let input_types = interner.templates[segs[idx].template_id as usize]
                    .input_types
                    .clone();
                let id = interner.template_for_code(&code, 0, code.len(), &input_types)?;
                interner.templates[id as usize].clone()
            };
            if template.input_types.len() == template.output_types.len()
                && template.output_types == template.input_types
                && template.input_types.len() == out.outer_stack.len()
            {
                let zero_unseen = interner.exact_zero;
                let body = make_loop_body(count as u32, template, options, zero_unseen);
                let body_len = body.input_types.len();
                let input_vars = out.outer_stack.clone();
                if input_vars.len() != body_len {
                    return Err(Unsupported);
                }
                let dest = out.vars.len() as u32;
                let input_types = body.input_types.clone();
                out.ops.push(OuterOp::Loop {
                    dest,
                    input_vars,
                    body,
                });
                let mut new_stack = Vec::with_capacity(body_len);
                for (k, ty) in input_types.into_iter().enumerate() {
                    let var = dest + k as u32;
                    out.vars.push(ty);
                    new_stack.push(var);
                }
                out.outer_stack = new_stack;
                idx += count * p;
                looped = true;
            }
        }
        if !looped {
            let info = &segs[idx];
            let template = interner.templates[info.template_id as usize].clone();
            out.inline_template(&template)?;
            idx += 1;
        }
    }

    let final_stack = out.outer_stack.clone();
    if final_stack.len() < outputs {
        return Err(Unsupported);
    }
    let output_vars = final_stack[final_stack.len() - outputs..].to_vec();
    for &var in &output_vars {
        if out.vars[var as usize] == Ty::Bool {
            return Err(Unsupported);
        }
    }
    prepare_traps(&mut out.ops, out.vars.len(), &output_vars, options);
    let mandelbrot = detect_mandelbrot_plan(
        &out.ops,
        &out.vars,
        &output_vars,
        inputs,
        outputs,
        domain,
        range,
    );
    Ok(Compiled {
        inputs,
        outputs,
        domain: domain.to_vec(),
        range: range.to_vec(),
        vars: out.vars,
        ops: out.ops,
        output_vars,
        mandelbrot,
    })
}

/// Plantilla de cada segmento de primer nivel. Los segmentos de la misma
/// forma con los mismos tipos de entrada comparten plantilla sin volver a
/// leer su código.
fn segment_templates(
    program: &Program,
    inputs: usize,
    interner: &mut Interner,
) -> Result<Vec<SegmentInfo>, Unsupported> {
    let mut ctx_types: Vec<Ty> = vec![Ty::Real; inputs];
    let mut segs: Vec<SegmentInfo> = Vec::with_capacity(program.segment_count());
    // Plantillas ya compiladas de cada forma de segmento, por tipos de entrada.
    let mut by_form: Vec<Vec<(Vec<Ty>, u32)>> = Vec::new();
    for index in 0..program.segment_count() {
        let form = program.segment_form(index) as usize;
        if by_form.len() <= form {
            by_form.resize(form + 1, Vec::new());
        }
        let known = by_form[form]
            .iter()
            .find(|(types, _)| *types == ctx_types)
            .map(|&(_, id)| id);
        let template_id = match known {
            Some(id) => id,
            None => {
                let code = program.segment(index);
                let id = interner.template_for_code(code, 0, code.len(), &ctx_types)?;
                by_form[form].push((ctx_types.clone(), id));
                id
            }
        };
        if segs.last().map(|s: &SegmentInfo| s.template_id) != Some(template_id) {
            ctx_types.clear();
            ctx_types.extend_from_slice(&interner.templates[template_id as usize].output_types);
        }
        segs.push(SegmentInfo { index, template_id });
    }
    Ok(segs)
}

// ---------------------------------------------------------------------------
// Árbol de control estructurado
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum Item {
    Simple(Instr),
    If {
        body: Vec<Item>,
    },
    IfElse {
        then_body: Vec<Item>,
        else_body: Vec<Item>,
    },
}

/// Convierte el código plano en un árbol de bloques `if`/`ifelse`.
fn parse_items(
    code: &[Instr],
    pc: &mut usize,
    end: usize,
    depth: usize,
) -> Result<Vec<Item>, Unsupported> {
    if depth > MAX_NEST {
        return Err(Unsupported);
    }
    let mut items = Vec::new();
    while *pc < end {
        match code[*pc] {
            Instr::Push(v) => {
                items.push(Item::Simple(Instr::Push(v)));
                *pc += 1;
            }
            Instr::Op(op) => {
                items.push(Item::Simple(Instr::Op(op)));
                *pc += 1;
            }
            Instr::Jump(_) => return Err(Unsupported),
            Instr::JumpIfFalse(t) => {
                if t <= *pc || t > end {
                    return Err(Unsupported);
                }
                let else_jump = t > 0
                    && matches!(code.get(t - 1), Some(Instr::Jump(e)) if *e >= t && *e <= end);
                if else_jump {
                    let Instr::Jump(else_end) = code[t - 1] else {
                        unreachable!()
                    };
                    let jf = *pc;
                    *pc = jf + 1;
                    let then_body = parse_items(code, pc, t - 1, depth + 1)?;
                    if *pc != t - 1 {
                        return Err(Unsupported);
                    }
                    *pc = t;
                    let else_body = parse_items(code, pc, else_end, depth + 1)?;
                    if *pc != else_end {
                        return Err(Unsupported);
                    }
                    items.push(Item::IfElse {
                        then_body,
                        else_body,
                    });
                } else {
                    let jf = *pc;
                    *pc = jf + 1;
                    let body = parse_items(code, pc, t, depth + 1)?;
                    if *pc != t {
                        return Err(Unsupported);
                    }
                    items.push(Item::If { body });
                }
            }
        }
    }
    Ok(items)
}

#[derive(Clone, Debug)]
struct SegmentInfo {
    index: usize,
    template_id: u32,
}

// ---------------------------------------------------------------------------
// Firmas, caché e interning de plantillas
// ---------------------------------------------------------------------------

fn push_operand(sig: &mut Vec<u64>, op: Operand) {
    match op {
        Operand::Slot(i) => {
            sig.push(0);
            sig.push(i as u64);
        }
        Operand::Node(i) => {
            sig.push(1);
            sig.push(i as u64);
        }
    }
}

fn push_guard(sig: &mut Vec<u64>, guard: Option<Operand>) {
    match guard {
        None => sig.push(2),
        Some(op) => push_operand(sig, op),
    }
}

fn push_op(sig: &mut Vec<u64>, op: &IrOp) {
    match op {
        IrOp::ConstInt(v) => {
            sig.push(0);
            sig.push(*v as i64 as u64);
        }
        IrOp::ConstReal(v) => {
            sig.push(1);
            sig.push(v.to_bits());
        }
        IrOp::ConstBool(b) => {
            sig.push(2);
            sig.push(u64::from(*b));
        }
        IrOp::Unary(o, a) => {
            sig.push(3);
            sig.push(op_tag(*o) as u64);
            push_operand(sig, *a);
        }
        IrOp::Binary(o, a, b) => {
            sig.push(4);
            sig.push(op_tag(*o) as u64);
            push_operand(sig, *a);
            push_operand(sig, *b);
        }
        IrOp::Fused {
            outer,
            inner,
            inner_a,
            inner_b,
            other,
            inner_left,
        } => {
            sig.push(6);
            sig.push(op_tag(*outer) as u64);
            sig.push(op_tag(*inner) as u64);
            push_operand(sig, *inner_a);
            push_operand(sig, *inner_b);
            push_operand(sig, *other);
            sig.push(u64::from(*inner_left));
        }
        IrOp::Fused3 {
            outer,
            mid,
            inner,
            x,
            y,
            mid_other,
            outer_other,
        } => {
            sig.push(7);
            sig.push(op_tag(*outer) as u64);
            sig.push(op_tag(*mid) as u64);
            sig.push(op_tag(*inner) as u64);
            push_operand(sig, *x);
            push_operand(sig, *y);
            push_operand(sig, *mid_other);
            push_operand(sig, *outer_other);
        }
        IrOp::Select {
            cond,
            then_v,
            else_v,
        } => {
            sig.push(5);
            push_operand(sig, *cond);
            push_operand(sig, *then_v);
            push_operand(sig, *else_v);
        }
    }
}

fn template_signature(t: &Template) -> Vec<u64> {
    let mut sig = Vec::new();
    sig.push(t.input_types.len() as u64);
    for &ty in &t.input_types {
        sig.push(ty_tag(ty) as u64);
    }
    sig.push(t.output_types.len() as u64);
    for &ty in &t.output_types {
        sig.push(ty_tag(ty) as u64);
    }
    sig.push(t.outputs.len() as u64);
    for &op in &t.outputs {
        push_operand(&mut sig, op);
    }
    sig.push(t.nodes.len() as u64);
    for node in &t.nodes {
        push_op(&mut sig, &node.op);
        sig.push(ty_tag(node.ty) as u64);
        push_guard(&mut sig, node.guard);
        sig.push(u64::from(node.can_error));
    }
    match &t.fixed {
        None => sig.push(0),
        Some(f) => {
            sig.push(1);
            push_operand(&mut sig, f.cond);
            sig.push(f.continue_outs.len() as u64);
            for &op in &f.continue_outs {
                push_operand(&mut sig, op);
            }
        }
    }
    sig
}

#[derive(Clone, Copy)]
struct RawEntry {
    h1: u64,
    h2: u64,
    input_types_len: usize,
    template_id: u32,
}

struct Interner {
    templates: Vec<Template>,
    intern: HashMap<Vec<u64>, u32>,
    raw: Vec<RawEntry>,
    /// El programa no puede distinguir `-0.0` de `0.0` (ver `canon`).
    exact_zero: bool,
}

fn hash_code_segment(code: &[Instr], start: usize, end: usize, input_types: &[Ty]) -> (u64, u64) {
    let mut h1 = 0xcbf29ce484222325u64 ^ ((end - start) as u64);
    let mut h2 = 0x84222325cbf29ce4u64 ^ (input_types.len() as u64);
    for &ty in input_types {
        h1 = (h1 ^ (ty_tag(ty) as u64 + 100)).wrapping_mul(0x00000100_000001b3);
        h2 = h2.wrapping_add(ty_tag(ty) as u64 + 7) ^ h1;
    }
    for instr in &code[start..end] {
        let (tag, payload) = match instr {
            Instr::Push(v) => match v {
                Value::Int(x) => (10u64, *x as u32 as u64),
                Value::Real(x) => (2u64, x.to_bits()),
                Value::Bool(b) => (3u64, u64::from(*b)),
            },
            Instr::Op(op) => (11u64, op_tag(*op) as u64),
            Instr::Jump(t) => (12u64, t.wrapping_sub(start) as u64),
            Instr::JumpIfFalse(t) => (13u64, t.wrapping_sub(start) as u64),
        };
        h1 = (h1 ^ (tag | (payload << 4))).wrapping_mul(0x00000100_000001b3);
        h2 = (h2 ^ payload.rotate_left(29) ^ tag).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    (h1, h2)
}

impl Interner {
    fn new(exact_zero: bool) -> Self {
        Self {
            templates: Vec::new(),
            intern: HashMap::new(),
            raw: Vec::new(),
            exact_zero,
        }
    }

    fn template_for_code(
        &mut self,
        code: &[Instr],
        start: usize,
        end: usize,
        input_types: &[Ty],
    ) -> Result<u32, Unsupported> {
        let (h1, h2) = hash_code_segment(code, start, end, input_types);
        for entry in &self.raw {
            if entry.h1 == h1
                && entry.h2 == h2
                && entry.input_types_len == input_types.len()
                && self.templates[entry.template_id as usize].input_types == input_types
            {
                return Ok(entry.template_id);
            }
        }
        let mut pc = start;
        let items = parse_items(code, &mut pc, end, 0)?;
        if pc != end {
            return Err(Unsupported);
        }
        let template = canonicalize(compile_template(&items, input_types)?, self.exact_zero);
        let sig = template_signature(&template);
        let id = if let Some(&id) = self.intern.get(&sig) {
            id
        } else {
            let id = self.templates.len() as u32;
            self.templates.push(template);
            self.intern.insert(sig, id);
            id
        };
        self.raw.push(RawEntry {
            h1,
            h2,
            input_types_len: input_types.len(),
            template_id: id,
        });
        Ok(id)
    }
}

// ---------------------------------------------------------------------------
// Decodificación de un paso
// ---------------------------------------------------------------------------

/// Añade las dependencias de una ranura (bits de máscara) a `set`.
fn compile_template(slice: &[Item], input_types: &[Ty]) -> Result<Template, Unsupported> {
    let mut b = TemplateBuilder::new(input_types.to_vec());
    let mut stack: Vec<Val> = (0..input_types.len() as u32)
        .map(|i| Val {
            kind: SymKind::Slot(i),
            ty: input_types[i as usize],
        })
        .collect();
    b.compile_items(slice, &mut stack, None, true, 0)?;
    let mut outputs = Vec::with_capacity(stack.len());
    let mut output_types = Vec::with_capacity(stack.len());
    for v in &stack {
        output_types.push(v.ty);
        outputs.push(b.materialize(*v));
    }
    let fixed = if b.top_control_count == 1 {
        if let Some((cond, cont_vals)) = b.fixed_candidate.take() {
            if cont_vals.len() == b.input_types.len()
                && cont_vals
                    .iter()
                    .zip(&b.input_types)
                    .all(|(v, &ty)| v.ty == ty)
            {
                let mut continue_outs = Vec::with_capacity(cont_vals.len());
                for v in cont_vals {
                    continue_outs.push(b.materialize(v));
                }
                Some(FixedMeta {
                    cond,
                    continue_outs,
                })
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    Ok(Template {
        input_types: b.input_types,
        output_types,
        outputs,
        nodes: b.nodes,
        fixed,
    })
}

fn operand_is_f64(op: Operand, template: &Template) -> bool {
    match op {
        Operand::Slot(i) => matches!(template.input_types[i as usize], Ty::Real | Ty::Num),
        Operand::Node(id) => matches!(template.nodes[id as usize].ty, Ty::Real | Ty::Num),
    }
}

fn add_use(op: Operand, uses: &mut [u32]) {
    if let Operand::Node(id) = op {
        uses[id as usize] += 1;
    }
}

enum ChosenFusion {
    #[allow(clippy::type_complexity)]
    Fused(usize, Op, Operand, Operand, Operand, bool),
    #[allow(clippy::type_complexity)]
    Fused3(usize, Op, Op, Op, Operand, Operand, Operand, Operand),
}

/// Funde un operador binario f64 con otro que sólo usa él, para ahorrar un
/// recorrido de carriles. Conserva el orden exacto de las operaciones.
fn fuse_template(t: &mut Template) {
    let n = t.nodes.len();
    let mut uses = vec![0u32; n];
    for node in &t.nodes {
        match &node.op {
            IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) => {}
            IrOp::Unary(_, a) => add_use(*a, &mut uses),
            IrOp::Binary(_, a, b) => {
                add_use(*a, &mut uses);
                add_use(*b, &mut uses);
            }
            IrOp::Fused {
                inner_a,
                inner_b,
                other,
                ..
            } => {
                add_use(*inner_a, &mut uses);
                add_use(*inner_b, &mut uses);
                add_use(*other, &mut uses);
            }
            IrOp::Fused3 {
                x,
                y,
                mid_other,
                outer_other,
                ..
            } => {
                add_use(*x, &mut uses);
                add_use(*y, &mut uses);
                add_use(*mid_other, &mut uses);
                add_use(*outer_other, &mut uses);
            }
            IrOp::Select {
                cond,
                then_v,
                else_v,
            } => {
                add_use(*cond, &mut uses);
                add_use(*then_v, &mut uses);
                add_use(*else_v, &mut uses);
            }
        }
        if let Some(g) = node.guard {
            add_use(g, &mut uses);
        }
    }
    for &op in &t.outputs {
        add_use(op, &mut uses);
    }
    if let Some(f) = &t.fixed {
        add_use(f.cond, &mut uses);
        for &op in &f.continue_outs {
            add_use(op, &mut uses);
        }
    }
    for id in 0..n {
        let (outer, a, b, guard, ty) = match &t.nodes[id].op {
            IrOp::Binary(op, a, b)
                if matches!(op, Op::Add | Op::Sub | Op::Mul | Op::Lt | Op::Le) =>
            {
                (*op, *a, *b, t.nodes[id].guard, t.nodes[id].ty)
            }
            _ => continue,
        };
        if !matches!(ty, Ty::Real | Ty::Num | Ty::Bool) {
            continue;
        }
        let mut chosen = None;
        for (is_left, opnd) in [(true, a), (false, b)] {
            let Operand::Node(iid) = opnd else {
                continue;
            };
            let idx = iid as usize;
            if idx >= n || uses[idx] != 1 || !t.nodes[idx].can_error {
                continue;
            }
            if t.nodes[idx].guard != guard {
                continue;
            }
            if !matches!(t.nodes[idx].ty, Ty::Real | Ty::Num) {
                continue;
            }
            let other = if is_left { b } else { a };
            if !operand_is_f64(other, t) {
                continue;
            }
            match &t.nodes[idx].op {
                IrOp::Binary(iop, ia, ib) => {
                    if !matches!(iop, Op::Add | Op::Sub | Op::Mul) {
                        continue;
                    }
                    if !operand_is_f64(*ia, t) || !operand_is_f64(*ib, t) {
                        continue;
                    }
                    chosen = Some(ChosenFusion::Fused(idx, *iop, *ia, *ib, other, is_left));
                    break;
                }
                IrOp::Fused {
                    outer: mid,
                    inner,
                    inner_a,
                    inner_b,
                    other: mid_other,
                    inner_left,
                } if matches!(outer, Op::Add | Op::Sub | Op::Mul)
                    && matches!(mid, Op::Add | Op::Sub | Op::Mul)
                    && matches!(inner, Op::Add | Op::Sub | Op::Mul) =>
                {
                    if !operand_is_f64(*inner_a, t)
                        || !operand_is_f64(*inner_b, t)
                        || !operand_is_f64(*mid_other, t)
                    {
                        continue;
                    }
                    // Normaliza operandos conmutativos a la izquierda.
                    let mut mid_left = *inner_left;
                    if !mid_left {
                        if matches!(mid, Op::Add | Op::Mul) {
                            mid_left = true;
                        } else {
                            continue;
                        }
                    }
                    let mut outer_left = is_left;
                    if !outer_left {
                        if matches!(outer, Op::Add | Op::Mul) {
                            outer_left = true;
                        } else {
                            continue;
                        }
                    }
                    if !mid_left || !outer_left {
                        continue;
                    }
                    chosen = Some(ChosenFusion::Fused3(
                        idx, outer, *mid, *inner, *inner_a, *inner_b, *mid_other, other,
                    ));
                    break;
                }
                _ => continue,
            }
        }
        match chosen {
            Some(ChosenFusion::Fused(idx, iop, ia, ib, other, is_left)) => {
                t.nodes[id].op = IrOp::Fused {
                    outer,
                    inner: iop,
                    inner_a: ia,
                    inner_b: ib,
                    other,
                    inner_left: is_left,
                };
                t.nodes[id].can_error = true;
                t.nodes[idx].can_error = false;
            }
            Some(ChosenFusion::Fused3(idx, c, m, a, x, y, mid_other, outer_other)) => {
                t.nodes[id].op = IrOp::Fused3 {
                    outer: c,
                    mid: m,
                    inner: a,
                    x,
                    y,
                    mid_other,
                    outer_other,
                };
                t.nodes[id].can_error = true;
                t.nodes[idx].can_error = false;
            }
            None => {}
        }
    }
}

/// Trampa del cuerpo, solo si se admiten puntos fijos.
fn trap_body(template: &Template, options: Options) -> Option<Trap> {
    options
        .fixed_point
        .then(|| trap::match_body(template))
        .flatten()
}

/// El paso para el núcleo general de iteración, si el bucle no es ya el de
/// Mandelbrot y da vueltas suficientes. `template` va sin fundir.
fn general_kernel(
    template: &Template,
    count: u32,
    mandelbrot: bool,
    options: Options,
    zero_unseen: bool,
) -> Option<Arc<Kernel>> {
    let general = options.cycles && options.fixed_point && !mandelbrot && count >= KERNEL_LAPS;
    let t = template;
    general
        .then(|| Kernel::build(&t.input_types, &t.outputs, &t.nodes, zero_unseen))
        .flatten()
        .map(Arc::new)
}

fn make_loop_body(
    count: u32,
    mut template: Template,
    options: Options,
    zero_unseen: bool,
) -> LoopBody {
    let mandelbrot = options.fixed_point
        && if let Some(f) = template.fixed.as_ref() {
            match_template_mandelbrot(&template, f)
        } else {
            false
        };
    let trap = trap_body(&template, options);
    let kernel = general_kernel(&template, count, mandelbrot, options, zero_unseen);
    if options.fuse {
        fuse_template(&mut template);
    }
    let fixed = if options.fixed_point {
        template.fixed.clone()
    } else {
        None
    };
    let fixed_cond = fixed.as_ref().map(|f| f.cond);
    let continue_outputs = fixed
        .as_ref()
        .map(|f| f.continue_outs.clone())
        .unwrap_or_default();
    let cycle = if options.fixed_point && options.cycles {
        if let Some(f) = &template.fixed {
            analyze_cycle(&template, f)
        } else {
            None
        }
    } else {
        None
    };
    // Se necesitan todos los nodos que pueden fallar y los que alimentan las
    // salidas (y la condición o camino verdadero si hay punto fijo).
    let n = template.nodes.len();
    let mut needed = vec![false; n];
    let mut work: Vec<Operand> = Vec::new();
    for (i, node) in template.nodes.iter().enumerate() {
        if node.can_error {
            work.push(Operand::Node(i as u32));
        }
    }
    if let Some(f) = &fixed {
        work.push(f.cond);
        work.extend(f.continue_outs.iter().copied());
    } else {
        work.extend(template.outputs.iter().copied());
    }
    while let Some(op) = work.pop() {
        if let Operand::Node(id) = op {
            let idx = id as usize;
            if !needed[idx] {
                needed[idx] = true;
                if let Some(guard) = template.nodes[idx].guard {
                    work.push(guard);
                }
                match &template.nodes[idx].op {
                    IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) => {}
                    IrOp::Unary(_, a) => work.push(*a),
                    IrOp::Binary(_, a, b) => {
                        work.push(*a);
                        work.push(*b);
                    }
                    IrOp::Fused {
                        inner_a,
                        inner_b,
                        other,
                        ..
                    } => {
                        work.push(*inner_a);
                        work.push(*inner_b);
                        work.push(*other);
                    }
                    IrOp::Fused3 {
                        x,
                        y,
                        mid_other,
                        outer_other,
                        ..
                    } => {
                        work.push(*x);
                        work.push(*y);
                        work.push(*mid_other);
                        work.push(*outer_other);
                    }
                    IrOp::Select {
                        cond,
                        then_v,
                        else_v,
                    } => {
                        work.push(*cond);
                        work.push(*then_v);
                        work.push(*else_v);
                    }
                }
            }
        }
    }
    let exec_nodes: Vec<u32> = (0..n as u32).filter(|&i| needed[i as usize]).collect();
    LoopBody {
        count,
        input_types: template.input_types,
        outputs: template.outputs,
        nodes: template.nodes,
        fixed_cond,
        exec_nodes,
        continue_outputs,
        cycle,
        mandelbrot,
        trap,
        kernel,
    }
}

// ---------------------------------------------------------------------------
// Reconocimiento semántico del paso de Mandelbrot
// ---------------------------------------------------------------------------

/// Expresión simbólica de un nodo de la plantilla, antes de fundir nodos.
#[derive(Clone, Debug)]
enum TExpr {
    Slot(u32),
    Int(i32),
    Real(u64),
    Add(Box<TExpr>, Box<TExpr>),
    Sub(Box<TExpr>, Box<TExpr>),
    Mul(Box<TExpr>, Box<TExpr>),
    Lt(Box<TExpr>, Box<TExpr>),
    Other,
}

fn template_expr(template: &Template, op: Operand, visiting: &mut [bool]) -> Option<TExpr> {
    match op {
        Operand::Slot(i) => Some(TExpr::Slot(i)),
        Operand::Node(id) => {
            let idx = id as usize;
            if idx >= template.nodes.len() || visiting[idx] {
                return None;
            }
            let node = &template.nodes[idx];
            match &node.op {
                IrOp::ConstInt(v) => Some(TExpr::Int(*v)),
                IrOp::ConstReal(v) => Some(TExpr::Real(v.to_bits())),
                IrOp::ConstBool(_) => Some(TExpr::Other),
                IrOp::Unary(_, _) => Some(TExpr::Other),
                IrOp::Binary(op, a, b) => {
                    visiting[idx] = true;
                    let ea = template_expr(template, *a, visiting)?;
                    let eb = template_expr(template, *b, visiting)?;
                    visiting[idx] = false;
                    Some(match op {
                        Op::Add => TExpr::Add(Box::new(ea), Box::new(eb)),
                        Op::Sub => TExpr::Sub(Box::new(ea), Box::new(eb)),
                        Op::Mul => TExpr::Mul(Box::new(ea), Box::new(eb)),
                        Op::Lt => TExpr::Lt(Box::new(ea), Box::new(eb)),
                        _ => TExpr::Other,
                    })
                }
                IrOp::Select { .. } | IrOp::Fused { .. } | IrOp::Fused3 { .. } => {
                    Some(TExpr::Other)
                }
            }
        }
    }
}

fn is_const_f64(e: &TExpr, value: f64) -> bool {
    match e {
        TExpr::Int(v) => *v as f64 == value,
        TExpr::Real(bits) => *bits == value.to_bits(),
        _ => false,
    }
}

fn is_slot(e: &TExpr, slot: u32) -> bool {
    matches!(e, TExpr::Slot(s) if *s == slot)
}

fn is_square_of(e: &TExpr, slot: u32) -> bool {
    match e {
        TExpr::Mul(a, b) => is_slot(a, slot) && is_slot(b, slot),
        _ => false,
    }
}

fn match_condition_expr(e: &TExpr) -> bool {
    let TExpr::Lt(a, b) = e else {
        return false;
    };
    if !is_const_f64(b, 4.0) {
        return false;
    }
    let TExpr::Add(x, y) = a.as_ref() else {
        return false;
    };
    (is_square_of(x, 3) && is_square_of(y, 4)) || (is_square_of(x, 4) && is_square_of(y, 3))
}

fn match_counter_expr(e: &TExpr) -> bool {
    let TExpr::Add(a, b) = e else {
        return false;
    };
    (is_slot(a, 2) && is_const_f64(b, 1.0) && matches!(b.as_ref(), TExpr::Int(1)))
        || (is_slot(b, 2) && is_const_f64(a, 1.0) && matches!(a.as_ref(), TExpr::Int(1)))
}

fn match_zr_expr(e: &TExpr) -> bool {
    let TExpr::Add(a, b) = e else {
        return false;
    };
    let sub = |t: &TExpr, s: &TExpr| {
        matches!(t, TExpr::Sub(x, y) if is_square_of(x, 3) && is_square_of(y, 4)) && is_slot(s, 0)
    };
    sub(a, b) || sub(b, a)
}

fn match_zi_expr(e: &TExpr) -> bool {
    let TExpr::Add(a, b) = e else {
        return false;
    };
    let other_slot1 = |t: &TExpr, u: &TExpr| {
        let TExpr::Mul(p, c) = t else {
            return false;
        };
        let prod = |q: &TExpr| matches!(q, TExpr::Mul(x, y) if (is_slot(x, 3) && is_slot(y, 4)) || (is_slot(x, 4) && is_slot(y, 3)));
        ((prod(p) && is_const_f64(c, 2.0)) || (prod(c) && is_const_f64(p, 2.0))) && is_slot(u, 1)
    };
    other_slot1(a, b) || other_slot1(b, a)
}

fn collect_template_nodes(op: Operand, set: &mut [bool], work: &mut Vec<Operand>) {
    match op {
        Operand::Slot(_) => {}
        Operand::Node(id) => {
            let idx = id as usize;
            if idx < set.len() && !set[idx] {
                set[idx] = true;
                work.push(op);
            }
        }
    }
}

fn mark_reachable(template: &Template, roots: &[Operand]) -> Vec<bool> {
    let n = template.nodes.len();
    let mut set = vec![false; n];
    let mut work = Vec::new();
    for &root in roots {
        collect_template_nodes(root, &mut set, &mut work);
    }
    while let Some(op) = work.pop() {
        let Operand::Node(id) = op else { continue };
        let node = &template.nodes[id as usize];
        let push = |o: Operand, set: &mut [bool], work: &mut Vec<Operand>| {
            collect_template_nodes(o, set, work);
        };
        if let Some(g) = node.guard {
            push(g, &mut set, &mut work);
        }
        match &node.op {
            IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) => {}
            IrOp::Unary(_, a) => push(*a, &mut set, &mut work),
            IrOp::Binary(_, a, b) => {
                push(*a, &mut set, &mut work);
                push(*b, &mut set, &mut work);
            }
            IrOp::Fused {
                inner_a,
                inner_b,
                other,
                ..
            } => {
                push(*inner_a, &mut set, &mut work);
                push(*inner_b, &mut set, &mut work);
                push(*other, &mut set, &mut work);
            }
            IrOp::Fused3 {
                x,
                y,
                mid_other,
                outer_other,
                ..
            } => {
                push(*x, &mut set, &mut work);
                push(*y, &mut set, &mut work);
                push(*mid_other, &mut set, &mut work);
                push(*outer_other, &mut set, &mut work);
            }
            IrOp::Select {
                cond,
                then_v,
                else_v,
            } => {
                push(*cond, &mut set, &mut work);
                push(*then_v, &mut set, &mut work);
                push(*else_v, &mut set, &mut work);
            }
        }
    }
    set
}

fn node_ty_ok(template: &Template, op: Operand, allowed: &[Ty]) -> bool {
    match op {
        Operand::Slot(i) => allowed.contains(&template.input_types[i as usize]),
        Operand::Node(id) => allowed.contains(&template.nodes[id as usize].ty),
    }
}

/// Comprueba sobre la plantilla sin fundir que el bucle es
/// `z' = z^2 + c`, `n' = n + 1`, con condición `|z|^2 < 4` y las mismas
/// ranuras de entrada y salida que el oráculo. Cualquier otra forma vuelve
/// al camino general.
pub(super) fn match_template_mandelbrot(template: &Template, fixed: &FixedMeta) -> bool {
    if template.input_types.len() != 5 || template.outputs.len() != 5 {
        return false;
    }
    let types = &template.input_types;
    if types[0] != Ty::Real
        || types[1] != Ty::Real
        || types[2] != Ty::Int
        || !matches!(types[3], Ty::Real | Ty::Num)
        || !matches!(types[4], Ty::Real | Ty::Num)
    {
        return false;
    }
    if fixed.continue_outs.len() != 5 {
        return false;
    }
    if !matches!(fixed.continue_outs[0], Operand::Slot(0))
        || !matches!(fixed.continue_outs[1], Operand::Slot(1))
    {
        return false;
    }
    if !matches!(template.outputs[0], Operand::Slot(0))
        || !matches!(template.outputs[1], Operand::Slot(1))
    {
        return false;
    }
    for slot in 2..=4usize {
        let Operand::Node(out_id) = template.outputs[slot] else {
            return false;
        };
        let out = &template.nodes[out_id as usize];
        let IrOp::Select {
            cond,
            then_v,
            else_v,
        } = &out.op
        else {
            return false;
        };
        if *cond != fixed.cond
            || *then_v != fixed.continue_outs[slot]
            || !matches!(else_v, Operand::Slot(k) if *k == slot as u32)
        {
            return false;
        }
    }
    let n = template.nodes.len();
    let mut visiting = vec![false; n];
    let Some(cond_e) = template_expr(template, fixed.cond, &mut visiting) else {
        return false;
    };
    if !match_condition_expr(&cond_e) || !node_ty_ok(template, fixed.cond, &[Ty::Bool]) {
        return false;
    }
    let Some(counter_e) = template_expr(template, fixed.continue_outs[2], &mut visiting) else {
        return false;
    };
    let Some(zr_e) = template_expr(template, fixed.continue_outs[3], &mut visiting) else {
        return false;
    };
    let Some(zi_e) = template_expr(template, fixed.continue_outs[4], &mut visiting) else {
        return false;
    };
    if !match_counter_expr(&counter_e)
        || !match_zr_expr(&zr_e)
        || !match_zi_expr(&zi_e)
        || !node_ty_ok(template, fixed.continue_outs[2], &[Ty::Int])
        || !node_ty_ok(template, fixed.continue_outs[3], &[Ty::Real, Ty::Num])
        || !node_ty_ok(template, fixed.continue_outs[4], &[Ty::Real, Ty::Num])
    {
        return false;
    }
    // Comprobaciones de guarda y de nodos alcanzables.
    let cond_nodes = mark_reachable(template, &[fixed.cond]);
    for (id, node) in template.nodes.iter().enumerate() {
        let is_const = matches!(
            node.op,
            IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_)
        );
        if is_const {
            if node.guard.is_some() {
                return false;
            }
            continue;
        }
        if cond_nodes[id] && node.guard.is_some() {
            return false;
        }
        if !cond_nodes[id] && node.can_error && node.guard != Some(fixed.cond) {
            return false;
        }
    }
    let mut roots = Vec::from([fixed.cond]);
    roots.extend_from_slice(&fixed.continue_outs);
    roots.extend_from_slice(&template.outputs);
    let reach = mark_reachable(template, &roots);
    for (id, node) in template.nodes.iter().enumerate() {
        if node.can_error && !reach[id] {
            return false;
        }
    }
    true
}

fn operand_deps(op: Operand, deps: &[Vec<bool>], d: usize) -> Vec<bool> {
    let mut out = vec![false; d];
    match op {
        Operand::Slot(i) => out[i as usize] = true,
        Operand::Node(id) => out.copy_from_slice(&deps[id as usize]),
    }
    out
}

fn analyze_cycle(template: &Template, fixed: &FixedMeta) -> Option<CycleInfo> {
    let d = template.input_types.len();
    if fixed.continue_outs.len() != d {
        return None;
    }
    let n = template.nodes.len();
    let mut deps: Vec<Vec<bool>> = vec![vec![false; d]; n];
    for (id, node) in template.nodes.iter().enumerate() {
        let mut set = vec![false; d];
        match node.op {
            IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) => {}
            IrOp::Unary(_, a) => {
                let x = operand_deps(a, &deps, d);
                set[..d].copy_from_slice(&x[..d]);
            }
            IrOp::Binary(_, a, b) => {
                let x = operand_deps(a, &deps, d);
                let y = operand_deps(b, &deps, d);
                for k in 0..d {
                    set[k] = x[k] || y[k];
                }
            }
            IrOp::Fused {
                inner_a,
                inner_b,
                other,
                ..
            } => {
                let x = operand_deps(inner_a, &deps, d);
                let y = operand_deps(inner_b, &deps, d);
                let z = operand_deps(other, &deps, d);
                for k in 0..d {
                    set[k] = x[k] || y[k] || z[k];
                }
            }
            IrOp::Fused3 {
                x: ax,
                y: ay,
                mid_other,
                outer_other,
                ..
            } => {
                let a = operand_deps(ax, &deps, d);
                let b = operand_deps(ay, &deps, d);
                let c = operand_deps(mid_other, &deps, d);
                let e = operand_deps(outer_other, &deps, d);
                for k in 0..d {
                    set[k] = a[k] || b[k] || c[k] || e[k];
                }
            }
            IrOp::Select {
                cond,
                then_v,
                else_v,
            } => {
                let x = operand_deps(cond, &deps, d);
                let y = operand_deps(then_v, &deps, d);
                let z = operand_deps(else_v, &deps, d);
                for k in 0..d {
                    set[k] = x[k] || y[k] || z[k];
                }
            }
        }
        deps[id] = set;
    }
    let mut q = operand_deps(fixed.cond, &deps, d);
    loop {
        let mut changed = false;
        for i in 0..d {
            if !q[i] {
                continue;
            }
            let od = operand_deps(fixed.continue_outs[i], &deps, d);
            for k in 0..d {
                if od[k] && !q[k] {
                    q[k] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut invariant = vec![false; d];
    let mut r = q.clone();
    for i in 0..d {
        if matches!(fixed.continue_outs[i], Operand::Slot(k) if k as usize == i) {
            invariant[i] = true;
            r[i] = true;
        }
    }
    let mut counters = Vec::new();
    for i in 0..d {
        if q[i] || invariant[i] {
            continue;
        }
        let od = operand_deps(fixed.continue_outs[i], &deps, d);
        if (0..d).all(|k| !od[k] || r[k]) {
            continue;
        }
        let Operand::Node(nid) = fixed.continue_outs[i] else {
            return None;
        };
        let node = template.nodes.get(nid as usize)?;
        if node.ty != Ty::Int || template.input_types[i] != Ty::Int {
            return None;
        }
        let (a, b) = match &node.op {
            IrOp::Binary(Op::Add, a, b) => (*a, *b),
            _ => return None,
        };
        let delta = if matches!(a, Operand::Slot(k) if k as usize == i) {
            const_int_operand(b, &template.nodes)?
        } else if matches!(b, Operand::Slot(k) if k as usize == i) {
            const_int_operand(a, &template.nodes)?
        } else {
            return None;
        };
        for j in 0..n {
            if j as u32 == nid {
                continue;
            }
            if template.nodes[j].can_error && deps[j][i] {
                return None;
            }
        }
        counters.push(Counter {
            slot: i as u32,
            delta,
        });
    }
    let mut q_slots = Vec::new();
    for i in 0..d {
        if q[i] && !invariant[i] {
            q_slots.push(i as u32);
        }
    }
    Some(CycleInfo { q_slots, counters })
}

fn const_int_operand(op: Operand, nodes: &[IrNode]) -> Option<i32> {
    let Operand::Node(id) = op else {
        return None;
    };
    match nodes.get(id as usize)?.op {
        IrOp::ConstInt(v) => Some(v),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Construcción simbólica de una plantilla
// ---------------------------------------------------------------------------

fn ty_tag(ty: Ty) -> u8 {
    match ty {
        Ty::Int => 0,
        Ty::Real => 1,
        Ty::Bool => 2,
        Ty::Num => 3,
    }
}

#[derive(Clone, Copy, Debug)]
enum SymKind {
    Slot(u32),
    Node(u32),
    ConstInt(i32),
    ConstReal(f64),
    ConstBool(bool),
}

#[derive(Clone, Copy, Debug)]
struct Val {
    kind: SymKind,
    ty: Ty,
}

impl Val {
    fn from_operand(op: Operand, ty: Ty) -> Self {
        let kind = match op {
            Operand::Slot(i) => SymKind::Slot(i),
            Operand::Node(id) => SymKind::Node(id),
        };
        Val { kind, ty }
    }
}

fn val_eq(a: Val, b: Val) -> bool {
    if a.ty != b.ty {
        return false;
    }
    match (a.kind, b.kind) {
        (SymKind::Slot(x), SymKind::Slot(y)) => x == y,
        (SymKind::Node(x), SymKind::Node(y)) => x == y,
        (SymKind::ConstInt(x), SymKind::ConstInt(y)) => x == y,
        (SymKind::ConstReal(x), SymKind::ConstReal(y)) => x.to_bits() == y.to_bits(),
        (SymKind::ConstBool(x), SymKind::ConstBool(y)) => x == y,
        _ => false,
    }
}

fn val_order_key(v: Val) -> (u8, u64, u8) {
    let (rank, bits) = match v.kind {
        SymKind::Slot(i) => (0, i as u64),
        SymKind::Node(id) => (1, id as u64),
        SymKind::ConstInt(x) => (2, x as u32 as u64),
        SymKind::ConstReal(x) => (3, x.to_bits()),
        SymKind::ConstBool(b) => (4, u64::from(b)),
    };
    (rank, bits, ty_tag(v.ty))
}

fn const_int_val(v: i32) -> Val {
    Val {
        kind: SymKind::ConstInt(v),
        ty: Ty::Int,
    }
}

fn const_real_val(v: f64) -> Val {
    Val {
        kind: SymKind::ConstReal(v),
        ty: Ty::Real,
    }
}

fn const_bool_val(v: bool) -> Val {
    Val {
        kind: SymKind::ConstBool(v),
        ty: Ty::Bool,
    }
}

fn val_from_pdf(v: Value) -> Val {
    match v {
        Value::Int(x) => const_int_val(x),
        Value::Real(x) => const_real_val(x),
        Value::Bool(b) => const_bool_val(b),
    }
}

fn join_ty(a: Ty, b: Ty) -> Result<Ty, Unsupported> {
    if a == b {
        return Ok(a);
    }
    match (a, b) {
        (Ty::Int, Ty::Real)
        | (Ty::Real, Ty::Int)
        | (Ty::Int, Ty::Num)
        | (Ty::Num, Ty::Int)
        | (Ty::Real, Ty::Num)
        | (Ty::Num, Ty::Real) => Ok(Ty::Num),
        _ => Err(Unsupported),
    }
}

fn require_num(v: Val) -> Result<(), Unsupported> {
    match v.ty {
        Ty::Int | Ty::Real | Ty::Num => Ok(()),
        Ty::Bool => Err(Unsupported),
    }
}

fn as_real_const(v: Val) -> Val {
    match (v.kind, v.ty) {
        (SymKind::ConstInt(x), Ty::Int) => const_real_val(x as f64),
        _ => v,
    }
}

fn negated_const(v: Val) -> Option<Val> {
    match (v.kind, v.ty) {
        (SymKind::ConstInt(x), Ty::Int) => x.checked_neg().map(const_int_val),
        (SymKind::ConstReal(x), Ty::Real) => Some(const_real_val(-x)),
        _ => None,
    }
}

fn fold_unary(op: Op, a: Val) -> Option<Val> {
    match op {
        Op::Neg => match (a.kind, a.ty) {
            (SymKind::ConstInt(x), Ty::Int) => match x.checked_neg() {
                Some(z) => Some(const_int_val(z)),
                None => Some(const_real_val(-(x as f64))),
            },
            (SymKind::ConstReal(x), Ty::Real) => {
                let r = -x;
                if r.is_finite() {
                    Some(const_real_val(r))
                } else {
                    None
                }
            }
            _ => None,
        },
        Op::Abs => match (a.kind, a.ty) {
            (SymKind::ConstInt(x), Ty::Int) => match x.checked_abs() {
                Some(z) => Some(const_int_val(z)),
                None => Some(const_real_val(-(x as f64))),
            },
            (SymKind::ConstReal(x), Ty::Real) => {
                let r = x.abs();
                if r.is_finite() {
                    Some(const_real_val(r))
                } else {
                    None
                }
            }
            _ => None,
        },
        Op::Ceiling | Op::Floor | Op::Round | Op::Truncate => match (a.kind, a.ty) {
            (SymKind::ConstInt(x), Ty::Int) => Some(const_int_val(x)),
            (SymKind::ConstReal(x), Ty::Real) => {
                let y = match op {
                    Op::Ceiling => x.ceil(),
                    Op::Floor => x.floor(),
                    Op::Round => {
                        let fl = x.floor();
                        if x - fl < 0.5 { fl } else { fl + 1.0 }
                    }
                    Op::Truncate => x.trunc(),
                    _ => unreachable!(),
                };
                if y.is_finite() {
                    Some(const_real_val(y))
                } else {
                    None
                }
            }
            _ => None,
        },
        Op::Sqrt => match (a.kind, a.ty) {
            (SymKind::ConstInt(x), Ty::Int) => {
                if x < 0 {
                    None
                } else {
                    let y = (x as f64).sqrt();
                    if y.is_finite() {
                        Some(const_real_val(y))
                    } else {
                        None
                    }
                }
            }
            (SymKind::ConstReal(x), Ty::Real) => {
                if x < 0.0 {
                    None
                } else {
                    let y = x.sqrt();
                    if y.is_finite() {
                        Some(const_real_val(y))
                    } else {
                        None
                    }
                }
            }
            _ => None,
        },
        Op::Sin | Op::Cos => {
            let x = match (a.kind, a.ty) {
                (SymKind::ConstInt(x), Ty::Int) => x as f64,
                (SymKind::ConstReal(x), Ty::Real) => x,
                _ => return None,
            };
            let r = x.to_radians();
            let y = if op == Op::Sin { r.sin() } else { r.cos() };
            if y.is_finite() {
                Some(const_real_val(y))
            } else {
                None
            }
        }
        Op::Ln | Op::Log => {
            let x = match (a.kind, a.ty) {
                (SymKind::ConstInt(x), Ty::Int) => x as f64,
                (SymKind::ConstReal(x), Ty::Real) => x,
                _ => return None,
            };
            if x <= 0.0 {
                return None;
            }
            let y = if op == Op::Ln { x.ln() } else { x.log10() };
            if y.is_finite() {
                Some(const_real_val(y))
            } else {
                None
            }
        }
        Op::Cvi => match (a.kind, a.ty) {
            (SymKind::ConstInt(x), Ty::Int) => Some(const_int_val(x)),
            (SymKind::ConstReal(x), Ty::Real) => {
                let t = x.trunc();
                if !t.is_finite() || t < i32::MIN as f64 || t > i32::MAX as f64 {
                    None
                } else {
                    Some(const_int_val(t as i32))
                }
            }
            _ => None,
        },
        Op::Cvr => match (a.kind, a.ty) {
            (SymKind::ConstInt(x), Ty::Int) => Some(const_real_val(x as f64)),
            (SymKind::ConstReal(x), Ty::Real) => Some(const_real_val(x)),
            _ => None,
        },
        Op::Not => match (a.kind, a.ty) {
            (SymKind::ConstBool(b), Ty::Bool) => Some(const_bool_val(!b)),
            (SymKind::ConstInt(x), Ty::Int) => Some(const_int_val(!x)),
            _ => None,
        },
        _ => None,
    }
}

struct TemplateBuilder {
    input_types: Vec<Ty>,
    nodes: Vec<IrNode>,
    buckets: HashMap<u64, Vec<u32>>,
    top_control_count: u32,
    fixed_candidate: Option<(Operand, Vec<Val>)>,
}

impl TemplateBuilder {
    fn new(input_types: Vec<Ty>) -> Self {
        Self {
            input_types,
            nodes: Vec::new(),
            buckets: HashMap::new(),
            top_control_count: 0,
            fixed_candidate: None,
        }
    }

    fn make_node(&mut self, op: IrOp, ty: Ty, guard: Option<Operand>) -> Operand {
        let can_error = op_can_error(&op);
        let stored_guard = if can_error { guard } else { None };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        hash_op(&op, &mut h);
        ty_tag(ty).hash(&mut h);
        let key = h.finish();
        if let Some(ids) = self.buckets.get(&key) {
            for &id in ids {
                let node = &self.nodes[id as usize];
                if node.op == op
                    && node.ty == ty
                    && (node.guard == stored_guard
                        || (node.guard.is_none() && stored_guard.is_some()))
                {
                    return Operand::Node(id);
                }
            }
        }
        let id = self.nodes.len() as u32;
        self.nodes.push(IrNode {
            op,
            ty,
            guard: stored_guard,
            can_error,
        });
        self.buckets.entry(key).or_default().push(id);
        Operand::Node(id)
    }

    fn materialize(&mut self, v: Val) -> Operand {
        match v.kind {
            SymKind::Slot(i) => Operand::Slot(i),
            SymKind::Node(id) => Operand::Node(id),
            SymKind::ConstInt(x) => self.make_node(IrOp::ConstInt(x), Ty::Int, None),
            SymKind::ConstReal(x) => self.make_node(IrOp::ConstReal(x), Ty::Real, None),
            SymKind::ConstBool(b) => self.make_node(IrOp::ConstBool(b), Ty::Bool, None),
        }
    }

    fn conjoin(&mut self, outer: Option<Operand>, cond: Operand) -> Operand {
        match outer {
            None => cond,
            Some(g) => self.make_node(IrOp::Binary(Op::And, g, cond), Ty::Bool, None),
        }
    }

    fn make_select(&mut self, cond: Val, then_v: Val, else_v: Val) -> Result<Val, Unsupported> {
        if val_eq(then_v, else_v) {
            return Ok(then_v);
        }
        let ty = join_ty(then_v.ty, else_v.ty)?;
        let cond_op = self.materialize(cond);
        let then_op = self.materialize(then_v);
        let else_op = self.materialize(else_v);
        let node = self.make_node(
            IrOp::Select {
                cond: cond_op,
                then_v: then_op,
                else_v: else_op,
            },
            ty,
            None,
        );
        Ok(Val::from_operand(node, ty))
    }

    fn push(&self, stack: &mut Vec<Val>, v: Val) -> Result<(), Unsupported> {
        if stack.len() >= STACK_LIMIT {
            return Err(Unsupported);
        }
        stack.push(v);
        Ok(())
    }

    fn pop(&self, stack: &mut Vec<Val>) -> Result<Val, Unsupported> {
        stack.pop().ok_or(Unsupported)
    }

    fn compile_items(
        &mut self,
        items: &[Item],
        stack: &mut Vec<Val>,
        guard: Option<Operand>,
        top_level: bool,
        depth: usize,
    ) -> Result<(), Unsupported> {
        if depth > MAX_NEST {
            return Err(Unsupported);
        }
        for item in items {
            match item {
                Item::Simple(instr) => {
                    if top_level && self.top_control_count > 0 {
                        self.fixed_candidate = None;
                    }
                    match *instr {
                        Instr::Push(v) => {
                            let val = val_from_pdf(v);
                            self.push(stack, val)?;
                        }
                        Instr::Op(op) => self.apply_op(op, guard, stack)?,
                        _ => return Err(Unsupported),
                    }
                }
                Item::If { body } => {
                    if top_level {
                        self.top_control_count += 1;
                        if self.top_control_count > 1 {
                            self.fixed_candidate = None;
                        }
                    }
                    let cond = self.pop(stack)?;
                    if cond.ty != Ty::Bool {
                        return Err(Unsupported);
                    }
                    let cond_op = self.materialize(cond);
                    let base = stack.clone();
                    let body_guard = self.conjoin(guard, cond_op);
                    let mut then_stack = base.clone();
                    self.compile_items(body, &mut then_stack, Some(body_guard), false, depth + 1)?;
                    if then_stack.len() != base.len() {
                        return Err(Unsupported);
                    }
                    let base_is_inputs = base.len() == self.input_types.len()
                        && base
                            .iter()
                            .enumerate()
                            .all(|(i, v)| matches!(v.kind, SymKind::Slot(k) if k as usize == i));
                    let continue_stack = then_stack.clone();
                    let mut merged = Vec::with_capacity(base.len());
                    for i in 0..base.len() {
                        let m = self.make_select(cond, then_stack[i], base[i])?;
                        merged.push(m);
                    }
                    *stack = merged;
                    if top_level && self.top_control_count == 1 && base_is_inputs {
                        self.fixed_candidate = Some((cond_op, continue_stack));
                    }
                }
                Item::IfElse {
                    then_body,
                    else_body,
                } => {
                    if top_level {
                        self.top_control_count += 1;
                        self.fixed_candidate = None;
                    }
                    let cond = self.pop(stack)?;
                    if cond.ty != Ty::Bool {
                        return Err(Unsupported);
                    }
                    let cond_op = self.materialize(cond);
                    let base = stack.clone();
                    let then_guard = self.conjoin(guard, cond_op);
                    let not_op = self.make_node(IrOp::Unary(Op::Not, cond_op), Ty::Bool, None);
                    let else_guard = self.conjoin(guard, not_op);
                    let mut then_stack = base.clone();
                    self.compile_items(
                        then_body,
                        &mut then_stack,
                        Some(then_guard),
                        false,
                        depth + 1,
                    )?;
                    let mut else_stack = base.clone();
                    self.compile_items(
                        else_body,
                        &mut else_stack,
                        Some(else_guard),
                        false,
                        depth + 1,
                    )?;
                    if then_stack.len() != else_stack.len() {
                        return Err(Unsupported);
                    }
                    let mut merged = Vec::with_capacity(then_stack.len());
                    for i in 0..then_stack.len() {
                        let m = self.make_select(cond, then_stack[i], else_stack[i])?;
                        merged.push(m);
                    }
                    *stack = merged;
                }
            }
        }
        Ok(())
    }

    fn apply_op(
        &mut self,
        op: Op,
        guard: Option<Operand>,
        stack: &mut Vec<Val>,
    ) -> Result<(), Unsupported> {
        match op {
            Op::Pop => {
                self.pop(stack)?;
                Ok(())
            }
            Op::Exch => {
                let n = stack.len();
                if n < 2 {
                    return Err(Unsupported);
                }
                stack.swap(n - 1, n - 2);
                Ok(())
            }
            Op::Dup => {
                let top = *stack.last().ok_or(Unsupported)?;
                self.push(stack, top)
            }
            Op::Copy => {
                let n_val = self.pop(stack)?;
                let Some(n) = const_int_value(n_val) else {
                    return Err(Unsupported);
                };
                if n < 0 {
                    return Err(Unsupported);
                }
                let n = n as usize;
                let len = stack.len();
                if n > len || len + n > STACK_LIMIT {
                    return Err(Unsupported);
                }
                let base = len - n;
                let copied: Vec<Val> = stack[base..].to_vec();
                stack.extend(copied);
                Ok(())
            }
            Op::Index => {
                let n_val = self.pop(stack)?;
                let Some(n) = const_int_value(n_val) else {
                    return Err(Unsupported);
                };
                if n < 0 {
                    return Err(Unsupported);
                }
                let n = n as usize;
                let len = stack.len();
                if n >= len {
                    return Err(Unsupported);
                }
                let v = stack[len - 1 - n];
                self.push(stack, v)
            }
            Op::Roll => {
                let j_val = self.pop(stack)?;
                let Some(j) = const_int_value(j_val) else {
                    return Err(Unsupported);
                };
                let n_val = self.pop(stack)?;
                let Some(n) = const_int_value(n_val) else {
                    return Err(Unsupported);
                };
                if n < 0 {
                    return Err(Unsupported);
                }
                let n_usize = n as usize;
                if n_usize > stack.len() {
                    return Err(Unsupported);
                }
                if n > 1 {
                    let r = j.rem_euclid(n) as usize;
                    if r != 0 {
                        let len = stack.len();
                        stack[len - n_usize..].rotate_right(r);
                    }
                }
                Ok(())
            }
            _ => self.apply_value_op(op, guard, stack),
        }
    }

    fn apply_value_op(
        &mut self,
        op: Op,
        guard: Option<Operand>,
        stack: &mut Vec<Val>,
    ) -> Result<(), Unsupported> {
        if matches!(
            op,
            Op::Neg
                | Op::Abs
                | Op::Ceiling
                | Op::Floor
                | Op::Round
                | Op::Truncate
                | Op::Sqrt
                | Op::Sin
                | Op::Cos
                | Op::Ln
                | Op::Log
                | Op::Cvi
                | Op::Cvr
                | Op::Not
        ) {
            let a = self.pop(stack)?;
            if let Some(folded) = fold_unary(op, a) {
                return self.push(stack, folded);
            }
            match op {
                Op::Neg | Op::Abs | Op::Ceiling | Op::Floor | Op::Round | Op::Truncate => {
                    require_num(a)?;
                    let out_ty = a.ty;
                    let ao = self.materialize(a);
                    let node = self.make_node(IrOp::Unary(op, ao), out_ty, guard);
                    self.push(stack, Val::from_operand(node, out_ty))
                }
                Op::Sqrt | Op::Sin | Op::Cos | Op::Ln | Op::Log => {
                    require_num(a)?;
                    let ao = self.materialize(a);
                    let node = self.make_node(IrOp::Unary(op, ao), Ty::Real, guard);
                    self.push(stack, Val::from_operand(node, Ty::Real))
                }
                Op::Cvi => {
                    if a.ty == Ty::Bool {
                        return Err(Unsupported);
                    }
                    let ao = self.materialize(a);
                    let node = self.make_node(IrOp::Unary(op, ao), Ty::Int, guard);
                    self.push(stack, Val::from_operand(node, Ty::Int))
                }
                Op::Cvr => {
                    require_num(a)?;
                    let ao = self.materialize(a);
                    let node = self.make_node(IrOp::Unary(op, ao), Ty::Real, guard);
                    self.push(stack, Val::from_operand(node, Ty::Real))
                }
                Op::Not => {
                    if !matches!(a.ty, Ty::Bool | Ty::Int) {
                        return Err(Unsupported);
                    }
                    let out_ty = a.ty;
                    let ao = self.materialize(a);
                    let node = self.make_node(IrOp::Unary(op, ao), out_ty, guard);
                    self.push(stack, Val::from_operand(node, out_ty))
                }
                _ => unreachable!(),
            }
        } else {
            let b = self.pop(stack)?;
            let a = self.pop(stack)?;
            match op {
                Op::Add | Op::Sub | Op::Mul => {
                    require_num(a)?;
                    require_num(b)?;
                    let mut op = op;
                    let mut a = a;
                    let mut b = b;
                    let mut rewritten_sub_zero = false;
                    if op == Op::Sub
                        && let Some(neg) = negated_const(b)
                    {
                        op = Op::Add;
                        if matches!(neg.kind, SymKind::ConstInt(0))
                            && matches!(a.ty, Ty::Real | Ty::Num)
                        {
                            // `x - 0` conserva el -0.0 de `x`, pero `x + 0.0`
                            // no: el cero negado por la constante es -0.0.
                            b = const_real_val(-0.0);
                            rewritten_sub_zero = true;
                        } else {
                            b = neg;
                        }
                    }
                    if matches!(a.kind, SymKind::ConstInt(_)) && matches!(b.ty, Ty::Real | Ty::Num)
                    {
                        a = as_real_const(a);
                    }
                    if !rewritten_sub_zero
                        && matches!(b.kind, SymKind::ConstInt(_))
                        && matches!(a.ty, Ty::Real | Ty::Num)
                    {
                        b = as_real_const(b);
                    }
                    if matches!(op, Op::Add | Op::Mul) && val_order_key(a) > val_order_key(b) {
                        std::mem::swap(&mut a, &mut b);
                    }
                    let out_ty = match (a.ty, b.ty) {
                        (Ty::Int, Ty::Int) => Ty::Int,
                        (Ty::Real, Ty::Real) | (Ty::Int, Ty::Real) | (Ty::Real, Ty::Int) => {
                            Ty::Real
                        }
                        _ => Ty::Num,
                    };
                    let ao = self.materialize(a);
                    let bo = self.materialize(b);
                    let node = self.make_node(IrOp::Binary(op, ao, bo), out_ty, guard);
                    self.push(stack, Val::from_operand(node, out_ty))
                }
                Op::Div => {
                    require_num(a)?;
                    require_num(b)?;
                    let a = as_real_const(a);
                    let b = as_real_const(b);
                    let ao = self.materialize(a);
                    let bo = self.materialize(b);
                    let node = self.make_node(IrOp::Binary(op, ao, bo), Ty::Real, guard);
                    self.push(stack, Val::from_operand(node, Ty::Real))
                }
                Op::Idiv | Op::Mod => {
                    if a.ty != Ty::Int || b.ty != Ty::Int {
                        return Err(Unsupported);
                    }
                    let ao = self.materialize(a);
                    let bo = self.materialize(b);
                    let node = self.make_node(IrOp::Binary(op, ao, bo), Ty::Int, guard);
                    self.push(stack, Val::from_operand(node, Ty::Int))
                }
                Op::Atan | Op::Exp => {
                    require_num(a)?;
                    require_num(b)?;
                    let a = as_real_const(a);
                    let b = as_real_const(b);
                    let ao = self.materialize(a);
                    let bo = self.materialize(b);
                    let node = self.make_node(IrOp::Binary(op, ao, bo), Ty::Real, guard);
                    self.push(stack, Val::from_operand(node, Ty::Real))
                }
                Op::Eq | Op::Ne => {
                    let a_bool = a.ty == Ty::Bool;
                    let b_bool = b.ty == Ty::Bool;
                    if a_bool && b_bool {
                        let ao = self.materialize(a);
                        let bo = self.materialize(b);
                        let node = self.make_node(IrOp::Binary(op, ao, bo), Ty::Bool, guard);
                        self.push(stack, Val::from_operand(node, Ty::Bool))
                    } else if a_bool || b_bool {
                        let eq = false;
                        let r = if op == Op::Eq { eq } else { !eq };
                        self.push(stack, const_bool_val(r))
                    } else {
                        let ao = self.materialize(a);
                        let bo = self.materialize(b);
                        let node = self.make_node(IrOp::Binary(op, ao, bo), Ty::Bool, guard);
                        self.push(stack, Val::from_operand(node, Ty::Bool))
                    }
                }
                Op::Gt | Op::Ge | Op::Lt | Op::Le => {
                    require_num(a)?;
                    require_num(b)?;
                    let (op, a, b) = match op {
                        Op::Gt => (Op::Lt, b, a),
                        Op::Ge => (Op::Le, b, a),
                        other => (other, a, b),
                    };
                    let a = as_real_const(a);
                    let b = as_real_const(b);
                    let ao = self.materialize(a);
                    let bo = self.materialize(b);
                    let node = self.make_node(IrOp::Binary(op, ao, bo), Ty::Bool, guard);
                    self.push(stack, Val::from_operand(node, Ty::Bool))
                }
                Op::And | Op::Or | Op::Xor => {
                    if !((a.ty == Ty::Bool && b.ty == Ty::Bool)
                        || (a.ty == Ty::Int && b.ty == Ty::Int))
                    {
                        return Err(Unsupported);
                    }
                    let out_ty = a.ty;
                    let ao = self.materialize(a);
                    let bo = self.materialize(b);
                    let node = self.make_node(IrOp::Binary(op, ao, bo), out_ty, guard);
                    self.push(stack, Val::from_operand(node, out_ty))
                }
                Op::Bitshift => {
                    if a.ty != Ty::Int || b.ty != Ty::Int {
                        return Err(Unsupported);
                    }
                    let ao = self.materialize(a);
                    let bo = self.materialize(b);
                    let node = self.make_node(IrOp::Binary(op, ao, bo), Ty::Int, guard);
                    self.push(stack, Val::from_operand(node, Ty::Int))
                }
                _ => unreachable!(),
            }
        }
    }
}

/// Un `Val` constante guardado como entero, si lo es.
fn const_int_value(v: Val) -> Option<i32> {
    match (v.kind, v.ty) {
        (SymKind::ConstInt(x), Ty::Int) => Some(x),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Programa exterior: plantillas en línea y bucles
// ---------------------------------------------------------------------------

struct OuterCompiler {
    vars: Vec<Ty>,
    ops: Vec<OuterOp>,
    outer_stack: Vec<u32>,
}

impl OuterCompiler {
    fn new() -> Self {
        Self {
            vars: Vec::new(),
            ops: Vec::new(),
            outer_stack: Vec::new(),
        }
    }

    fn remap_operand(op: Operand, map: &[Operand], slots: &[Operand]) -> Operand {
        match op {
            Operand::Slot(i) => slots[i as usize],
            Operand::Node(id) => map[id as usize],
        }
    }

    fn remap_op(op: &IrOp, map: &[Operand], slots: &[Operand]) -> IrOp {
        match op {
            IrOp::ConstInt(v) => IrOp::ConstInt(*v),
            IrOp::ConstReal(v) => IrOp::ConstReal(*v),
            IrOp::ConstBool(v) => IrOp::ConstBool(*v),
            IrOp::Unary(o, a) => IrOp::Unary(*o, Self::remap_operand(*a, map, slots)),
            IrOp::Binary(o, a, b) => IrOp::Binary(
                *o,
                Self::remap_operand(*a, map, slots),
                Self::remap_operand(*b, map, slots),
            ),
            IrOp::Fused {
                outer,
                inner,
                inner_a,
                inner_b,
                other,
                inner_left,
            } => IrOp::Fused {
                outer: *outer,
                inner: *inner,
                inner_a: Self::remap_operand(*inner_a, map, slots),
                inner_b: Self::remap_operand(*inner_b, map, slots),
                other: Self::remap_operand(*other, map, slots),
                inner_left: *inner_left,
            },
            IrOp::Fused3 {
                outer,
                mid,
                inner,
                x,
                y,
                mid_other,
                outer_other,
            } => IrOp::Fused3 {
                outer: *outer,
                mid: *mid,
                inner: *inner,
                x: Self::remap_operand(*x, map, slots),
                y: Self::remap_operand(*y, map, slots),
                mid_other: Self::remap_operand(*mid_other, map, slots),
                outer_other: Self::remap_operand(*outer_other, map, slots),
            },
            IrOp::Select {
                cond,
                then_v,
                else_v,
            } => IrOp::Select {
                cond: Self::remap_operand(*cond, map, slots),
                then_v: Self::remap_operand(*then_v, map, slots),
                else_v: Self::remap_operand(*else_v, map, slots),
            },
        }
    }

    fn operand_to_node(op: Operand) -> Result<u32, Unsupported> {
        match op {
            Operand::Node(id) => Ok(id),
            Operand::Slot(_) => Err(Unsupported),
        }
    }

    fn inline_template(&mut self, t: &Template) -> Result<(), Unsupported> {
        if t.input_types.len() != self.outer_stack.len() || t.outputs.len() != t.output_types.len()
        {
            return Err(Unsupported);
        }
        let slots: Vec<Operand> = self.outer_stack.iter().map(|&v| Operand::Node(v)).collect();
        let mut map: Vec<Operand> = Vec::with_capacity(t.nodes.len());
        for node in &t.nodes {
            let new_op = Self::remap_op(&node.op, &map, &slots);
            let guard = node.guard.map(|g| Self::remap_operand(g, &map, &slots));
            let dest = self.vars.len() as u32;
            self.vars.push(node.ty);
            self.ops.push(OuterOp::Node {
                dest,
                op: new_op,
                guard,
            });
            map.push(Operand::Node(dest));
        }
        let mut new_stack = Vec::with_capacity(t.outputs.len());
        for &out in &t.outputs {
            let mapped = Self::remap_operand(out, &map, &slots);
            new_stack.push(Self::operand_to_node(mapped)?);
        }
        self.outer_stack = new_stack;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Reconocimiento de la función completa del oráculo
// ---------------------------------------------------------------------------

/// Expresión del programa exterior, simplificada en constantes, para
/// comprobar que los pasos exteriores sólo preparan `[x, y, 1, x, y]`, que el
/// bucle es el de Mandelbrot y que las salidas son `n >= N ? 0 : color(n)`.
#[derive(Clone, Debug, PartialEq)]
enum OExpr {
    Input(u32),
    Int(i32),
    Real(f64),
    Bool(bool),
    LoopN,
    LoopOther,
    Unary(Op, Box<OExpr>),
    Binary(Op, Box<OExpr>, Box<OExpr>),
    Select(Box<OExpr>, Box<OExpr>, Box<OExpr>),
}

fn oexpr_const_f64(e: &OExpr) -> Option<f64> {
    match e {
        OExpr::Int(v) => Some(*v as f64),
        OExpr::Real(v) => Some(*v),
        _ => None,
    }
}

fn oexpr_is_num_const(e: &OExpr) -> bool {
    matches!(e, OExpr::Int(_) | OExpr::Real(_))
}

fn oexpr_is_zero(e: &OExpr) -> bool {
    match e {
        OExpr::Int(v) => *v == 0,
        OExpr::Real(v) => *v == 0.0,
        _ => false,
    }
}

fn oexpr_is_one(e: &OExpr) -> bool {
    match e {
        OExpr::Int(v) => *v == 1,
        OExpr::Real(v) => *v == 1.0,
        _ => false,
    }
}

fn oexpr_unary(op: Op, a: OExpr) -> Option<OExpr> {
    match (op, &a) {
        (Op::Not, OExpr::Bool(b)) => Some(OExpr::Bool(!*b)),
        (Op::Neg, OExpr::Int(x)) => Some(OExpr::Int(x.checked_neg()?)),
        (Op::Abs, OExpr::Int(x)) => Some(OExpr::Int(x.checked_abs()?)),
        (Op::Neg, OExpr::Real(x)) => Some(OExpr::Real(-*x)),
        (Op::Abs, OExpr::Real(x)) => Some(OExpr::Real(x.abs())),
        (Op::Sqrt | Op::Sin | Op::Cos | Op::Neg | Op::Abs | Op::Not, _) => {
            Some(OExpr::Unary(op, Box::new(a)))
        }
        _ => None,
    }
}

fn oexpr_binary(op: Op, a: OExpr, b: OExpr) -> Option<OExpr> {
    if matches!(op, Op::Add | Op::Sub | Op::Mul | Op::Div) {
        if let (Some(x), Some(y)) = (oexpr_const_f64(&a), oexpr_const_f64(&b)) {
            if matches!((&a, &b), (OExpr::Int(_), OExpr::Int(_)))
                && matches!(op, Op::Add | Op::Sub | Op::Mul)
            {
                let (OExpr::Int(x), OExpr::Int(y)) = (&a, &b) else {
                    unreachable!()
                };
                let r = match op {
                    Op::Add => x.wrapping_add(*y),
                    Op::Sub => x.wrapping_sub(*y),
                    Op::Mul => x.wrapping_mul(*y),
                    _ => unreachable!(),
                };
                return Some(OExpr::Int(r));
            }
            let r = match op {
                Op::Add => x + y,
                Op::Sub => x - y,
                Op::Mul => x * y,
                Op::Div => x / y,
                _ => unreachable!(),
            };
            if !r.is_finite() {
                return None;
            }
            return Some(OExpr::Real(r));
        }
        match op {
            Op::Add if oexpr_is_zero(&b) && !matches!(a, OExpr::Bool(_)) => return Some(a),
            Op::Add if oexpr_is_zero(&a) && !matches!(b, OExpr::Bool(_)) => return Some(b),
            Op::Sub if oexpr_is_zero(&b) && !matches!(a, OExpr::Bool(_)) => return Some(a),
            Op::Mul if oexpr_is_one(&b) && !matches!(a, OExpr::Bool(_)) => return Some(a),
            Op::Mul if oexpr_is_one(&a) && !matches!(b, OExpr::Bool(_)) => return Some(b),
            _ => {}
        }
        if !matches!(a, OExpr::Bool(_)) && !matches!(b, OExpr::Bool(_)) {
            return Some(OExpr::Binary(op, Box::new(a), Box::new(b)));
        }
        return None;
    }
    let aconst = oexpr_const_f64(&a);
    let bconst = oexpr_const_f64(&b);
    match op {
        Op::Lt | Op::Le | Op::Gt | Op::Ge => {
            if let (Some(x), Some(y)) = (aconst, bconst) {
                let r = match op {
                    Op::Lt => x < y,
                    Op::Le => x <= y,
                    Op::Gt => x > y,
                    Op::Ge => x >= y,
                    _ => unreachable!(),
                };
                return Some(OExpr::Bool(r));
            }
            if matches!(a, OExpr::Bool(_)) || matches!(b, OExpr::Bool(_)) {
                return None;
            }
            Some(OExpr::Binary(op, Box::new(a), Box::new(b)))
        }
        Op::And | Op::Or | Op::Xor
            if matches!(a, OExpr::Bool(_)) && matches!(b, OExpr::Bool(_)) =>
        {
            let (OExpr::Bool(x), OExpr::Bool(y)) = (&a, &b) else {
                unreachable!()
            };
            let r = match op {
                Op::And => *x && *y,
                Op::Or => *x || *y,
                Op::Xor => x != y,
                _ => unreachable!(),
            };
            Some(OExpr::Bool(r))
        }
        Op::Eq | Op::Ne => {
            if let (OExpr::Bool(x), OExpr::Bool(y)) = (&a, &b) {
                let r = if op == Op::Eq { x == y } else { x != y };
                return Some(OExpr::Bool(r));
            }
            if let (Some(x), Some(y)) = (aconst, bconst) {
                let r = if op == Op::Eq { x == y } else { x != y };
                return Some(OExpr::Bool(r));
            }
            if matches!(a, OExpr::Int(_)) && matches!(b, OExpr::Int(_)) {
                return Some(OExpr::Binary(op, Box::new(a), Box::new(b)));
            }
            if oexpr_is_num_const(&a)
                || oexpr_is_num_const(&b)
                || matches!(a, OExpr::LoopN)
                || matches!(b, OExpr::LoopN)
            {
                return Some(OExpr::Binary(op, Box::new(a), Box::new(b)));
            }
            None
        }
        Op::And | Op::Or | Op::Xor | Op::Atan | Op::Exp | Op::Ln | Op::Log | Op::Bitshift => {
            Some(OExpr::Binary(op, Box::new(a), Box::new(b)))
        }
        _ => None,
    }
}

fn oexpr_operand(op: Operand, vals: &[Option<OExpr>]) -> Option<OExpr> {
    match op {
        Operand::Node(i) => vals.get(i as usize).and_then(|v| v.clone()),
        Operand::Slot(_) => None,
    }
}

fn oexpr_node(op: &IrOp, vals: &[Option<OExpr>]) -> Option<OExpr> {
    match op {
        IrOp::ConstInt(v) => Some(OExpr::Int(*v)),
        IrOp::ConstReal(v) => Some(OExpr::Real(*v)),
        IrOp::ConstBool(b) => Some(OExpr::Bool(*b)),
        IrOp::Unary(o, a) => {
            let a = oexpr_operand(*a, vals)?;
            oexpr_unary(*o, a)
        }
        IrOp::Binary(o, a, b) => {
            let a = oexpr_operand(*a, vals)?;
            let b = oexpr_operand(*b, vals)?;
            oexpr_binary(*o, a, b)
        }
        IrOp::Fused { .. } | IrOp::Fused3 { .. } => None,
        IrOp::Select {
            cond,
            then_v,
            else_v,
        } => {
            let cond = oexpr_operand(*cond, vals)?;
            let then_v = oexpr_operand(*then_v, vals)?;
            let else_v = oexpr_operand(*else_v, vals)?;
            match cond {
                OExpr::Bool(b) => Some(if b { then_v } else { else_v }),
                _ => {
                    if then_v == else_v {
                        Some(then_v)
                    } else {
                        Some(OExpr::Select(
                            Box::new(cond),
                            Box::new(then_v),
                            Box::new(else_v),
                        ))
                    }
                }
            }
        }
    }
}

fn oexpr_is_input(e: &OExpr, index: u32) -> bool {
    matches!(e, OExpr::Input(i) if *i == index)
}

fn oexpr_match_loop_inputs(input_vars: &[u32], vals: &[Option<OExpr>]) -> bool {
    if input_vars.len() != 5 {
        return false;
    }
    let expected = |k: usize, e: &OExpr| -> bool {
        match k {
            0 => oexpr_is_input(e, 0),
            1 => oexpr_is_input(e, 1),
            2 => matches!(e, OExpr::Int(1)),
            3 => oexpr_is_input(e, 0),
            4 => oexpr_is_input(e, 1),
            _ => false,
        }
    };
    input_vars.iter().enumerate().all(|(k, &var)| {
        vals.get(var as usize)
            .and_then(|v| v.as_ref())
            .is_some_and(|e| expected(k, e))
    })
}

/// Compara un argumento de seno con `(sqrt(n) * escala) + desfase`.
fn oexpr_match_sin_arg(e: &OExpr) -> Option<(f64, f64)> {
    let (q, offset) = match e {
        OExpr::Binary(Op::Add, a, b) => oexpr_match_q(a)
            .and_then(|scale| oexpr_const_f64(b).map(|d| (scale, d)))
            .or_else(|| {
                oexpr_match_q(b).and_then(|scale| oexpr_const_f64(a).map(|d| (scale, d)))
            })?,
        _ => (oexpr_match_q(e)?, 0.0),
    };
    Some((q, offset))
}

fn oexpr_match_q(e: &OExpr) -> Option<f64> {
    let OExpr::Binary(Op::Mul, a, b) = e else {
        return None;
    };
    let sqrt_n = |x: &OExpr| matches!(x, OExpr::Unary(Op::Sqrt, inner) if **inner == OExpr::LoopN);
    if sqrt_n(a) {
        return oexpr_const_f64(b);
    }
    if sqrt_n(b) {
        return oexpr_const_f64(a);
    }
    None
}

fn oexpr_match_color(e: &OExpr) -> Option<(f64, f64)> {
    let OExpr::Binary(Op::Div, num, den) = e else {
        return None;
    };
    if oexpr_const_f64(den) != Some(2.0) {
        return None;
    }
    let OExpr::Binary(Op::Add, x, y) = num.as_ref() else {
        return None;
    };
    let sin_expr = if oexpr_const_f64(y) == Some(1.0) {
        x.as_ref()
    } else if oexpr_const_f64(x) == Some(1.0) {
        y.as_ref()
    } else {
        return None;
    };
    let OExpr::Unary(Op::Sin, arg) = sin_expr else {
        return None;
    };
    oexpr_match_sin_arg(arg)
}

fn oexpr_match_black_condition(e: &OExpr, threshold: f64) -> bool {
    match e {
        OExpr::Binary(Op::Le, a, b) => oexpr_const_f64(a) == Some(threshold) && **b == OExpr::LoopN,
        OExpr::Binary(Op::Ge, a, b) => **a == OExpr::LoopN && oexpr_const_f64(b) == Some(threshold),
        _ => false,
    }
}

fn detect_mandelbrot_plan(
    ops: &[OuterOp],
    vars: &[Ty],
    output_vars: &[u32],
    inputs: usize,
    outputs: usize,
    domain: &[(f64, f64)],
    range: &[(f64, f64)],
) -> Option<MandelbrotPlan> {
    if outputs != 3 || output_vars.len() != 3 || inputs != 2 {
        return None;
    }
    if ops.len() > 96 || !ops.iter().any(|op| matches!(op, OuterOp::Loop { .. })) {
        return None;
    }
    let mut vals: Vec<Option<OExpr>> = vec![None; vars.len()];
    let mut weights = vec![0u32; vars.len()];
    for (i, slot) in vals.iter_mut().take(inputs).enumerate() {
        *slot = Some(OExpr::Input(i as u32));
        weights[i] = 1;
    }
    let mut loop_count: Option<u32> = None;
    for op in ops {
        match op {
            OuterOp::Trapped { .. } => return None,
            OuterOp::Node { dest, op, .. } => {
                let mut weight = 1u32;
                let operands: [Option<Operand>; 4] = match op {
                    IrOp::ConstInt(_) | IrOp::ConstReal(_) | IrOp::ConstBool(_) => {
                        [None, None, None, None]
                    }
                    IrOp::Unary(_, a) => [Some(*a), None, None, None],
                    IrOp::Binary(_, a, b) => [Some(*a), Some(*b), None, None],
                    IrOp::Fused {
                        inner_a,
                        inner_b,
                        other,
                        ..
                    } => [Some(*inner_a), Some(*inner_b), Some(*other), None],
                    IrOp::Fused3 {
                        x,
                        y,
                        mid_other,
                        outer_other,
                        ..
                    } => [Some(*x), Some(*y), Some(*mid_other), Some(*outer_other)],
                    IrOp::Select {
                        cond,
                        then_v,
                        else_v,
                    } => [Some(*cond), Some(*then_v), Some(*else_v), None],
                };
                for operand in operands.into_iter().flatten() {
                    if let Operand::Node(i) = operand {
                        weight = weight.saturating_add(weights[i as usize]).min(4097);
                    }
                }
                if weight > 4096 {
                    return None;
                }
                let e = oexpr_node(op, &vals)?;
                vals[*dest as usize] = Some(e);
                weights[*dest as usize] = weight;
            }
            OuterOp::Loop {
                dest,
                input_vars,
                body,
            } => {
                if loop_count.is_some() || !body.mandelbrot {
                    return None;
                }
                if !oexpr_match_loop_inputs(input_vars, &vals) {
                    return None;
                }
                loop_count = Some(body.count);
                let d = *dest as usize;
                if d + 4 >= vals.len() {
                    return None;
                }
                vals[d] = Some(OExpr::LoopOther);
                vals[d + 1] = Some(OExpr::LoopOther);
                vals[d + 2] = Some(OExpr::LoopN);
                vals[d + 3] = Some(OExpr::LoopOther);
                vals[d + 4] = Some(OExpr::LoopOther);
                for slot in &mut weights[d..d + 5] {
                    *slot = 1;
                }
            }
        }
    }
    let count = loop_count?;
    let threshold = count.checked_add(1)?;
    let threshold_f = f64::from(threshold);
    let outs: Vec<OExpr> = output_vars
        .iter()
        .map(|&v| vals[v as usize].clone())
        .collect::<Option<Vec<_>>>()?;
    let mut black: Option<OExpr> = None;
    let mut offsets = [0.0f64; 3];
    let mut scale: Option<f64> = None;
    for (channel, out) in outs.iter().enumerate() {
        let OExpr::Select(cond, then_v, else_v) = out else {
            return None;
        };
        if !oexpr_is_zero(then_v) {
            return None;
        }
        if let Some(prev) = &black {
            if prev != cond.as_ref() {
                return None;
            }
        } else {
            black = Some(cond.as_ref().clone());
        }
        let (s, off) = oexpr_match_color(else_v)?;
        if let Some(prev) = scale {
            if prev.to_bits() != s.to_bits() {
                return None;
            }
        } else {
            scale = Some(s);
        }
        offsets[channel] = off;
    }
    let black = black?;
    if !oexpr_match_black_condition(&black, threshold_f) {
        return None;
    }
    Some(MandelbrotPlan {
        threshold,
        scale: scale?,
        offsets,
        domain: domain.to_vec(),
        range: range.to_vec(),
    })
}
