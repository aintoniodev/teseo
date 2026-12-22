use super::*;
use crate::content::images::tests::{file, stream};
use crate::content::resources::{ImageInput, parse_image_source};
use crate::document::Document;
use crate::filters::{self, Cap, Filter};
use crate::scene::{ImageData, ImageSource};
use crate::syntax::{Dict, Obj, ObjRef};

/// Flate con bloques sin comprimir: basta para probar lo que lee.
fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(65535).peekable();
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let sum = crate::flate::adler32_update(1, data);
    out.extend_from_slice(&sum.to_be_bytes());
    out
}

fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 56) as u8
        })
        .collect()
}

/// El promedio por áreas, píxel a píxel.
fn direct(source: &[u8], (w, h): (usize, usize), (tw, th): (usize, usize)) -> Vec<u8> {
    let overlap = |i: usize, j: usize, n: usize, t: usize| {
        let (low, high) = ((i * t).max(j * n), ((i + 1) * t).min((j + 1) * n));
        high.saturating_sub(low) as u64
    };
    let area = (w * h) as u64;
    let mut out = Vec::new();
    for y in 0..th {
        for x in 0..tw {
            let mut sum = 0u64;
            for row in 0..h {
                for column in 0..w {
                    let weight = overlap(row, y, h, th) * overlap(column, x, w, tw);
                    sum += weight * u64::from(source[row * w + column]);
                }
            }
            out.push(((sum + area / 2) / area) as u8);
        }
    }
    out
}

#[test]
fn reducer_matches_the_direct_average() {
    for (size, target) in [
        ((37, 23), (11, 7)),
        ((16, 16), (4, 4)),
        ((9, 31), (9, 1)),
        ((50, 3), (1, 3)),
        ((13, 13), (12, 12)),
    ] {
        let source = noise(size.0 * size.1);
        let side = |(a, b): (usize, usize)| (a as u32, b as u32);
        let mut reducer = AreaReducer::new(side(size), side(target), 1);
        for row in source.chunks(size.0) {
            reducer.push(row);
        }
        assert_eq!(
            reducer.finish()[..],
            direct(&source, size, target),
            "{size:?} a {target:?}"
        );
    }
}

#[test]
fn a_shrunk_image_keeps_twice_what_is_drawn() {
    let shrink = |drawn, factor| Shrink {
        drawn: (drawn, drawn),
        factor,
    };
    assert_eq!(shrink(100.0, 1.0).target((1000, 1000)), Some((200, 200)));
    assert_eq!(shrink(100.0, 3.0).target((1000, 1000)), Some((600, 600)));
    // Ahorrando menos de un cuarto, entera.
    assert_eq!(shrink(450.0, 1.0).target((1000, 1000)), None);
    assert_eq!(shrink(5000.0, 1.0).target((1000, 1000)), None);
    assert_eq!(shrink(0.0, 1.0).target((1000, 1000)), Some((1, 1)));
}

#[test]
fn spare_budget_reduces_less_and_only_bombs_go_below() {
    assert!(factor(BUDGET / 4) > 1.99);
    assert_eq!(factor(2 * BUDGET), 1.0);
    assert!(factor(16 * CEILING) < 0.26);
}

fn predicted(kind: i64, rows: &[u8], row: usize) -> (Vec<u8>, Filter) {
    let mut coded = Vec::new();
    for (y, line) in rows.chunks(row).enumerate() {
        if kind < 10 {
            coded.extend_from_slice(line);
            continue;
        }
        // Filtro 2 (arriba) en las pares y 1 (izquierda, de tres) en las impares.
        let tag = if y % 2 == 0 { 2u8 } else { 1 };
        coded.push(tag);
        for (i, &v) in line.iter().enumerate() {
            let guess = match tag {
                2 if y > 0 => rows[(y - 1) * row + i],
                1 if i >= 3 => line[i - 3],
                _ => 0,
            };
            coded.push(v.wrapping_sub(guess));
        }
    }
    let mut parms = Dict::new();
    parms.insert(&b"Predictor"[..], Obj::Int(kind));
    parms.insert(&b"Colors"[..], Obj::Int(3));
    parms.insert(&b"Columns"[..], Obj::Int(row as i64 / 3));
    let filter = Filter {
        name: b"FlateDecode".to_vec(),
        parms,
    };
    (zlib(&coded), filter)
}

