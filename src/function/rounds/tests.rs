use super::*;

const OPENING: &str = "cvi exch cvi exch";
const CLOSING: &str = "exch 4092 div exch 4092 div 1 2 index sub";

/// Distintas formas de `(a, b) → (b, (a + b² + k) mod 4093)`.
const FORMS: [&str; 6] = [
    "dup dup mul K add 3 -1 roll add 4093 mod",
    "0 index dup mul K add 3 2 roll exch add 4093 mod",
    "dup dup mul -K sub 3 -1 roll add 4093 mod",
    "exch 1 index dup mul add K add 4093 mod",
    "exch 1 index 0 index mul K add add 4093 mod",
    "1 index 1 index dup mul add K add 3 -1 roll pop 4093 mod",
];

fn key(i: usize) -> i64 {
    (i as i64 * 1_237 + 911) % 4093
}

pub(super) fn program(rounds: usize, form: impl Fn(usize) -> String) -> String {
    let body: Vec<String> = (0..rounds).map(form).collect();
    format!("{{ {OPENING} {} {CLOSING} }}", body.join(" "))
}

pub(super) fn standard(i: usize) -> String {
    FORMS[i % FORMS.len()].replace('K', &key(i).to_string())
}

pub(super) fn function(source: &str, top: f64) -> Function {
    Function::from_type4(source.as_bytes(), &[[0.0, top]; 2], &[[0.0, 1.0]; 3]).unwrap()
}

/// Puntos repartidos por el dominio, más de un bloque y sin ser múltiplo.
fn points() -> Vec<f64> {
    (0..633u32)
        // De tres en tres en la misma celda, como las muestras de un píxel.
        .map(|i| (i / 3, i % 3))
        .flat_map(|(i, s)| {
            let x = f64::from(i * 37 % 1001) + f64::from(s) * 0.25;
            [x, f64::from(i * 91 % 997) + 0.75]
        })
        .collect()
}

/// Lo reconocido da lo mismo que el intérprete en todos los puntos.
fn assert_matches(source: &str) {
    let f = function(source, 1000.0);
    let rounds = Rounds::recognize(&f).expect(source);
    let flat = points();
    let mut out = vec![None; flat.len() / 2];
    rounds.eval_flat(&flat, &mut out);
    for (point, got) in flat.chunks(2).zip(out) {
        let mut expected = [0.0; 3];
        f.eval(point, &mut expected).unwrap();
        assert_eq!(got, Some(expected.map(|v| v as f32)), "{point:?}");
    }
}

fn rejected(source: &str) -> bool {
    Rounds::recognize(&function(source, 1000.0)).is_none()
}

#[test]
fn every_spelling_matches_the_interpreter() {
    for form in FORMS {
        assert_matches(&program(80, |i| form.replace('K', &key(i).to_string())));
    }
    assert_matches(&program(101, standard));
}

#[test]
fn modulus_may_change_between_rounds() {
    assert_matches(&program(90, |i| {
        standard(i).replace("4093", if i % 3 == 0 { "251" } else { "4093" })
    }));
}

#[test]
fn a_round_that_does_not_fit_goes_to_the_interpreter() {
    let source = program(100, |i| match i {
        70 => "dup dup mul 5 add 3 -1 roll add 4093 mod 1 add".to_owned(),
        _ => standard(i),
    });
    assert_eq!(
        Rounds::recognize(&function(&source, 1000.0)).unwrap().count,
        // La ronda 70 sí cierra; lo que cambia es lo que va detrás.
        71
    );
    assert_matches(&source);
}

#[test]
fn short_programs_are_left_alone() {
    assert!(rejected(&program(MIN_ROUNDS - 1, standard)));
}

#[test]
fn negative_dividends_are_not_recognized() {
    // `mod` de PostScript conserva el signo del dividendo.
    assert!(rejected(&program(80, |_| {
        "dup dup mul 9000 sub 3 -1 roll add 4093 mod".to_owned()
    })));
    assert!(rejected(&program(80, |_| {
        "dup dup mul neg 3 -1 roll add 4093 mod".to_owned()
    })));
}

#[test]
fn a_real_key_is_not_recognized() {
    // `5.0 add` da un real y `mod` no lo admite.
    let source = program(80, |_| {
        "dup dup mul 5.0 add 3 -1 roll add 4093 mod".to_owned()
    });
    assert!(
        Function::from_type4(source.as_bytes(), &[[0.0, 9.0]; 2], &[[0.0, 1.0]; 3])
            .map_or(true, |f| Rounds::recognize(&f).is_none())
    );
}

