//! Vectores cuyo resultado esperado viene de fuera de este decodificador, y
//! flujos hostiles que no pueden pasarse de tiempo ni de memoria.
//!
//! `fixtures/*.jb2` (salvo `mixed` y `wide-patterns`) son los flujos de las
//! páginas `bitmap-*.pdf` de las pruebas de pdf.js (ver `NOTICE`): todas
//! dibujan la misma imagen de 399×400. Su huella es la de lo que extrae
//! `pdfimages` de Poppler, que coincide en 79 de las 96.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::decode;

macro_rules! fixtures {
    ($($name:literal),+ $(,)?) => {
        [$(($name, include_bytes!(concat!("fixtures/", $name, ".jb2")).as_slice())),+]
    };
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[test]
fn every_coding_of_the_test_page_gives_the_same_image() {
    let cases = fixtures![
        // Región genérica: MMR, plantillas, píxeles adaptativos y TPGD.
        "mmr",
        "tpgdon",
        "customat",
        "customat-tpgdon",
        "template1",
        "template1-tpgdon",
        "template1-customat",
        "template2",
        "template2-tpgdon",
        "template2-customat",
        "template3",
        "template3-tpgdon",
        "template3-customat",
        // Refinamiento con las dos plantillas, con y sin TPGRON.
        "refine",
        "refine-tpgron",
        "refine-template1",
        "refine-template1-tpgron",
        "refine-customat-tpgron",
        // Semitonos: rejilla girada, diez planos, MMR y salto de celdas.
        "halftone",
        "halftone-grid",
        "halftone-10bpp",
        "halftone-10bpp-mmr",
        "halftone-skip-grid",
        "halftone-skip-grid-template1",
        "halftone-template2",
        // Diccionarios y texto: transpuesto, las cuatro esquinas, agregados.
        "symbol",
        "symbol-texttranspose",
        "symbol-textbottomleft",
        "symbol-textbottomright",
        "symbol-texttopright",
        "symbol-textbottomlefttranspose",
        "symbol-textbottomrighttranspose",
        "symbol-texttoprighttranspose",
        "symbol-symbolrefineone",
        "symbol-symbolrefineseveral",
        "symbol-symbolrefine-textrefine",
        "symbol-textrefine",
        "symbol-context-reuse",
        "symbol-symhuffcustom-texthuffcustom",
        "symbol-symhuffrefine-textrefine",
        // Organización del flujo.
        "randomaccess",
        "initially-unknown-size",
        "composite-or-xor-replace",
    ];
    let mut wrong = Vec::new();
    for (name, data) in cases {
        // Poppler da el negro a 1 y el relleno a 0; el filtro, al revés.
        let black = decode(data, &[], 1 << 20).map(|mut out| {
            out.iter_mut().for_each(|b| *b = !*b);
            out.chunks_mut(50).for_each(|row| row[49] &= 0xfe);
            out
        });
        match black {
            Ok(out) if out.len() == 20_000 && fnv(&out) == 0xa559_fc27_7eb2_f538 => {}
            _ => wrong.push(name),
        }
    }
    assert!(wrong.is_empty(), "salen distintos: {wrong:?}");
}

/// Un diccionario que refina una instancia, agrega dos (una refinada) y vuelve
/// a refinar una: IARDX e IARDY son los mismos en los tres. Los píxeles se
/// dibujaron a mano y Poppler, PDFium y MuPDF sacan esos.
#[test]
fn one_set_of_offset_contexts_per_dictionary() {
    let data = include_bytes!("fixtures/mixed.jb2");
    let rows = [
        "ffffffffff",
        "e1e0f87fff",
        "deef77bc3f",
        "dee0f7bbdf",
        "c0ef703bdf",
        "deef77b81f",
        "dee0f7bbdf",
        "effffff3df",
    ];
    let got: Vec<String> = decode(data, &[], 100)
        .unwrap()
        .chunks(5)
        .map(|row| row.iter().map(|b| format!("{b:02x}")).collect())
        .collect();
    assert_eq!(got, rows);
}

/// Patrones de 128 píxeles de ancho en aritmético; la huella, la de Poppler.
#[test]
fn patterns_wider_than_a_signed_byte() {
    let data = include_bytes!("fixtures/wide-patterns.jb2");
    let out = decode(data, &[], 1 << 10).unwrap();
    assert_eq!(fnv(&out), 0x92d6_2f95_3f96_fd0b);
}

/// Cabecera de segmento con cualquier número de referidos (los ≤ 256 ocupan un
/// byte).
fn segment(number: u32, kind: u8, referred: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = number.to_be_bytes().to_vec();
    out.push(kind);
    let count = referred.len() as u32;
    if count < 5 {
        out.push((count as u8) << 5);
    } else {
        out.extend((0xe000_0000 | count).to_be_bytes());
        out.extend(vec![0; (referred.len() + 1).div_ceil(8)]);
    }
    let size = match number {
        0..=256 => 1,
        257..=65536 => 2,
        _ => 4,
    };
    for &n in referred {
        out.extend(&u32::from(n).to_be_bytes()[4 - size..]);
    }
    out.push(1);
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
    out
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn page(side: u32) -> Vec<u8> {
    let mut data = words(&[side, side, 0, 0]);
    data.extend([0, 0, 0]);
    segment(0, 48, &[], &data)
}

/// Diccionario de `count` patrones en MMR, todos blancos.
fn patterns(number: u32, side: u8, count: u32) -> Vec<u8> {
    let mut data = vec![1, side, side];
    data.extend(words(&[count - 1]));
    segment(number, 16, &[], &data)
}

fn halftone(referred: &[u8], side: u32, grid: u32) -> Vec<u8> {
    let mut data = words(&[side, side, 0, 0]);
    data.extend([0, 0]);
    data.extend(words(&[grid, grid, 0, 0]));
    data.extend([0; 4]);
    // Plano de grises aritmético sobre ruido: la mitad de las celdas piden
    // el segundo patrón.
    data.extend((0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
    segment(9, 22, referred, &data)
}

/// Una tabla de 65536 líneas en dos bits cada una.
fn table(number: u32) -> Vec<u8> {
    let mut data = vec![0];
    data.extend(words(&[0, 1 << 16]));
    data.extend(vec![0xaa; (1 << 14) + 1]);
    segment(number, 53, &[], &data)
}

fn hostile(case: &str) -> Vec<u8> {
    let mut out = page(255);
    match case {
        // El mismo diccionario de 65536 patrones nombrado 4000 veces.
        "referencias" => {
            out.extend(patterns(1, 1, 1 << 16));
            out.extend(halftone(&[1; 4000], 255, 1));
        }
        // Cientos de diccionarios de patrones de un píxel.
        "patrones" => (1..600).for_each(|n| out.extend(patterns(n, 1, 1 << 16))),
        "tablas" => (1..600).for_each(|n| out.extend(table(n))),
        // Un patrón de 1×1 delante de otro de 255×255 en cuatro millones de
        // celdas.
        _ => {
            out.extend(patterns(1, 1, 1));
            out.extend(patterns(2, 255, 1));
            out.extend(halftone(&[1, 2], 255, 2048));
        }
    }
    out
}

#[test]
#[ignore]
fn hostile_probe() {
    let case = std::env::var("TESEO_JBIG2_CASE").expect("caso");
    let error = decode(&hostile(&case), &[], 1 << 20).err();
    let peak = crate::sys::peak_resident_bytes().expect("memoria del proceso");
    println!(
        "PROBE:{peak}:{}",
        error.map_or_else(String::new, |e| e.to_string())
    );
}

/// Cada caso en su proceso, para medir su memoria y poder cortarlo.
#[test]
fn hostile_streams_stay_within_time_and_memory() {
    let exe = std::env::current_exe().expect("ruta del test");
    for (case, expected) in [
        ("referencias", "demasiados patrones"),
        ("patrones", "demasiados mapas guardados"),
        ("tablas", "demasiados mapas guardados"),
        ("celdas", "demasiado trabajo"),
    ] {
        let mut child = Command::new(&exe)
            .args(["--exact", "jbig2::vector_tests::hostile_probe"])
            .args(["--ignored", "--nocapture"])
            .env("TESEO_JBIG2_CASE", case)
            .stdout(Stdio::piped())
            .spawn()
            .expect("lanzar sonda");
        let start = Instant::now();
        while child.try_wait().expect("sonda").is_none() {
            if start.elapsed() > Duration::from_secs(60) {
                child.kill().expect("cortar sonda");
                panic!("{case}: más de 60 s");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let output = child.wait_with_output().expect("salida");
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.split("PROBE:").nth(1).expect(case);
        let (peak, error) = line.split_once(':').expect(case);
        let peak: u64 = peak.parse().expect(case);
        assert!(error.contains(expected), "{case}: {error}");
        assert!(peak < 800 << 20, "{case}: {} MB", peak >> 20);
    }
}
