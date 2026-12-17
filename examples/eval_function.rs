//! Evalúa un programa PostScript de tipo 4 y escribe los colores RGB que salen.
//!
//! Uso: eval_function PROGRAMA [x0 x1 y0 y1]
//! Lee puntos "x y" por la entrada estándar y escribe "r g b" por línea.
//! Sin dominio, usa el del oráculo: [-2.1 0.7 -1.4 1.4].

use std::env;
use std::fs;
use std::io::{self, BufRead};
use std::process;
use teseo::function::Function;

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() != 2 && args.len() != 6 {
        return Err("uso: eval_function PROGRAMA [x0 x1 y0 y1]".into());
    }
    let bytes = fs::read(&args[1])?;
    let domain = if args.len() == 6 {
        let mut d = [[0.0f64; 2]; 2];
        d[0][0] = args[2].parse()?;
        d[0][1] = args[3].parse()?;
        d[1][0] = args[4].parse()?;
        d[1][1] = args[5].parse()?;
        d
    } else {
        [[-2.1, 0.7], [-1.4, 1.4]]
    };
    let range = [[0.0, 1.0]; 3];
    let function = Function::from_type4(&bytes, &domain, &range)?;
    let stdin = io::stdin();
    let mut out = [0.0f64; 3];
    for line in stdin.lock().lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let x: f64 = parts.next().ok_or("punto sin x")?.parse()?;
        let y: f64 = parts.next().ok_or("punto sin y")?.parse()?;
        function.eval(&[x, y], &mut out)?;
        println!("{} {} {}", out[0], out[1], out[2]);
    }
    Ok(())
}
