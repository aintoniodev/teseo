//! La cota contra `eval` sobre programas y cajas al azar, con semilla fija.
//!
//! En cada caja aceptada: ningún valor de `eval` sale del rango de la cota (con
//! las mismas cuentas, sin holgura) y ni la primera ni la segunda diferencia a
//! lo largo de un eje pasan de sus topes.

use super::{Abs, Jet, Machine};
use crate::function::{Function, FunctionKind};

/// Muestras por lado de cada caja, contando los bordes.
const POINTS: usize = 9;
const PROGRAMS: usize = 60_000;
const OPERATORS: [&str; 35] = [
    "add", "sub", "mul", "div", "idiv", "mod", "neg", "abs", "sqrt", "sin", "cos", "floor",
    "ceiling", "round", "truncate", "cvi", "cvr", "eq", "ne", "gt", "ge", "lt", "le", "and", "or",
    "xor", "not", "pop", "exch", "dup", "copy", "index", "roll", "if", "ifelse",
];

/// SplitMix64.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// Una constante: entera casi siempre, para que las comparaciones caigan
    /// justo en los bordes de las cajas y las divisiones redondeen.
    fn constant(&mut self) -> String {
        match self.below(6) {
            0 => format!("{}.5", self.below(9)),
            1 => format!("{}", 1 + self.below(100)),
            _ => format!("{}", self.below(8)),
        }
    }
}

/// Un número encima de los `height` que ya hay sobre las entradas `x y`.
fn number(random: &mut Random, depth: u32, height: usize) -> String {
    if depth == 0 || random.below(4) == 0 {
        return match random.below(5) {
            0 | 1 => format!("{} index", height + 1),
            2 => format!("{height} index"),
            _ => random.constant(),
        };
    }
    let depth = depth - 1;
    let one = number(random, depth, height);
    let two = |random: &mut Random| number(random, depth, height + 1);
    match random.below(14) {
        0 => format!("{one} {} add", two(random)),
        1 => format!("{one} {} sub", two(random)),
        2 => format!("{one} {} mul", two(random)),
        3 => format!("{one} {} div", two(random)),
        4 => {
            // Una constante que vuelve a salir de dividirse, y un escalón.
            let n = 1 + random.below(200);
            let step = ["floor", "cvi", "truncate", "round", "ceiling"][random.below(5) as usize];
            format!("{n} {n} div {step} {} mul", two(random))
        }
        5 => {
            let op = ["idiv", "mod"][random.below(2) as usize];
            format!(
                "{} {} {op} {} add",
                random.below(50),
                1 + random.below(9),
                two(random)
            )
        }
        6 => {
            let ops = ["neg", "abs", "sqrt", "sin", "cos", "cvr"];
            format!("{one} {}", ops[random.below(6) as usize])
        }
        7 => {
            let ops = ["floor", "ceiling", "round", "truncate", "cvi"];
            format!("{one} {}", ops[random.below(5) as usize])
        }
        8 => format!("{one} dup mul"),
        9 => {
            let other = two(random);
            match random.below(3) {
                0 => format!("{one} {other} exch pop"),
                1 => format!("{one} {other} 2 copy sub 3 1 roll pop pop"),
                _ => format!("{one} {other} 1 index mul exch pop"),
            }
        }
        10 => {
            let (b, c) = (two(random), number(random, depth, height + 2));
            let turns = random.below(7) as i64 - 3;
            format!("{one} {b} {c} 3 {turns} roll exch pop exch pop")
        }
        11 => {
            let test = truth(random, depth, height);
            let other = number(random, depth, height);
            format!("{test} {{ {one} }} {{ {other} }} ifelse")
        }
        12 => {
            let test = truth(random, depth, height + 1);
            format!("{one} {test} {{ {} add }} if", random.constant())
        }
        _ => format!("{one} 0.0625 mul"),
    }
}

/// Un booleano encima de los `height` que ya hay sobre las entradas.
fn truth(random: &mut Random, depth: u32, height: usize) -> String {
    let depth = depth.saturating_sub(1);
    match random.below(if depth == 0 { 2 } else { 5 }) {
        0 | 1 => {
            let op = ["eq", "ne", "gt", "ge", "lt", "le"][random.below(6) as usize];
            let a = number(random, depth, height);
            let b = number(random, depth, height + 1);
            format!("{a} {b} {op}")
        }
        2 | 3 => {
            let op = ["and", "or", "xor"][random.below(3) as usize];
            let a = truth(random, depth, height);
            let b = truth(random, depth, height + 1);
            format!("{a} {b} {op}")
        }
        _ => format!("{} not", truth(random, depth, height)),
    }
}

/// Las cotas de la salida de `program` sobre la caja `[x0, x0 + w] × [y0, …]`,
/// por unidad de paso de cada eje.
fn jet(function: &Function, origin: [f64; 2], side: f64) -> Option<(Jet, Vec<String>)> {
    let FunctionKind::Type4 { program, .. } = &function.kind else {
        return None;
    };
    let mut machine = Machine::default();
    for lo in origin {
        machine.give(Jet {
            lo,
            hi: lo + side,
            d1: 1.0,
            d2: 0.0,
        })?;
    }
    for segment in 0..program.segment_count() {
        machine.run(program.segment(segment))?;
    }
    match machine.stack.last()? {
        Abs::Num(v) => Some((*v, machine.executed.clone())),
        Abs::Bool(_) => None,
    }
}

