use std::sync::Arc;

use super::compile::Options;
use super::*;
use crate::function::Function;
use crate::geom::{Matrix, Point};
use crate::shading::{Shading, ShadingKind};

const ORACLE_STEP: &str = "2 copy dup mul exch dup mul add 4 lt {2 copy mul 2 mul 3 1 roll dup mul exch dup mul exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll} if";

fn scalar(function: &Function, input: &[f64]) -> Option<[f32; 3]> {
    let mut out = vec![0.0f64; function.outputs()];
    if function.eval(input, &mut out).is_err() {
        return None;
    }
    let mut rgb = [0.0f32; 3];
    for i in 0..function.outputs().min(3) {
        rgb[i] = out[i] as f32;
    }
    Some(rgb)
}

fn assert_same(actual: Option<[f32; 3]>, expected: Option<[f32; 3]>, context: &str) {
    match (actual, expected) {
        (None, None) => {}
        (Some(a), Some(b)) => {
            for i in 0..3 {
                assert_eq!(
                    a[i].to_bits(),
                    b[i].to_bits(),
                    "{context}: componente {i}: {a:?} != {b:?}"
                );
            }
        }
        _ => panic!("{context}: {actual:?} != {expected:?}"),
    }
}

fn check_points(function: &Function, batch: &BatchFunction, points: &[[f64; 2]], context: &str) {
    let owned: Vec<Vec<f64>> = points.iter().map(|p| p.to_vec()).collect();
    let refs: Vec<&[f64]> = owned.iter().map(|p| p.as_slice()).collect();
    let mut out = vec![None; points.len()];
    batch.eval_points(&refs, &mut out);
    for (i, p) in points.iter().enumerate() {
        let expected = scalar(function, p);
        assert_same(out[i], expected, &format!("{context} punto {i} {p:?}"));
    }
}

fn oracle_program_with(steps: usize, threshold: usize, seed: Option<u64>) -> String {
    let mut text = String::from("{ 0 0 0\n");
    if let Some(seed) = seed {
        let mut rng = Rng::new(seed ^ 0x0bad_c0de);
        let mut variants = Vec::with_capacity(8);
        for _ in 0..8 {
            variants.push(postscript_variant(ORACLE_STEP, &mut rng, 0.1));
        }
        for _ in 0..steps {
            let pick = rng.pick(variants.len());
            text.push_str(&variants[pick]);
            text.push('\n');
        }
    } else {
        for _ in 0..steps {
            text.push_str(ORACLE_STEP);
            text.push('\n');
        }
    }
    text.push_str(&format!(
        "pop pop 3 1 roll pop pop dup {threshold} ge {{pop 0 0 0}} {{sqrt 40 mul dup sin 1 add 2 div exch dup 50 add sin 1 add 2 div exch 110 add sin 1 add 2 div}} ifelse }}"
    ));
    text
}

fn oracle_program(steps: usize) -> String {
    oracle_program_with(steps, steps, None)
}

fn same_points() -> Vec<[f64; 2]> {
    vec![
        [0.0, 0.0],
        [-1.0, 0.0],
        [0.25, 0.0],
        [-0.75, 0.1],
        [0.4, 0.5],
        [-1.9, 0.0],
        [-0.1, 0.76],
        [0.28, 0.01],
        [-2.05, 1.35],
        [0.65, -1.35],
    ]
}

#[test]
fn oracle_matches_scalar() {
    let dom = [[-2.1, 0.7], [-1.4, 1.4]];
    let range = [[0.0, 1.0]; 3];
    let prog = oracle_program(10_000);
    let function = Function::from_type4(prog.as_bytes(), &dom, &range).unwrap();
    for p in [
        [-2.05, -1.0],
        [-1.0, 0.5],
        [0.0, 0.0],
        [0.65, 1.35],
        [-0.75, 0.1],
    ] {
        let mut out = [0.0f64; 3];
        let r = function.eval(&p, &mut out);
        eprintln!(
            "p={p:?} r={r:?} out={out:?} bits={:?}",
            out.map(f64::to_bits)
        );
    }
    let batch = function.batch();
    let c = batch.compiled.as_ref().expect("debe compilar el oráculo");
    let mut has_loop = false;
    let mut has_fused3 = false;
    for op in &c.ops {
        if let compile::OuterOp::Loop { body, .. } = op {
            has_loop = true;
            for node in &body.nodes {
                if matches!(node.op, compile::IrOp::Fused3 { .. }) {
                    has_fused3 = true;
                }
            }
        }
    }
    assert!(has_loop);
    assert!(
        has_fused3,
        "el bucle debe fundir la cadena de tres operadores"
    );
    check_points(&function, &batch, &same_points(), "oraculo");
}

#[test]
fn oracle_full_two_thousand_points() {
    let dom = [[-2.1, 0.7], [-1.4, 1.4]];
    let range = [[0.0, 1.0]; 3];
    let prog = oracle_program(10_000);
    let function = Function::from_type4(prog.as_bytes(), &dom, &range).unwrap();
    for p in [
        [-2.05, -1.0],
        [-1.0, 0.5],
        [0.0, 0.0],
        [0.65, 1.35],
        [-0.75, 0.1],
    ] {
        let mut out = [0.0f64; 3];
        let r = function.eval(&p, &mut out);
        eprintln!(
            "p={p:?} r={r:?} out={out:?} bits={:?}",
            out.map(f64::to_bits)
        );
    }
    let batch = function.batch();
    assert!(batch.compiled.is_some());
    let mut rng = Rng::new(0x0005_eed0_f0ac);
    let mut points = Vec::with_capacity(2000);
    for _ in 0..1400 {
        let x = -2.1 + rng.unit() * 2.8;
        let y = -1.4 + rng.unit() * 2.8;
        points.push([x, y]);
    }
    // Puntos del borde del conjunto y de los bulbos, donde el bucle tarda más.
    for _ in 0..300 {
        let angle = rng.unit() * std::f64::consts::TAU;
        let c = 0.25 * angle.cos();
        let s = 0.5 + 0.5 * angle.cos();
        let x = c * (1.0 - 0.5 * s * s) + (rng.unit() - 0.5) * 0.02;
        let y = angle.sin() * 0.5 * (1.0 - 0.5 * s) + (rng.unit() - 0.5) * 0.02;
        points.push([x, y]);
    }
    for i in 0..300 {
        let t = i as f64 / 300.0;
        let x = -0.75 + 0.25 * (t * 40.0).cos();
        let y = 0.1 + 0.1 * (t * 40.0).sin();
        points.push([x, y]);
    }
    let owned: Vec<Vec<f64>> = points.iter().map(|p| p.to_vec()).collect();
    let refs: Vec<&[f64]> = owned.iter().map(|p| p.as_slice()).collect();
    let mut out = vec![None; points.len()];
    batch.eval_points(&refs, &mut out);
    for (i, p) in points.iter().enumerate() {
        let expected = scalar(&function, p);
        assert_same(out[i], expected, &format!("oraculo borde {i} {p:?}"));
    }
}

