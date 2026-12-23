//! El núcleo general de iteración frente a `Function::eval`, punto a punto.

use super::compile::{self, Compiled, Options, OuterOp};
use super::iterate::Role;
use crate::function::Function;

const COLOR: &str = "pop pop 3 1 roll pop pop dup 900 ge {pop 0 0 0} {sqrt 40 mul dup sin \
    1 add 2 div exch dup 50 add sin 1 add 2 div exch 110 add sin 1 add 2 div} ifelse";

/// Paso `z' = (q + cx, p + cy)` con la pila `cx cy n zx zy`: `p` deja el
/// término imaginario y `q` cierra el real.
fn step(radius: &str, p: &str, q: &str) -> String {
    format!(
        "2 copy dup mul exch dup mul add {radius} {{{p} 3 1 roll dup mul exch dup mul {q} \
         4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll}} if\n"
    )
}

/// Varias fórmulas, cada una escrita de dos maneras que calculan lo mismo.
fn formulas() -> Vec<(&'static str, [String; 2])> {
    let both = |p: &str, q: &str, q2: &str| [step("4 lt", p, q), step("4 ge not", p, q2)];
    vec![
        (
            "perpendicular",
            both("2 copy abs mul 1.98 mul", "exch sub", "sub neg"),
        ),
        (
            "barco",
            both("2 copy mul 2.07 mul abs", "exch sub", "sub neg"),
        ),
        (
            "celta",
            both("2 copy mul 1.93 mul", "exch sub abs", "sub neg abs"),
        ),
        ("tricorn", both("2 copy mul -2 mul", "exch sub", "sub neg")),
        (
            "término cúbico",
            both(
                "2 copy mul 2 mul",
                "exch sub dup dup mul 1 index mul 0.05 mul add",
                "sub neg dup dup mul 1 index mul 0.05 mul add",
            ),
        ),
        (
            "radio 30",
            [
                step("30 lt", "2 copy abs mul 2 mul", "exch sub"),
                step("30 ge not", "2 copy abs mul 2 mul", "sub neg"),
            ],
        ),
    ]
}

/// La función con `laps` pasos, alternando las dos escrituras.
fn function(forms: &[String; 2], laps: usize, trap: Option<(&[String; 2], usize)>) -> Function {
    let mut text = String::from("{ 0 0 0\n");
    for lap in 0..laps {
        let form = (lap * 7 / 3) % 2;
        text.push_str(&forms[form]);
        if let Some((trap, from)) = trap
            && lap >= from
        {
            text.push_str(&trap[form]);
        }
    }
    text.push_str(COLOR);
    text.push('}');
    let domain = [[-2.0, 1.0], [-1.5, 1.5]];
    Function::from_type4(text.as_bytes(), &domain, &[[0.0, 1.0]; 3]).unwrap()
}

fn traps() -> [String; 2] {
    [
        "2 copy 30000 mul sin exch 30000 mul sin mul 0.8 gt {exch pop 100 exch} if\n".into(),
        "2 copy 30000 mul sin exch 30000 mul sin mul 0.8 le not {exch pop 100 exch} if\n".into(),
    ]
}

fn kernels(compiled: &Compiled) -> usize {
    compiled
        .ops
        .iter()
        .filter(|op| matches!(op, OuterOp::Loop { body, .. } if body.kernel.is_some()))
        .count()
}

