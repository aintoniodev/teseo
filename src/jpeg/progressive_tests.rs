//! Cada imagen de `fixtures` está guardada dos veces por libjpeg con los
//! mismos coeficientes, secuencial (`_b`) y progresiva (`_p`): tienen que
//! salir idénticas.

use super::*;

macro_rules! pair {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!("fixtures/", $name, "_b.jpg")).as_slice(),
            include_bytes!(concat!("fixtures/", $name, "_p.jpg")).as_slice(),
        )
    };
}

const PAIRS: [(&str, &[u8], &[u8]); 5] = [
    pair!("gris"),
    pair!("color444"),
    pair!("color422"),
    pair!("color420"),
    pair!("cmyk"),
];

fn decode(data: &[u8]) -> Result<Vec<u8>, Error> {
    let decoder = Decoder::new(data)?;
    let row = decoder.width() * decoder.components();
    let mut out = vec![0; row * decoder.height()];
    decoder.decode(None, &mut |y, line| {
        out[y * row..][..row].copy_from_slice(line);
    })?;
    Ok(out)
}

/// Posiciones de los marcadores `kind`.
fn markers(data: &[u8], kind: u8) -> Vec<usize> {
    data.windows(2)
        .enumerate()
        .filter_map(|(i, w)| (w == [0xFF, kind]).then_some(i))
        .collect()
}

#[test]
fn progressive_matches_sequential() {
    for (name, sequential, progressive) in PAIRS {
        assert_eq!(markers(progressive, 0xC2).len(), 1, "{name}");
        assert!(markers(progressive, 0xDA).len() > 1, "{name}");
        assert!(
            decode(progressive).unwrap() == decode(sequential).unwrap(),
            "{name}"
        );
    }
}

#[test]
fn truncated_or_broken_progressive_data() {
    for (name, _, data) in PAIRS {
        // Sin EOI está completa; cortada antes, no.
        assert!(decode(&data[..data.len() - 2]).is_ok(), "{name}");
        for end in 0..data.len() - 2 {
            assert!(decode(&data[..end]).is_err(), "{name} cortada en {end}");
        }
        for position in (0..data.len()).step_by(3) {
            for byte in [0, 1, 0x7F, 0xFF] {
                let mut broken = data.to_vec();
                broken[position] = byte;
                if Decoder::new(&broken).is_ok_and(|d| d.width() * d.height() <= 1 << 16) {
                    let _ignored = decode(&broken);
                }
            }
        }
    }
}

#[test]
fn impossible_scans_are_rejected() {
    let data = PAIRS[0].2;
    assert!(decode(data).is_ok(), "el fichero sin tocar es válido");
    let scans = markers(data, 0xDA);
    let eoi = data.len() - 2;
    // Un barrido repetido (el primero de DC) rompe la progresión.
    let first = &data[scans[0]..scans[1]];
    let mut repeated = data[..eoi].to_vec();
    repeated.extend(first);
    repeated.extend([0xFF, 0xD9]);
    assert!(decode(&repeated).is_err());
    // Sin el primer barrido, los AC llegan antes que el DC.
    let mut headless = data[..scans[0]].to_vec();
    headless.extend(&data[scans[1]..]);
    assert!(decode(&headless).is_err());
    // Banda, aproximación y mezcla de DC con AC fuera de la norma.
    let header = scans[0] + 4 + 1 + 2;
    for spec in [
        [0, 5, 0x01],
        [9, 3, 0x01],
        [1, 64, 0],
        [0, 0, 0x31],
        [0, 0, 0x0E],
    ] {
        let mut broken = data.to_vec();
        broken[header..header + 3].copy_from_slice(&spec);
        assert!(decode(&broken).is_err(), "{spec:?}");
    }
}

#[test]
fn a_header_larger_than_its_data_is_rejected() {
    for size in [[0x3F, 0xFF, 0x3F, 0xFF], [0x08, 0x00, 0x08, 0x00]] {
        let mut data = PAIRS[1].2.to_vec();
        assert!(decode(&data).is_ok(), "el fichero sin tocar es válido");
        let frame = markers(&data, 0xC2)[0];
        data[frame + 5..frame + 9].copy_from_slice(&size);
        assert!(decode(&data).is_err());
    }
}

/// Como `decode`, recorriendo los barridos una vez por cada `rows` filas de MCU.
fn decode_in_bands(data: &[u8], rows: usize) -> Vec<u8> {
    let mut decoder = Decoder::new(data).unwrap();
    let row = decoder.width() * decoder.components();
    let mut out = vec![0; row * decoder.height()];
    let transform = decoder.uses_transform(None);
    let (pos, tables) = (decoder.pos, decoder.tables.clone());
    let mut emitted = Vec::new();
    for first in (0..decoder.frame.mcus_high).step_by(rows) {
        (decoder.pos, decoder.tables) = (pos, tables.clone());
        decoder
            .decode_band((first, rows), transform, &mut |y, line| {
                emitted.push(y);
                out[y * row..][..row].copy_from_slice(line);
            })
            .unwrap();
    }
    assert!(emitted.iter().copied().eq(0..decoder.height()), "filas");
    out
}

#[test]
fn bands_match_the_whole_image() {
    for (name, _, progressive) in PAIRS {
        let whole = decode(progressive).unwrap();
        for rows in [1, 2, 3, 5] {
            assert!(
                decode_in_bands(progressive, rows) == whole,
                "{name} en bandas de {rows}"
            );
        }
    }
}