#[test]
fn oracle_mixed_variants_match_scalar() {
    let dom = [[-2.1, 0.7], [-1.4, 1.4]];
    let range = [[0.0, 1.0]; 3];
    for seed in [1u64, 7, 42, 2026] {
        let prog = oracle_program_with(1000, 1000, Some(seed));
        let function = Function::from_type4(prog.as_bytes(), &dom, &range).unwrap();
        let batch = function.batch();
        let c = batch.compiled.as_ref().expect("variantes deben compilar");
        let loops: Vec<u32> = c
            .ops
            .iter()
            .filter_map(|op| match op {
                compile::OuterOp::Loop { body, .. } => Some(body.count),
                _ => None,
            })
            .collect();
        assert!(
            loops.iter().any(|&n| n > 900),
            "semilla {seed}: se esperaba un bucle enrollado, hay {loops:?}"
        );
        check_points(
            &function,
            &batch,
            &same_points(),
            &format!("variantes {seed}"),
        );
    }
}

// ---------------------------------------------------------------------------
// Generador aleatorio de programas de tipo 4
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }

    fn pick(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn range_i32(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.pick((hi - lo + 1) as usize) as i32
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum V {
    Int,
    Real,
    Bool,
}

fn is_num(v: V) -> bool {
    matches!(v, V::Int | V::Real)
}

fn push_const(rng: &mut Rng, code: &mut String, stack: &mut Vec<V>, ty: V) {
    match ty {
        V::Int => {
            let v = if rng.chance(0.12) {
                0
            } else {
                rng.range_i32(-12, 12)
            };
            code.push_str(&format!("{v} "));
            stack.push(V::Int);
        }
        V::Real => {
            let choices = [0.0, 1.0, -1.0, 0.5, -2.5, 3.25, 10.0, -0.25, 0.0, 2.0];
            let v = if rng.chance(0.7) {
                choices[rng.pick(choices.len())]
            } else {
                rng.unit() * 8.0 - 4.0
            };
            code.push_str(&format!("{v:?} "));
            stack.push(V::Real);
        }
        V::Bool => {
            let b = rng.chance(0.5);
            code.push_str(if b { "true " } else { "false " });
            stack.push(V::Bool);
        }
    }
}

fn emit_compare(rng: &mut Rng, code: &mut String, stack: &mut Vec<V>) -> bool {
    if stack.len() < 2 || !is_num(stack[stack.len() - 1]) || !is_num(stack[stack.len() - 2]) {
        return false;
    }
    stack.pop();
    stack.pop();
    let ops = ["gt", "ge", "lt", "le", "eq", "ne"];
    code.push_str(&format!("{} ", ops[rng.pick(ops.len())]));
    stack.push(V::Bool);
    true
}

fn emit_condition(rng: &mut Rng, code: &mut String, stack: &mut Vec<V>, depth: usize) {
    if rng.chance(0.25) && !stack.is_empty() && is_num(stack[stack.len() - 1]) {
        let top = stack[stack.len() - 1];
        code.push_str("dup ");
        stack.push(top);
        let ty = if rng.chance(0.5) { top } else { V::Real };
        push_const(rng, code, stack, ty);
        emit_compare(rng, code, stack);
    } else {
        let ta = if rng.chance(0.5) { V::Int } else { V::Real };
        let tb = if rng.chance(0.5) { V::Int } else { V::Real };
        push_const(rng, code, stack, ta);
        push_const(rng, code, stack, tb);
        emit_compare(rng, code, stack);
    }
    if depth < 2 && rng.chance(0.35) {
        if rng.chance(0.4) {
            code.push_str("not ");
        } else {
            emit_condition(rng, code, stack, depth + 1);
            let choose = rng.pick(3);
            let op = ["and", "or", "xor"][choose];
            code.push_str(&format!("{op} "));
            stack.pop();
        }
    }
}

/// Bloque que conserva longitud y tipos de la pila.
fn gen_preserve_body(rng: &mut Rng, code: &mut String, stack: &mut Vec<V>, depth: usize, n: usize) {
    for _ in 0..n {
        let Some(&top) = stack.last() else {
            return;
        };
        match rng.pick(4) {
            0 if is_num(top) => {
                if top == V::Int && rng.chance(0.5) {
                    let ops = ["neg", "abs", "ceiling", "floor", "round", "truncate"];
                    code.push_str(&format!("{} ", ops[rng.pick(ops.len())]));
                } else if top == V::Int {
                    push_const(rng, code, stack, V::Int);
                    let op = ["add", "sub", "mul"][rng.pick(3)];
                    code.push_str(&format!("{op} "));
                    stack.pop();
                } else {
                    let ty = if rng.chance(0.8) { V::Real } else { V::Int };
                    push_const(rng, code, stack, ty);
                    let op = ["add", "sub", "mul"][rng.pick(3)];
                    code.push_str(&format!("{op} "));
                    stack.pop();
                    stack.pop();
                    stack.push(top);
                }
            }
            1 => match top {
                V::Int => {
                    let ops = ["neg", "abs", "ceiling", "floor", "round", "truncate"];
                    code.push_str(&format!("{} ", ops[rng.pick(ops.len())]));
                }
                V::Real => {
                    let ops = [
                        "neg", "abs", "ceiling", "floor", "round", "truncate", "sin", "cos",
                    ];
                    code.push_str(&format!("{} ", ops[rng.pick(ops.len())]));
                }
                V::Bool => {
                    code.push_str("not ");
                }
            },
            2 if depth < 2 => {
                emit_condition(rng, code, stack, 0);
                stack.pop();
                let mut inner = String::new();
                let mut inner_stack = stack.clone();
                let count = 1 + rng.pick(3);
                gen_preserve_body(rng, &mut inner, &mut inner_stack, depth + 1, count);
                if inner_stack.len() == stack.len() {
                    code.push_str(&format!("{{ {inner}}} if "));
                }
            }
            _ => match top {
                V::Real => {
                    push_const(rng, code, stack, V::Real);
                    code.push_str(if rng.chance(0.5) { "add " } else { "mul " });
                    stack.pop();
                }
                V::Int => {
                    push_const(rng, code, stack, V::Int);
                    code.push_str(if rng.chance(0.5) { "add " } else { "mul " });
                    stack.pop();
                }
                V::Bool => {
                    push_const(rng, code, stack, V::Bool);
                    let op = ["and", "or", "xor"][rng.pick(3)];
                    code.push_str(&format!("{op} "));
                    stack.pop();
                }
            },
        }
    }
}

fn gen_program(rng: &mut Rng, statements: usize) -> String {
    let mut code = String::new();
    let mut stack: Vec<V> = vec![V::Real, V::Real];
    for _ in 0..statements {
        match rng.pick(9) {
            0 => {
                let pick = rng.pick(2);
                let ty = if pick == 0 { V::Int } else { V::Real };
                push_const(rng, &mut code, &mut stack, ty);
            }
            1 => {
                if stack.len() < 2
                    || !is_num(stack[stack.len() - 1])
                    || !is_num(stack[stack.len() - 2])
                {
                    push_const(rng, &mut code, &mut stack, V::Real);
                    continue;
                }
                let b = stack.pop().unwrap();
                let a = stack.pop().unwrap();
                let choose = rng.pick(5);
                let op = ["add", "sub", "mul", "div", "atan"][choose];
                let out = if a == V::Int && b == V::Int && choose < 3 {
                    V::Int
                } else {
                    V::Real
                };
                code.push_str(&format!("{op} "));
                stack.push(out);
            }
            2 => {
                let Some(&top) = stack.last() else {
                    push_const(rng, &mut code, &mut stack, V::Real);
                    continue;
                };
                match top {
                    V::Bool => {
                        code.push_str("not ");
                    }
                    V::Int => {
                        let ops = [
                            "neg", "abs", "ceiling", "floor", "round", "truncate", "cvi", "cvr",
                        ];
                        let choose = rng.pick(ops.len());
                        code.push_str(&format!("{} ", ops[choose]));
                        if choose == 7 {
                            stack.pop();
                            stack.push(V::Real);
                        }
                    }
                    V::Real => {
                        let ops = [
                            "neg", "abs", "ceiling", "floor", "round", "truncate", "sqrt", "sin",
                            "cos", "ln", "log", "cvi", "cvr",
                        ];
                        let choose = rng.pick(ops.len());
                        code.push_str(&format!("{} ", ops[choose]));
                        if choose == 11 {
                            stack.pop();
                            stack.push(V::Int);
                        }
                    }
                }
            }
            3 => {
                if stack.len() >= 2
                    && stack[stack.len() - 1] == V::Int
                    && stack[stack.len() - 2] == V::Int
                {
                    let choice = rng.pick(3);
                    let op = ["idiv", "mod", "bitshift"][choice];
                    stack.pop();
                    stack.pop();
                    code.push_str(&format!("{op} "));
                    stack.push(V::Int);
                } else {
                    push_const(rng, &mut code, &mut stack, V::Int);
                }
            }
            4 => {
                if stack.is_empty() {
                    push_const(rng, &mut code, &mut stack, V::Real);
                    continue;
                }
                let choice = rng.pick(6);
                match choice {
                    0 => {
                        let top = *stack.last().unwrap();
                        code.push_str("dup ");
                        stack.push(top);
                    }
                    1 if stack.len() >= 2 => {
                        let n = stack.len();
                        stack.swap(n - 1, n - 2);
                        code.push_str("exch ");
                    }
                    2 => {
                        stack.pop();
                        code.push_str("pop ");
                    }
                    3 => {
                        let n = rng.range_i32(1, stack.len() as i32);
                        code.push_str(&format!("{n} copy "));
                        let len = stack.len();
                        let copied: Vec<V> = stack[len - n as usize..].to_vec();
                        stack.extend(copied);
                    }
                    4 => {
                        let n = rng.pick(stack.len());
                        code.push_str(&format!("{n} index "));
                        let v = stack[stack.len() - 1 - n];
                        stack.push(v);
                    }
                    _ => {
                        let n = rng.range_i32(1, stack.len() as i32);
                        let j = rng.range_i32(-7, 7);
                        code.push_str(&format!("{n} {j} roll "));
                        let len = stack.len();
                        let n = n as usize;
                        if n > 1 {
                            let r = j.rem_euclid(n as i32) as usize;
                            if r != 0 {
                                stack[len - n..].rotate_right(r);
                            }
                        }
                    }
                }
            }
            5 if !stack.is_empty() => {
                emit_condition(rng, &mut code, &mut stack, 0);
                stack.pop();
                let mut body = String::new();
                let mut body_stack = stack.clone();
                let count = 1 + rng.pick(3);
                gen_preserve_body(rng, &mut body, &mut body_stack, 1, count);
                if body_stack.len() == stack.len() {
                    code.push_str(&format!("{{ {body}}} if "));
                }
            }
            6 if !stack.is_empty() => {
                emit_condition(rng, &mut code, &mut stack, 0);
                stack.pop();
                let mut then_code = String::new();
                let mut then_stack = stack.clone();
                let mut else_code = String::new();
                let mut else_stack = stack.clone();
                let ct = 1 + rng.pick(2);
                let ce = 1 + rng.pick(2);
                gen_preserve_body(rng, &mut then_code, &mut then_stack, 1, ct);
                gen_preserve_body(rng, &mut else_code, &mut else_stack, 1, ce);
                if then_stack.len() == stack.len() && else_stack.len() == stack.len() {
                    code.push_str(&format!("{{ {then_code}}} {{ {else_code}}} ifelse "));
                }
            }
            7 => {
                let Some(&top) = stack.last() else {
                    push_const(rng, &mut code, &mut stack, V::Real);
                    continue;
                };
                if !is_num(top) {
                    push_const(rng, &mut code, &mut stack, V::Real);
                    continue;
                }
                match rng.pick(6) {
                    0 => {
                        code.push_str("0 div ");
                        stack.pop();
                        stack.push(V::Real);
                    }
                    1 if top == V::Int => {
                        code.push_str("0 idiv ");
                        stack.pop();
                        stack.push(V::Int);
                    }
                    2 if top == V::Int => {
                        code.push_str("0 mod ");
                        stack.pop();
                        stack.push(V::Int);
                    }
                    3 => {
                        code.push_str("-1 sqrt ");
                        stack.pop();
                        stack.push(V::Real);
                    }
                    4 => {
                        code.push_str("-1 ln ");
                        stack.pop();
                        stack.push(V::Real);
                    }
                    _ => {
                        code.push_str("1e300 exp ");
                        stack.pop();
                        stack.push(V::Real);
                    }
                }
            }
            _ => {
                if stack.is_empty() {
                    push_const(rng, &mut code, &mut stack, V::Real);
                    continue;
                }
                emit_condition(rng, &mut code, &mut stack, 0);
                stack.pop();
                let mut then_code = String::new();
                let mut then_stack = stack.clone();
                let mut else_code = String::new();
                let mut else_stack = stack.clone();
                gen_preserve_body(rng, &mut then_code, &mut then_stack, 1, 1);
                gen_preserve_body(rng, &mut else_code, &mut else_stack, 1, 1);
                if then_stack.len() == stack.len() && else_stack.len() == stack.len() {
                    code.push_str(&format!("{{ {then_code}}} {{ {else_code}}} ifelse "));
                }
            }
        }
        while stack.len() > 12 {
            stack.pop();
            code.push_str("pop ");
        }
        while stack.len() < 2 {
            push_const(rng, &mut code, &mut stack, V::Real);
        }
    }
    while stack.len() > 3 {
        stack.pop();
        code.push_str("pop ");
    }
    while stack.len() < 3 {
        let pick = rng.pick(2);
        push_const(
            rng,
            &mut code,
            &mut stack,
            if pick == 0 { V::Int } else { V::Real },
        );
    }
    format!("{{ {code}}}")
}

#[test]
fn random_programs_match_scalar() {
    let dom = [[-2.0, 2.0], [-2.0, 2.0]];
    let range = [[-1.0e6, 1.0e6]; 3];
    let points = [[0.5, -0.25], [-1.7, 1.3], [0.0, 0.0], [f64::NAN, 0.5]];
    let mut rng = Rng::new(0x1234_5678_9abc_def0);
    let mut accepted = 0usize;
    let mut attempts = 0usize;
    let mut with_if = 0usize;
    let mut with_ifelse = 0usize;
    let mut with_none = 0usize;
    while accepted < 1200 && attempts < 8000 {
        attempts += 1;
        let count = 6 + rng.pick(12);
        let code = gen_program(&mut rng, count);
        if code.contains(" if ") {
            with_if += 1;
        }
        if code.contains("ifelse") {
            with_ifelse += 1;
        }
        let function = match Function::from_type4(code.as_bytes(), &dom, &range) {
            Ok(f) => f,
            Err(_) => continue,
        };
        let batch = function.batch();
        let owned: Vec<Vec<f64>> = points.iter().map(|p| p.to_vec()).collect();
        let refs: Vec<&[f64]> = owned.iter().map(|p| p.as_slice()).collect();
        let mut out = vec![None; points.len()];
        batch.eval_points(&refs, &mut out);
        for (i, p) in points.iter().enumerate() {
            let expected = scalar(&function, p);
            if expected.is_none() {
                with_none += 1;
            } else if code.contains("sqrt") || code.contains("ln") || code.contains(" exp ") {
                // Ejercita valores y errores de dominio.
            }
            assert_same(
                out[i],
                expected,
                &format!("aleatorio {attempts} {code} punto {i}"),
            );
        }
        for options in [
            Options {
                symbolic: true,
                rolling: false,
                fixed_point: false,
                cycles: false,
                fuse: true,
            },
            Options {
                symbolic: true,
                rolling: true,
                fixed_point: false,
                cycles: false,
                fuse: true,
            },
            Options {
                symbolic: true,
                rolling: true,
                fixed_point: true,
                cycles: false,
                fuse: true,
            },
            Options {
                symbolic: true,
                rolling: true,
                fixed_point: true,
                cycles: true,
                fuse: false,
            },
        ] {
            let b2 = batch_with(&function, options);
            let mut out2 = vec![None; points.len()];
            b2.eval_points(&refs, &mut out2);
            for (i, p) in points.iter().enumerate() {
                assert_same(out2[i], scalar(&function, p), "aleatorio opciones");
            }
        }
        accepted += 1;
    }
    assert!(
        accepted >= 1200,
        "sólo se aceptaron {accepted} de {attempts}"
    );
    assert!(with_if > 50, "pocos programas con if: {with_if}");
    assert!(
        with_ifelse > 50,
        "pocos programas con ifelse: {with_ifelse}"
    );
    assert!(with_none > 100, "pocos resultados None: {with_none}");
}

// ---------------------------------------------------------------------------
// Variantes de Pluma y bucles no Mandelbrot
// ---------------------------------------------------------------------------

fn is_number_token(token: &str) -> bool {
    let b = token.as_bytes();
    if b.is_empty() {
        return false;
    }
    let mut i = 0;
    if matches!(b[0], b'+' | b'-') {
        i += 1;
    }
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    i == b.len() && digits > 0
}

fn split_tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if b[i] == b'{' || b[i] == b'}' {
            out.push(&text[i..i + 1]);
            i += 1;
        } else {
            let start = i;
            while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'{' && b[i] != b'}' {
                i += 1;
            }
            out.push(&text[start..i]);
        }
    }
    out
}

