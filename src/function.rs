//! Funciones de cálculo del PDF, tipos 2 y 4.
//!
//! El tipo 4 se compila a un vector plano de instrucciones con saltos. La pila es fija
//! (256 valores) y se reutiliza por hilo, así que evaluar no reserva memoria.
//!
//! Decisiones de error: la división por cero, los tipos incorrectos, la pila corta o
//! desbordada y los resultados no finitos devuelven `Error::Invalid`; nunca hay pánico.
//! Lo que se puede comprobar al compilar (tipos y profundidad de pila) se rechaza en
//! `Program::analyze`. `atan` de `0 0` devuelve 0.

pub mod batch;

pub use batch::BatchFunction;

use crate::document::Document;
use crate::error::Error;
use crate::syntax::{Dict, Obj};
use std::cell::RefCell;
use std::sync::Arc;

/// Capacidad fija de la pila de evaluación.
const STACK_CAP: usize = 256;

/// Valor de la pila PostScript. Entero, real y booleano son tipos distintos.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Value {
    Int(i32),
    Real(f64),
    Bool(bool),
}

/// Operadores de la tabla de la norma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Idiv,
    Mod,
    Neg,
    Abs,
    Ceiling,
    Floor,
    Round,
    Truncate,
    Sqrt,
    Sin,
    Cos,
    Atan,
    Exp,
    Ln,
    Log,
    Cvi,
    Cvr,
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    And,
    Or,
    Xor,
    Not,
    Bitshift,
    Pop,
    Exch,
    Dup,
    Copy,
    Index,
    Roll,
}

/// Instrucción del programa plano.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Instr {
    Push(Value),
    Op(Op),
    Jump(usize),
    JumpIfFalse(usize),
}

/// Programa PostScript ya compilado.
#[derive(Debug, Clone)]
pub(crate) struct Program {
    pub(crate) code: Vec<Instr>,
}

/// Representación interna de una función ya analizada.
#[derive(Debug, Clone)]
pub(crate) enum FunctionKind {
    Type2 {
        domain: [f64; 2],
        c0: Vec<f64>,
        c1: Vec<f64>,
        n: f64,
        range: Option<Vec<(f64, f64)>>,
    },
    Type4 {
        program: Arc<Program>,
        inputs: usize,
        outputs: usize,
        domain: Vec<(f64, f64)>,
        range: Vec<(f64, f64)>,
    },
    /// Varias funciones de una salida evaluadas con la misma entrada.
    Array {
        funcs: Vec<Function>,
        inputs: usize,
        outputs: usize,
    },
    /// Envoltorio que convierte una salida de gris en tres componentes RGB.
    GrayToRgb { inner: Box<Function> },
}

/// Función de cálculo ya analizada.
#[derive(Debug, Clone)]
pub struct Function {
    pub(crate) kind: FunctionKind,
}

thread_local! {
    static STACK: RefCell<[Value; STACK_CAP]> = const { RefCell::new([Value::Int(0); STACK_CAP]) };
}

impl Function {
    /// Analiza una función PDF a partir de su objeto.
    pub fn parse(doc: &Document, obj: &Obj) -> Result<Self, Error> {
        let resolved = doc.deref(obj)?;
        let dict = resolved
            .as_dict()
            .ok_or_else(|| Error::Invalid("función sin diccionario".into()))?;
        let type_obj = required(doc, dict, b"FunctionType", "FunctionType")?;
        let kind = type_obj
            .as_i64()
            .ok_or_else(|| Error::Invalid("FunctionType no es entero".into()))?;
        match kind {
            2 => {
                let domain =
                    parse_numbers(doc, &required(doc, dict, b"Domain", "Domain")?, "Domain")?;
                if domain.len() != 2 {
                    return Err(Error::Invalid(
                        "Domain de tipo 2 no tiene dos valores".into(),
                    ));
                }
                let c0 = match optional(doc, dict, b"C0")? {
                    Some(o) => parse_numbers(doc, &o, "C0")?,
                    None => vec![0.0],
                };
                let c1 = match optional(doc, dict, b"C1")? {
                    Some(o) => parse_numbers(doc, &o, "C1")?,
                    None => vec![1.0],
                };
                if c0.is_empty() || c0.len() != c1.len() {
                    return Err(Error::Invalid(
                        "C0 y C1 deben tener la misma longitud".into(),
                    ));
                }
                let n_obj = required(doc, dict, b"N", "N")?;
                let n = number(&n_obj, "N")?;
                let range = match optional(doc, dict, b"Range")? {
                    Some(o) => {
                        let vals = parse_numbers(doc, &o, "Range")?;
                        let pairs = pairs(&vals, "Range")?;
                        if pairs.len() != c0.len() {
                            return Err(Error::Invalid("Range no coincide con las salidas".into()));
                        }
                        Some(pairs)
                    }
                    None => None,
                };
                build_type2([domain[0], domain[1]], c0, c1, n, range)
            }
            4 => {
                let domain_vals =
                    parse_numbers(doc, &required(doc, dict, b"Domain", "Domain")?, "Domain")?;
                let range_vals =
                    parse_numbers(doc, &required(doc, dict, b"Range", "Range")?, "Range")?;
                let domain = pairs(&domain_vals, "Domain")?;
                let range = pairs(&range_vals, "Range")?;
                if domain.is_empty() || range.is_empty() {
                    return Err(Error::Invalid(
                        "Domain y Range no pueden estar vacíos".into(),
                    ));
                }
                let stream = resolved
                    .as_stream()
                    .ok_or_else(|| Error::Invalid("función tipo 4 sin flujo".into()))?;
                let data = doc.stream_data(stream)?;
                let dom: Vec<[f64; 2]> = domain.iter().map(|&(a, b)| [a, b]).collect();
                let ran: Vec<[f64; 2]> = range.iter().map(|&(a, b)| [a, b]).collect();
                Function::from_type4(&data, &dom, &ran)
            }
            other => Err(Error::Unsupported(format!("FunctionType {other}"))),
        }
    }

    /// Construye una función de tipo 4 desde su programa y sus intervalos.
    pub fn from_type4(
        bytes: &[u8],
        domain: &[[f64; 2]],
        range: &[[f64; 2]],
    ) -> Result<Self, Error> {
        if domain.is_empty() || range.is_empty() {
            return Err(Error::Invalid(
                "Domain y Range no pueden estar vacíos".into(),
            ));
        }
        let mut dom = Vec::with_capacity(domain.len());
        for &[lo, hi] in domain {
            if !lo.is_finite() || !hi.is_finite() || lo > hi {
                return Err(Error::Invalid("Domain no válido".into()));
            }
            dom.push((lo, hi));
        }
        let mut ran = Vec::with_capacity(range.len());
        for &[lo, hi] in range {
            if !lo.is_finite() || !hi.is_finite() || lo > hi {
                return Err(Error::Invalid("Range no válido".into()));
            }
            ran.push((lo, hi));
        }
        let program = Program::parse(bytes)?;
        program.analyze(dom.len(), ran.len())?;
        Ok(Function {
            kind: FunctionKind::Type4 {
                program: Arc::new(program),
                inputs: dom.len(),
                outputs: ran.len(),
                domain: dom,
                range: ran,
            },
        })
    }

    /// Construye una función de tipo 2.
    pub fn from_type2(
        domain: [f64; 2],
        c0: &[f64],
        c1: &[f64],
        n: f64,
        range: Option<&[[f64; 2]]>,
    ) -> Result<Self, Error> {
        let range = range.map(|r| {
            r.iter()
                .map(|&[lo, hi]| (lo, hi))
                .collect::<Vec<(f64, f64)>>()
        });
        build_type2(domain, c0.to_vec(), c1.to_vec(), n, range)
    }

