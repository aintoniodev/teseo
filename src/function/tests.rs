use super::*;

fn eval_src(
    src: &str,
    domain: &[[f64; 2]],
    range: &[[f64; 2]],
    input: &[f64],
) -> Result<Vec<f64>, Error> {
    let f = Function::from_type4(src.as_bytes(), domain, range)?;
    let mut out = vec![0.0; range.len()];
    f.eval(input, &mut out)?;
    Ok(out)
}

fn eval_n(src: &str, n: usize) -> Result<Vec<f64>, Error> {
    let range = vec![[-1e100, 1e100]; n];
    eval_src(src, &[[0.0, 0.0]], &range, &[0.0])
}

fn eval1(src: &str) -> Result<f64, Error> {
    Ok(eval_n(src, 1)?[0])
}

fn eval_bool(src: &str) -> Result<bool, Error> {
    let p = format!("{src} {{1.0}} {{0.0}} ifelse");
    Ok(eval1(&p)? != 0.0)
}

fn is_int(src: &str) -> Result<bool, Error> {
    let p = format!("{src} 0 and 0 eq {{1.0}} {{0.0}} ifelse");
    match eval1(&p) {
        Ok(v) => Ok(v != 0.0),
        Err(_) => Ok(false),
    }
}

fn approx(a: f64, b: f64) {
    assert!(
        (a - b).abs() <= 1e-12 * (1.0 + a.abs() + b.abs()),
        "{a} != {b}"
    );
}

#[test]
fn type2_formula_and_clamp() {
    // Identidad por defecto.
    let f = Function::from_type2([0.0, 1.0], &[0.0], &[1.0], 1.0, None).unwrap();
    let mut out = [0.0];
    f.eval(&[0.25], &mut out).unwrap();
    approx(out[0], 0.25);

    // Recorte de entrada al dominio y de salida al Range.
    let f = Function::from_type2([0.0, 1.0], &[0.0], &[1.0], 2.0, Some(&[[0.0, 1.0]])).unwrap();
    f.eval(&[-2.0], &mut out).unwrap();
    approx(out[0], 0.0);
    f.eval(&[2.0], &mut out).unwrap();
    approx(out[0], 1.0);
    f.eval(&[0.5], &mut out).unwrap();
    approx(out[0], 0.25);

    // Potencia de base negativa con exponente entero.
    let f = Function::from_type2([-2.0, 2.0], &[0.0], &[1.0], 3.0, None).unwrap();
    f.eval(&[-2.0], &mut out).unwrap();
    approx(out[0], -8.0);

    // Varias salidas y C0/C1 por defecto.
    let f = Function::from_type2([0.0, 1.0], &[0.0, 10.0], &[1.0, 20.0], 1.0, None).unwrap();
    assert_eq!(f.inputs(), 1);
    assert_eq!(f.outputs(), 2);
    let mut out2 = [0.0, 0.0];
    f.eval(&[0.25], &mut out2).unwrap();
    approx(out2[0], 0.25);
    approx(out2[1], 12.5);

    // Errores de construcción.
    assert!(Function::from_type2([1.0, 0.0], &[0.0], &[1.0], 1.0, None).is_err());
    assert!(Function::from_type2([0.0, 1.0], &[0.0], &[1.0, 2.0], 1.0, None).is_err());
    assert!(Function::from_type2([0.0, 1.0], &[0.0], &[1.0], f64::NAN, None).is_err());
    assert!(Function::from_type2([0.0, 1.0], &[0.0], &[1.0], 1.0, Some(&[[1.0, 0.0]])).is_err());
}