fn postscript_variant(text: &str, rng: &mut Rng, p: f64) -> String {
    let tokens = split_tokens(text);
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let a = tokens[i];
        let b = tokens.get(i + 1).copied().unwrap_or("");
        let c = tokens.get(i + 2).copied().unwrap_or("");
        if is_number_token(a) && is_number_token(b) && c == "roll" {
            let n: i64 = a.parse().unwrap_or(0);
            let j: i64 = b.parse().unwrap_or(0);
            out.push(a.to_string());
            let new_j = if rng.chance(0.5) {
                if j > 0 { j - n } else { j + n }
            } else {
                j
            };
            out.push(new_j.to_string());
            out.push("roll".to_string());
            i += 3;
        } else if is_number_token(a)
            && matches!(b, "add" | "mul" | "sub" | "lt" | "ge")
            && rng.chance(p)
        {
            match b {
                "add" => out.extend([a.to_string(), "exch".into(), "add".into()]),
                "mul" => out.extend([a.to_string(), "exch".into(), "mul".into()]),
                "sub" => out.extend([a.to_string(), "neg".into(), "add".into()]),
                "lt" => out.extend([a.to_string(), "exch".into(), "gt".into()]),
                "ge" => out.extend([a.to_string(), "exch".into(), "le".into()]),
                _ => unreachable!(),
            }
            i += 2;
        } else if matches!(a, "add" | "mul")
            && (i == 0 || !is_number_token(tokens[i - 1]))
            && rng.chance(p / 2.0)
        {
            out.extend(["exch".into(), a.to_string()]);
            i += 1;
        } else if a == "exch" && rng.chance(p / 2.0) {
            let j = if rng.chance(0.5) { "1" } else { "-1" };
            out.extend(["2".into(), j.into(), "roll".into()]);
            i += 1;
        } else if a == "dup" && rng.chance(p / 2.0) {
            if rng.chance(0.5) {
                out.extend(["0".into(), "index".into()]);
            } else {
                out.extend(["1".into(), "copy".into()]);
            }
            i += 1;
        } else {
            out.push(a.to_string());
            i += 1;
        }
    }
    out.join(" ")
}

