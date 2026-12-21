//! La lectura en orden contra el inflado en serie.

use std::io::Read;

use super::super::tests::{
    TestBits, config_with_cap, fixed_huffman_stream, mixed_incompressible_zone_stream,
    stored_blocks_stream, with_timeout, wrap_zlib, write_fixed_symbol, zeros_64mb_stream,
};
use super::ordered::{OrderedReader, inflate_ordered_with};
use crate::flate::Decoder;

type Outcome = (Vec<u8>, Option<String>);

/// Lee hasta el final o el primer error, con lecturas de tamaños variados.
fn drain(reader: &mut impl Read) -> Outcome {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 70_000];
    for size in [1, 7, 4096, 70_000].into_iter().cycle() {
        match reader.read(&mut buf[..size]) {
            Ok(0) => return (out, None),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) => return (out, Some(e.to_string())),
        }
    }
    unreachable!("el ciclo de tamaños no acaba")
}

fn serial(stream: &[u8]) -> Outcome {
    match Decoder::new(stream) {
        Ok(mut decoder) => drain(&mut decoder),
        Err(e) => (Vec::new(), Some(e.to_string())),
    }
}

fn ordered(stream: Vec<u8>, threads: usize, chunk: usize) -> Outcome {
    with_timeout("lectura en orden", move || {
        let cfg = config_with_cap(threads, chunk, 64 << 10);
        inflate_ordered_with(&stream, cfg, 1 << 20, |r| drain(r))
    })
}

/// Misma salida y mismo error. Con error, uno puede haber entregado más que
/// el otro, pero nunca algo distinto.
fn assert_same(name: &str, stream: &[u8]) {
    let (want, want_err) = serial(stream);
    for (threads, chunk) in [(1, 512), (2, 97), (4, 2048), (10, 301)] {
        let (got, err) = ordered(stream.to_vec(), threads, chunk);
        let what = format!("{name}, {threads} hilos, trozos de {chunk}");
        assert_eq!(err.is_some(), want_err.is_some(), "{what}: {err:?}");
        if err.is_none() {
            assert!(got == want, "{what}: salida distinta");
        } else {
            let common = got.len().min(want.len());
            assert!(got[..common] == want[..common], "{what}: prefijo distinto");
            // El mensaje del lector en serie, no el de la cadena.
            assert_eq!(err, want_err, "{what}");
        }
    }
}

/// Bloques fijos con coincidencias a la distancia máxima.
fn long_distance_stream() -> Vec<u8> {
    let mut bits = TestBits::new();
    let mut expected: Vec<u8> = Vec::new();
    for block in 0..40 {
        bits.write(u32::from(block == 39), 1);
        bits.write(1, 2);
        let literals = if block == 0 { 33_000 } else { 50 };
        for i in 0..literals {
            let byte = ((i * 31 + block * 7 + i / 255) & 0xFF) as u8;
            write_fixed_symbol(&mut bits, u16::from(byte));
            expected.push(byte);
        }
        for m in 0..100u32 {
            // Longitud 258 (símbolo 285) y código de distancia 29.
            write_fixed_symbol(&mut bits, 285);
            bits.write(0b10111, 5);
            let extra = 8191 - m * 3;
            bits.write(extra, 13);
            let from = expected.len() - (24_577 + extra as usize);
            for k in 0..258 {
                expected.push(expected[from + k]);
            }
        }
        write_fixed_symbol(&mut bits, 256);
    }
    wrap_zlib(bits.finish(), &expected).0
}

fn samples() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("guardados", stored_blocks_stream(3000).0),
        ("fijos", fixed_huffman_stream(40, 3000).0),
        (
            "dinámicos",
            mixed_incompressible_zone_stream(40, 40_000, 40, 40, 4).0,
        ),
        ("distancias largas", long_distance_stream()),
    ]
}

#[test]
fn matches_serial_on_every_block_type() {
    for (name, stream) in samples() {
        assert!(serial(&stream).1.is_none(), "{name}");
        assert_same(name, &stream);
    }
}

#[test]
fn truncated_and_corrupt_streams_fail_like_serial() {
    for (name, stream) in samples() {
        let len = stream.len();
        for cut in [1, 2, 9, len / 3, len - 2] {
            assert_same(name, &stream[..cut]);
        }
        for at in [0, len / 4, len / 2, len - 1] {
            let mut bad = stream.clone();
            bad[at] ^= 0x10;
            assert_same(name, &bad);
        }
    }
}

#[test]
fn slow_reader_fills_the_limit_without_passing_it() {
    let (stream, len) = zeros_64mb_stream();
    let (total, peak) = with_timeout("consumidor lento", move || {
        let cfg = config_with_cap(8, 2048, 256 << 10);
        inflate_ordered_with(&stream, cfg, 8 << 20, |reader: &mut OrderedReader| {
            let mut total = 0usize;
            loop {
                let n = reader.next_slice(64 << 10).expect("lectura").len();
                if n == 0 {
                    return (total, reader.max_in_flight());
                }
                if total % (8 << 20) < n {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                total += n;
                if total + (1 << 20) > len {
                    let peak = reader.max_in_flight();
                    let mut rest = Vec::new();
                    reader.read_to_end(&mut rest).expect("lectura");
                    return (total + rest.len(), peak);
                }
            }
        })
    });
    assert_eq!(total, len);
    assert!(peak > 1 << 20, "no hubo adelanto: {peak}");
    assert!(peak <= 12 << 20, "en vuelo {peak} por encima del tope");
}

#[test]
fn dropping_the_reader_early_stops_the_workers() {
    let (stream, _) = zeros_64mb_stream();
    let first = with_timeout("abandono", move || {
        let cfg = config_with_cap(8, 2048, 256 << 10);
        inflate_ordered_with(&stream, cfg, 4 << 20, |reader| {
            let mut four = [7u8; 4];
            reader.read_exact(&mut four).map(|()| four)
        })
    });
    assert_eq!(first.expect("lectura"), [0; 4]);
}

#[test]
fn consumer_inflates_alone_when_no_helper_runs() {
    let (stream, want) = zeros_64mb_stream();
    let got = with_timeout("consumidor solo", move || {
        // Sin hilos auxiliares, el consumidor decodifica y entrega él mismo.
        let cfg = config_with_cap(0, 2048, 256 << 10);
        inflate_ordered_with(&stream, cfg, 4 << 20, |r| {
            let mut total = 0usize;
            loop {
                let n = r.next_slice(1 << 20).expect("lectura").len();
                if n == 0 {
                    return total;
                }
                total += n;
            }
        })
    });
    assert_eq!(got, want);
}

#[test]
fn consumer_inflates_alone_a_corrupt_stream_like_serial() {
    let (mut stream, _) = stored_blocks_stream(40);
    let mid = stream.len() / 2;
    stream[mid] ^= 0xFF;
    let (want, want_err) = serial(&stream);
    let (got, err) = with_timeout("consumidor solo corrupto", move || {
        let cfg = config_with_cap(0, 97, 64 << 10);
        inflate_ordered_with(&stream, cfg, 1 << 20, |r| drain(r))
    });
    assert_eq!(err, want_err);
    let common = got.len().min(want.len());
    assert!(got[..common] == want[..common]);
}