/// Puntos repartidos al azar por el dominio (y algo fuera).
fn points(count: usize, mut state: u64) -> Vec<f64> {
    let mut unit = move || {
        state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    (0..count)
        .flat_map(|_| [-2.1 + 3.2 * unit(), -1.6 + 3.2 * unit()])
        .collect()
}

fn assert_matches_eval(function: &Function, count: usize, seed: u64, name: &str) {
    let batch = function.batch();
    let flat = points(count, seed);
    let mut got = vec![None; count];
    batch.eval_flat(&flat, &mut got);
    let mut out = [0.0f64; 3];
    for (point, got) in flat.chunks(2).zip(got) {
        let expected = function
            .eval(point, &mut out)
            .ok()
            .map(|()| out.map(|v| (v as f32).to_bits()));
        assert_eq!(
            got.map(|c| c.map(f32::to_bits)),
            expected,
            "{name}: c = {point:?}"
        );
    }
}

#[test]
fn every_formula_matches_eval_through_the_kernel() {
    for (seed, (name, forms)) in formulas().into_iter().enumerate() {
        let function = function(&forms, 900, None);
        let compiled = compile::compile(&function, Options::default()).unwrap();
        assert_eq!(kernels(&compiled), 1, "{name}: un solo bucle con núcleo");
        assert_matches_eval(&function, 700, seed as u64 + 1, name);
    }
}

#[test]
fn a_late_trap_is_a_second_loop_and_matches_eval() {
    let trap = traps();
    for (seed, (name, forms)) in formulas().into_iter().enumerate().take(3) {
        let function = function(&forms, 900, Some((&trap, 200)));
        let compiled = compile::compile(&function, Options::default()).unwrap();
        assert_eq!(
            kernels(&compiled),
            2,
            "{name}: tramo puro y tramo con trampa"
        );
        assert_matches_eval(&function, 700, seed as u64 + 31, name);
    }
}

#[test]
fn the_lap_counter_is_skipped_only_when_nothing_reads_it() {
    let role = |step: String| {
        let forms = [step.clone(), step];
        let function = function(&forms, 300, None);
        let compiled = compile::compile(&function, Options::default()).unwrap();
        let role = compiled.ops.iter().find_map(|op| match op {
            OuterOp::Loop { body, .. } => body.kernel.as_ref().map(|k| k.role(2)),
            _ => None,
        });
        (function, role)
    };
    let (_, plain) = role(step("4 lt", "2 copy abs mul 2 mul", "exch sub"));
    assert_eq!(plain, Some(Role::Counter));
    // El paso depende de la vuelta: cambia de fórmula a partir de la 137.
    let (function, reads) = role(step(
        "4 lt",
        "2 copy mul 3 index 137 lt {2 mul} {-2 mul} ifelse",
        "exch sub",
    ));
    assert_eq!(reads, Some(Role::Core));
    assert_matches_eval(&function, 500, 99, "depende de la vuelta");
}

#[test]
fn an_overflow_inside_the_loop_is_reported_like_eval() {
    // Sin condición de salida, los puntos de fuera crecen hasta infinito.
    let square = "3 -1 roll 1 add 3 1 roll dup mul exch dup mul add 3 index add 2 index\n";
    let forms = [square.to_string(), square.to_string()];
    let function = function(&forms, 40, None);
    assert_matches_eval(&function, 300, 5, "desbordamiento");
}

/// Un bucle caro y detrás miles de tramos que no se enrollan (periodo nueve):
/// cada uno deja variables exteriores, y todas a la vez no caben en un trozo.
#[test]
fn a_program_with_too_many_variables_is_evaluated_point_by_point() {
    let mut text = String::from("{ pop\n");
    text.push_str(&"dup 0.5 lt {0.01 add} if\n".repeat(64));
    for k in 0..20_000 {
        let limit = k % 9 + 1;
        text.push_str(&format!("dup {limit} lt {{0.00{limit} add}} if\n"));
    }
    text.push_str("dup dup }");
    let domain = [[0.0, 1.0], [0.0, 1.0]];
    let function = Function::from_type4(text.as_bytes(), &domain, &[[0.0, 1.0]; 3]).unwrap();
    let compiled = compile::compile(&function, Options::default()).unwrap();
    assert!(compiled.vars.len() > 90_000, "{}", compiled.vars.len());
    assert_eq!(super::eval::chunk_len(&compiled), 0);
    assert_matches_eval(&function, 40, 7, "demasiadas variables");
}
