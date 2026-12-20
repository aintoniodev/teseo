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

fn program(rounds: usize, form: impl Fn(usize) -> String) -> String {
    let body: Vec<String> = (0..rounds).map(form).collect();
    format!("{{ {OPENING} {} {CLOSING} }}", body.join(" "))
}

fn standard(i: usize) -> String {
    FORMS[i % FORMS.len()].replace('K', &key(i).to_string())
}

fn function(source: &str, top: f64) -> Function {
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
        Rounds::recognize(&function(&source, 1000.0))
            .unwrap()
            .table
            .len(),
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