fn repeat_step(step: &str, times: usize, suffix: &str) -> String {
    let mut s = String::from("{ ");
    for _ in 0..times {
        s.push_str(step);
        s.push('\n');
    }
    s.push_str(suffix);
    s.push_str(" }");
    s
}

fn check_repeated_variants(code: &str, dom: &[[f64; 2]], range: &[[f64; 2]], points: &[[f64; 2]]) {
    let function = Function::from_type4(code.as_bytes(), dom, range).expect("programa válido");
    let options_all = [
        Options::default(),
        Options {
            symbolic: true,
            rolling: false,
            fixed_point: true,
            cycles: true,
            fuse: true,
        },
        Options {
            symbolic: true,
            rolling: true,
            fixed_point: false,
            cycles: true,
            fuse: true,
        },
        Options {
            symbolic: true,
            rolling: true,
            fixed_point: true,
            cycles: false,
            fuse: true,
        },
        Options {
            symbolic: true,
            rolling: true,
            fixed_point: true,
            cycles: true,
            fuse: false,
        },
        Options {
            symbolic: false,
            rolling: true,
            fixed_point: true,
            cycles: true,
            fuse: true,
        },
    ];
    let owned: Vec<Vec<f64>> = points.iter().map(|p| p.to_vec()).collect();
    let refs: Vec<&[f64]> = owned.iter().map(|p| p.as_slice()).collect();
    for (oi, options) in options_all.into_iter().enumerate() {
        let batch = batch_with(&function, options);
        let mut out = vec![None; points.len()];
        batch.eval_points(&refs, &mut out);
        for (i, p) in points.iter().enumerate() {
            assert_same(
                out[i],
                scalar(&function, p),
                &format!("repetición opción {oi} punto {i} {p:?}"),
            );
        }
    }
}

