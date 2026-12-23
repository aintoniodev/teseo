use std::sync::Mutex;

use super::{BATCH, BLOCK_BYTES, Layout, inflate_predicted, run};
use crate::error::Error;
use crate::filters::predictor::{Predictor, paeth};

/// Flujo zlib de bloques sin comprimir: la entrada comprimida mide lo mismo
/// que la salida, así que con unos MiB va por el inflado en paralelo.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(65_535).peekable();
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let adler = crate::flate::adler32_update(1, data);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn noise(len: usize, mut seed: u32) -> Vec<u8> {
    (0..len)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 11) as u8
        })
        .collect()
}

/// Las filas de `data` con el filtro PNG que diga `tag` para cada una.
fn filtered(data: &[u8], row: usize, pixel: usize, tag: impl Fn(usize) -> u8) -> Vec<u8> {
    let mut out = Vec::new();
    for (y, line) in data.chunks(row).enumerate() {
        out.push(tag(y));
        for (x, &byte) in line.iter().enumerate() {
            let left = if x >= pixel { line[x - pixel] } else { 0 };
            let up = if y > 0 { data[(y - 1) * row + x] } else { 0 };
            let corner = if y > 0 && x >= pixel {
                data[(y - 1) * row + x - pixel]
            } else {
                0
            };
            let guess = match tag(y) {
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => paeth(left, up, corner),
                _ => 0,
            };
            out.push(byte.wrapping_sub(guess));
        }
    }
    out
}

fn predictor(kind: i64, colors: i64, bits: i64, columns: i64) -> Predictor {
    let mut parms = crate::syntax::Dict::new();
    for (key, value) in [
        (&b"Predictor"[..], kind),
        (&b"Colors"[..], colors),
        (&b"BitsPerComponent"[..], bits),
        (&b"Columns"[..], columns),
    ] {
        parms.insert(key, crate::syntax::Obj::Int(value));
    }
    Predictor::parse(&parms).unwrap().unwrap()
}

fn decode(input: &[u8], predictor: Predictor, expected: usize) -> Result<Option<Vec<u8>>, Error> {
    let out = Mutex::new((vec![0u8; expected], vec![0u8; expected]));
    let enough = inflate_predicted(input, predictor, expected as u64, &|pos, bytes| {
        let mut out = out.lock().unwrap();
        let at = pos as usize..pos as usize + bytes.len();
        out.1[at.clone()].iter_mut().for_each(|seen| *seen += 1);
        out.0[at].copy_from_slice(bytes);
    })?;
    let (bytes, seen) = out.into_inner().unwrap();
    assert!(!enough || seen.iter().all(|&n| n == 1));
    Ok(enough.then_some(bytes))
}

fn roundtrip(colors: usize, bits: usize, columns: usize, height: usize, tag: fn(usize) -> u8) {
    let row = (columns * colors * bits).div_ceil(8);
    let pixel = (colors * bits).div_ceil(8);
    let data = noise(row * height, 7);
    let input = zlib_stored(&filtered(&data, row, pixel, tag));
    let predictor = predictor(15, colors as i64, bits as i64, columns as i64);
    let got = decode(&input, predictor, data.len()).unwrap().unwrap();
    assert!(
        got == data,
        "{colors} colores, {bits} bits, {columns}x{height}"
    );
}

/// Los cinco filtros, desordenados y con tramos largos sin corte.
fn mixed(y: usize) -> u8 {
    let scrambled = (y as u32).wrapping_mul(2_654_435_761) >> 13;
    if (400..1900).contains(&y) {
        [2, 3, 4][scrambled as usize % 3]
    } else {
        (scrambled % 5) as u8
    }
}

#[test]
fn filas_repartidas_en_muchos_bloques() {
    // Tres bloques largos y uno corto, por el inflado en paralelo.
    let height = 3 * BLOCK_BYTES / 3001 + 100;
    roundtrip(3, 8, 1000, height, mixed);
}

#[test]
fn sin_ningun_corte_la_cadena_va_de_bloque_en_bloque() {
    let height = 3 * BLOCK_BYTES / 3001 + 100;
    roundtrip(3, 8, 1000, height, |_| 4);
    roundtrip(3, 8, 1000, height, |_| 2);
    roundtrip(3, 8, 1000, height, |_| 3);
}

