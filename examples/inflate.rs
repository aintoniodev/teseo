//! Lee un flujo zlib de un archivo y escribe la salida.
//!
//! Uso: `inflate [--stream | --parallel] <entrada.zlib> [salida]`
//! Sin opciones usa `inflate`; con `--stream` usa `Decoder` por trozos y
//! escribe sin cargar la salida entera en memoria; con `--parallel` usa
//! `inflate_parallel`.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use teseo::flate::{Decoder, inflate, inflate_parallel};
use teseo::sys::{Advice, Mmap};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut stream = false;
    let mut parallel = false;
    let mut paths = Vec::new();
    for arg in std::env::args().skip(1) {
        if arg == "--stream" {
            stream = true;
        } else if arg == "--parallel" {
            parallel = true;
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty() || paths.len() > 2 || (stream && parallel) {
        eprintln!("uso: inflate [--stream | --parallel] <entrada.zlib> [salida]");
        std::process::exit(2);
    }

    let input_path = PathBuf::from(&paths[0]);
    let mapped = Mmap::open(&input_path)?;
    if !mapped.is_empty() {
        let _ = mapped.advise(Advice::Sequential, 0..mapped.len());
    }
    let data: &[u8] = &mapped;

    let out_file = paths.get(1).map(File::create).transpose()?;
    let stdout = io::stdout();
    let mut out: Box<dyn Write> = match out_file {
        Some(f) => Box::new(io::BufWriter::new(f)),
        None => Box::new(io::BufWriter::new(stdout.lock())),
    };

    if stream {
        let mut decoder = Decoder::new(data)?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = decoder.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }
    } else if parallel {
        let decoded = inflate_parallel(data, None)?;
        out.write_all(&decoded)?;
    } else {
        let decoded = inflate(data, None)?;
        out.write_all(&decoded)?;
    }
    out.flush()?;
    Ok(())
}