#[test]
fn repeated_logistic_map() {
    // x = 3.7 * x * (1 - x), 1000 veces; deja tres copias de x.
    let step = "dup 3.7 mul 1 exch sub mul";
    let code = repeat_step(step, 1000, "dup dup");
    let dom = [[-2.0, 2.0], [-0.5, 0.5]];
    let range = [[-1.0e9, 1.0e9]; 3];
    // La pila tiene un solo valor: se ajusta el dominio con un segundo
    // sobrante que se descarta al principio.
    let mut fixed = String::from("{ pop ");
    let inner = &code[2..code.len() - 2];
    fixed.push_str(inner);
    fixed.push_str(" }");
    check_repeated_variants(
        &fixed,
        &dom,
        &range,
        &[[0.23, 0.0], [0.5, 1.0], [0.9, -1.0]],
    );
}

#[test]
fn repeated_sum_accumulates() {
    let step = "0.1 add";
    let code = repeat_step(step, 1000, "dup dup");
    let dom = [[-2.0, 2.0], [-0.5, 0.5]];
    let mut fixed = String::from("{ pop ");
    let inner = &code[2..code.len() - 2];
    fixed.push_str(inner);
    fixed.push_str(" }");
    check_repeated_variants(
        &fixed,
        &dom,
        &[[-1.0e7, 1.0e7]; 3],
        &[[0.3, 0.0], [-2.5, 1.0], [1e6, -1e6]],
    );
}

#[test]
fn repeated_counter_overflows() {
    // Pila [n, z]: z=0 y la condición sobre z siempre es cierta.
    // n empieza cerca del máximo entero de 32 bits y suma 1 por paso.
    let step = "dup 0.5 lt { exch 1 add exch 0.0 add } if";
    let code = repeat_step(step, 1000, "pop dup dup");
    let dom = [[-2.0, 2.0], [-0.5, 0.5]];
    let program = format!("{{ 2147483640 0.0 {} }}", &code[2..code.len() - 2]);
    check_repeated_variants(
        &program,
        &dom,
        &[[-1.0e12, 1.0e12]; 3],
        &[[0.0, 0.0], [0.5, 0.5], [1.0, -1.0]],
    );
}

#[test]
fn repeated_condition_becomes_true_later() {
    let step = "dup 1 sub dup 0 lt { 5 add } if exch pop";
    let code = repeat_step(step, 1000, "dup dup");
    let mut fixed = String::from("{ pop ");
    let inner = &code[2..code.len() - 2];
    fixed.push_str(inner);
    fixed.push_str(" }");
    check_repeated_variants(
        &fixed,
        &[[-2.0, 2.0], [-0.5, 0.5]],
        &[[-1.0e9, 1.0e9]; 3],
        &[[0.0, 0.0], [10.0, 0.0], [-5.0, 0.0]],
    );
}

#[test]
fn repeated_mixed_variants_random() {
    let mut rng = Rng::new(0x0000_000a_bcde_f123);
    let mut variants = Vec::new();
    for _ in 0..8 {
        variants.push(postscript_variant(ORACLE_STEP, &mut rng, 0.1));
    }
    let mut body = String::from("{ 0 0 0\n");
    for _ in 0..1000 {
        let idx = rng.pick(variants.len());
        body.push_str(&variants[idx]);
        body.push('\n');
    }
    body.push_str("pop pop 3 1 roll pop pop dup 1000 ge {pop 0 0 0} {sqrt 40 mul dup sin 1 add 2 div exch dup 50 add sin 1 add 2 div exch 110 add sin 1 add 2 div} ifelse }");
    let function = Function::from_type4(
        body.as_bytes(),
        &[[-2.1, 0.7], [-1.4, 1.4]],
        &[[0.0, 1.0]; 3],
    )
    .unwrap();
    let batch = function.batch();
    let c = batch
        .compiled
        .as_ref()
        .expect("debe compilar con variantes");
    let mut loops = 0;
    for op in &c.ops {
        if let compile::OuterOp::Loop { body, .. } = op {
            assert!(body.count > 900, "bucle demasiado corto: {}", body.count);
            loops += 1;
        }
    }
    assert!(loops >= 1);
    check_points(
        &function,
        &batch,
        &[[0.0, 0.0], [-0.75, 0.1], [0.4, 0.5], [-1.0, 0.0]],
        "variantes mezcladas",
    );
}

// ---------------------------------------------------------------------------
// Fronteras de lotes y errores de tamaño
// ---------------------------------------------------------------------------

#[test]
fn batch_boundaries_match_scalar() {
    let dom = [[-2.0, 2.0], [-2.0, 2.0]];
    let step = "dup 4 mul 1 exch sub mul";
    let code = repeat_step(step, 30, "dup dup");
    let fixed = format!("{{ pop {} }}", &code[2..code.len() - 2]);
    let function = Function::from_type4(fixed.as_bytes(), &dom, &[[-1e9, 1e9]; 3]).unwrap();
    let batch = function.batch();
    for n in [0usize, 1, 2, 63, 64, 65, 127, 128, 129, 255, 256, 257] {
        let inputs_owned: Vec<Vec<f64>> = (0..n)
            .map(|i| vec![0.1 + (i as f64) * 0.001, 0.2 - (i as f64) * 0.0005])
            .collect();
        let refs: Vec<&[f64]> = inputs_owned.iter().map(|v| v.as_slice()).collect();
        let mut out = vec![None; n];
        batch.eval_points(&refs, &mut out);
        for i in 0..n {
            assert_same(out[i], scalar(&function, &inputs_owned[i]), "lote borde");
        }
    }
}

#[test]
fn batch_short_inputs_are_none() {
    let dom = [[-2.0, 2.0], [-2.0, 2.0]];
    let function =
        Function::from_type4(b"{ dup add exch sqrt dup }", &dom, &[[-1e3, 1e3]; 3]).unwrap();
    let batch = function.batch();
    let inputs: [&[f64]; 3] = [&[1.0, 2.0], &[1.0], &[4.0, 9.0]];
    let mut out = vec![None; 3];
    batch.eval_points(&inputs, &mut out);
    for (i, input) in inputs.iter().enumerate() {
        assert_same(out[i], scalar(&function, input), "entrada corta");
    }
    assert!(out[1].is_none());
}

