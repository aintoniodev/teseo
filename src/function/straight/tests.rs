//! Programas rectos al azar contra el intérprete.

use super::exec::Divisor;
use super::exec::{Ins, run};
use super::*;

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

/// Una ronda `x y → y z`, cada vez con otra forma, que deja `z` en
/// `[0, 4096)`. Parte de `x` e `y` en ese intervalo.
fn round(rng: &mut Rng) -> String {
    let k = rng.below(4096);
    let c = 1 + rng.below(4095);
    let s = 1 + rng.below(11);
    let poly = match rng.below(10) {
        0 => format!("dup dup mul {k} add"),
        1 => format!("dup {c} mul {k} sub"),
        2 => format!("dup -{s} bitshift {k} xor"),
        3 => format!("dup not {c} and"),
        4 => format!("dup {s} bitshift 1 index sub abs"),
        5 => format!("dup neg {c} idiv {k} or"),
        6 => format!("dup {k} sub -{c} mod neg"),
        7 => format!("dup 2 copy pop mul {c} mod"),
        8 => format!("{k} 1 index sub"),
        _ => format!("dup {c} mul 1 index -{s} bitshift xor cvi"),
    };
    let mix = rng.pick(&["add", "sub", "xor", "or", "and"]);
    let rest = rng.pick(&[
        "4095 and",
        "4093 mod abs",
        "-4096 mod abs",
        "-1 bitshift 4095 and",
        "not 4095 and",
        "3 idiv 4095 and",
        "1 index 1 mod add 4095 and",
    ]);
    let roll = rng.pick(&["3 -1 roll", "3 2 roll", "2 index exch"]);
    let drop = if roll == "2 index exch" {
        " 3 -1 roll pop"
    } else {
        ""
    };
    format!("{poly} {roll} exch {mix} {rest}{drop}")
}

fn program(seed: u64, rounds: usize, opening: &str) -> String {
    let mut rng = Rng(seed);
    let body: Vec<String> = (0..rounds).map(|_| round(&mut rng)).collect();
    format!(
        "{{ {opening} {} exch 4095 div exch 4095 div 1 2 index sub }}",
        body.join(" ")
    )
}

fn function(source: &str, top: f64) -> Function {
    Function::from_type4(source.as_bytes(), &[[0.0, top]; 2], &[[0.0, 1.0]; 3]).unwrap()
}

fn points(top: u32) -> Vec<f64> {
    (0..300u32)
        .flat_map(|i| {
            [
                f64::from(i * 37 % (top + 1)),
                f64::from(i * 91 % (top + 1)) + 0.5,
            ]
        })
        .collect()
}

fn expected(f: &Function, flat: &[f64]) -> Vec<Color> {
    flat.chunks(2)
        .map(|point| {
            let mut out = [0.0; 3];
            f.eval(point, &mut out).ok()?;
            Some(out.map(|v| v as f32))
        })
        .collect()
}

#[test]
fn random_straight_programs_match_the_interpreter() {
    for seed in 1..25 {
        let opening = ["cvi exch cvi exch", "truncate cvi exch floor cvi exch"][seed % 2];
        let source = program(seed as u64, 400, opening);
        let f = function(&source, 100.0);
        let straight = Straight::recognize(&f).expect(&source);
        assert!(straight.registers < 16, "{}", straight.registers);
        let flat = points(100);
        let want = expected(&f, &flat);
        let mut got = vec![None; want.len()];
        straight.eval_flat(&flat, &mut got);
        assert_eq!(got, want, "semilla {seed}");
        straight.precompute(101 * 101, 4);
        assert!(straight.table.get().is_some());
        straight.eval_flat(&flat, &mut got);
        assert_eq!(got, want, "semilla {seed}, con tabla");
    }
}

#[test]
fn the_divisor_is_exact() {
    let mut rng = Rng(7);
    let mut divisors = vec![2, 3, 5, 7, 4093, 4096, 65535, i32::MAX, -2, -4093, 641];
    divisors.extend(
        (0..200)
            .map(|_| rng.below(1 << 31) as i32)
            .filter(|&d| d > 1),
    );
    for d in divisors {
        let divisor = Divisor::new(d).unwrap();
        let mut registers = [[0; LANES]; 3];
        for round in 0..20 {
            registers[0] = std::array::from_fn(|i| match (round, i) {
                (0, 0) => i32::MIN,
                (0, 1) => i32::MAX,
                (0, i) if i < 8 => d.wrapping_mul(i as i32 - 4),
                _ => rng.below(u64::MAX) as i32,
            });
            run(
                &[Ins::Mod(1, 0, divisor), Ins::Idiv(2, 0, divisor)],
                &mut registers,
            );
            for i in 0..LANES {
                let n = registers[0][i];
                assert_eq!(registers[1][i], n.wrapping_rem(d), "{n} mod {d}");
                assert_eq!(registers[2][i], n.wrapping_div(d), "{n} idiv {d}");
            }
        }
    }
}

/// Lo que daría un real, un error o depende de la coordenada sin truncar.
#[test]
fn programs_that_cannot_be_compiled_are_left_alone() {
    let filler = "dup pop ".repeat(1500);
    for body in [
        // El producto puede salirse de 32 bits.
        "cvi exch cvi exch dup 100000 mul 100000 mul add",
        // La coordenada se usa sin truncar.
        "exch cvi exch dup add",
        "cvi exch",
        // Divisor variable.
        "cvi exch cvi exch 1 index mod",
    ] {
        let source = format!("{{ {body} {filler} dup dup }}");
        let f = function(&source, 1000.0);
        assert!(Straight::recognize(&f).is_none(), "{body}");
    }
    let short = function("{ cvi exch cvi exch add dup dup }", 1000.0);
    assert!(Straight::recognize(&short).is_none());
}

/// Unas rondas reconocidas con una rara en medio no dejan el resto al
/// intérprete, y las que son todas reconocidas siguen en su núcleo.
#[test]
fn a_long_tail_after_the_rounds_goes_to_the_straight_path() {
    let known = "dup dup mul 7 add 3 -1 roll add 4093 mod ";
    let odd = "dup dup mul 9 add 3 -1 roll exch sub 4095 and ";
    let source = format!(
        "{{ cvi exch cvi exch {}{odd}{}exch 4095 div exch 4095 div dup }}",
        known.repeat(100),
        known.repeat(400),
    );
    let f = function(&source, 100.0);
    let batch = f.batch();
    assert!(batch.is_cell_cipher() && Straight::recognize(&f).is_some());
    let flat = points(100);
    let want = expected(&f, &flat);
    let mut got = vec![None; want.len()];
    batch.eval_flat(&flat, &mut got);
    assert_eq!(got, want);
    let uniform = source.replace(odd, known);
    let f = function(&uniform, 100.0);
    let rounds = super::super::rounds::Rounds::recognize(&f).expect("se reconoce");
    assert!(rounds.tail_len() <= MAX_TAIL);
}