#[test]
fn values_beyond_single_precision_are_not_recognized() {
    let large = program(80, |i| standard(i).replace("4093", "5003"));
    assert!(rejected(&large), "5002² pasa de 2^24");
    let wide = function(&program(80, standard), 5000.0);
    assert!(Rounds::recognize(&wide).is_none(), "5000² pasa de 2^24");
}

#[test]
fn inputs_must_be_integers() {
    let source = program(80, standard).replace(OPENING, "");
    assert!(
        Function::from_type4(source.as_bytes(), &[[0.0, 9.0]; 2], &[[0.0, 1.0]; 3])
            .map_or(true, |f| Rounds::recognize(&f).is_none())
    );
}

/// La GPU con esos tramos, o `None` si la máquina no tiene. Si la tiene y la
/// biblioteca no compila, falla: callarlo apagaría la GPU sin avisar.
pub(super) fn gpu(words: &[sys::metal::GpuStage], lanes: usize) -> Option<sys::metal::Gpu> {
    match sys::metal::Gpu::open(words, lanes) {
        Ok(gpu) => Some(gpu),
        Err(sys::metal::OpenError::NoDevice) => None,
        Err(sys::metal::OpenError::Build) => panic!("la biblioteca Metal no compila"),
    }
}

/// Las rondas en la GPU dan, reducidas, lo mismo que en la CPU. Sin GPU no hay
/// nada que comparar.
#[test]
fn gpu_rounds_match_cpu_rounds() {
    let lanes = 8 * sys::ROUND_LANES;
    // Número de rondas suelto, para pasar por las que no llenan una vuelta.
    // Con `squares`, todas las rondas son `y² + k`, que llevan núcleo propio.
    for (rounds, moduli, squares) in [
        (101, [4093, 4093], false),
        (5003, [4095, 4095], false),
        (10_001, [64, 64], false),
        (77, [4093, 1009], false),
        (101, [4093, 4093], true),
        (5003, [4095, 4095], true),
        (78, [4093, 1009], true),
    ] {
        let table: Vec<[i32; 4]> = (0..rounds)
            .map(|i| {
                let m = moduli[i % 2];
                let k = (key(i) % i64::from(m)) as i32 - m / 2;
                // Cuadráticas y lineales mezcladas.
                let linear = !squares && key(i / 2) % 2 == 0;
                let c = if linear { (i as i32 * 37) % (m / 2) } else { 0 };
                [k, c, i32::from(!linear), m]
            })
            .collect();
        let inverses: Vec<i32> = table
            .iter()
            .map(|&[.., m]| (((1i64 << 31) + i64::from(m) / 2) / i64::from(m)) as i32)
            .collect();
        let exact = moduli[0] != moduli[1];
        let stage = stages::Stage::Modular {
            table: table.clone(),
            inverses,
            exact,
            shift: [0, 0],
        };
        let words = table::gpu_stages(std::slice::from_ref(&stage)).unwrap();
        let Some(mut gpu) = gpu(&words, lanes) else {
            return;
        };
        let mut a: Vec<i32> = (0..lanes as i32).map(|i| i % 1001).collect();
        let mut b: Vec<i32> = (0..lanes as i32).map(|i| 1000 - i * 7 % 1001).collect();
        let (mut c, mut d) = (a.clone(), b.clone());
        assert!(gpu.run(&mut a, &mut b), "la GPU no terminó");
        stage.run(&mut c, &mut d);
        let m = table[rounds - 1][3];
        let reduced = |v: &[i32]| -> Vec<i32> { v.iter().map(|v| v.rem_euclid(m)).collect() };
        assert_eq!(
            reduced(&a),
            reduced(&c),
            "{rounds} rondas, módulos {moduli:?}, cuadrados: {squares}"
        );
        assert_eq!(
            reduced(&b),
            reduced(&d),
            "{rounds} rondas, módulos {moduli:?}, cuadrados: {squares}"
        );
    }
}

/// Con la tabla calculada de antemano los colores no cambian, tampoco fuera
/// del dominio ni con un dominio que no es cuadrado.
#[test]
fn precomputed_cells_give_the_same_colors() {
    let source = program(40_000, standard);
    let build = || {
        let mut f = function(&source, 300.0);
        if let FunctionKind::Type4 { domain, .. } = &mut f.kind {
            domain[1] = (3.0, 190.0);
        }
        Rounds::recognize(&f).expect("se reconoce")
    };
    let points: Vec<f64> = (0..2000)
        .flat_map(|i| [f64::from(i * 37 % 320) - 5.0, f64::from(i * 11 % 200) - 2.5])
        .collect();
    let (direct, table) = (build(), build());
    let cells = 301 * 188;
    table.precompute(cells, 4);
    assert!(table.states.get().is_some(), "la tabla se calcula");
    let mut expected = vec![None; points.len() / 2];
    let mut got = expected.clone();
    direct.eval_flat(&points, &mut expected);
    table.eval_flat(&points, &mut got);
    assert_eq!(got, expected);
}