#[test]
fn compiled_eval_chunk_boundary() {
    let dom = [[-2.0, 2.0], [-2.0, 2.0]];
    let step = "dup 3 mul 1 exch sub mul";
    let code = repeat_step(step, 10, "dup dup");
    let fixed = format!("{{ pop {} }}", &code[2..code.len() - 2]);
    let function = Function::from_type4(fixed.as_bytes(), &dom, &[[-1e9, 1e9]; 3]).unwrap();
    let batch = function.batch();
    // Más de CHUNK puntos para cruzar el trozo interior.
    let n = 65540usize;
    let owned: Vec<Vec<f64>> = (0..n)
        .map(|i| vec![0.01 + (i as f64) * 1e-6, 0.3 - (i as f64) * 1e-6])
        .collect();
    let refs: Vec<&[f64]> = owned.iter().map(|v| v.as_slice()).collect();
    let mut out = vec![None; n];
    batch.eval_points(&refs, &mut out);
    for i in (0..n).step_by(997) {
        assert_same(out[i], scalar(&function, &owned[i]), "trozo grande");
    }
    assert_same(out[n - 1], scalar(&function, &owned[n - 1]), "último");
}

// ---------------------------------------------------------------------------
// Sombreados
// ---------------------------------------------------------------------------

#[test]
fn shading_colors_at_matches_color_at() {
    let dom4 = [-2.1, 0.7, -1.4, 1.4];
    let function = Function::from_type4(
        oracle_program(200).as_bytes(),
        &[[dom4[0], dom4[1]], [dom4[2], dom4[3]]],
        &[[0.0, 1.0]; 3],
    )
    .unwrap();
    let batch = function.batch();
    let shading = Shading {
        kind: ShadingKind::FunctionBased {
            domain: dom4,
            matrix: Matrix::identity(),
            function: Arc::new(function),
        },
        background: None,
        bbox: None,
    };
    let mut rng = Rng::new(77);
    let mut points = Vec::new();
    for _ in 0..300 {
        points.push(Point::new(
            dom4[0] + rng.unit() * 2.8,
            dom4[2] + rng.unit() * 2.8,
        ));
    }
    points.push(Point::new(dom4[0] - 0.1, 0.0));
    points.push(Point::new(f64::NAN, 0.0));
    points.push(Point::new(dom4[1], dom4[3]));
    let mut out = vec![None; points.len()];
    shading.colors_at(&batch, &points, &mut out);
    for (i, p) in points.iter().enumerate() {
        assert_same(out[i], shading.color_at(*p), "sombreado tipo 1");
    }
}

#[test]
fn shading_radial_colors_at_matches_color_at() {
    let function = Function::from_type4(b"{ dup dup }", &[[0.0, 1.0]], &[[0.0, 1.0]; 3]).unwrap();
    let batch = function.batch();
    let shading = Shading {
        kind: ShadingKind::Radial {
            coords: [0.0, 0.0, 1.0, 5.0, 0.0, 2.0],
            domain: [0.0, 1.0],
            function: Arc::new(function),
            extend: [true, false],
        },
        background: None,
        bbox: None,
    };
    let mut rng = Rng::new(99);
    let mut points = Vec::new();
    for _ in 0..300 {
        points.push(Point::new(rng.unit() * 10.0 - 2.0, rng.unit() * 10.0 - 5.0));
    }
    points.push(Point::new(0.0, 0.0));
    points.push(Point::new(5.0, 0.0));
    let mut out = vec![None; points.len()];
    shading.colors_at(&batch, &points, &mut out);
    for (i, p) in points.iter().enumerate() {
        assert_same(out[i], shading.color_at(*p), "sombreado radial");
    }
}

#[test]
fn shading_mesh_colors_are_none() {
    let function = Function::from_type4(b"{ dup dup }", &[[0.0, 1.0]], &[[0.0, 1.0]; 3]).unwrap();
    let batch = function.batch();
    let shading = Shading {
        kind: ShadingKind::LatticeMesh {
            columns: 2,
            rows: 1,
            vertices: Vec::new().into(),
        },
        background: None,
        bbox: None,
    };
    let points = [Point::new(0.0, 0.0), Point::new(1.0, 1.0)];
    let mut out = vec![Some([1.0; 3]); 2];
    shading.colors_at(&batch, &points, &mut out);
    assert_eq!(out, [None, None]);
}

// ---------------------------------------------------------------------------
// Funciones que no son de tipo 4 y tipos variados
// ---------------------------------------------------------------------------

#[test]
fn type2_and_array_batches_match() {
    let f =
        Function::from_type2([0.0, 1.0], &[0.0, 0.2, 0.4], &[1.0, 0.8, 0.1], 2.0, None).unwrap();
    let batch = f.batch();
    for x in [-0.5, 0.0, 0.3, 0.99, 1.5, f64::NAN] {
        let inputs: [&[f64]; 1] = [&[x]];
        let mut out = [None];
        batch.eval_points(&inputs, &mut out);
        assert_same(out[0], scalar(&f, &[x]), "tipo 2");
    }
    let g1 = Function::from_type4(b"{ dup 0.5 add }", &[[0.0, 1.0]], &[[-1.0, 2.0]]).unwrap();
    let g2 = Function::from_type4(b"{ 1 exch sub }", &[[0.0, 1.0]], &[[-1.0, 2.0]]).unwrap();
    let g3 = Function::from_type4(b"{ dup mul }", &[[0.0, 1.0]], &[[-1.0, 2.0]]).unwrap();
    let arr = Function::array(vec![g1.clone(), g2, g3]).unwrap();
    let batch = arr.batch();
    let inputs: [&[f64]; 3] = [&[0.0], &[0.25], &[1.0]];
    let mut out = [None; 3];
    batch.eval_points(&inputs, &mut out);
    for (i, inp) in inputs.iter().enumerate() {
        assert_same(out[i], scalar(&arr, inp), "array");
    }
    let gray = g1.gray_to_rgb().unwrap();
    let batch = gray.batch();
    let mut out = [None; 3];
    batch.eval_points(&inputs, &mut out);
    for (i, inp) in inputs.iter().enumerate() {
        assert_same(out[i], scalar(&gray, inp), "gris");
    }
}