#[test]
fn integer_and_real_arithmetic() {
    assert_eq!(eval1("2 3 add").unwrap(), 5.0);
    assert!(is_int("2 3 add").unwrap());
    assert!(!is_int("2.0 3 add").unwrap());
    approx(eval1("1.5 2.25 add").unwrap(), 3.75);
    approx(eval1("5 2 sub").unwrap(), 3.0);
    approx(eval1("3 5 sub").unwrap(), -2.0);
    approx(eval1("4 2.5 mul").unwrap(), 10.0);
    approx(eval1("2.5 neg").unwrap(), -2.5);
    approx(eval1("-2.5 abs").unwrap(), 2.5);
    assert!(!is_int("2.5 neg").unwrap());

    // Desbordamiento de 32 bits: pasa a real.
    let max = i32::MAX;
    assert_eq!(eval1(&format!("{max} 1 add")).unwrap(), 2147483648.0);
    assert!(!is_int(&format!("{max} 1 add")).unwrap());
    assert_eq!(
        eval1(&format!("{} 1 sub", i32::MIN)).unwrap(),
        -2147483649.0
    );
    assert_eq!(eval1(&format!("{max} 2 mul")).unwrap(), 4294967294.0);
    assert_eq!(eval1(&format!("{} neg", i32::MIN)).unwrap(), 2147483648.0);
    assert_eq!(eval1(&format!("{} abs", i32::MIN)).unwrap(), 2147483648.0);
    assert!(is_int(&format!("{} abs", i32::MIN + 1)).unwrap());
    assert!(is_int("5 neg").unwrap());

    // div siempre real.
    approx(eval1("4 2 div").unwrap(), 2.0);
    assert!(!is_int("4 2 div").unwrap());
    assert!(eval1("1 0 div").is_err());
    // div por cero en tiempo de ejecución.
    let f = Function::from_type4(b"{ 1 exch div }", &[[0.0, 1.0]], &[[0.0, 1.0]]).unwrap();
    let mut out = [0.0];
    assert!(f.eval(&[0.0], &mut out).is_err());

    // idiv y mod truncan hacia cero; exigen enteros.
    assert_eq!(eval1("7 2 idiv").unwrap(), 3.0);
    assert_eq!(eval1("-7 2 idiv").unwrap(), -3.0);
    assert_eq!(eval1("7 -2 idiv").unwrap(), -3.0);
    assert_eq!(eval1("-7 -2 idiv").unwrap(), 3.0);
    assert_eq!(eval1("7 2 mod").unwrap(), 1.0);
    assert_eq!(eval1("-7 2 mod").unwrap(), -1.0);
    assert_eq!(eval1("7 -2 mod").unwrap(), 1.0);
    assert_eq!(eval1("-7 -2 mod").unwrap(), -1.0);
    assert!(is_int("7 2 idiv").unwrap());
    assert!(Function::from_type4(b"{ 7.0 2 idiv }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(eval1("7 0 idiv").is_err());
    assert!(eval1("7 0 mod").is_err());
    assert!(eval1("-2147483648 -1 idiv").is_err());
    assert_eq!(eval1("-2147483648 -1 mod").unwrap(), 0.0);
}

#[test]
fn rounding_and_powers() {
    assert_eq!(eval1("2.3 ceiling").unwrap(), 3.0);
    assert_eq!(eval1("-2.3 ceiling").unwrap(), -2.0);
    assert_eq!(eval1("2.7 floor").unwrap(), 2.0);
    assert_eq!(eval1("-2.7 floor").unwrap(), -3.0);
    assert!(is_int("3 ceiling").unwrap() && is_int("3 floor").unwrap());

    // round: .5 hacia arriba (hacia +infinito).
    assert_eq!(eval1("0.5 round").unwrap(), 1.0);
    assert_eq!(eval1("-0.5 round").unwrap(), 0.0);
    assert_eq!(eval1("1.5 round").unwrap(), 2.0);
    assert_eq!(eval1("-1.5 round").unwrap(), -1.0);
    assert_eq!(eval1("2.4 round").unwrap(), 2.0);
    assert_eq!(eval1("-2.4 round").unwrap(), -2.0);
    assert!(is_int("2 round").unwrap());
    assert_eq!(eval1("-3 truncate").unwrap(), -3.0);
    assert!(is_int("-3 truncate").unwrap());

    // truncate conserva el tipo real; cvi devuelve entero.
    approx(eval1("2.7 truncate").unwrap(), 2.0);
    approx(eval1("-2.7 truncate").unwrap(), -2.0);
    assert!(!is_int("2.7 truncate").unwrap());
    assert_eq!(eval1("2.7 cvi").unwrap(), 2.0);
    assert_eq!(eval1("-2.7 cvi").unwrap(), -2.0);
    assert!(is_int("2.7 cvi").unwrap());
    assert!(eval1("5 cvi").unwrap() == 5.0 && is_int("5 cvi").unwrap());
    assert!(!is_int("5 cvr").unwrap());
    assert_eq!(eval1("5 cvr").unwrap(), 5.0);
    assert!(eval1("1e30 cvi").is_err());
    assert!(Function::from_type4(b"{ true cvi }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());

    approx(eval1("4 sqrt").unwrap(), 2.0);
    approx(eval1("2 sqrt").unwrap(), std::f64::consts::SQRT_2);
    assert!(!is_int("4 sqrt").unwrap());
    assert!(eval1("-1 sqrt").is_err());

    approx(eval1("2 3 exp").unwrap(), 8.0);
    approx(eval1("2 -1 exp").unwrap(), 0.5);
    approx(eval1("4 0.5 exp").unwrap(), 2.0);
    approx(eval1("0 0 exp").unwrap(), 1.0);
    assert!(!is_int("2 3 exp").unwrap());
    assert!(eval1("-2 0.5 exp").is_err());
    assert!(eval1("0 -1 exp").is_err());

    approx(eval1("2.718281828459045 ln").unwrap(), 1.0);
    approx(eval1("100 log").unwrap(), 2.0);
    assert!(!is_int("4 ln").unwrap());
    assert!(eval1("0 ln").is_err());
    assert!(eval1("-1 log").is_err());
}

#[test]
fn trigonometry_in_degrees() {
    approx(eval1("30 sin").unwrap(), 0.5);
    approx(eval1("90 sin").unwrap(), 1.0);
    approx(eval1("60 cos").unwrap(), 0.5);
    approx(eval1("180 cos").unwrap(), -1.0);
    assert!(!is_int("90 sin").unwrap());

    approx(eval1("1 0 atan").unwrap(), 90.0);
    approx(eval1("0 1 atan").unwrap(), 0.0);
    approx(eval1("1 1 atan").unwrap(), 45.0);
    approx(eval1("1.0 -1.0 atan").unwrap(), 135.0);
    approx(eval1("-1 0 atan").unwrap(), 270.0);
    approx(eval1("0 -1 atan").unwrap(), 180.0);
    approx(eval1("-1 -1 atan").unwrap(), 225.0);
    assert_eq!(eval1("0 0 atan").unwrap(), 0.0);
    for src in ["1 0 atan", "-1 0 atan", "0 -1 atan", "1 1 atan"] {
        let a = eval1(src).unwrap();
        assert!((0.0..360.0).contains(&a));
    }
}

#[test]
fn booleans_and_bits() {
    assert!(eval_bool("true true and").unwrap());
    assert!(!eval_bool("true false and").unwrap());
    assert!(eval_bool("false true or").unwrap());
    assert!(eval_bool("true false xor").unwrap());
    assert!(!eval_bool("true true xor").unwrap());
    assert!(eval_bool("false not").unwrap());
    assert!(!eval_bool("true not").unwrap());

    assert_eq!(eval1("6 3 and").unwrap(), 2.0);
    assert_eq!(eval1("6 3 or").unwrap(), 7.0);
    assert_eq!(eval1("6 3 xor").unwrap(), 5.0);
    assert_eq!(eval1("-1 255 and").unwrap(), 255.0);
    assert_eq!(eval1("0 not").unwrap(), -1.0);
    assert!(is_int("6 3 and").unwrap());

    assert_eq!(eval1("2 3 bitshift").unwrap(), 16.0);
    assert_eq!(eval1("16 -2 bitshift").unwrap(), 4.0);
    assert_eq!(eval1("-1 -1 bitshift").unwrap(), 2147483647.0);
    assert_eq!(eval1("1 31 bitshift").unwrap(), -2147483648.0);
    assert_eq!(eval1("1 32 bitshift").unwrap(), 0.0);
    assert_eq!(eval1("1 -32 bitshift").unwrap(), 0.0);
    assert_eq!(eval1("5 0 bitshift").unwrap(), 5.0);
    assert!(Function::from_type4(b"{ 1.0 2 bitshift }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());

    assert!(eval_bool("1 1.0 eq").unwrap());
    assert!(eval_bool("1 2 ne").unwrap());
    assert!(eval_bool("true true eq").unwrap());
    assert!(!eval_bool("true false eq").unwrap());
    assert!(!eval_bool("1 true eq").unwrap());
    assert!(eval_bool("1 true ne").unwrap());

    assert!(eval_bool("1.0 2.0 lt").unwrap());
    assert!(eval_bool("2.0 1.0 gt").unwrap());
    assert!(eval_bool("2.0 2.0 ge").unwrap());
    assert!(eval_bool("2.0 2.0 le").unwrap());
    assert!(!eval_bool("2.0 1.0 lt").unwrap());

    // Mezclas de tipos incorrectas.
    assert!(Function::from_type4(b"{ 1 true and }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ 1.0 not }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ true 1 lt }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
}

#[test]
fn stack_and_control() {
    assert_eq!(eval_n("pop 1 2 exch", 2).unwrap(), vec![2.0, 1.0]);
    assert_eq!(eval_n("pop 1 2 dup", 3).unwrap(), vec![1.0, 2.0, 2.0]);
    assert_eq!(eval_n("pop 1 2 3 pop", 2).unwrap(), vec![1.0, 2.0]);
    assert_eq!(
        eval_n("pop 1 2 3 0 index", 4).unwrap(),
        vec![1.0, 2.0, 3.0, 3.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 2 index", 4).unwrap(),
        vec![1.0, 2.0, 3.0, 1.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 2 copy", 4).unwrap(),
        vec![2.0, 3.0, 2.0, 3.0]
    );
    assert_eq!(eval_n("pop 1 2 3 0 copy", 3).unwrap(), vec![1.0, 2.0, 3.0]);
    assert!(Function::from_type4(b"{ pop 1 2 3 4 copy }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ pop 1 2 -1 copy }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ pop 1 2 3 3 index }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ pop 1 2 -1 index }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ pop 1.0 2 copy }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());

    // roll: j positivo, negativo, mayor que n y menor que -n.
    assert_eq!(
        eval_n("pop 1 2 3 3 1 roll", 3).unwrap(),
        vec![3.0, 1.0, 2.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 3 -1 roll", 3).unwrap(),
        vec![2.0, 3.0, 1.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 3 4 roll", 3).unwrap(),
        vec![3.0, 1.0, 2.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 3 -4 roll", 3).unwrap(),
        vec![2.0, 3.0, 1.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 3 2 roll", 3).unwrap(),
        vec![2.0, 3.0, 1.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 3 0 roll", 3).unwrap(),
        vec![1.0, 2.0, 3.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 0 99 roll", 3).unwrap(),
        vec![1.0, 2.0, 3.0]
    );
    assert_eq!(
        eval_n("pop 1 2 3 1 99 roll", 3).unwrap(),
        vec![1.0, 2.0, 3.0]
    );
    assert!(Function::from_type4(b"{ pop 1 2 3 4 1 roll }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ pop 1 2 -1 1 roll }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());

    // if / ifelse y anidamiento.
    assert_eq!(eval1("true { 1.0 } { 2.0 } ifelse").unwrap(), 1.0);
    assert_eq!(eval1("false { 1.0 } { 2.0 } ifelse").unwrap(), 2.0);
    assert_eq!(eval1("false { 1.0 } if 2.0").unwrap(), 2.0);
    assert_eq!(eval1("true { 1.0 } if").unwrap(), 1.0);
    assert_eq!(
        eval1("2 3 lt { 4 5 lt { 1.0 } { 2.0 } ifelse } { 3.0 } ifelse").unwrap(),
        1.0
    );
    // Ramas con distinta profundidad de pila: el análisis pasa y decide en ejecución.
    let f =
        Function::from_type4(b"{ pop true { 1.0 } if }", &[[0.0, 0.0]], &[[0.0, 10.0]]).unwrap();
    let mut out = [0.0];
    f.eval(&[0.0], &mut out).unwrap();
    assert_eq!(out[0], 1.0);
    let f =
        Function::from_type4(b"{ pop false { 1.0 } if }", &[[0.0, 0.0]], &[[0.0, 10.0]]).unwrap();
    assert!(f.eval(&[0.0], &mut out).is_err());
    assert!(Function::from_type4(b"{ 1 2 if }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ true { 1 } if", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ true 1 if }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ 1 } extra", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
}

#[test]
fn postscript_lexer() {
    assert_eq!(eval1("1 2 add").unwrap(), 3.0);
    assert_eq!(eval1("{ 1 2 add }").unwrap(), 3.0);
    assert_eq!(eval1("% comentario\n1 % otro\n2 add").unwrap(), 3.0);
    assert_eq!(eval1("1 2 add%sin espacio\n").unwrap(), 3.0);
    assert_nums(&eval_n("+1 .5 2. -1.5", 4).unwrap(), &[1.0, 0.5, 2.0, -1.5]);
    assert_eq!(eval1("1.5e1").unwrap(), 15.0);
    assert_eq!(eval1("{1 2 add}").unwrap(), 3.0);
    assert!(Function::from_type4(b"{ 1abc }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ . }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ 1 1e999 add }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ 1 array }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ true } }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(
        Function::from_type4(b"{ true { 1 } if } { 2 }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err()
    );
}

fn assert_nums(a: &[f64], b: &[f64]) {
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(b) {
        approx(*x, *y);
    }
}

#[test]
fn compile_checks() {
    // Pila corta: solo hay una entrada Real en la pila.
    assert!(Function::from_type4(b"{ add }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ pop pop }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    // Tipos incorrectos conocidos.
    assert!(Function::from_type4(b"{ true 1 add }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ 1.0 1 idiv }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    assert!(Function::from_type4(b"{ true }", &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
    // Pila de al menos 100 valores.
    let mut s = String::from("{ ");
    for _ in 0..100 {
        s.push_str("1 ");
    }
    for _ in 0..99 {
        s.push_str("add ");
    }
    s.push('}');
    assert_eq!(eval1(&s).unwrap(), 100.0);

    // Más de la capacidad fija: error al compilar, sin reservar nada gigante.
    let mut s = String::from("{ ");
    for _ in 0..300 {
        s.push_str("1 ");
    }
    s.push('}');
    assert!(Function::from_type4(s.as_bytes(), &[[0.0, 0.0]], &[[0.0, 1.0]]).is_err());
}

#[test]
fn outputs_clamped_to_range() {
    let range = vec![[0.0, 1.0]];
    assert_eq!(
        eval_src("{ 2.0 }", &[[0.0, 0.0]], &range, &[0.0]).unwrap()[0],
        1.0
    );
    assert_eq!(
        eval_src("{ -2 }", &[[0.0, 0.0]], &range, &[0.0]).unwrap()[0],
        0.0
    );
    // Se recortan las entradas al Domain.
    let range = vec![[-1e100, 1e100]];
    let out = eval_src("{ }", &[[0.0, 10.0]], &range, &[100.0]).unwrap();
    assert_eq!(out[0], 10.0);
}

fn direct(x: f64, y: f64) -> (i32, [f64; 3]) {
    let mut zx = 0.0f64;
    let mut zy = 0.0f64;
    let mut n = 0i32;
    while n < 10_000 {
        if zx * zx + zy * zy < 4.0 {
            let nx = zx * zx - zy * zy + x;
            let ny = zx * zy * 2.0 + y;
            zx = nx;
            zy = ny;
            n += 1;
        } else {
            break;
        }
    }
    if n >= 10_000 {
        (10_000, [0.0, 0.0, 0.0])
    } else {
        let q = (n as f64).sqrt() * 40.0;
        let f = |d: f64| ((q + d).to_radians().sin() + 1.0) / 2.0;
        (n, [f(0.0), f(50.0), f(110.0)])
    }
}

const ORACLE_STEPS: usize = 10_000;
const ORACLE_STEP: &str = concat!(
    "2 copy dup mul exch dup mul add 4 lt {2 copy mul 2 mul 3 1 roll dup mul exch dup mul ",
    "exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll} if\n",
);

/// Programa del oráculo de Mandelbrot: cabecera, pasos iguales y cola.
fn oracle_program() -> Vec<u8> {
    let mut source = String::with_capacity(32 + ORACLE_STEP.len() * (ORACLE_STEPS + 1));
    source.push_str("{ 0 0 0\n");
    for _ in 0..ORACLE_STEPS {
        source.push_str(ORACLE_STEP);
    }
    source.push_str(&format!(
        "pop pop 3 1 roll pop pop dup {ORACLE_STEPS} ge {{pop 0 0 0}} \
         {{sqrt 40 mul dup sin 1 add 2 div exch dup 50 add sin 1 add 2 div \
         exch 110 add sin 1 add 2 div}} ifelse }}"
    ));
    source.into_bytes()
}

#[test]
fn real_oracle_2000_points() {
    let bytes = oracle_program();
    let domain = [[-2.1, 0.7], [-1.4, 1.4]];
    let range = [[0.0, 1.0]; 3];
    let f = Function::from_type4(&bytes, &domain, &range).expect("programa real");
    let mut out = [0.0f64; 3];

    // Programa equivalente que deja solo el contador de iteraciones.
    let marker = b"pop pop 3 1 roll pop pop";
    let pos = bytes
        .windows(marker.len())
        .rposition(|w| w == marker)
        .expect("cola del oráculo");
    let mut nprog = bytes[..pos + marker.len()].to_vec();
    nprog.extend_from_slice(b" }");
    let fn_iter = Function::from_type4(&nprog, &domain, &[[0.0, 10_000.0]]).expect("contador");
    let mut out_iter = [0.0f64];

    let mut state = 0x9e3779b97f4a7c15u64;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((state >> 11) as f64) / ((1u64 << 53) as f64)
    };
    let (x0, x1, y0, y1) = (-2.1, 0.7, -1.4, 1.4);
    let mut max_diff = 0.0f64;
    let mut checked = 0usize;
    for i in 0..2000 {
        let (x, y) = match i {
            0 => (0.0, 0.0),
            1 => (-1.0, 0.0),
            2 => (x0, y0),
            3 => (x1, y1),
            _ => (x0 + next() * (x1 - x0), y0 + next() * (y1 - y0)),
        };
        f.eval(&[x, y], &mut out).unwrap();
        fn_iter.eval(&[x, y], &mut out_iter).unwrap();
        let (n_ref, color_ref) = direct(x, y);
        assert_eq!(
            out_iter[0].round() as i32,
            n_ref,
            "iteraciones distintas en ({x}, {y})"
        );
        for c in 0..3 {
            let diff = (out[c] - color_ref[c]).abs();
            if diff > max_diff {
                max_diff = diff;
            }
            assert!(
                diff < 1e-9,
                "color distinto en ({x},{y}) canal {c}: {} vs {}",
                out[c],
                color_ref[c]
            );
        }
        checked += 1;
    }
    eprintln!(
        "oráculo real: {checked} puntos, iteraciones iguales, error máximo de color = {max_diff:.3e}"
    );
}

fn bits(src: &str, n: usize) -> Vec<u64> {
    eval_n(src, n)
        .unwrap()
        .into_iter()
        .map(f64::to_bits)
        .collect()
}

#[test]
fn equivalent_programs_identical_bits() {
    // Solo identidades exactas en IEEE 754: permutaciones de pila, conmutatividad
    // de add/mul y resta como suma del opuesto. No se prueba reasociación, porque
    // cambiar el orden de las sumas sí puede cambiar los bits.
    assert_eq!(
        bits("{ pop 1.1 2.2 exch }", 2),
        bits("{ pop 1.1 2.2 2 1 roll }", 2)
    );
    assert_eq!(bits("{ pop 1.25 dup }", 2), bits("{ pop 1.25 0 index }", 2));
    assert_eq!(bits("{ pop 1.25 dup }", 2), bits("{ pop 1.25 1 copy }", 2));
    assert_eq!(
        bits("{ pop 3.7 1.2 sub }", 1),
        bits("{ pop 3.7 1.2 neg add }", 1)
    );
    assert_eq!(
        bits("{ pop 1.7 2.3 3.9 3 1 roll }", 3),
        bits("{ pop 1.7 2.3 3.9 3 -2 roll }", 3)
    );
    assert_eq!(
        bits("{ pop 1.7 2.3 3.9 3 1 roll }", 3),
        bits("{ pop 1.7 2.3 3.9 3 4 roll }", 3)
    );
    assert_eq!(
        bits("{ pop 1.7 2.3 3.9 3 -1 roll }", 3),
        bits("{ pop 1.7 2.3 3.9 3 2 roll }", 3)
    );
    assert_eq!(
        bits("{ pop 1.1 2.2 add }", 1),
        bits("{ pop 1.1 2.2 exch add }", 1)
    );
    assert_eq!(
        bits("{ pop 1.1 2.2 mul }", 1),
        bits("{ pop 1.1 2.2 exch mul }", 1)
    );
    assert_eq!(
        eval_bool("1.1 2.2 lt").unwrap(),
        eval_bool("1.1 2.2 exch gt").unwrap()
    );
    assert_eq!(
        eval_bool("1.1 2.2 ge").unwrap(),
        eval_bool("1.1 2.2 exch le").unwrap()
    );
}

#[test]
#[ignore]
fn bench_oracle_operators() {
    let bytes = oracle_program();
    let domain = [[-2.1, 0.7], [-1.4, 1.4]];
    let range = [[0.0, 1.0]; 3];
    let f = Function::from_type4(&bytes, &domain, &range).unwrap();
    let p = Program::parse(&bytes).unwrap();
    let depth = p.analyze(2, 3).unwrap();
    let instrs = p.instr_count() as f64;
    let mut out = [0.0f64; 3];
    // (0,0) está dentro del conjunto: hace las 10.000 iteraciones, todos los `if` verdaderos.
    for _ in 0..2 {
        f.eval(&[0.0, 0.0], &mut out).unwrap();
    }
    let reps = 20u32;
    let t0 = std::time::Instant::now();
    for _ in 0..reps {
        f.eval(&[0.0, 0.0], &mut out).unwrap();
    }
    let elapsed = t0.elapsed().as_nanos() as f64;
    let per_eval = elapsed / reps as f64;
    eprintln!(
        "instrucciones={} profundidad={} ns/eval={:.0} ns/instruccion={:.2} ns/operador_fuente={:.2}",
        p.instr_count(),
        depth,
        per_eval,
        per_eval / instrs,
        per_eval / 423_882.0
    );
}

fn rng(st: &mut u64) -> u64 {
    *st = st
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *st >> 11
}

#[test]
fn hostile_inputs_no_panic_or_huge_alloc() {
    let mut st = 0x1234_5678_9abc_def0u64;
    for _ in 0..1200 {
        let len = (rng(&mut st) % 200) as usize;
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            bytes.push((rng(&mut st) & 0xff) as u8);
        }
        if let Ok(p) = Program::parse(&bytes) {
            let _ = p.analyze(1, 1);
            if let Ok(f) = Function::from_type4(&bytes, &[[-1.0, 1.0]], &[[-10.0, 10.0]]) {
                let mut out = [0.0];
                let _ = f.eval(&[0.25], &mut out);
            }
        }
    }

    // Programas con valores enormes, saltos y errores numéricos.
    let hostile = [
        "1 0 div",
        "0 0 div",
        "1 0 idiv",
        "1 0 mod",
        "-2 0.5 exp",
        "1e308 1e308 mul",
        "1e308 dup mul",
        "5 999999999 roll",
        "5 -999999999 roll",
        "1 2 3 999999999 index",
        "1 2 3 999999999 copy",
        "1 2 3 4 5 6 7 8 9 10 3 2 roll",
        "10 20 geom?",
        "999999999999999999999999999999999999999999999999 1 add",
        "1e999",
        "1.0 0 ln",
        "0.0 0 atan",
    ];
    for src in hostile {
        let bytes = format!("{{ {src} }}");
        if let Ok(p) = Program::parse(bytes.as_bytes()) {
            let _ = p.analyze(1, 1);
            if let Ok(f) = Function::from_type4(bytes.as_bytes(), &[[0.0, 1.0]], &[[0.0, 1.0]]) {
                let mut out = [0.0];
                let _ = f.eval(&[0.5], &mut out);
            }
        }
    }

    // Anidamiento profundo sin recursión.
    let mut s = String::new();
    for _ in 0..2000 {
        s.push_str("true { ");
    }
    s.push_str("1.0");
    for _ in 0..2000 {
        s.push_str(" } if");
    }
    let f = Function::from_type4(s.as_bytes(), &[[0.0, 0.0]], &[[0.0, 2.0]]).unwrap();
    let mut out = [0.0];
    f.eval(&[0.0], &mut out).unwrap();
    assert_eq!(out[0], 1.0);
}

fn pdf_with_objects(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut all = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >>".to_vec(),
    ];
    all.extend_from_slice(objects);
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in all.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", all.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            all.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn reference(num: u32) -> crate::syntax::Obj {
    crate::syntax::Obj::Ref(crate::syntax::ObjRef { num, r#gen: 0 })
}

#[test]
fn parse_type2_from_document() {
    let objects = vec![b"<< /FunctionType 2 /Domain [0 1] /C0 [0.2] /C1 [0.8] /N 2 >>".to_vec()];
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&objects)).unwrap();
    let f = Function::parse(&doc, &reference(4)).unwrap();
    assert_eq!(f.inputs(), 1);
    assert_eq!(f.outputs(), 1);
    let mut out = [0.0];
    f.eval(&[0.5], &mut out).unwrap();
    approx(out[0], 0.35);
}

#[test]
fn parse_type4_from_document() {
    let program = b"{ 2 mul 1 add }";
    let mut body = format!(
        "<< /FunctionType 4 /Domain [0 2] /Range [0 10] /Length {} >>\nstream\n",
        program.len()
    )
    .into_bytes();
    body.extend_from_slice(program);
    body.extend_from_slice(b"\nendstream");
    let objects = vec![body];
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&objects)).unwrap();
    let f = Function::parse(&doc, &reference(4)).unwrap();
    assert_eq!(f.inputs(), 1);
    assert_eq!(f.outputs(), 1);
    let mut out = [0.0];
    f.eval(&[1.5], &mut out).unwrap();
    approx(out[0], 4.0);
}

#[test]
fn null_values_are_treated_as_missing() {
    let objects = vec![
        b"<< /FunctionType 2 /Domain [0 1] /C0 99 0 R /C1 null /N 1 >>".to_vec(),
        b"<< /FunctionType 2 /Domain 99 0 R /C0 [0] /C1 [1] /N 1 >>".to_vec(),
        b"<< /FunctionType null /Domain [0 1] >>".to_vec(),
    ];
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&objects)).unwrap();
    let f = Function::parse(&doc, &reference(4)).unwrap();
    let mut out = [0.0];
    f.eval(&[0.25], &mut out).unwrap();
    approx(out[0], 0.25);
    assert!(matches!(
        Function::parse(&doc, &reference(5)),
        Err(Error::Missing("Domain"))
    ));
    assert!(matches!(
        Function::parse(&doc, &reference(6)),
        Err(Error::Missing("FunctionType"))
    ));
}