    /// Compone varias funciones de una salida en una sola de varias salidas.
    pub(crate) fn array(funcs: Vec<Function>) -> Result<Self, Error> {
        if funcs.is_empty() {
            return Err(Error::Invalid("array de funciones vacío".into()));
        }
        let inputs = funcs[0].inputs();
        for f in &funcs {
            if f.inputs() != inputs || f.outputs() != 1 {
                return Err(Error::Invalid(
                    "cada función del array debe tener una sola salida".into(),
                ));
            }
        }
        let outputs = funcs.len();
        Ok(Function {
            kind: FunctionKind::Array {
                funcs,
                inputs,
                outputs,
            },
        })
    }

    /// Convierte una función de una salida en otra de tres salidas grises.
    pub(crate) fn gray_to_rgb(self) -> Result<Self, Error> {
        if self.outputs() != 1 {
            return Err(Error::Invalid(
                "el gris necesita una función de una salida".into(),
            ));
        }
        Ok(Function {
            kind: FunctionKind::GrayToRgb {
                inner: Box::new(self),
            },
        })
    }

    /// Número de entradas de la función.
    pub fn inputs(&self) -> usize {
        match &self.kind {
            FunctionKind::Type2 { .. } => 1,
            FunctionKind::Type4 { inputs, .. } => *inputs,
            FunctionKind::Array { inputs, .. } => *inputs,
            FunctionKind::GrayToRgb { inner } => inner.inputs(),
        }
    }

    /// Número de salidas de la función.
    pub fn outputs(&self) -> usize {
        match &self.kind {
            FunctionKind::Type2 { c0, .. } => c0.len(),
            FunctionKind::Type4 { outputs, .. } => *outputs,
            FunctionKind::Array { outputs, .. } => *outputs,
            FunctionKind::GrayToRgb { .. } => 3,
        }
    }

    /// Evalúa la función sobre `input` y escribe el resultado en `output`.
    pub fn eval(&self, input: &[f64], output: &mut [f64]) -> Result<(), Error> {
        match &self.kind {
            FunctionKind::Type2 {
                domain,
                c0,
                c1,
                n,
                range,
            } => {
                if input.is_empty() || output.len() < c0.len() {
                    return Err(Error::Invalid(
                        "tamaño de entrada o salida incorrecto".into(),
                    ));
                }
                let x = input[0];
                if x.is_nan() {
                    return Err(Error::Invalid("entrada no válida".into()));
                }
                let x = if x < domain[0] {
                    domain[0]
                } else if x > domain[1] {
                    domain[1]
                } else {
                    x
                };
                let p = power(x, *n)?;
                for i in 0..c0.len() {
                    let mut v = c0[i] + p * (c1[i] - c0[i]);
                    if !v.is_finite() {
                        return Err(Error::Invalid("resultado no finito".into()));
                    }
                    if let Some(r) = range {
                        let (lo, hi) = r[i];
                        if v < lo {
                            v = lo;
                        } else if v > hi {
                            v = hi;
                        }
                    }
                    output[i] = v;
                }
                Ok(())
            }
            FunctionKind::Type4 {
                program,
                inputs,
                outputs,
                domain,
                range,
            } => eval_type4(program, *inputs, *outputs, domain, range, input, output),
            FunctionKind::Array {
                funcs,
                inputs,
                outputs,
            } => {
                if input.len() < *inputs || output.len() < *outputs {
                    return Err(Error::Invalid(
                        "tamaño de entrada o salida incorrecto".into(),
                    ));
                }
                let mut tmp = [0.0f64; 1];
                for (i, f) in funcs.iter().enumerate() {
                    f.eval(input, &mut tmp)?;
                    output[i] = tmp[0];
                }
                Ok(())
            }
            FunctionKind::GrayToRgb { inner } => {
                if output.len() < 3 {
                    return Err(Error::Invalid("salida demasiado corta".into()));
                }
                let mut tmp = [0.0f64; 1];
                inner.eval(input, &mut tmp)?;
                output[0] = tmp[0];
                output[1] = tmp[0];
                output[2] = tmp[0];
                Ok(())
            }
        }
    }
}

fn build_type2(
    domain: [f64; 2],
    c0: Vec<f64>,
    c1: Vec<f64>,
    n: f64,
    range: Option<Vec<(f64, f64)>>,
) -> Result<Function, Error> {
    if !domain[0].is_finite() || !domain[1].is_finite() || domain[0] > domain[1] {
        return Err(Error::Invalid("Domain no válido".into()));
    }
    if c0.is_empty() || c0.len() != c1.len() {
        return Err(Error::Invalid(
            "C0 y C1 deben tener la misma longitud".into(),
        ));
    }
    if c0.iter().chain(c1.iter()).any(|v| !v.is_finite()) || !n.is_finite() {
        return Err(Error::Invalid("valor no finito en función tipo 2".into()));
    }
    if let Some(r) = &range {
        if r.len() != c0.len() {
            return Err(Error::Invalid("Range no coincide con las salidas".into()));
        }
        for &(lo, hi) in r {
            if !lo.is_finite() || !hi.is_finite() || lo > hi {
                return Err(Error::Invalid("Range no válido".into()));
            }
        }
    }
    Ok(Function {
        kind: FunctionKind::Type2 {
            domain,
            c0,
            c1,
            n,
            range,
        },
    })
}

fn power(x: f64, n: f64) -> Result<f64, Error> {
    let y = if x < 0.0 {
        if n.fract() == 0.0 {
            let mag = (-x).powf(n);
            if (n % 2.0).abs() == 1.0 { -mag } else { mag }
        } else {
            return Err(Error::Invalid("potencia no real".into()));
        }
    } else {
        x.powf(n)
    };
    if !y.is_finite() {
        return Err(Error::Invalid("resultado no finito".into()));
    }
    Ok(y)
}

fn eval_type4(
    program: &Program,
    inputs: usize,
    outputs: usize,
    domain: &[(f64, f64)],
    range: &[(f64, f64)],
    input: &[f64],
    output: &mut [f64],
) -> Result<(), Error> {
    if input.len() < inputs || output.len() < outputs {
        return Err(Error::Invalid(
            "tamaño de entrada o salida incorrecto".into(),
        ));
    }
    STACK.with(|cell| {
        let mut guard = cell.borrow_mut();
        let stack: &mut [Value; STACK_CAP] = &mut guard;
        let mut sp = 0usize;
        for i in 0..inputs {
            let mut v = input[i];
            if v.is_nan() {
                return Err(Error::Invalid("entrada no válida".into()));
            }
            let (lo, hi) = domain[i];
            if v < lo {
                v = lo;
            } else if v > hi {
                v = hi;
            }
            push(stack, &mut sp, Value::Real(v))?;
        }
        let code = &program.code;
        let mut pc = 0usize;
        while pc < code.len() {
            match code[pc] {
                Instr::Push(v) => {
                    push(stack, &mut sp, v)?;
                    pc += 1;
                }
                Instr::Op(op) => {
                    exec_op(op, stack, &mut sp)?;
                    pc += 1;
                }
                Instr::Jump(target) => {
                    if target > code.len() {
                        return Err(Error::Invalid("salto fuera del programa".into()));
                    }
                    pc = target;
                }
                Instr::JumpIfFalse(target) => {
                    if target > code.len() {
                        return Err(Error::Invalid("salto fuera del programa".into()));
                    }
                    let v = pop(stack, &mut sp)?;
                    match v {
                        Value::Bool(b) => {
                            if b {
                                pc += 1;
                            } else {
                                pc = target;
                            }
                        }
                        _ => return Err(Error::Invalid("se esperaba booleano".into())),
                    }
                }
            }
        }
        if sp < outputs {
            return Err(Error::Invalid("faltan salidas en la pila".into()));
        }
        let base = sp - outputs;
        for i in 0..outputs {
            let raw = match stack[base + i] {
                Value::Real(r) => r,
                Value::Int(n) => n as f64,
                Value::Bool(_) => return Err(Error::Invalid("salida booleana".into())),
            };
            if !raw.is_finite() {
                return Err(Error::Invalid("salida no finita".into()));
            }
            let (lo, hi) = range[i];
            let v = if raw < lo {
                lo
            } else if raw > hi {
                hi
            } else {
                raw
            };
            output[i] = v;
        }
        Ok(())
    })
}