/// Rondas cuadráticas y lineales mezcladas, con sus distintas escrituras.
const MIXED: [&str; 6] = [
    "dup 1 copy mul K add 3 2 roll add 3001 mod",
    "dup C mul K add 3 -1 roll add 3001 mod",
    "dup C exch mul K exch add 3 2 roll exch add 3001 mod",
    "0 index dup mul K exch add 3 -1 roll exch add 3001 mod",
    "dup dup add K add 3 -1 roll add 3001 mod",
    "dup dup mul 3 mul 1 index C mul add K add 3 -1 roll add 3001 mod",
];

fn mixed(i: usize) -> String {
    let c = (i * 733) % 2999 + 2;
    // Las cuadráticas con factor propio no pueden salirse de 2^24.
    let form = MIXED[(i * 7 + i / 5) % (MIXED.len() - 1)];
    form.replace('C', &c.to_string())
        .replace('K', &(key(i) % 3001).to_string())
}

#[test]
fn mixed_quadratic_and_linear_rounds_match_the_interpreter() {
    assert_matches(&program(131, mixed));
    // `x + y + k` en la primera ronda no dice cuál es cuál hasta la segunda.
    assert_matches(&program(90, |i| match i {
        0 => "dup 1 mul 7 add 3 -1 roll add 3001 mod".to_owned(),
        _ => mixed(i),
    }));
    assert_matches(&program(90, |i| match i {
        0 => "exch dup 1 mul 7 add 3 -1 roll add 3001 mod".to_owned(),
        _ => mixed(i),
    }));
}

#[test]
fn a_quadratic_coefficient_is_kept_when_it_fits() {
    let small = program(80, |i| {
        MIXED[5]
            .replace('C', "11")
            .replace('K', &(i % 97).to_string())
            .replace("3001", "1009")
    });
    assert_matches(&small);
    assert!(
        rejected(&small.replace("1009", "3001")),
        "3·3000² pasa de 2^24"
    );
}

#[test]
fn a_negative_coefficient_is_not_recognized() {
    assert!(rejected(&program(80, |_| {
        "dup -5 mul 9 add 3 -1 roll add 3001 mod".to_owned()
    })));
}

/// El penúltimo valor se reduce con el módulo de su ronda, no con el de la
/// última, tanto punto a punto como en la tabla calculada de antemano.
#[test]
fn each_exit_value_keeps_the_modulus_of_its_round() {
    for [before, last] in [["4093", "251"], ["251", "4093"]] {
        let source = program(40_000, |i| {
            let m = match 40_000 - i {
                2 => before,
                1 => last,
                _ => "4093",
            };
            standard(i).replace("4093", m)
        });
        assert_matches(&source);
        let f = function(&source, 300.0);
        let rounds = Rounds::recognize(&f).expect("se reconoce");
        rounds.precompute(301 * 301, 4);
        assert!(rounds.states.get().is_some(), "la tabla se calcula");
        let flat: Vec<f64> = (0..600u32).map(|i| f64::from(i * 37 % 301)).collect();
        let mut got = vec![None; flat.len() / 2];
        rounds.eval_flat(&flat, &mut got);
        for (point, got) in flat.chunks(2).zip(got) {
            let mut expected = [0.0; 3];
            f.eval(point, &mut expected).unwrap();
            assert_eq!(got, Some(expected.map(|v| v as f32)), "{point:?}");
        }
    }
}

/// Las constantes que se mueven al desplazamiento de cada valor no cambian los
/// colores, tampoco con la tabla calculada de antemano.
#[test]
fn mixed_rounds_keep_their_colors_in_the_precomputed_table() {
    let source = program(40_001, mixed);
    let f = function(&source, 300.0);
    let rounds = Rounds::recognize(&f).expect("se reconoce");
    assert_eq!(rounds.count, 40_001);
    assert_ne!(rounds.stages[0].pending().unwrap().0, [0, 0]);
    let flat: Vec<f64> = (0..600u32).map(|i| f64::from(i * 37 % 301)).collect();
    let mut expected = vec![None; flat.len() / 2];
    for (point, color) in flat.chunks(2).zip(&mut expected) {
        let mut out = [0.0; 3];
        f.eval(point, &mut out).unwrap();
        *color = Some(out.map(|v| v as f32));
    }
    let mut got = vec![None; expected.len()];
    rounds.eval_flat(&flat, &mut got);
    assert_eq!(got, expected);
    rounds.precompute(301 * 301, 4);
    assert!(rounds.states.get().is_some(), "la tabla se calcula");
    rounds.eval_flat(&flat, &mut got);
    assert_eq!(got, expected);
}