#[test]
fn rows_match_the_whole_decode() {
    let data = noise(30 * 17);
    for kind in [1, 2, 12, 15] {
        let (raw, filter) = predicted(kind, &data, 30);
        let chain = [filter];
        let whole = filters::decode(&chain, &raw, Cap::strict(1 << 20)).unwrap();
        let mut rows = Vec::new();
        let streamed = filters::for_each_row(&chain, &raw, (30, 17), &mut |row| {
            rows.extend_from_slice(row);
            Ok(())
        });
        assert!(streamed.unwrap(), "{kind}");
        assert_eq!(rows, whole, "{kind}");
    }
}

fn document(objects: &[Vec<u8>]) -> Document {
    Document::from_bytes(file("", b"", "<< >>", objects)).unwrap()
}

/// La imagen del objeto 5, dibujada a `drawn` píxeles de lado.
fn parsed(objects: &[Vec<u8>], drawn: Option<f64>) -> ImageSource {
    let doc = document(objects);
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let stream = object.as_stream().unwrap();
    let shrink = drawn.map(|drawn| Shrink {
        drawn: (drawn, drawn),
        factor: 1.0,
    });
    parse_image_source(&doc, &stream.dict, ImageInput::Stream(stream), shrink).unwrap()
}

fn gray_image(side: usize, extra: &str, data: &[u8]) -> Vec<u8> {
    let dict = format!(
        "/Type /XObject /Subtype /Image /Width {side} /Height {side} \
         /BitsPerComponent 8 /ColorSpace /DeviceGray /Filter /FlateDecode {extra}"
    );
    stream(&dict, &zlib(data))
}

#[test]
fn an_image_over_budget_is_averaged_while_read() {
    const SIDE: usize = 1500;
    let samples: Vec<u8> = (0..SIDE * SIDE)
        .map(|i| (i % SIDE / 100 * 16) as u8)
        .collect();
    let objects = [
        gray_image(SIDE, "/SMask 6 0 R", &samples),
        gray_image(SIDE, "", &samples),
    ];
    let whole = parsed(&objects, None);
    assert_eq!((whole.width, whole.height), (1500, 1500));
    let small = parsed(&objects, Some(512.0));
    assert_eq!((small.width, small.height), (1024, 1024));
    let ImageData::Masked { rgb, alpha } = small.data else {
        panic!("sin máscara");
    };
    assert_eq!(
        (alpha.width, alpha.height, rgb.len()),
        (1024, 1024, 1024 * 1024 * 3)
    );
    // En el centro de cada franja de cien columnas no hay mezcla.
    for band in 0..15 {
        let x = (band * 100 + 50) * 1024 / SIDE;
        assert_eq!(usize::from(rgb[(500 * 1024 + x) * 3]), band * 16);
        assert_eq!(usize::from(alpha.data[500 * 1024 + x]), band * 16);
    }
}

#[test]
fn stencils_over_budget_lose_resolution() {
    let doc = document(&[]);
    let mut dict = Dict::new();
    for key in [&b"Width"[..], b"Height"] {
        dict.insert(key, Obj::Int(512));
    }
    // Un tablero de un píxel: un rectángulo por píxel pintado.
    let samples: Vec<u8> = (0..512)
        .flat_map(|y| [if y % 2 == 0 { 0x55u8 } else { 0xaa }; 64])
        .collect();
    let path = |used| crate::content::stencil::path(&doc, &dict, &samples, used).unwrap();
    assert!(path(None).1 > 100_000);
    assert!(path(Some((1 << 21, (30.0, 30.0)))).1 <= 1 << 12);
    // Dibujada a su tamaño no se reduce aunque el presupuesto esté gastado.
    assert!(path(Some((1 << 21, (512.0, 512.0)))).1 > 100_000);
}

/// Una máscara leída reducida no pasa a quien la pide entera: con la primera
/// todavía viva, la caché del documento distingue los tamaños.
#[test]
fn a_reduced_mask_is_not_reused_at_full_size() {
    const SIDE: usize = 1500;
    let samples = vec![0x80u8; SIDE * SIDE];
    let doc = document(&[
        gray_image(SIDE, "/SMask 6 0 R", &samples),
        gray_image(SIDE, "", &samples),
    ]);
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let stream = object.as_stream().unwrap();
    let mask_width = |shrink| {
        let input = ImageInput::Stream(stream);
        let image = parse_image_source(&doc, &stream.dict, input, shrink).unwrap();
        let ImageData::Masked { ref alpha, .. } = image.data else {
            panic!("sin máscara");
        };
        (alpha.width, image)
    };
    let small = Shrink {
        drawn: (100.0, 100.0),
        factor: 1.0,
    };
    let (width, held) = mask_width(Some(small));
    assert_eq!(width, 200);
    assert_eq!(mask_width(None).0, 1500);
    drop(held);
}