/// Contrasta la cota con `eval`; `false` si `eval` no da alguna muestra.
fn check(function: &Function, origin: [f64; 2], side: f64, bound: Jet, text: &str) -> bool {
    let step = side / (POINTS - 1) as f64;
    let mut values = [[0.0; POINTS]; POINTS];
    for (j, row) in values.iter_mut().enumerate() {
        for (i, value) in row.iter_mut().enumerate() {
            let at = |k: usize, lo: f64| {
                if k == POINTS - 1 {
                    lo + side
                } else {
                    lo + k as f64 * step
                }
            };
            let mut out = [0.0];
            if function
                .eval(&[at(i, origin[0]), at(j, origin[1])], &mut out)
                .is_err()
            {
                return false;
            }
            *value = out[0];
            assert!(
                out[0] >= bound.lo && out[0] <= bound.hi,
                "{text} en {origin:?} + {side}: {} fuera de [{}, {}]",
                out[0],
                bound.lo,
                bound.hi
            );
        }
    }
    let noise = 1e-9 * (1.0 + bound.lo.abs().max(bound.hi.abs()));
    check_midpoint(function, origin, side, bound, noise, text);
    let along = |a: f64, b: f64, c: f64| {
        let first = (b - a).abs().max((c - b).abs()) / step;
        let second = (a - 2.0 * b + c).abs() / (step * step);
        assert!(
            first <= bound.d1 * (1.0 + 1e-9) + noise,
            "{text} en {origin:?} + {side}: derivada {first} sobre {}",
            bound.d1
        );
        assert!(
            second <= bound.d2 * (1.0 + 1e-9) + noise,
            "{text} en {origin:?} + {side}: segunda derivada {second} sobre {}",
            bound.d2
        );
    };
    for j in 0..POINTS {
        for i in 1..POINTS - 1 {
            along(values[j][i - 1], values[j][i], values[j][i + 1]);
            along(values[i - 1][j], values[i][j], values[i + 1][j]);
        }
    }
    true
}

/// La media de la regla del punto medio con `n × n` muestras.
fn midpoint(function: &Function, origin: [f64; 2], side: f64, n: usize) -> f64 {
    let at = |k: usize, lo: f64| lo + (k as f64 + 0.5) * side / n as f64;
    let mut sum = 0.0;
    for k in 0..n * n {
        let mut out = [0.0];
        let point = [at(k % n, origin[0]), at(k / n, origin[1])];
        function.eval(&point, &mut out).expect("dentro de la caja");
        sum += out[0];
    }
    sum / (n * n) as f64
}

/// El error del punto medio no pasa de `M h² / 12`, con `M` el tope de las
/// segundas derivadas y `h` el lado de la celda, haya o no derivada cruzada.
fn check_midpoint(
    function: &Function,
    origin: [f64; 2],
    side: f64,
    bound: Jet,
    noise: f64,
    text: &str,
) {
    let fine = 48;
    let reference = midpoint(function, origin, side, fine);
    let slack = bound.d2 * (side / fine as f64).powi(2) / 12.0 + noise;
    for grid in [1, 2] {
        let error = (midpoint(function, origin, side, grid) - reference).abs();
        let top = bound.d2 * (side / grid as f64).powi(2) / 12.0;
        assert!(
            error <= top + slack,
            "{text} en {origin:?} + {side}, {grid} × {grid}: error {error} sobre {top}"
        );
    }
}

#[test]
fn no_random_program_escapes_its_bound() {
    let mut random = Random(0x5EED);
    let mut accepted = 0;
    let mut curved = 0;
    let mut covered = [false; OPERATORS.len()];
    for _ in 0..PROGRAMS {
        let text = format!("{{ {} }}", number(&mut random, 4, 0));
        let wide = [[-1000.0, 1000.0]; 2];
        let function = Function::from_type4(text.as_bytes(), &wide, &[[-2e9, 2e9]])
            .unwrap_or_else(|error| panic!("{error}: {text}"));
        for _ in 0..4 {
            let origin = [random.below(12) as f64 - 2.0, random.below(12) as f64 - 2.0];
            let side = [0.25, 1.0, 1.0, 3.0][random.below(4) as usize];
            let Some((bound, executed)) = jet(&function, origin, side) else {
                continue;
            };
            if check(&function, origin, side, bound, &text) {
                accepted += 1;
                curved += usize::from(bound.d2 > 0.0);
                for word in &executed {
                    if let Some(at) = OPERATORS.iter().position(|&op| op == word) {
                        covered[at] = true;
                    }
                }
            }
        }
    }
    println!("cajas con cota {accepted}, con curvatura {curved}");
    assert!(accepted > PROGRAMS / 4, "solo {accepted} cajas con cota");
    assert!(curved > PROGRAMS / 3, "solo {curved} cajas con curvatura");
    for (op, seen) in OPERATORS.iter().zip(covered) {
        assert!(seen, "ninguna caja con cota usa {op}");
    }
}

#[test]
fn huge_magnitudes_give_no_bound() {
    let function = Function::from_type4(
        b"{ pop 0.01 mul 1e15 add 1e15 sub }",
        &[[0.0, 100.0]; 2],
        &[[0.0, 1.0]],
    )
    .expect("programa válido");
    assert!(jet(&function, [1.0, 1.0], 1.0).is_none());
}