fn push(stack: &mut [Value; STACK_CAP], sp: &mut usize, v: Value) -> Result<(), Error> {
    if *sp >= STACK_CAP {
        return Err(Error::Invalid("pila desbordada".into()));
    }
    stack[*sp] = v;
    *sp += 1;
    Ok(())
}

fn pop(stack: &mut [Value; STACK_CAP], sp: &mut usize) -> Result<Value, Error> {
    if *sp == 0 {
        return Err(Error::Invalid("pila corta".into()));
    }
    *sp -= 1;
    Ok(stack[*sp])
}

#[derive(Clone, Copy)]
enum Num {
    Int(i32),
    Real(f64),
}

impl Num {
    fn f64(self) -> f64 {
        match self {
            Num::Int(v) => v as f64,
            Num::Real(v) => v,
        }
    }
}

fn pop_num(stack: &mut [Value; STACK_CAP], sp: &mut usize) -> Result<Num, Error> {
    match pop(stack, sp)? {
        Value::Int(v) => Ok(Num::Int(v)),
        Value::Real(v) => Ok(Num::Real(v)),
        Value::Bool(_) => Err(Error::Invalid("se esperaba un número".into())),
    }
}

fn pop_int(stack: &mut [Value; STACK_CAP], sp: &mut usize) -> Result<i32, Error> {
    match pop(stack, sp)? {
        Value::Int(v) => Ok(v),
        _ => Err(Error::Invalid("se esperaba un entero".into())),
    }
}

fn finite(v: f64) -> Result<f64, Error> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(Error::Invalid("resultado no finito".into()))
    }
}

fn exec_op(op: Op, stack: &mut [Value; STACK_CAP], sp: &mut usize) -> Result<(), Error> {
    match op {
        Op::Add | Op::Sub | Op::Mul => {
            let b = pop_num(stack, sp)?;
            let a = pop_num(stack, sp)?;
            let v = match (a, b) {
                (Num::Int(x), Num::Int(y)) => {
                    let r = match op {
                        Op::Add => x.checked_add(y),
                        Op::Sub => x.checked_sub(y),
                        Op::Mul => x.checked_mul(y),
                        _ => unreachable!(),
                    };
                    match r {
                        Some(z) => Value::Int(z),
                        None => {
                            let (x, y) = (x as f64, y as f64);
                            let z = match op {
                                Op::Add => x + y,
                                Op::Sub => x - y,
                                Op::Mul => x * y,
                                _ => unreachable!(),
                            };
                            Value::Real(finite(z)?)
                        }
                    }
                }
                (a, b) => {
                    let (x, y) = (a.f64(), b.f64());
                    let z = match op {
                        Op::Add => x + y,
                        Op::Sub => x - y,
                        Op::Mul => x * y,
                        _ => unreachable!(),
                    };
                    Value::Real(finite(z)?)
                }
            };
            push(stack, sp, v)
        }
        Op::Div => {
            let b = pop_num(stack, sp)?.f64();
            let a = pop_num(stack, sp)?.f64();
            if b == 0.0 {
                return Err(Error::Invalid("división por cero".into()));
            }
            push(stack, sp, Value::Real(finite(a / b)?))
        }
        Op::Idiv => {
            let b = pop_int(stack, sp)?;
            let a = pop_int(stack, sp)?;
            if b == 0 {
                return Err(Error::Invalid("división por cero".into()));
            }
            if a == i32::MIN && b == -1 {
                return Err(Error::Invalid("desbordamiento en idiv".into()));
            }
            push(stack, sp, Value::Int(a / b))
        }
        Op::Mod => {
            let b = pop_int(stack, sp)?;
            let a = pop_int(stack, sp)?;
            if b == 0 {
                return Err(Error::Invalid("división por cero".into()));
            }
            let r = if a == i32::MIN && b == -1 { 0 } else { a % b };
            push(stack, sp, Value::Int(r))
        }
        Op::Neg => match pop_num(stack, sp)? {
            Num::Int(x) => match x.checked_neg() {
                Some(z) => push(stack, sp, Value::Int(z)),
                None => push(stack, sp, Value::Real(-(x as f64))),
            },
            Num::Real(x) => push(stack, sp, Value::Real(finite(-x)?)),
        },
        Op::Abs => match pop_num(stack, sp)? {
            Num::Int(x) => match x.checked_abs() {
                Some(z) => push(stack, sp, Value::Int(z)),
                None => push(stack, sp, Value::Real(-(x as f64))),
            },
            Num::Real(x) => push(stack, sp, Value::Real(finite(x.abs())?)),
        },
        Op::Ceiling | Op::Floor | Op::Round | Op::Truncate => match pop_num(stack, sp)? {
            Num::Int(x) => push(stack, sp, Value::Int(x)),
            Num::Real(x) => {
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
                push(stack, sp, Value::Real(finite(y)?))
            }
        },
        Op::Sqrt => {
            let x = pop_num(stack, sp)?.f64();
            if x < 0.0 {
                return Err(Error::Invalid("raíz de negativo".into()));
            }
            push(stack, sp, Value::Real(finite(x.sqrt())?))
        }
        Op::Sin | Op::Cos => {
            let x = pop_num(stack, sp)?.f64().to_radians();
            let y = if op == Op::Sin { x.sin() } else { x.cos() };
            push(stack, sp, Value::Real(finite(y)?))
        }
        Op::Atan => {
            let x = pop_num(stack, sp)?.f64();
            let y = pop_num(stack, sp)?.f64();
            let deg = if x == 0.0 && y == 0.0 {
                0.0
            } else {
                let mut d = y.atan2(x).to_degrees();
                if d < 0.0 {
                    d += 360.0;
                }
                if d >= 360.0 || d == 0.0 {
                    d = 0.0;
                }
                d
            };
            push(stack, sp, Value::Real(finite(deg)?))
        }
        Op::Exp => {
            let e = pop_num(stack, sp)?.f64();
            let base = pop_num(stack, sp)?.f64();
            let z = base.powf(e);
            if z.is_nan() {
                return Err(Error::Invalid("potencia no real".into()));
            }
            push(stack, sp, Value::Real(finite(z)?))
        }
        Op::Ln | Op::Log => {
            let x = pop_num(stack, sp)?.f64();
            if x <= 0.0 {
                return Err(Error::Invalid("logaritmo fuera de dominio".into()));
            }
            let y = if op == Op::Ln { x.ln() } else { x.log10() };
            push(stack, sp, Value::Real(finite(y)?))
        }
        Op::Cvi => match pop(stack, sp)? {
            Value::Int(x) => push(stack, sp, Value::Int(x)),
            Value::Real(x) => {
                let t = x.trunc();
                if !t.is_finite() || t < i32::MIN as f64 || t > i32::MAX as f64 {
                    return Err(Error::Invalid("cvi fuera de rango".into()));
                }
                push(stack, sp, Value::Int(t as i32))
            }
            Value::Bool(_) => Err(Error::Invalid("cvi necesita un número".into())),
        },
        Op::Cvr => match pop_num(stack, sp)? {
            Num::Int(x) => push(stack, sp, Value::Real(x as f64)),
            Num::Real(x) => push(stack, sp, Value::Real(x)),
        },
        Op::Eq | Op::Ne => {
            let b = pop(stack, sp)?;
            let a = pop(stack, sp)?;
            let eq = match (a, b) {
                (Value::Int(x), Value::Int(y)) => x == y,
                (Value::Int(x), Value::Real(y)) => x as f64 == y,
                (Value::Real(x), Value::Int(y)) => x == y as f64,
                (Value::Real(x), Value::Real(y)) => x == y,
                (Value::Bool(x), Value::Bool(y)) => x == y,
                _ => false,
            };
            push(stack, sp, Value::Bool(if op == Op::Eq { eq } else { !eq }))
        }
        Op::Gt | Op::Ge | Op::Lt | Op::Le => {
            let b = pop_num(stack, sp)?.f64();
            let a = pop_num(stack, sp)?.f64();
            let r = match op {
                Op::Gt => a > b,
                Op::Ge => a >= b,
                Op::Lt => a < b,
                Op::Le => a <= b,
                _ => unreachable!(),
            };
            push(stack, sp, Value::Bool(r))
        }
        Op::And | Op::Or | Op::Xor => {
            let b = pop(stack, sp)?;
            let a = pop(stack, sp)?;
            let v = match (a, b) {
                (Value::Bool(x), Value::Bool(y)) => Value::Bool(match op {
                    Op::And => x && y,
                    Op::Or => x || y,
                    Op::Xor => x != y,
                    _ => unreachable!(),
                }),
                (Value::Int(x), Value::Int(y)) => Value::Int(match op {
                    Op::And => x & y,
                    Op::Or => x | y,
                    Op::Xor => x ^ y,
                    _ => unreachable!(),
                }),
                _ => {
                    return Err(Error::Invalid(
                        "and/or/xor exigen dos enteros o dos booleanos".into(),
                    ));
                }
            };
            push(stack, sp, v)
        }
        Op::Not => {
            let v = match pop(stack, sp)? {
                Value::Bool(x) => Value::Bool(!x),
                Value::Int(x) => Value::Int(!x),
                Value::Real(_) => {
                    return Err(Error::Invalid("not exige entero o booleano".into()));
                }
            };
            push(stack, sp, v)
        }
        Op::Bitshift => {
            let s = pop_int(stack, sp)?;
            let a = pop_int(stack, sp)?;
            let r = if s == 0 {
                a
            } else if s >= 32 || s <= -32 {
                0
            } else if s > 0 {
                ((a as u32) << (s as u32)) as i32
            } else {
                ((a as u32) >> ((-s) as u32)) as i32
            };
            push(stack, sp, Value::Int(r))
        }
        Op::Pop => {
            pop(stack, sp)?;
            Ok(())
        }
        Op::Exch => {
            if *sp < 2 {
                return Err(Error::Invalid("pila corta".into()));
            }
            stack.swap(*sp - 1, *sp - 2);
            Ok(())
        }
        Op::Dup => {
            if *sp == 0 {
                return Err(Error::Invalid("pila corta".into()));
            }
            let v = stack[*sp - 1];
            push(stack, sp, v)
        }
        Op::Copy => {
            let n = pop_int(stack, sp)?;
            if n < 0 {
                return Err(Error::Invalid("copy con n negativo".into()));
            }
            let n = n as usize;
            if n > *sp {
                return Err(Error::Invalid("copy con n mayor que la pila".into()));
            }
            let base = *sp - n;
            for i in 0..n {
                let v = stack[base + i];
                push(stack, sp, v)?;
            }
            Ok(())
        }
        Op::Index => {
            let n = pop_int(stack, sp)?;
            if n < 0 || n as usize >= *sp {
                return Err(Error::Invalid("index fuera de la pila".into()));
            }
            let v = stack[*sp - 1 - n as usize];
            push(stack, sp, v)
        }
        Op::Roll => {
            let j = pop_int(stack, sp)?;
            let n = pop_int(stack, sp)?;
            if n < 0 {
                return Err(Error::Invalid("roll con n negativo".into()));
            }
            let n = n as usize;
            if n > *sp {
                return Err(Error::Invalid("roll con n mayor que la pila".into()));
            }
            if n > 1 {
                let r = j.rem_euclid(n as i32) as usize;
                if r != 0 {
                    stack[*sp - n..*sp].rotate_right(r);
                }
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Léxico y compilación del tipo 4
// ---------------------------------------------------------------------------

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
}

enum Tok<'a> {
    Value(Value),
    Word(&'a [u8]),
    LBrace,
    RBrace,
    Eof,
}

fn is_space(b: u8) -> bool {
    b <= b' '
}

impl<'a> Lexer<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip(&mut self) {
        loop {
            while self.pos < self.bytes.len() && is_space(self.bytes[self.pos]) {
                self.pos += 1;
            }
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'%' {
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'\n'
                    && self.bytes[self.pos] != b'\r'
                {
                    self.pos += 1;
                }
                continue;
            }
            break;
        }
    }

    fn next(&mut self) -> Result<Tok<'a>, Error> {
        self.skip();
        if self.pos >= self.bytes.len() {
            return Ok(Tok::Eof);
        }
        match self.bytes[self.pos] {
            b'{' => {
                self.pos += 1;
                Ok(Tok::LBrace)
            }
            b'}' => {
                self.pos += 1;
                Ok(Tok::RBrace)
            }
            _ => {
                let start = self.pos;
                let bytes = self.bytes;
                let len = bytes.len();
                let mut pos = start;
                while pos < len {
                    let b = bytes[pos];
                    if b <= b' ' || b == b'{' || b == b'}' || b == b'%' {
                        break;
                    }
                    pos += 1;
                }
                self.pos = pos;
                let word = &bytes[start..pos];
                match parse_number(word)? {
                    Some(v) => Ok(Tok::Value(v)),
                    None => Ok(Tok::Word(word)),
                }
            }
        }
    }
}