#[test]
fn integer_and_real_mix_matches() {
    let dom = [[-2.0, 2.0], [-2.0, 2.0]];
    let range = [[-1e9, 1e9]; 3];
    let programs = [
        "{ 1 2 add 3 4 mul exch div dup }",
        "{ 5 2 idiv -7 3 mod 6 -2 bitshift }",
        "{ 1 2 3 1 roll 1 index 2 copy }",
        "{ cvi 2.7 cvi 3.9 neg cvi }",
        "{ dup 0.5 lt { 2 mul } { 3 add } ifelse dup }",
        "{ 2147483640 1 add 2147483640 1 add 2147483640 1 add }",
        "{ 0 0 eq 1 0 ne true not }",
        "{ -2 sqrt 1 0 div 5 }",
    ];
    let points = [[0.3, -0.7], [-1.2, 1.5], [0.0, 0.0]];
    for code in programs {
        let function = match Function::from_type4(code.as_bytes(), &dom, &range) {
            Ok(f) => f,
            Err(_) => continue,
        };
        let batch = function.batch();
        check_points(&function, &batch, &points, code);
    }
}

// ---------------------------------------------------------------------------
// Regresiones de exactitud de bucles periódicos y ceros con signo
// ---------------------------------------------------------------------------

fn periodic_code(unit: &str, times: usize) -> String {
    format!("{{ 0 {} }}", unit.repeat(times))
}

fn has_roll_loop(batch: &BatchFunction) -> bool {
    batch.compiled.as_ref().is_some_and(|compiled| {
        compiled
            .ops
            .iter()
            .any(|op| matches!(op, compile::OuterOp::Loop { body, .. } if body.count >= 2))
    })
}

#[test]
fn rolling_period_is_not_multiplied_by_count() {
    let unit = "0 index -1 lt {1 add} if  1 index 1e3 ne {1.5 add} {2 mul} ifelse ";
    let code = periodic_code(unit, 3);
    let function = Function::from_type4(
        code.as_bytes(),
        &[[-2.0, 2.0], [-2.0, 2.0]],
        &[[-1e9, 1e9]; 3],
    )
    .unwrap();
    let batch = function.batch();
    assert!(
        has_roll_loop(&batch),
        "el programa periódico debe enrollarse"
    );
    check_points(&function, &batch, &[[-2.0, -0.0]], "periodo p=2");
}

#[test]
fn rolling_loop_executes_dependencies_of_failing_nodes() {
    let unit = "0 index 2 lt {neg} if  2 index 0.7 ne {0.25 add} if  -1 div ";
    let code = periodic_code(unit, 4);
    let function = Function::from_type4(
        code.as_bytes(),
        &[[-2.0, 2.0], [-2.0, 2.0]],
        &[[-1e9, 1e9]; 3],
    )
    .unwrap();
    let batch = function.batch();
    assert!(
        has_roll_loop(&batch),
        "el programa periódico debe enrollarse"
    );
    check_points(
        &function,
        &batch,
        &[[-2.0, -0.0], [0.5, 0.25], [-1.25, 1.5]],
        "dependencias del bucle",
    );

    let unit = "1 add  2 index 1.5 lt {2 index add} if  0 index 2 gt {neg} if ";
    let code = periodic_code(unit, 3);
    let function = Function::from_type4(
        code.as_bytes(),
        &[[-2.0, 2.0], [-2.0, 2.0]],
        &[[-1e9, 1e9]; 3],
    )
    .unwrap();
    let batch = function.batch();
    assert!(
        has_roll_loop(&batch),
        "el programa periódico debe enrollarse"
    );
    check_points(&function, &batch, &[[-2.0, -0.0]], "dependencias 2");
}

#[test]
fn rolling_fixed_point_with_numeric_types_does_not_panic() {
    let cond = "2 index 0.25 eq {round cvi 7 mod dup 2 lt {1 add} if} if ";
    let code = format!("{{ 0 2 index add {} }}", cond.repeat(3));
    let function = Function::from_type4(
        code.as_bytes(),
        &[[-2.0, 2.0], [-2.0, 2.0]],
        &[[-1e9, 1e9]; 3],
    )
    .unwrap();
    let batch = function.batch();
    check_points(
        &function,
        &batch,
        &[[-2.0, -0.0], [0.5, -0.25], [1.7, 1.3]],
        "punto fijo con tipos numéricos",
    );
}

#[test]
fn repeated_blocks_with_types_that_cannot_roll_keep_their_code() {
    // Un bloque inicial cambia la altura de la pila y los siguientes bloques
    // repiten una forma que no puede ser la plantilla de un bucle.
    let unit = "0 index 0.5 lt { 0.25 add } if  dup 2 index mul 3 1 roll ";
    let code = periodic_code(unit, 3);
    let function = Function::from_type4(
        code.as_bytes(),
        &[[-2.0, 2.0], [-2.0, 2.0]],
        &[[-1e9, 1e9]; 3],
    )
    .unwrap();
    let batch = function.batch();
    check_points(
        &function,
        &batch,
        &[[-2.0, -0.0], [0.5, 0.25], [-1.25, 1.5]],
        "bloques no enrollables",
    );
}

#[test]
fn signed_zero_in_mixed_numeric_lanes_matches_scalar() {
    let dom = [[-2.0, 2.0], [-2.0, 2.0]];
    let range = [[-1e9, 1e9]; 3];
    let points = [
        [0.5, 1.0],
        [0.5, -1.0],
        [-0.5, 0.25],
        [-0.5, -0.25],
        [0.0, 0.0],
    ];
    let programs = [
        "{ dup 0 gt { 0 } { 0.0 } ifelse neg }",
        "{ dup 0 gt { 0 } { 0.0 } ifelse -1 mul }",
        "{ dup 0 gt { 0 } { -0.0 } ifelse 0 sub }",
        "{ 0.0 neg 0 sub dup dup }",
        "{ 0 0 index 0.1 gt { 3 1 roll } if neg dup dup }",
    ];
    for code in programs {
        let function = Function::from_type4(code.as_bytes(), &dom, &range).unwrap();
        let batch = function.batch();
        check_points(&function, &batch, &points, code);
    }
}

#[test]
fn large_integer_arithmetic_matches_scalar() {
    let dom = [[-2.0, 2.0], [-2.0, 2.0]];
    let range = [[-1e9, 1e9]; 3];
    let points = [[0.5, 1.0], [-0.5, -1.0], [0.0, 0.0]];
    let programs = [
        "{ 2147483647 1 add dup dup }",
        "{ -2147483648 1 sub dup dup }",
        "{ 2147483647 2147483647 mul dup dup }",
        "{ 65536 65536 mul dup dup }",
        "{ -2147483648 neg dup dup }",
        "{ dup 0 gt { 2147483647 } { 0.5 } ifelse 2147483647 mul dup dup }",
        "{ dup 0 gt { 2147483647 } { 0.5 } ifelse 1 add dup dup }",
    ];
    for code in programs {
        let function = Function::from_type4(code.as_bytes(), &dom, &range).unwrap();
        let batch = function.batch();
        check_points(&function, &batch, &points, code);
    }
}

