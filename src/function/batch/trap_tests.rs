//! Pruebas del bucle con trampa: siempre contra `Function::eval`, bit a bit.

use super::compile::{Options, OuterOp, compile};
use crate::function::Function;

const STEP: &str = "2 copy dup mul exch dup mul add 4 lt {2 copy mul 2 mul 3 1 roll dup mul exch dup mul exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll} if";
const TRAP: &str = "2 copy 16000 mul sin exch 16000 mul sin mul 0.85 gt {exch pop 100 exch} if";

/// Las mismas operaciones escritas de otra forma, como hace la Pluma: cambia
/// cómo se mueven los operandos, no el orden en que se calculan.
const REWRITES: [(&str, &str, &str); 4] = [
    ("original", STEP, TRAP),
    (
        "permutada",
        "2 copy 0 index mul exch 0 index mul exch add 4 exch gt {2 copy exch mul 2 exch mul 3 -2 roll dup mul 2 1 roll 0 index mul exch sub 4 index add 2 -1 roll 3 index add 3 2 roll 1 exch add 3 -2 roll} if",
        "2 copy 16000.0 mul sin exch 16000 exch mul sin exch mul .85 exch lt {2 1 roll pop +100 exch} if",
    ),
    (
        "copias",
        "2 copy 0 index mul exch 1 copy mul exch add 4. lt {2 copy mul 2 mul 3 1 roll 1 copy mul exch 0 index mul exch sub 4 index add 2 1 roll 3 index add 3 -1 roll 1 add 3 1 roll} if",
        "2 copy 16000 mul sin 2 -1 roll 16000 mul sin mul 0.850 gt {2 1 roll pop 100 2 1 roll} if",
    ),
    // Otra aritmética con el mismo resultado: hace falta comparar lo que se
    // calcula, no los operadores.
    (
        "aritmética",
        "2 copy dup mul exch dup mul add 4 ge not {2 copy mul dup add 3 -2 roll dup mul exch dup mul sub neg 4 index add exch 3 index add 3 -1 roll -1 sub 3 1 roll} if",
        "2 copy 16000 mul sin exch 16000 mul sin mul 0.85 le not {exch pop 100 exch} if",
    ),
];

const COLOR: &str = "pop pop 3 1 roll pop pop dup 1000 ge {pop 0 0 0} {sqrt 40 mul dup sin 1 add 2 div exch dup 50 add sin 1 add 2 div exch 110 add sin 1 add 2 div} ifelse";

/// `plain` pasos puros y `trapped` con trampa; cada iteración toma una de las
/// escrituras de `forms`.
fn program(plain: usize, trapped: usize, forms: &[(&str, &str)], tail: &str) -> String {
    let mut text = String::from("{ 0 0 0\n");
    for i in 0..plain + trapped {
        let (step, trap) = forms[(i * 7 + i / 3) % forms.len()];
        text.push_str(step);
        text.push('\n');
        if i >= plain {
            text.push_str(trap);
            text.push('\n');
        }
    }
    text.push_str(tail);
    text.push_str(" }");
    text
}

fn mixed_forms() -> Vec<(&'static str, &'static str)> {
    REWRITES
        .iter()
        .map(|&(_, step, trap)| (step, trap))
        .collect()
}

fn function(text: &str) -> Function {
    let domain = [[-0.8, 0.4], [-0.6, 0.6]];
    Function::from_type4(text.as_bytes(), &domain, &[[0.0, 1.0]; 3]).expect("función de prueba")
}

/// Si todas las iteraciones quedan en un único `OuterOp::Trapped`.
fn trapped(function: &Function) -> bool {
    let compiled = compile(function, Options::default()).expect("compila");
    let count = |f: fn(&OuterOp) -> bool| compiled.ops.iter().filter(|&op| f(op)).count();
    count(|op| matches!(op, OuterOp::Trapped { .. })) == 1
        && count(|op| matches!(op, OuterOp::Loop { .. })) == 0
}

fn grid(side: usize) -> Vec<[f64; 2]> {
    let mut points = Vec::new();
    for y in 0..side {
        for x in 0..side {
            let at = |i: usize| (i as f64 + 0.5) / side as f64;
            points.push([-0.8 + 1.2 * at(x), -0.6 + 1.2 * at(y)]);
        }
    }
    points
}

fn assert_matches_eval(function: &Function, points: &[[f64; 2]], context: &str) {
    let flat: Vec<f64> = points.iter().flatten().copied().collect();
    let mut out = vec![None; points.len()];
    function.batch().eval_flat(&flat, &mut out);
    let mut expected = [0.0f64; 3];
    for (point, got) in points.iter().zip(out) {
        function.eval(point, &mut expected).expect("eval");
        let expected = expected.map(|v| (v as f32).to_bits());
        let got = got.expect("color").map(f32::to_bits);
        assert_eq!(got, expected, "{context}: {point:?}");
    }
}

#[test]
fn every_writing_is_recognized_and_matches_eval() {
    for (name, step, trap) in REWRITES {
        let f = function(&program(400, 600, &[(step, trap)], COLOR));
        assert!(trapped(&f), "{name}");
        assert_matches_eval(&f, &grid(24), name);
    }
    let f = function(&program(400, 600, &mixed_forms(), COLOR));
    assert!(trapped(&f), "mezcla de escrituras");
    assert_matches_eval(&f, &grid(48), "mezcla de escrituras");
}