fn parse_number(word: &[u8]) -> Result<Option<Value>, Error> {
    let first = word[0];
    let numeric = first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.');
    if !numeric {
        return Ok(None);
    }
    if word.len() == 1 && first.is_ascii_digit() {
        return Ok(Some(Value::Int((first - b'0') as i32)));
    }
    let mut i = 0;
    if matches!(word[0], b'+' | b'-') {
        i += 1;
    }
    let mut digits = 0;
    while i < word.len() && word[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    let mut has_dot = false;
    if i < word.len() && word[i] == b'.' {
        has_dot = true;
        i += 1;
        while i < word.len() && word[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return Err(Error::Invalid("número PostScript no válido".into()));
    }
    let mut has_exp = false;
    if i < word.len() && matches!(word[i], b'e' | b'E') {
        has_exp = true;
        i += 1;
        if i < word.len() && matches!(word[i], b'+' | b'-') {
            i += 1;
        }
        let mut d = 0;
        while i < word.len() && word[i].is_ascii_digit() {
            i += 1;
            d += 1;
        }
        if d == 0 {
            return Err(Error::Invalid("número PostScript no válido".into()));
        }
    }
    if i != word.len() {
        return Err(Error::Invalid("número PostScript no válido".into()));
    }
    if !has_dot && !has_exp {
        let mut neg = false;
        let mut j = 0usize;
        if word[0] == b'-' {
            neg = true;
            j = 1;
        } else if word[0] == b'+' {
            j = 1;
        }
        let mut acc = 0i64;
        let mut ok = true;
        while j < word.len() {
            let d = (word[j] - b'0') as i64;
            match acc.checked_mul(10).and_then(|x| x.checked_add(d)) {
                Some(v) => acc = v,
                None => {
                    ok = false;
                    break;
                }
            }
            j += 1;
        }
        if ok {
            let v = if neg { -acc } else { acc };
            if (i32::MIN as i64..=i32::MAX as i64).contains(&v) {
                return Ok(Some(Value::Int(v as i32)));
            }
            if (v as f64).is_finite() {
                return Ok(Some(Value::Real(v as f64)));
            }
        }
    }
    let s = std::str::from_utf8(word)
        .map_err(|_| Error::Invalid("número PostScript no válido".into()))?;
    let r: f64 = s
        .parse()
        .map_err(|_| Error::Invalid("número PostScript no válido".into()))?;
    if !r.is_finite() {
        return Err(Error::Invalid("número PostScript no finito".into()));
    }
    Ok(Some(Value::Real(r)))
}

fn lookup_op(word: &[u8]) -> Option<Op> {
    let op = match word.len() {
        2 => match word {
            b"eq" => Op::Eq,
            b"ne" => Op::Ne,
            b"gt" => Op::Gt,
            b"ge" => Op::Ge,
            b"lt" => Op::Lt,
            b"le" => Op::Le,
            b"or" => Op::Or,
            b"ln" => Op::Ln,
            _ => return None,
        },
        3 => match word {
            b"add" => Op::Add,
            b"sub" => Op::Sub,
            b"mul" => Op::Mul,
            b"div" => Op::Div,
            b"mod" => Op::Mod,
            b"neg" => Op::Neg,
            b"abs" => Op::Abs,
            b"sin" => Op::Sin,
            b"cos" => Op::Cos,
            b"exp" => Op::Exp,
            b"log" => Op::Log,
            b"cvi" => Op::Cvi,
            b"cvr" => Op::Cvr,
            b"and" => Op::And,
            b"xor" => Op::Xor,
            b"not" => Op::Not,
            b"pop" => Op::Pop,
            b"dup" => Op::Dup,
            _ => return None,
        },
        4 => match word {
            b"idiv" => Op::Idiv,
            b"sqrt" => Op::Sqrt,
            b"atan" => Op::Atan,
            b"exch" => Op::Exch,
            b"copy" => Op::Copy,
            b"roll" => Op::Roll,
            _ => return None,
        },
        5 => match word {
            b"floor" => Op::Floor,
            b"round" => Op::Round,
            b"index" => Op::Index,
            _ => return None,
        },
        7 => match word {
            b"ceiling" => Op::Ceiling,
            _ => return None,
        },
        8 => match word {
            b"truncate" => Op::Truncate,
            b"bitshift" => Op::Bitshift,
            _ => return None,
        },
        _ => return None,
    };
    Some(op)
}

enum Frame {
    Outer,
    Block { jf: usize },
    SecondBlock { je: usize },
}

enum Pending {
    First { jf: usize },
    Second { je: usize },
}

fn patch_jump(code: &mut [Instr], idx: usize, target: usize) -> Result<(), Error> {
    match code.get_mut(idx) {
        Some(Instr::Jump(t)) | Some(Instr::JumpIfFalse(t)) => {
            *t = target;
            Ok(())
        }
        _ => Err(Error::Invalid("salto interno sin parchear".into())),
    }
}

impl Program {
    /// Lee el código PostScript y lo compila a instrucciones planas.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let mut lex = Lexer::new(bytes);
        let mut code: Vec<Instr> = Vec::with_capacity(bytes.len() / 3);
        let mut frames: Vec<Frame> = Vec::new();
        let mut pending: Option<Pending> = None;
        let mut outer_seen = false;
        let mut outer_closed = false;
        let mut started = false;
        loop {
            let tok = lex.next()?;
            if outer_closed && !matches!(tok, Tok::Eof) {
                return Err(Error::Invalid("contenido tras el programa".into()));
            }
            match tok {
                Tok::Eof => {
                    if pending.is_some() {
                        return Err(Error::Invalid("falta if o ifelse".into()));
                    }
                    if !frames.is_empty() {
                        return Err(Error::Invalid("falta cerrar llave".into()));
                    }
                    break;
                }
                Tok::LBrace => match pending.take() {
                    Some(Pending::First { jf }) => {
                        let je = code.len();
                        code.push(Instr::Jump(usize::MAX));
                        let else_start = code.len();
                        patch_jump(&mut code, jf, else_start)?;
                        frames.push(Frame::SecondBlock { je });
                    }
                    Some(Pending::Second { .. }) => {
                        return Err(Error::Invalid("se esperaba ifelse".into()));
                    }
                    None => {
                        if !started && !outer_seen && frames.is_empty() {
                            started = true;
                            outer_seen = true;
                            frames.push(Frame::Outer);
                        } else {
                            started = true;
                            let jf = code.len();
                            code.push(Instr::JumpIfFalse(usize::MAX));
                            frames.push(Frame::Block { jf });
                        }
                    }
                },
                Tok::RBrace => {
                    if pending.is_some() {
                        return Err(Error::Invalid("se esperaba if o ifelse".into()));
                    }
                    let frame = frames
                        .pop()
                        .ok_or_else(|| Error::Invalid("llave de cierre sin apertura".into()))?;
                    match frame {
                        Frame::Outer => outer_closed = true,
                        Frame::Block { jf } => pending = Some(Pending::First { jf }),
                        Frame::SecondBlock { je } => pending = Some(Pending::Second { je }),
                    }
                }
                Tok::Value(v) => {
                    if pending.is_some() {
                        return Err(Error::Invalid("se esperaba if o ifelse".into()));
                    }
                    started = true;
                    code.push(Instr::Push(v));
                }
                Tok::Word(w) => {
                    if let Some(p) = pending.take() {
                        match (p, w) {
                            (Pending::First { jf }, b"if") => {
                                let target = code.len();
                                patch_jump(&mut code, jf, target)?;
                            }
                            (Pending::Second { je }, b"ifelse") => {
                                let target = code.len();
                                patch_jump(&mut code, je, target)?;
                            }
                            _ => return Err(Error::Invalid("se esperaba if o ifelse".into())),
                        }
                        continue;
                    }
                    if w == b"if" || w == b"ifelse" {
                        return Err(Error::Invalid("falta bloque antes de if/ifelse".into()));
                    }
                    started = true;
                    match w {
                        b"true" => code.push(Instr::Push(Value::Bool(true))),
                        b"false" => code.push(Instr::Push(Value::Bool(false))),
                        other => match lookup_op(other) {
                            Some(op) => code.push(Instr::Op(op)),
                            None => {
                                return Err(Error::Unsupported(format!(
                                    "operador PostScript {}",
                                    String::from_utf8_lossy(other)
                                )));
                            }
                        },
                    }
                }
            }
        }
        for instr in &code {
            if let Instr::Jump(t) | Instr::JumpIfFalse(t) = instr
                && *t == usize::MAX
            {
                return Err(Error::Invalid("salto sin parchear".into()));
            }
        }
        Ok(Program { code })
    }

    /// Comprueba tipos y profundidad de pila que se conocen al compilar.
    pub(crate) fn analyze(&self, inputs: usize, outputs: usize) -> Result<usize, Error> {
        if inputs == 0 || inputs > STACK_CAP {
            return Err(Error::Invalid("número de entradas no válido".into()));
        }
        let initial = AbsState::Known(vec![Abs::Real; inputs]);
        let mut current = Some(initial);
        let mut pending: Vec<(usize, AbsState)> = Vec::new();
        let mut max_depth = inputs;
        let n = self.code.len();
        let mut pc = 0usize;
        while pc < n {
            if !pending.is_empty()
                && let Some(pos) = pending.iter().position(|(target, _)| *target == pc)
            {
                let (_, st) = pending.remove(pos);
                current = Some(match current.take() {
                    Some(cur) => merge_states(cur, st),
                    None => st,
                });
            }
            let Some(state) = current.take() else {
                pc += 1;
                continue;
            };
            let depth_max = state.max_depth();
            if depth_max > STACK_CAP {
                return Err(Error::Invalid("pila demasiado profunda".into()));
            }
            max_depth = max_depth.max(depth_max);
            let instr = self.code[pc];
            match instr {
                Instr::Jump(target) => {
                    if target <= pc || target > n {
                        return Err(Error::Invalid("salto fuera del programa".into()));
                    }
                    store_pending(&mut pending, target, state)?;
                }
                Instr::JumpIfFalse(target) => {
                    if target <= pc || target > n {
                        return Err(Error::Invalid("salto fuera del programa".into()));
                    }
                    let state = step_jump_if_false(state)?;
                    let d = state.max_depth();
                    if d > STACK_CAP {
                        return Err(Error::Invalid("pila demasiado profunda".into()));
                    }
                    max_depth = max_depth.max(d);
                    store_pending(&mut pending, target, state.clone())?;
                    current = Some(state);
                }
                Instr::Push(v) => {
                    let state = step_push(state, v)?;
                    let d = state.max_depth();
                    if d > STACK_CAP {
                        return Err(Error::Invalid("pila demasiado profunda".into()));
                    }
                    max_depth = max_depth.max(d);
                    current = Some(state);
                }
                Instr::Op(op) => {
                    let state = step_op(state, op)?;
                    let d = state.max_depth();
                    if d > STACK_CAP {
                        return Err(Error::Invalid("pila demasiado profunda".into()));
                    }
                    max_depth = max_depth.max(d);
                    current = Some(state);
                }
            }
            pc += 1;
        }
        if let Some(pos) = pending.iter().position(|(target, _)| *target == n) {
            let (_, st) = pending.remove(pos);
            current = Some(match current.take() {
                Some(cur) => merge_states(cur, st),
                None => st,
            });
        }
        let final_state =
            current.ok_or_else(|| Error::Invalid("el programa no llega al final".into()))?;
        if final_state.max_depth() < outputs {
            return Err(Error::Invalid("faltan salidas en la pila".into()));
        }
        if let AbsState::Known(v) = &final_state {
            for item in &v[v.len() - outputs..] {
                if matches!(item, Abs::Bool(_)) {
                    return Err(Error::Invalid("salida booleana".into()));
                }
            }
        }
        Ok(max_depth)
    }
}

// ---------------------------------------------------------------------------
// Análisis abstracto de pila para el tipo 4
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Abs {
    Int(Option<i32>),
    Real,
    Num,
    Bool(Option<bool>),
    Any,
}

#[derive(Clone, Copy, Debug)]
enum AbsNum {
    Int(Option<i32>),
    Real,
    Num,
    Any,
}

#[derive(Clone, Debug)]
enum AbsState {
    Known(Vec<Abs>),
    Range { min: usize, max: usize },
}

impl AbsState {
    fn max_depth(&self) -> usize {
        match self {
            AbsState::Known(v) => v.len(),
            AbsState::Range { max, .. } => *max,
        }
    }
}

fn join_abs(a: Abs, b: Abs) -> Abs {
    if a == b {
        return a;
    }
    match (a, b) {
        (Abs::Any, _) | (_, Abs::Any) => Abs::Any,
        (Abs::Int(x), Abs::Int(y)) => {
            if x == y {
                Abs::Int(x)
            } else {
                Abs::Int(None)
            }
        }
        (Abs::Bool(x), Abs::Bool(y)) => {
            if x == y {
                Abs::Bool(x)
            } else {
                Abs::Bool(None)
            }
        }
        (Abs::Int(_), Abs::Real)
        | (Abs::Real, Abs::Int(_))
        | (Abs::Int(_), Abs::Num)
        | (Abs::Num, Abs::Int(_))
        | (Abs::Num, Abs::Real)
        | (Abs::Real, Abs::Num)
        | (Abs::Num, Abs::Num) => Abs::Num,
        (Abs::Real, Abs::Real) => Abs::Real,
        _ => Abs::Any,
    }
}

fn merge_states(a: AbsState, b: AbsState) -> AbsState {
    match (a, b) {
        (AbsState::Known(mut x), AbsState::Known(y)) => {
            if x.len() == y.len() {
                for (u, v) in x.iter_mut().zip(y) {
                    *u = join_abs(*u, v);
                }
                AbsState::Known(x)
            } else {
                AbsState::Range {
                    min: x.len().min(y.len()),
                    max: x.len().max(y.len()),
                }
            }
        }
        (AbsState::Known(x), AbsState::Range { min, max }) => AbsState::Range {
            min: x.len().min(min),
            max: x.len().max(max),
        },
        (AbsState::Range { min, max }, AbsState::Known(x)) => AbsState::Range {
            min: x.len().min(min),
            max: x.len().max(max),
        },
        (
            AbsState::Range {
                min: min1,
                max: max1,
            },
            AbsState::Range {
                min: min2,
                max: max2,
            },
        ) => AbsState::Range {
            min: min1.min(min2),
            max: max1.max(max2),
        },
    }
}

fn store_pending(
    pending: &mut Vec<(usize, AbsState)>,
    target: usize,
    state: AbsState,
) -> Result<(), Error> {
    if state.max_depth() > STACK_CAP {
        return Err(Error::Invalid("pila demasiado profunda".into()));
    }
    if let Some(pos) = pending.iter().position(|(t, _)| *t == target) {
        let merged = merge_states(pending[pos].1.clone(), state);
        if merged.max_depth() > STACK_CAP {
            return Err(Error::Invalid("pila demasiado profunda".into()));
        }
        pending[pos].1 = merged;
    } else {
        pending.push((target, state));
    }
    Ok(())
}

fn step_push(state: AbsState, value: Value) -> Result<AbsState, Error> {
    let abs = match value {
        Value::Int(v) => Abs::Int(Some(v)),
        Value::Real(_) => Abs::Real,
        Value::Bool(v) => Abs::Bool(Some(v)),
    };
    match state {
        AbsState::Known(mut v) => {
            if v.len() >= STACK_CAP {
                return Err(Error::Invalid("pila demasiado profunda".into()));
            }
            v.push(abs);
            Ok(AbsState::Known(v))
        }
        AbsState::Range { min, max } => {
            if max >= STACK_CAP {
                return Err(Error::Invalid("pila demasiado profunda".into()));
            }
            Ok(AbsState::Range {
                min: min + 1,
                max: max + 1,
            })
        }
    }
}

fn step_jump_if_false(state: AbsState) -> Result<AbsState, Error> {
    match state {
        AbsState::Known(mut v) => {
            let top = v.pop().ok_or_else(|| Error::Invalid("pila corta".into()))?;
            match top {
                Abs::Bool(_) | Abs::Any => Ok(AbsState::Known(v)),
                _ => Err(Error::Invalid("se esperaba un booleano".into())),
            }
        }
        AbsState::Range { min, max } => {
            if max == 0 {
                return Err(Error::Invalid("pila corta".into()));
            }
            Ok(AbsState::Range {
                min: min.saturating_sub(1),
                max: max - 1,
            })
        }
    }
}

fn range_effect(min: usize, max: usize, pops: usize, pushes: usize) -> Result<AbsState, Error> {
    if max < pops {
        return Err(Error::Invalid("pila corta".into()));
    }
    let min2 = min.saturating_sub(pops);
    let max2 = max - pops + pushes;
    if max2 > STACK_CAP {
        return Err(Error::Invalid("pila demasiado profunda".into()));
    }
    Ok(AbsState::Range {
        min: min2,
        max: max2,
    })
}

fn pop_abs(v: &mut Vec<Abs>) -> Result<Abs, Error> {
    v.pop().ok_or_else(|| Error::Invalid("pila corta".into()))
}

fn pop_abs_num(v: &mut Vec<Abs>) -> Result<AbsNum, Error> {
    let a = pop_abs(v)?;
    match a {
        Abs::Int(c) => Ok(AbsNum::Int(c)),
        Abs::Real => Ok(AbsNum::Real),
        Abs::Num => Ok(AbsNum::Num),
        Abs::Any => Ok(AbsNum::Any),
        Abs::Bool(_) => Err(Error::Invalid("se esperaba un número".into())),
    }
}

fn arithmetic_result(op: Op, a: AbsNum, b: AbsNum) -> Abs {
    match (a, b) {
        (AbsNum::Any, _) | (_, AbsNum::Any) => Abs::Any,
        (AbsNum::Int(x), AbsNum::Int(y)) => {
            if let (Some(x), Some(y)) = (x, y) {
                let r = match op {
                    Op::Add => x.checked_add(y),
                    Op::Sub => x.checked_sub(y),
                    Op::Mul => x.checked_mul(y),
                    _ => unreachable!(),
                };
                match r {
                    Some(z) => Abs::Int(Some(z)),
                    None => Abs::Real,
                }
            } else {
                Abs::Int(None)
            }
        }
        (AbsNum::Real, _) | (_, AbsNum::Real) => Abs::Real,
        _ => Abs::Num,
    }
}

fn as_int_abs(a: AbsNum) -> Result<Abs, Error> {
    match a {
        AbsNum::Real => Err(Error::Invalid("se esperaba un entero".into())),
        AbsNum::Int(c) => Ok(Abs::Int(c)),
        AbsNum::Num => Ok(Abs::Int(None)),
        AbsNum::Any => Ok(Abs::Any),
    }
}

fn step_op(state: AbsState, op: Op) -> Result<AbsState, Error> {
    match state {
        AbsState::Range { min, max } => match op {
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Idiv
            | Op::Mod
            | Op::Atan
            | Op::Exp
            | Op::Eq
            | Op::Ne
            | Op::Gt
            | Op::Ge
            | Op::Lt
            | Op::Le
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::Bitshift => range_effect(min, max, 2, 1),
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
            | Op::Not => range_effect(min, max, 1, 1),
            Op::Pop => range_effect(min, max, 1, 0),
            Op::Exch => range_effect(min, max, 2, 2),
            Op::Dup => range_effect(min, max, 1, 2),
            Op::Index => range_effect(min, max, 1, 1),
            Op::Roll => range_effect(min, max, 2, 0),
            Op::Copy => {
                if max == 0 {
                    return Err(Error::Invalid("pila corta".into()));
                }
                let max2 = 2 * (max - 1);
                if max2 > STACK_CAP {
                    return Err(Error::Invalid("pila demasiado profunda".into()));
                }
                Ok(AbsState::Range {
                    min: min.saturating_sub(1),
                    max: max2,
                })
            }
        },
        AbsState::Known(mut v) => {
            match op {
                Op::Add | Op::Sub | Op::Mul => {
                    let b = pop_abs_num(&mut v)?;
                    let a = pop_abs_num(&mut v)?;
                    v.push(arithmetic_result(op, a, b));
                }
                Op::Div => {
                    pop_abs_num(&mut v)?;
                    pop_abs_num(&mut v)?;
                    v.push(Abs::Real);
                }
                Op::Idiv | Op::Mod => {
                    let b = pop_abs_num(&mut v)?;
                    let a = pop_abs_num(&mut v)?;
                    match (a, b) {
                        (AbsNum::Int(Some(x)), AbsNum::Int(Some(y))) => {
                            let r = if op == Op::Idiv {
                                if y == 0 || (x == i32::MIN && y == -1) {
                                    None
                                } else {
                                    Some(x / y)
                                }
                            } else if y == 0 {
                                None
                            } else if x == i32::MIN && y == -1 {
                                Some(0)
                            } else {
                                Some(x % y)
                            };
                            v.push(match r {
                                Some(r) => Abs::Int(Some(r)),
                                None => Abs::Int(None),
                            });
                        }
                        (AbsNum::Int(_), AbsNum::Int(_)) => v.push(Abs::Int(None)),
                        (AbsNum::Real, _) | (_, AbsNum::Real) => {
                            return Err(Error::Invalid("se esperaba un entero".into()));
                        }
                        (AbsNum::Any, _) | (_, AbsNum::Any) => v.push(Abs::Any),
                        _ => v.push(Abs::Int(None)),
                    }
                }
                Op::Neg | Op::Abs => {
                    let a = pop_abs_num(&mut v)?;
                    let r = match a {
                        AbsNum::Int(c) => match c {
                            Some(x) => {
                                let z = if op == Op::Neg {
                                    x.checked_neg()
                                } else {
                                    x.checked_abs()
                                };
                                match z {
                                    Some(z) => Abs::Int(Some(z)),
                                    None => Abs::Real,
                                }
                            }
                            None => Abs::Int(None),
                        },
                        AbsNum::Real => Abs::Real,
                        AbsNum::Num => Abs::Num,
                        AbsNum::Any => Abs::Any,
                    };
                    v.push(r);
                }
                Op::Ceiling | Op::Floor | Op::Round | Op::Truncate => {
                    let a = pop_abs_num(&mut v)?;
                    let r = match a {
                        AbsNum::Int(c) => Abs::Int(c),
                        AbsNum::Real => Abs::Real,
                        AbsNum::Num => Abs::Num,
                        AbsNum::Any => Abs::Any,
                    };
                    v.push(r);
                }
                Op::Sqrt => {
                    pop_abs_num(&mut v)?;
                    v.push(Abs::Real);
                }
                Op::Sin | Op::Cos => {
                    pop_abs_num(&mut v)?;
                    v.push(Abs::Real);
                }
                Op::Atan | Op::Exp => {
                    pop_abs_num(&mut v)?;
                    pop_abs_num(&mut v)?;
                    v.push(Abs::Real);
                }
                Op::Ln | Op::Log => {
                    pop_abs_num(&mut v)?;
                    v.push(Abs::Real);
                }
                Op::Cvi => {
                    let a = pop_abs_num(&mut v)?;
                    let r = match a {
                        AbsNum::Int(c) => Abs::Int(c),
                        AbsNum::Real | AbsNum::Num => Abs::Int(None),
                        AbsNum::Any => Abs::Any,
                    };
                    v.push(r);
                }
                Op::Cvr => {
                    let a = pop_abs_num(&mut v)?;
                    let r = match a {
                        AbsNum::Int(_) | AbsNum::Real | AbsNum::Num => Abs::Real,
                        AbsNum::Any => Abs::Any,
                    };
                    v.push(r);
                }
                Op::Eq | Op::Ne => {
                    let b = pop_abs(&mut v)?;
                    let a = pop_abs(&mut v)?;
                    let r = match (a, b) {
                        (Abs::Int(Some(x)), Abs::Int(Some(y))) => {
                            let eq = x == y;
                            Abs::Bool(Some(if op == Op::Eq { eq } else { !eq }))
                        }
                        (Abs::Bool(Some(x)), Abs::Bool(Some(y))) => {
                            let eq = x == y;
                            Abs::Bool(Some(if op == Op::Eq { eq } else { !eq }))
                        }
                        _ => Abs::Bool(None),
                    };
                    v.push(r);
                }
                Op::Gt | Op::Ge | Op::Lt | Op::Le => {
                    let b = pop_abs_num(&mut v)?;
                    let a = pop_abs_num(&mut v)?;
                    let r = match (a, b) {
                        (AbsNum::Int(Some(x)), AbsNum::Int(Some(y))) => {
                            let b = match op {
                                Op::Gt => x > y,
                                Op::Ge => x >= y,
                                Op::Lt => x < y,
                                Op::Le => x <= y,
                                _ => unreachable!(),
                            };
                            Abs::Bool(Some(b))
                        }
                        _ => Abs::Bool(None),
                    };
                    v.push(r);
                }
                Op::And | Op::Or | Op::Xor => {
                    let b = pop_abs(&mut v)?;
                    let a = pop_abs(&mut v)?;
                    let r = match (a, b) {
                        (Abs::Bool(x), Abs::Bool(y)) => match (x, y) {
                            (Some(x), Some(y)) => Abs::Bool(Some(match op {
                                Op::And => x && y,
                                Op::Or => x || y,
                                Op::Xor => x != y,
                                _ => unreachable!(),
                            })),
                            _ => Abs::Bool(None),
                        },
                        (Abs::Int(x), Abs::Int(y)) => match (x, y) {
                            (Some(x), Some(y)) => Abs::Int(Some(match op {
                                Op::And => x & y,
                                Op::Or => x | y,
                                Op::Xor => x ^ y,
                                _ => unreachable!(),
                            })),
                            _ => Abs::Int(None),
                        },
                        (Abs::Int(_), Abs::Num)
                        | (Abs::Num, Abs::Int(_))
                        | (Abs::Num, Abs::Num) => Abs::Int(None),
                        (Abs::Any, _) | (_, Abs::Any) => Abs::Any,
                        (Abs::Real, _) | (_, Abs::Real) => {
                            return Err(Error::Invalid(
                                "and/or/xor exigen enteros o booleanos".into(),
                            ));
                        }
                        _ => {
                            return Err(Error::Invalid(
                                "and/or/xor exigen dos enteros o dos booleanos".into(),
                            ));
                        }
                    };
                    v.push(r);
                }
                Op::Not => {
                    let a = pop_abs(&mut v)?;
                    let r = match a {
                        Abs::Bool(Some(b)) => Abs::Bool(Some(!b)),
                        Abs::Bool(None) => Abs::Bool(None),
                        Abs::Int(Some(x)) => Abs::Int(Some(!x)),
                        Abs::Int(None) => Abs::Int(None),
                        Abs::Real => {
                            return Err(Error::Invalid("not exige entero o booleano".into()));
                        }
                        Abs::Num => Abs::Int(None),
                        Abs::Any => Abs::Any,
                    };
                    v.push(r);
                }
                Op::Bitshift => {
                    let s = pop_abs_num(&mut v)?;
                    let a = pop_abs_num(&mut v)?;
                    let sb = as_int_abs(s)?;
                    let ab = as_int_abs(a)?;
                    let r = match (ab, sb) {
                        (Abs::Int(Some(x)), Abs::Int(Some(s))) => {
                            let r = if s == 0 {
                                x
                            } else if s >= 32 || s <= -32 {
                                0
                            } else if s > 0 {
                                ((x as u32) << (s as u32)) as i32
                            } else {
                                ((x as u32) >> ((-s) as u32)) as i32
                            };
                            Abs::Int(Some(r))
                        }
                        (Abs::Any, _) | (_, Abs::Any) => Abs::Any,
                        _ => Abs::Int(None),
                    };
                    v.push(r);
                }
                Op::Pop => {
                    pop_abs(&mut v)?;
                }
                Op::Exch => {
                    if v.len() < 2 {
                        return Err(Error::Invalid("pila corta".into()));
                    }
                    let n = v.len();
                    v.swap(n - 1, n - 2);
                }
                Op::Dup => {
                    let top = *v
                        .last()
                        .ok_or_else(|| Error::Invalid("pila corta".into()))?;
                    if v.len() >= STACK_CAP {
                        return Err(Error::Invalid("pila demasiado profunda".into()));
                    }
                    v.push(top);
                }
                Op::Copy => {
                    let a = pop_abs_num(&mut v)?;
                    match a {
                        AbsNum::Int(Some(n)) => {
                            if n < 0 {
                                return Err(Error::Invalid("copy con n negativo".into()));
                            }
                            let n = n as usize;
                            if n > v.len() {
                                return Err(Error::Invalid("copy con n mayor que la pila".into()));
                            }
                            let base = v.len() - n;
                            let copied: Vec<Abs> = v[base..].to_vec();
                            if v.len() + copied.len() > STACK_CAP {
                                return Err(Error::Invalid("pila demasiado profunda".into()));
                            }
                            v.extend(copied);
                        }
                        AbsNum::Int(None) => {
                            let remaining = v.len();
                            let max = 2 * remaining;
                            if max > STACK_CAP {
                                return Err(Error::Invalid("pila demasiado profunda".into()));
                            }
                            return Ok(AbsState::Range {
                                min: remaining,
                                max,
                            });
                        }
                        AbsNum::Real => {
                            return Err(Error::Invalid("copy exige un entero".into()));
                        }
                        AbsNum::Num => {
                            let remaining = v.len();
                            let max = 2 * remaining;
                            if max > STACK_CAP {
                                return Err(Error::Invalid("pila demasiado profunda".into()));
                            }
                            return Ok(AbsState::Range {
                                min: remaining,
                                max,
                            });
                        }
                        AbsNum::Any => {
                            let remaining = v.len();
                            let max = 2 * remaining;
                            if max > STACK_CAP {
                                return Err(Error::Invalid("pila demasiado profunda".into()));
                            }
                            return Ok(AbsState::Range {
                                min: remaining,
                                max,
                            });
                        }
                    }
                }
                Op::Index => {
                    let a = pop_abs_num(&mut v)?;
                    match a {
                        AbsNum::Int(Some(n)) => {
                            if n < 0 || n as usize >= v.len() {
                                return Err(Error::Invalid("index fuera de la pila".into()));
                            }
                            let chosen = v[v.len() - 1 - n as usize];
                            v.push(chosen);
                        }
                        AbsNum::Int(None) | AbsNum::Num | AbsNum::Any => {
                            v.push(Abs::Any);
                        }
                        AbsNum::Real => {
                            return Err(Error::Invalid("index exige un entero".into()));
                        }
                    }
                }
                Op::Roll => {
                    let j = pop_abs_num(&mut v)?;
                    let n = pop_abs_num(&mut v)?;
                    match (n, j) {
                        (AbsNum::Int(Some(n)), AbsNum::Int(Some(j))) => {
                            if n < 0 || n as usize > v.len() {
                                return Err(Error::Invalid("roll fuera de la pila".into()));
                            }
                            let n = n as usize;
                            if n > 1 {
                                let r = j.rem_euclid(n as i32) as usize;
                                if r != 0 {
                                    let base = v.len() - n;
                                    v[base..].rotate_right(r);
                                }
                            }
                        }
                        (AbsNum::Real, _) | (_, AbsNum::Real) => {
                            return Err(Error::Invalid("roll exige enteros".into()));
                        }
                        (AbsNum::Int(_), AbsNum::Int(_)) => {
                            if let AbsNum::Int(Some(n)) = n {
                                if n < 0 || n as usize > v.len() {
                                    return Err(Error::Invalid("roll fuera de la pila".into()));
                                }
                                let n = n as usize;
                                if n > 0 {
                                    let base = v.len() - n;
                                    v[base..].fill(Abs::Any);
                                }
                            } else {
                                v.fill(Abs::Any);
                            }
                        }
                        _ => {
                            v.fill(Abs::Any);
                        }
                    }
                }
            }
            Ok(AbsState::Known(v))
        }
    }
}

// ---------------------------------------------------------------------------
// Lectura de diccionarios de función
// ---------------------------------------------------------------------------

fn required(doc: &Document, dict: &Dict, key: &[u8], what: &'static str) -> Result<Obj, Error> {
    let v = dict.get(key).ok_or(Error::Missing(what))?;
    let obj = doc.deref(v)?;
    if matches!(obj, Obj::Null) {
        return Err(Error::Missing(what));
    }
    Ok(obj)
}

fn optional(doc: &Document, dict: &Dict, key: &[u8]) -> Result<Option<Obj>, Error> {
    match dict.get(key) {
        Some(v) => {
            let obj = doc.deref(v)?;
            if matches!(obj, Obj::Null) {
                Ok(None)
            } else {
                Ok(Some(obj))
            }
        }
        None => Ok(None),
    }
}

fn number(obj: &Obj, what: &'static str) -> Result<f64, Error> {
    let v = obj
        .as_f64()
        .ok_or_else(|| Error::Invalid(format!("{what} no es número")))?;
    if !v.is_finite() {
        return Err(Error::Invalid(format!("{what} no finito")));
    }
    Ok(v)
}

fn parse_numbers(doc: &Document, obj: &Obj, what: &'static str) -> Result<Vec<f64>, Error> {
    let arr = obj
        .as_array()
        .ok_or_else(|| Error::Invalid(format!("{what} no es un array")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let v = doc.deref(item)?;
        out.push(number(&v, what)?);
    }
    Ok(out)
}

fn pairs(vals: &[f64], what: &'static str) -> Result<Vec<(f64, f64)>, Error> {
    if vals.is_empty() || !vals.len().is_multiple_of(2) {
        return Err(Error::Invalid(format!("{what} debe tener pares")));
    }
    let mut out = Vec::with_capacity(vals.len() / 2);
    for chunk in vals.as_chunks::<2>().0 {
        if chunk[0] > chunk[1] {
            return Err(Error::Invalid(format!("{what} no está ordenado")));
        }
        out.push((chunk[0], chunk[1]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
