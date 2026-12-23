//! Rondas al azar de todos los tipos contra el intérprete.

use super::stages::Stage;
use super::tests::function;
use super::*;

const TOP: i64 = 1000;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len() as u64) as usize]
    }
}

/// Restos que dejan todo por debajo de 4096.
const SMALL: [&str; 12] = [
    "4096 mod",
    "4095 and",
    "4093 mod",
    "2 mod",
    "0 and",
    "1 and",
    "251 mod",
    "1024 mod",
    "4090 and",
    "2730 and",
    "64 mod",
    "4095 exch and",
];

/// Una ronda `x y → y resto(mezcla(x, P(y)))` con `y` y `x` por debajo de 4096.
fn round(rng: &mut Rng, mix: &str, rest: &str) -> String {
    let (free_k, free_c) = (rng.below(4096), 1 + rng.below(4095));
    let k = rng.pick(&[0, 1, 4095, free_k]);
    let c = rng.pick(&[1, 2, 4094, 4095, free_c]);
    let shift = rng.below(12);
    let poly = match rng.below(4) {
        0 | 1 => format!("dup dup mul {k} add"),
        2 => format!("dup {c} mul {k} add"),
        _ => format!("dup {shift} bitshift {k} add"),
    };
    if rng.below(2) == 0 {
        format!("{poly} 3 -1 roll {mix} {rest}")
    } else {
        format!("exch 1 index {} {mix} {rest}", &poly["dup ".len()..])
    }
}

/// Programa por tramos `(rondas, mezclas, restos)`; las dos primeras dejan las
/// entradas por debajo de 4096.
fn program(seed: u64, runs: &[(usize, &[&str], &[&str])]) -> String {
    let mut rng = Rng(seed);
    let mut body = Vec::new();
    for &(count, mixes, rests) in runs {
        for _ in 0..count {
            let (mix, rest) = (rng.pick(mixes), rng.pick(rests));
            body.push(round(&mut rng, mix, rest));
        }
    }
    format!(
        "{{ cvi exch cvi exch {} exch 16777216 div exch 16777216 div 1 2 index sub }}",
        body.join(" ")
    )
}

fn flat() -> Vec<f64> {
    (0..700u32)
        .flat_map(|i| [f64::from(i * 37 % 1001), f64::from(i * 91 % 997) + 0.5])
        .collect()
}

fn expected(f: &Function, flat: &[f64]) -> Vec<Option<[f32; 3]>> {
    flat.chunks(2)
        .map(|point| {
            let mut out = [0.0; 3];
            f.eval(point, &mut out).unwrap();
            Some(out.map(|v| v as f32))
        })
        .collect()
}

fn check(source: &str, top: i64) -> Rounds {
    let f = function(source, top as f64);
    let rounds = Rounds::recognize(&f).expect("se reconoce");
    let flat: Vec<f64> = flat().iter().map(|v| v % (top as f64 + 1.0)).collect();
    let mut got = vec![None; flat.len() / 2];
    rounds.eval_flat(&flat, &mut got);
    assert_eq!(got, expected(&f, &flat));
    rounds
}

fn kinds(rounds: &Rounds) -> String {
    rounds
        .stages
        .iter()
        .map(|s| match s {
            Stage::Modular { .. } => 'm',
            Stage::Mask(_) => 'b',
            Stage::General(_) => 'g',
        })
        .collect()
}

const ALL_MIXES: [&str; 3] = ["add", "xor", "or"];
const MODULAR: (&[&str], &[&str]) = (&["add"], &["4093 mod"]);
const MASKED: (&[&str], &[&str]) = (&["add", "xor"], &["4095 and", "4096 mod"]);

/// Primera mitad modular y segunda binaria, como tramos propios.
fn halves(seed: u64) -> String {
    program(
        seed,
        &[(90, MODULAR.0, MODULAR.1), (101, MASKED.0, MASKED.1)],
    )
}

/// Un tramo de cada núcleo, con rachas cortas en medio, y vuelta a empezar.
fn every_stage(seed: u64, times: usize) -> String {
    let runs: [(usize, &[&str], &[&str]); 5] = [
        (40, MODULAR.0, MODULAR.1),
        (33, MASKED.0, MASKED.1),
        (3, MODULAR.0, MODULAR.1),
        (45, &ALL_MIXES, &SMALL),
        (35, MODULAR.0, &["251 mod"]),
    ];
    program(seed, &runs.repeat(times))
}

#[test]
fn each_half_gets_its_kernel() {
    for seed in [1, 2, 3] {
        assert_eq!(kinds(&check(&halves(seed), TOP)), "mb");
    }
}

#[test]
fn a_change_of_mask_changes_the_stage() {
    let rounds = check(
        &program(
            5,
            &[
                (40, &["add", "xor"], &["4095 and"]),
                (41, &["xor", "add"], &["255 and"]),
                (39, &["xor"], &["1023 and"]),
                (38, &["or"], &["4095 and"]),
            ],
        ),
        TOP,
    );
    assert_eq!(kinds(&rounds), "bbbg");
}