fn gen_periodic_step(rng: &mut Rng) -> String {
    let base = vec![V::Real, V::Real, V::Int];
    loop {
        let mut code = String::new();
        let mut stack = base.clone();
        let count = 1 + rng.pick(2);
        gen_preserve_body(rng, &mut code, &mut stack, 0, count);
        if code.contains(" if ") || code.contains("ifelse") {
            return code.trim().to_string();
        }
    }
}

fn gen_periodic_program(rng: &mut Rng, period_len: usize) -> String {
    let base = vec![V::Real, V::Real, V::Int];
    let period: Vec<String> = (0..period_len).map(|_| gen_periodic_step(rng)).collect();
    let reps = 2 + rng.pick(5);
    let (head, tail) = loop {
        let head_count = 1 + rng.pick(2);
        let mut head_code = String::new();
        let mut head_stack = base.clone();
        gen_preserve_body(rng, &mut head_code, &mut head_stack, 0, head_count);
        let tail_count = 1 + rng.pick(2);
        let mut tail_code = String::new();
        let mut tail_stack = base.clone();
        gen_preserve_body(rng, &mut tail_code, &mut tail_stack, 0, tail_count);
        let head_code = head_code.trim().to_string();
        let tail_code = tail_code.trim().to_string();
        if head_code != tail_code && !period.contains(&head_code) && !period.contains(&tail_code) {
            break (head_code, tail_code);
        }
    };
    let mut code = format!("{{ 0 {head} ");
    for _ in 0..reps {
        for step in &period {
            code.push_str(step);
            code.push(' ');
        }
    }
    code.push_str(&tail);
    code.push_str(" }");
    code
}

#[test]
fn random_periodic_programs_match_scalar() {
    let dom = [[-2.0, 2.0], [-2.0, 2.0]];
    let range = [[-1e9, 1e9]; 3];
    let points = [
        [0.5, -0.25],
        [-1.7, 1.3],
        [0.0, 0.0],
        [-2.0, -0.0],
        [0.3, 0.5],
        [-0.25, -1.75],
    ];
    let mut rng = Rng::new(0x5045_5249_4f44_4943);
    let mut total = 0usize;
    let mut rolled = 0usize;
    for period_len in 1..=4 {
        let mut accepted = 0usize;
        let mut attempts = 0usize;
        while accepted < 40 && attempts < 800 {
            attempts += 1;
            let code = gen_periodic_program(&mut rng, period_len);
            let Ok(function) = Function::from_type4(code.as_bytes(), &dom, &range) else {
                continue;
            };
            let batch = function.batch();
            if batch.compiled.is_none() {
                continue;
            }
            if has_roll_loop(&batch) {
                rolled += 1;
            }
            check_points(
                &function,
                &batch,
                &points,
                &format!("periódico p={period_len} intento {attempts} {code}"),
            );
            let variants = [
                Options {
                    symbolic: true,
                    rolling: true,
                    fixed_point: false,
                    cycles: false,
                    fuse: true,
                },
                Options {
                    symbolic: true,
                    rolling: true,
                    fixed_point: true,
                    cycles: false,
                    fuse: true,
                },
                Options {
                    symbolic: true,
                    rolling: true,
                    fixed_point: true,
                    cycles: true,
                    fuse: false,
                },
            ];
            let owned: Vec<Vec<f64>> = points.iter().map(|p| p.to_vec()).collect();
            let refs: Vec<&[f64]> = owned.iter().map(|p| p.as_slice()).collect();
            for options in variants {
                let variant = batch_with(&function, options);
                let mut out = vec![None; points.len()];
                variant.eval_points(&refs, &mut out);
                for (i, p) in points.iter().enumerate() {
                    assert_same(
                        out[i],
                        scalar(&function, p),
                        &format!("periódico opciones p={period_len} punto {i} {p:?} {code}"),
                    );
                }
            }
            accepted += 1;
            total += 1;
        }
        assert!(
            accepted >= 40,
            "periodo {period_len}: sólo se aceptaron {accepted} de {attempts}"
        );
    }
    assert!(total >= 160, "pocos programas periódicos: {total}");
    assert!(
        rolled > 40,
        "pocos programas periódicos enrollados: {rolled}"
    );
}

// ---------------------------------------------------------------------------
// Reconocimiento semántico de Mandelbrot y pasos parecidos
// ---------------------------------------------------------------------------

fn loop_mandelbrot_flags(batch: &BatchFunction) -> Vec<bool> {
    batch
        .compiled
        .as_ref()
        .map(|compiled| {
            compiled
                .ops
                .iter()
                .filter_map(|op| match op {
                    compile::OuterOp::Loop { body, .. } => Some(body.mandelbrot),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn oracle_program_single_step(step: &str, steps: usize) -> String {
    let mut text = String::from("{ 0 0 0\n");
    for _ in 0..steps {
        text.push_str(step);
        text.push('\n');
    }
    text.push_str(&format!(
        "pop pop 3 1 roll pop pop dup {steps} ge {{pop 0 0 0}} {{sqrt 40 mul dup sin 1 add 2 div exch dup 50 add sin 1 add 2 div exch 110 add sin 1 add 2 div}} ifelse }}"
    ));
    text
}

#[test]
fn mandelbrot_equivalent_rewrites_are_recognized() {
    let dom = [[-2.1, 0.7], [-1.4, 1.4]];
    for seed in [3u64, 11, 2026, 0xfeed] {
        let prog = oracle_program_with(300, 300, Some(seed));
        let function = Function::from_type4(prog.as_bytes(), &dom, &[[0.0, 1.0]; 3]).unwrap();
        let batch = function.batch();
        let flags = loop_mandelbrot_flags(&batch);
        assert!(
            !flags.is_empty() && flags.iter().all(|&f| f),
            "semilla {seed}: se esperaba reconocer el bucle: {flags:?}"
        );
        check_points(
            &function,
            &batch,
            &same_points(),
            &format!("Mandelbrot reescrito {seed}"),
        );
    }
}

#[test]
fn mandelbrot_lookalikes_stay_in_general_path() {
    let dom = [[-2.1, 0.7], [-1.4, 1.4]];
    let modified = [
        (
            "otra constante de escape",
            ORACLE_STEP.replace("add 4 lt", "add 5 lt"),
        ),
        ("condición le", ORACLE_STEP.replace("4 lt", "4 le")),
        (
            "otra fórmula",
            ORACLE_STEP.replace("sub 4 index add", "sub 4 index add 1 add"),
        ),
    ];
    for (name, step) in modified {
        let prog = oracle_program_single_step(&step, 300);
        let function = Function::from_type4(prog.as_bytes(), &dom, &[[0.0, 1.0]; 3]).unwrap();
        let batch = function.batch();
        let flags = loop_mandelbrot_flags(&batch);
        assert!(
            !flags.is_empty() && flags.iter().all(|&f| !f),
            "{name}: no debía reconocerse: {flags:?}"
        );
        check_points(
            &function,
            &batch,
            &same_points(),
            &format!("parecido {name}"),
        );
    }
}