#[test]
fn todos_los_anchos_de_pixel() {
    for (colors, bits) in [
        (1, 1),
        (1, 2),
        (1, 4),
        (1, 8),
        (2, 8),
        (3, 8),
        (4, 8),
        (3, 16),
        (4, 16),
        (5, 8),
    ] {
        roundtrip(colors, bits, 701, 61, mixed);
        roundtrip(colors, bits, 1, 9, mixed);
    }
    // Una fila más larga que el bloque va sola.
    roundtrip(1, 8, BLOCK_BYTES + 5, 3, |_| 4);
}

#[test]
fn tiff_y_ultima_fila_a_medias() {
    let (row, height) = (600 * 3, 2500);
    let data = noise(row * height, 3);
    let mut diff = data.clone();
    for line in diff.chunks_mut(row) {
        for x in (3..row).rev() {
            line[x] = line[x].wrapping_sub(line[x - 3]);
        }
    }
    let expected = data.len() - 100;
    let got = decode(&zlib_stored(&diff), predictor(2, 3, 8, 600), expected);
    assert!(got.unwrap().unwrap() == data[..expected]);
    let png = zlib_stored(&filtered(&data, row, 3, mixed));
    let got = decode(&png, predictor(12, 3, 8, 600), expected);
    assert!(got.unwrap().unwrap() == data[..expected]);
}

#[test]
fn truncado_y_filtro_no_valido() {
    let (row, height) = (3000, 3000);
    let data = noise(row * height, 9);
    let rows = predictor(15, 3, 8, 1000);
    for cut in [100 * 3001 + 7, 2000 * 3001] {
        let short = filtered(&data, row, 3, mixed)[..cut].to_vec();
        assert_eq!(
            decode(&zlib_stored(&short), rows, data.len()).unwrap(),
            None
        );
    }
    for bad in [0, 1700, height - 1] {
        let mut wrong = filtered(&data, row, 3, mixed);
        wrong[bad * 3001] = 5;
        let got = decode(&zlib_stored(&wrong), rows, data.len());
        assert!(matches!(got, Err(Error::Invalid(m)) if m.contains("PNG")));
    }
}

#[test]
fn en_serie_y_en_paralelo_se_lee_hasta_el_final() {
    let (row, height) = (3000, 1000);
    let data = noise(row * height, 5);
    let input = zlib_stored(&filtered(&data, row, 3, mixed));
    let rows = predictor(15, 3, 8, 1000);
    // Sobran filas detrás de lo pedido y la suma del final está mal.
    let mut wrong = input.clone();
    let last = wrong.len() - 1;
    wrong[last] ^= 1;
    let short = &input[..input.len() - 4000];
    for alone in [true, false] {
        let decode = |input: &[u8]| run(input, Layout::new(rows, 300 * 3000), alone, &|_, _| {});
        assert!(matches!(decode(&input), Ok(true)), "en serie: {alone}");
        assert!(decode(&wrong).is_err(), "en serie: {alone}");
        assert!(decode(short).is_err(), "en serie: {alone}");
    }
}

#[test]
fn las_filas_cortas_se_entregan_juntas() {
    let data = noise(2 * BLOCK_BYTES, 11);
    let input = zlib_stored(&filtered(&data, 1, 1, |y| (y % 3) as u8));
    let calls = Mutex::new((0usize, vec![0u8; data.len()]));
    let enough = inflate_predicted(
        &input,
        predictor(15, 1, 8, 1),
        data.len() as u64,
        &|pos, bytes| {
            let mut calls = calls.lock().unwrap();
            calls.0 += 1;
            calls.1[pos as usize..pos as usize + bytes.len()].copy_from_slice(bytes);
        },
    );
    assert!(matches!(enough, Ok(true)));
    let (calls, got) = calls.into_inner().unwrap();
    assert!(got == data);
    assert!(calls <= data.len() / BATCH + 16, "{calls} entregas");
}

#[test]
fn tiff_de_16_bits_lleva_el_acarreo_en_la_ultima_fila_a_medias() {
    // Parámetros que no cuadran con la imagen: lo pedido acaba a media muestra.
    let rows = predictor(2, 3, 16, 100);
    let encoded = noise(600 * 9000, 13);
    for expected in [600 * 5000 + 7, 600 * 7100 + 301, 601, 599] {
        // Con bytes detrás y con el flujo acabando justo en lo pedido.
        for len in [expected + 600, expected] {
            let mut whole = encoded[..len].to_vec();
            rows.apply(&mut whole).unwrap();
            let got = decode(&zlib_stored(&encoded[..len]), rows, expected);
            assert!(
                got.unwrap().unwrap() == whole[..expected],
                "{expected} {len}"
            );
        }
    }
}
