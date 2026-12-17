//! Mide leer, preparar y evaluar la función de `oraculo` (10.000 pasos) en
//! los centros de 1000×1000 píxeles sobre el dominio [-2.1 0.7 -1.4 1.4].
//!
//! Uso: function_batch_bench [SEMILLA] [LADO]
//! Con SEMILLA, genera los ocho pasos equivalentes de `Pluma.postscript` y
//! elige uno al azar por paso, como el PDF con semilla. Sin argumento usa el
//! paso original repetido. LADO es el lado de la rejilla (1000 por defecto).
//! Imprime los tiempos de leer el programa, preparar el lote y evaluar. El
//! número de hilos lo fija `TESEO_THREADS` (o todos los disponibles).

use std::env;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use teseo::function::Function;
use teseo::geom::{Matrix, Point};
use teseo::pool;
use teseo::shading::{Shading, ShadingKind};

const DOMAIN: [f64; 4] = [-2.1, 0.7, -1.4, 1.4];
const STEPS: usize = 10_000;
const SIDE: usize = 1000;

const ORACLE_STEP: &str = "2 copy dup mul exch dup mul add 4 lt {2 copy mul 2 mul 3 1 roll dup mul exch dup mul exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll} if";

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

    fn chance(&mut self, p: f64) -> bool {
        (self.next() >> 11) as f64 / ((1u64 << 53) as f64) < p
    }

    fn pick(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn is_number(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    if matches!(bytes[0], b'+' | b'-') {
        i += 1;
    }
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    i == bytes.len() && digits > 0
}

fn split_tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'{' || bytes[i] == b'}' {
            out.push(&text[i..i + 1]);
            i += 1;
        } else {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'{'
                && bytes[i] != b'}'
            {
                i += 1;
            }
            out.push(&text[start..i]);
        }
    }
    out
}

/// Misma sustitución de operadores equivalentes que `Pluma.postscript`.
fn variant(text: &str, rng: &mut Rng, p: f64) -> String {
    let tokens = split_tokens(text);
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let a = tokens[i];
        let b = tokens.get(i + 1).copied().unwrap_or("");
        let c = tokens.get(i + 2).copied().unwrap_or("");
        if is_number(a) && is_number(b) && c == "roll" {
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
        } else if is_number(a) && matches!(b, "add" | "mul" | "sub" | "lt" | "ge") && rng.chance(p)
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
            && (i == 0 || !is_number(tokens[i - 1]))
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

fn oracle_program(steps: usize, seed: Option<u64>) -> String {
    let mut program = String::from("{ 0 0 0\n");
    if let Some(seed) = seed {
        let mut rng = Rng::new(seed);
        let mut variants = Vec::with_capacity(8);
        for _ in 0..8 {
            variants.push(variant(ORACLE_STEP, &mut rng, 0.1));
        }
        for _ in 0..steps {
            let pick = rng.pick(variants.len());
            program.push_str(&variants[pick]);
            program.push('\n');
        }
    } else {
        for _ in 0..steps {
            program.push_str(ORACLE_STEP);
            program.push('\n');
        }
    }
    program.push_str("pop pop 3 1 roll pop pop dup 10000 ge {pop 0 0 0} {sqrt 40 mul dup sin 1 add 2 div exch dup 50 add sin 1 add 2 div exch 110 add sin 1 add 2 div} ifelse }");
    program
}

fn main() {
    let seed: Option<u64> = env::args().nth(1).and_then(|s| s.parse().ok());
    let side: usize = env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(SIDE);
    let program = oracle_program(STEPS, seed);
    let domain = [[DOMAIN[0], DOMAIN[1]], [DOMAIN[2], DOMAIN[3]]];
    let range = [[0.0, 1.0]; 3];

    let t = Instant::now();
    let function = match Function::from_type4(program.as_bytes(), &domain, &range) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("error al leer la función: {e}");
            std::process::exit(1);
        }
    };
    let read_ms = t.elapsed().as_secs_f64() * 1000.0;

    let t = Instant::now();
    let batch = function.batch();
    let prepare_ms = t.elapsed().as_secs_f64() * 1000.0;

    let shading = Shading {
        kind: ShadingKind::FunctionBased {
            domain: DOMAIN,
            matrix: Matrix::identity(),
            function: Arc::new(function),
        },
        background: None,
        bbox: None,
    };

    let threads = env::var("TESEO_THREADS")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        });
    let chunks = threads;
    let total = side * side;
    let per = total.div_ceil(chunks);
    // Reparte los centros en rueda entre los trozos para que todos tengan la
    // misma mezcla de puntos rápidos y lentos del dominio.
    let mut by_chunk: Vec<Vec<Point>> = vec![Vec::with_capacity(per); chunks];
    let dx = (DOMAIN[1] - DOMAIN[0]) / side as f64;
    let dy = (DOMAIN[3] - DOMAIN[2]) / side as f64;
    for idx in 0..total {
        let px = idx % side;
        let py = idx / side;
        let x = DOMAIN[0] + (px as f64 + 0.5) * dx;
        let y = DOMAIN[2] + (py as f64 + 0.5) * dy;
        by_chunk[idx % chunks].push(Point::new(x, y));
    }
    let mut points = Vec::with_capacity(total);
    for part in by_chunk {
        points.extend(part);
    }
    let t = Instant::now();
    let outputs = pool::parallel_map(chunks, |c| {
        let start = c * per;
        let end = (start + per).min(total);
        if start >= end {
            return Vec::new();
        }
        let mut out = vec![None; end - start];
        shading.colors_at(&batch, &points[start..end], &mut out);
        out
    });
    let eval_ms = t.elapsed().as_secs_f64() * 1000.0;
    black_box(&outputs);

    let present: usize = outputs
        .iter()
        .map(|chunk| chunk.iter().filter(|v| v.is_some()).count())
        .sum();
    let threads_label = env::var("TESEO_THREADS").unwrap_or_else(|_| {
        format!(
            "{} (todos)",
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        )
    });
    println!(
        "semilla={seed:?} hilos={threads_label} lado={side} puntos={present} leer={read_ms:.3} ms preparar={prepare_ms:.3} ms evaluar={eval_ms:.3} ms"
    );
}