#[test]
fn random_rounds_of_every_type_match_the_interpreter() {
    for seed in 1..12 {
        let rounds = check(&program(seed, &[(97, &ALL_MIXES, &SMALL)]), TOP);
        assert!(kinds(&rounds).contains('g'), "{}", kinds(&rounds));
    }
    for seed in 20..24 {
        assert_eq!(kinds(&check(&every_stage(seed, 1), TOP)), "mbgm");
    }
}

/// Constantes y máscaras en el borde de la cota, con la mezcla y el resto que
/// sea.
#[test]
fn limit_constants_match_the_interpreter() {
    let big = (1 << 24) - 1;
    for mix in ["xor", "or"] {
        for rest in [format!("{big} and"), "65535 and".into(), "65536 mod".into()] {
            let round = format!("dup 1 mul 3 -1 roll {mix} {rest}");
            let source = format!(
                "{{ cvi exch cvi exch {} exch {big} div exch {big} div dup }}",
                vec![round; 70].join(" ")
            );
            check(&source, TOP);
        }
        // `y + k` llega justo a 2^24 - 1.
        for k in [0, 4095, big - 4095] {
            let round = format!("dup 1 mul {k} add 3 -1 roll {mix} 4095 and");
            let source = format!(
                "{{ cvi exch cvi exch {} exch 4095 div exch 4095 div dup }}",
                vec![round; 70].join(" ")
            );
            check(&source, TOP);
        }
    }
    // `x + y + k` llega justo a 2^24 - 1.
    let k = big - 2 * 4095;
    for rest in ["4095 and", "4093 mod", "4095 mod"] {
        let round = format!("dup 1 mul {k} add 3 -1 roll add {rest}");
        let source = format!(
            "{{ cvi exch cvi exch {} exch 4095 div exch 4095 div dup }}",
            vec![round; 70].join(" ")
        );
        check(&source, 4092);
    }
}

#[test]
fn bit_rounds_that_do_not_fit_are_not_recognized() {
    for round in [
        // La constante del lado de `x`.
        "exch 5 add 1 index dup mul xor 4095 and",
        // Máscara negativa.
        "dup dup mul 3 add 3 -1 roll xor -2 and",
        // Desplazamiento a la derecha.
        "dup -3 bitshift 3 add 3 -1 roll xor 4095 and",
        // Mezcla sin resto.
        "dup dup mul 3 add 3 -1 roll xor",
    ] {
        let source = format!("{{ cvi exch cvi exch {} }}", vec![round; 70].join(" "));
        let f = Function::from_type4(source.as_bytes(), &[[0.0, 9.0]; 2], &[[0.0, 1.0]; 3]);
        assert!(
            f.map_or(true, |f| Rounds::recognize(&f).is_none()),
            "{round}"
        );
    }
}

/// La GPU y la CPU dejan los mismos valores con todos los núcleos. Sin GPU no
/// hay nada que comparar.
#[test]
fn gpu_stages_match_cpu_stages() {
    let lanes = 8 * sys::ROUND_LANES;
    for (seed, source) in [
        (1, halves(7)),
        (2, every_stage(8, 30)),
        (
            3,
            program(
                9,
                &[(5003, &ALL_MIXES, &["4095 and", "4093 mod", "251 mod"])],
            ),
        ),
        (4, program(10, &[(10_001, MASKED.0, MASKED.1)])),
    ] {
        let rounds = Rounds::recognize(&function(&source, TOP as f64)).expect("se reconoce");
        let words = table::gpu_stages(&rounds.stages).unwrap_or_default();
        // Los módulos diminutos dejan la GPU fuera.
        let Some(mut gpu) = (!words.is_empty())
            .then(|| super::tests::gpu(&words, lanes))
            .flatten()
        else {
            continue;
        };
        let mut a: Vec<i32> = (0..lanes as i32).map(|i| i % 1001).collect();
        let mut b: Vec<i32> = (0..lanes as i32).map(|i| 1000 - i * 7 % 1001).collect();
        let (mut c, mut d) = (a.clone(), b.clone());
        assert!(gpu.run(&mut a, &mut b), "la GPU no terminó");
        rounds.apply(&mut c, &mut d);
        for i in 0..lanes {
            assert_eq!(
                rounds.residues(a[i], b[i]),
                rounds.residues(c[i], d[i]),
                "programa {seed}, carril {i}"
            );
        }
    }
}

/// Tras un tramo general de una ronda entra también el valor anterior a ella,
/// que aquí es mucho mayor: la cota del tramo modular lo tiene que contar.
#[test]
fn the_older_value_bounds_the_stage_after_a_single_round() {
    let big = "dup 1 mul 3 -1 roll xor 65535 and ";
    let small = "dup 1 mul 3 -1 roll or 7 and ";
    let modular = "dup dup mul 5 add 3 -1 roll add 251 mod ";
    let source = format!(
        "{{ cvi exch cvi exch {}{small}{}exch 65535 div exch 65535 div dup }}",
        big.repeat(70),
        modular.repeat(40),
    );
    let rounds = check(&source, TOP);
    assert_eq!(kinds(&rounds), "bgm");
    assert!(matches!(
        rounds.stages[2],
        Stage::Modular { exact: true, .. }
    ));
}
