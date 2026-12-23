//! Ficheros de unas decenas de bytes que piden muchísimo: se rechazan o se
//! recortan sin reservar lo que anuncian.

use std::time::{Duration, Instant};

use super::{decode, marker};

/// Holgado: la máquina de integración puede ir cargada.
const LIMIT: Duration = Duration::from_secs(20);

fn start(width: u32, height: u32, tile: (u32, u32), components: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [width, height, 0, 0, tile.0, tile.1, 0, 0] {
        siz.extend(v.to_be_bytes());
    }
    siz.extend((components.len() as u16).to_be_bytes());
    for &step in components {
        siz.extend([7, step, step]);
    }
    marker(&mut out, 0xFF51, &siz);
    out
}

fn coding(levels: u8, transform: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let cod = [0, 0, 0, 1, u8::from(transform), levels, 4, 4, 0, 1];
    marker(&mut out, 0xFF52, &cod);
    let mut qcd = vec![0x40];
    qcd.extend(std::iter::repeat_n(13 << 3, 1 + 3 * usize::from(levels)));
    marker(&mut out, 0xFF5C, &qcd);
    out
}

fn part(out: &mut Vec<u8>, index: u16, header: &[u8], data: &[u8]) {
    let mut sot = index.to_be_bytes().to_vec();
    sot.extend(((header.len() + data.len()) as u32 + 14).to_be_bytes());
    sot.extend([0, 1]);
    marker(out, 0xFF90, &sot);
    out.extend_from_slice(header);
    out.extend([0xFF, 0x93]);
    out.extend_from_slice(data);
}

fn quickly(stream: &[u8]) -> Result<(), String> {
    let started = Instant::now();
    let result = decode(stream).map(|_| ()).map_err(|e| e.to_string());
    assert!(started.elapsed() < LIMIT, "{:?}", started.elapsed());
    result
}

/// Los componentes van tan submuestreados que caben, pero la salida mide la
/// rejilla de referencia: 2 000 000 de lado.
#[test]
fn output_bigger_than_the_components_is_refused() {
    let side = 2_000_000;
    let mut stream = start(side, side, (side, side), &[255]);
    stream.extend(coding(5, false));
    part(&mut stream, 0, &[], &[0; 8]);
    let error = quickly(&stream).unwrap_err();
    assert!(error.contains("demasiado grande"), "{error}");
}

/// La tesela baja a cero niveles y no se puede reducir como la cabecera
/// principal promete.
#[test]
fn a_tile_with_fewer_levels_cannot_skip_the_limit() {
    let side = 12_000;
    let mut stream = start(side, side, (side, side), &[1, 1, 1]);
    stream.extend(coding(5, false));
    part(&mut stream, 0, &coding(0, true), &[0; 4]);
    let error = quickly(&stream).unwrap_err();
    assert!(error.contains("tesela demasiado grande"), "{error}");
}

/// Cada tesela pide un cuarto de millón de recintos de 1 x 1: el presupuesto
/// es de toda la imagen.
#[test]
fn precincts_are_charged_to_the_whole_image() {
    let tiles = 128;
    let mut stream = start(512 * tiles, 512, (512, 512), &[1]);
    let cod = [1, 0, 0, 1, 0, 0, 4, 4, 0, 1, 0x00];
    marker(&mut stream, 0xFF52, &cod);
    marker(&mut stream, 0xFF5C, &[0x40, 13 << 3]);
    for index in 0..tiles {
        part(&mut stream, index as u16, &[], &[0]);
    }
    if let Err(error) = quickly(&stream) {
        panic!("las primeras teselas caben: {error}");
    }
}

/// Una imagen mayor que el tope se reconstruye a la resolución que cabe.
#[test]
fn huge_images_drop_a_level() {
    let (width, height) = (8200, 8200);
    let mut stream = start(width, height, (width, height), &[1]);
    stream.extend(coding(1, false));
    part(&mut stream, 0, &[], &[0, 0]);
    let got = decode(&stream).unwrap();
    assert_eq!((got.width, got.height), (4100, 4100));
    assert!(got.components[0].data.words().iter().all(|&v| v == 128));
}