/// El color usa `zx` y `zy`: no vale el atajo del disco y el ciclo tiene que
/// dejar el estado exacto. Sin tramo puro, el ciclo cae dentro de la trampa.
#[test]
fn cycle_inside_the_trapped_stretch_keeps_the_exact_state() {
    let state = "add 2 div abs 1 index 1000 ge {1 add} if exch pop exch pop exch pop dup dup";
    for plain in [0, 3, 400] {
        let f = function(&program(plain, 1001, &mixed_forms(), state));
        assert!(trapped(&f), "tramo puro {plain}");
        // Puntos interiores, con órbitas de periodo 1 y 2.
        let mut points = grid(16);
        points.extend([[0.0, 0.0], [-0.1, 0.1], [-0.76, 0.0], [-0.125, 0.649]]);
        assert_matches_eval(&f, &points, "estado exacto");
    }
}

#[test]
fn escaping_and_trapped_orbits_match_eval() {
    let f = function(&program(5, 300, &mixed_forms(), COLOR));
    // Escapan en el tramo puro, justo en su frontera y ya con trampa.
    let points = [
        [0.4, 0.6],
        [0.39, 0.3],
        [-0.8, 0.6],
        [0.3, 0.02],
        [0.26, 0.0],
        [-0.75, 0.05],
    ];
    assert_matches_eval(&f, &points, "escape");
}

#[test]
fn similar_functions_are_not_recognized() {
    let near = [
        // Otra trampa: coseno.
        TRAP.replace("sin mul", "cos mul"),
        // Cae en un valor que sigue iterando.
        TRAP.replace("100", "1"),
        // Cambia `zy` en vez de `zx`.
        TRAP.replace("exch pop 100 exch", "pop 100"),
        // La comparación al revés.
        TRAP.replace("gt", "lt"),
    ];
    for trap in near {
        let f = function(&program(40, 60, &[(STEP, &trap)], COLOR));
        assert!(!trapped(&f), "{trap}");
        assert_matches_eval(&f, &grid(8), &trap);
    }
    let step = STEP.replace("2 mul 3 1 roll", "3 mul 3 1 roll");
    let f = function(&program(40, 60, &[(&step, TRAP)], COLOR));
    assert!(!trapped(&f), "otro paso");
}

/// Cualquier paso repetido, no solo el de Mandelbrot: escrito de varias formas
/// se enrolla en un solo bucle y da lo mismo que `eval`.
#[test]
fn mixed_writings_of_any_step_are_rolled() {
    // Pila: x y. La aplicación logística, que no es ninguna ruta especial.
    let forms = [
        "exch dup 1 exch sub mul 3.7 mul exch 0.5 mul 1 index add dup 1 gt {1 sub} if",
        "exch dup 1 exch sub mul 3.7 exch mul exch 0.5 exch mul 1 index exch add dup 1 le not {-1 add} if",
        "exch dup 1 1 index sub exch pop mul 3.7 mul exch 0.5 mul 1 index add 1 1 index lt {1 sub} if",
        "2 1 roll 0 index 1 sub neg mul 3.7 mul 2 -1 roll 0.5 mul 1 index add 0 index 1 exch lt {-1 add} if",
    ];
    let points: Vec<[f64; 2]> = (0..144)
        .map(|i| [f64::from(i % 12) / 12.0, f64::from(i / 12) / 12.0])
        .collect();
    let atan = " 1 index 1 index atan 360 div }";
    for (tail, rolls) in [(" 0 }", true), (atan, false)] {
        let mut text = String::from("{\n");
        for i in 0..200 {
            text.push_str(forms[(i * 7 + i / 3) % forms.len()]);
            text.push('\n');
        }
        text.push_str(tail);
        let domain = [[0.0, 1.0]; 2];
        let f = Function::from_type4(text.as_bytes(), &domain, &[[0.0, 1.0]; 3])
            .expect("función de prueba");
        let compiled = compile(&f, Options::default()).expect("compila");
        // Un solo bucle con todas las iteraciones. Con `atan` se ve el signo
        // de un cero, `sub neg` se queda como está y solo se enrollan trozos.
        let whole = compiled
            .ops
            .iter()
            .any(|op| matches!(op, OuterOp::Loop { body, .. } if body.count >= 199));
        assert_eq!(whole, rolls, "{tail:?}");
        assert_matches_eval(&f, &points, tail);
    }
}

/// `ge not` es `lt`, así que las dos ramas quedan iguales y la condición sobra;
/// su error, no: con `x < 0` la raíz falla y no hay color.
#[test]
fn a_merged_branch_keeps_the_errors_of_its_condition() {
    let text = "{ 1 index sqrt 0 gt {2 copy lt} {2 copy ge not} ifelse \
                {1} {0} ifelse 3 1 roll pop pop }";
    let domain = [[-1.0, 1.0]; 2];
    let f = Function::from_type4(text.as_bytes(), &domain, &[[0.0, 1.0]]).expect("función");
    let mut out = [None; 2];
    f.batch().eval_flat(&[-0.5, 0.5, 0.25, 0.5], &mut out);
    assert!(f.eval(&[-0.5, 0.5], &mut [0.0]).is_err());
    assert_eq!(out[0], None);
    assert!(out[1].is_some());
}

/// Con pocas vueltas la iteración es barata y se sigue sobremuestreando; en el
/// bucle con trampa cuentan los dos tramos.
#[test]
fn only_long_escape_loops_are_sampled_once() {
    let cases = [
        (20, 0, false),
        (100, 0, true),
        (20, 20, false),
        (40, 40, true),
    ];
    for (plain, trap_steps, once) in cases {
        let f = function(&program(plain, trap_steps, &mixed_forms(), COLOR));
        assert_eq!(trapped(&f), trap_steps > 0, "{plain}+{trap_steps}");
        let compiled = compile(&f, Options::default()).expect("compila");
        assert_eq!(compiled.is_escape_iteration(), once, "{plain}+{trap_steps}");
    }
}
