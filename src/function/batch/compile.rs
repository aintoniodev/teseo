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

use crate::function::{Function, FunctionKind, Instr, Op, Program, Value};

/// Límite de anidamiento de ramas al compilar. Más allá se usa `eval`.
const MAX_NEST: usize = 256;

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
}

/// El programa usa algo que el compilador por lotes no admite: se evalúa con
/// `Function::eval` punto a punto.
#[derive(Debug)]
pub(crate) struct Unsupported;

fn op_tag(op: Op) -> u8 {
    match op {
        Op::Add => 0,
        Op::Sub => 1,
        Op::Mul => 2,
        Op::Div => 3,
        Op::Idiv => 4,
        Op::Mod => 5,
        Op::Neg => 6,
        Op::Abs => 7,
        Op::Ceiling => 8,
        Op::Floor => 9,
        Op::Round => 10,
        Op::Truncate => 11,
        Op::Sqrt => 12,
        Op::Sin => 13,
        Op::Cos => 14,
        Op::Atan => 15,
        Op::Exp => 16,
        Op::Ln => 17,
        Op::Log => 18,
        Op::Cvi => 19,
        Op::Cvr => 20,
        Op::Eq => 21,
        Op::Ne => 22,
        Op::Gt => 23,
        Op::Ge => 24,
        Op::Lt => 25,
        Op::Le => 26,
        Op::And => 27,
        Op::Or => 28,
        Op::Xor => 29,
        Op::Not => 30,
        Op::Bitshift => 31,
        Op::Pop => 32,
        Op::Exch => 33,
        Op::Dup => 34,
        Op::Copy => 35,
        Op::Index => 36,
        Op::Roll => 37,
    }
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

fn op_can_error(op: &IrOp) -> bool {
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

fn compile_type4(
    program: &Program,
    inputs: usize,
    outputs: usize,
    domain: &[(f64, f64)],
    range: &[(f64, f64)],
    options: Options,
) -> Result<Compiled, Unsupported> {
    let code = &program.code;
    let mut pc = 0usize;
    let items = parse_items(code, &mut pc, code.len(), 0)?;
    if pc != code.len() {
        return Err(Unsupported);
    }
    let segments = split_segments(&items);
    let mut interner = Interner::new();
    let mut ctx_types: Vec<Ty> = vec![Ty::Real; inputs];
    let mut segs: Vec<SegmentInfo> = Vec::with_capacity(segments.len());
    for &(start, end) in &segments {
        let slice = &items[start..end];
        let template_id = interner.template_for_slice(slice, &ctx_types)?;
        let out_types = interner.templates[template_id as usize]
            .output_types
            .clone();
        ctx_types = out_types;
        segs.push(SegmentInfo {
            start,
            end,
            template_id,
        });
    }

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
                let start_item = segs[idx].start;
                let end_item = segs[idx + p - 1].end;
                let input_types = interner.templates[segs[idx].template_id as usize]
                    .input_types
                    .clone();
                let slice = &items[start_item..end_item];
                let id = interner.template_for_slice(slice, &input_types)?;
                interner.templates[id as usize].clone()
            };
            if template.input_types.len() == template.output_types.len()
                && template.output_types == template.input_types
                && template.input_types.len() == out.outer_stack.len()
            {
                let body = make_loop_body(count as u32, template, options);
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
    Ok(Compiled {
        inputs,
        outputs,
        domain: domain.to_vec(),
        range: range.to_vec(),
        vars: out.vars,
        ops: out.ops,
        output_vars,
    })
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

fn split_segments(items: &[Item]) -> Vec<(usize, usize)> {
    let mut segments = Vec::new();
    let mut start = 0usize;
    for (i, item) in items.iter().enumerate() {
        if matches!(item, Item::If { .. } | Item::IfElse { .. }) {
            segments.push((start, i + 1));
            start = i + 1;
        }
    }
    if start < items.len() {
        segments.push((start, items.len()));
    }
    segments
}

#[derive(Clone, Debug)]
struct SegmentInfo {
    start: usize,
    end: usize,
    template_id: u32,
}

// ---------------------------------------------------------------------------
// Firmas, caché e interning de plantillas
// ---------------------------------------------------------------------------

fn fnv_mix(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x00000100_000001b3);
}

fn hash_int(v: i32, h: &mut u64) {
    fnv_mix(h, v as u32 as u64);
}

fn hash_val(v: Value, h: &mut u64) {
    match v {
        Value::Int(x) => {
            fnv_mix(h, 1);
            hash_int(x, h);
        }
        Value::Real(x) => {
            fnv_mix(h, 2);
            fnv_mix(h, x.to_bits());
        }
        Value::Bool(b) => {
            fnv_mix(h, 3);
            fnv_mix(h, u64::from(b));
        }
    }
}

fn hash_instr(instr: &Instr, h: &mut u64) {
    match instr {
        Instr::Push(v) => {
            fnv_mix(h, 10);
            hash_val(*v, h);
        }
        Instr::Op(op) => {
            fnv_mix(h, 11);
            fnv_mix(h, op_tag(*op) as u64);
        }
        Instr::Jump(t) => {
            fnv_mix(h, 12);
            fnv_mix(h, *t as u64);
        }
        Instr::JumpIfFalse(t) => {
            fnv_mix(h, 13);
            fnv_mix(h, *t as u64);
        }
    }
}

fn hash_item(item: &Item, h: &mut u64) {
    match item {
        Item::Simple(i) => {
            fnv_mix(h, 20);
            hash_instr(i, h);
        }
        Item::If { body } => {
            fnv_mix(h, 21);
            fnv_mix(h, body.len() as u64);
            for it in body {
                hash_item(it, h);
            }
        }
        Item::IfElse {
            then_body,
            else_body,
        } => {
            fnv_mix(h, 22);
            fnv_mix(h, then_body.len() as u64);
            for it in then_body {
                hash_item(it, h);
            }
            fnv_mix(h, else_body.len() as u64);
            for it in else_body {
                hash_item(it, h);
            }
        }
    }
}

fn hash_slice(items: &[Item], input_types: &[Ty]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &ty in input_types {
        fnv_mix(&mut h, ty_tag(ty) as u64 + 100);
    }
    fnv_mix(&mut h, items.len() as u64);
    for it in items {
        hash_item(it, &mut h);
    }
    h
}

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

struct RawEntry {
    rep_items: Vec<Item>,
    input_types: Vec<Ty>,
    template_id: u32,
}

struct Interner {
    templates: Vec<Template>,
    intern: HashMap<Vec<u64>, u32>,
    raw: HashMap<u64, Vec<RawEntry>>,
}

impl Interner {
    fn new() -> Self {
        Self {
            templates: Vec::new(),
            intern: HashMap::new(),
            raw: HashMap::new(),
        }
    }

    fn template_for_slice(
        &mut self,
        slice: &[Item],
        input_types: &[Ty],
    ) -> Result<u32, Unsupported> {
        let h = hash_slice(slice, input_types);
        if let Some(entries) = self.raw.get(&h) {
            for e in entries {
                if e.input_types == input_types && e.rep_items.as_slice() == slice {
                    return Ok(e.template_id);
                }
            }
        }
        let template = compile_template(slice, input_types)?;
        let sig = template_signature(&template);
        let id = if let Some(&id) = self.intern.get(&sig) {
            id
        } else {
            let id = self.templates.len() as u32;
            self.templates.push(template);
            self.intern.insert(sig, id);
            id
        };
        self.raw.entry(h).or_default().push(RawEntry {
            rep_items: slice.to_vec(),
            input_types: input_types.to_vec(),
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

fn make_loop_body(count: u32, mut template: Template, options: Options) -> LoopBody {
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
    }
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
