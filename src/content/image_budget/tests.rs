use super::*;
use crate::content::images::tests::{file, page, stream};
use crate::content::resources::{ImageInput, parse_image_source};
use crate::document::Document;
use crate::filters::{self, Cap, Filter};
use crate::scene::ImageAlpha;
use crate::syntax::{Dict, Obj, ObjRef};
use std::sync::Arc;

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
            reducer.finish(),
            direct(&source, size, target),
            "{size:?} a {target:?}"
        );
    }
}

#[test]
fn nothing_changes_while_the_page_fits() {
    assert_eq!(target(0, (6000, 6000), 3), None);
    assert_eq!(target(BUDGET - 300, (10, 10), 3), None);
    // Una sola más grande que el presupuesto sigue a seis veces la página.
    let (side, _) = target(0, (22000, 22000), 3).unwrap();
    assert!((6000..7000).contains(&side), "{side}");
}

/// Miles de imágenes de 100 Mpx no pasan de unos cientos de MB.
#[test]
fn many_images_stay_bounded() {
    for count in [16, 200, 2000] {
        let mut held = 0;
        for _ in 0..count {
            let (w, h) = target(held, (10_000, 10_000), 3).unwrap_or((10_000, 10_000));
            held += w as usize * h as usize * 3;
        }
        assert!(held < 3 * BUDGET, "{count}: {held}");
    }
}

#[test]
fn a_shared_mask_counts_once() {
    let alpha = ImageAlpha {
        width: 10,
        height: 10,
        interpolate: false,
        replaces_soft_mask: true,
        data: Arc::from(vec![0; 100]),
    };
    let image = ImageSource {
        width: 1,
        height: 1,
        interpolate: false,
        data: ImageData::Masked {
            rgb: Arc::from(vec![0; 3]),
            alpha,
        },
    };
    let mut budget = ImageBudget::default();
    budget.charge(&image);
    budget.charge(&image);
    assert_eq!(budget.held(), 106);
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

/// La imagen del objeto 5, con `held` bytes ya gastados en la página.
fn parsed(objects: &[Vec<u8>], held: usize) -> ImageSource {
    let doc = document(objects);
    let object = doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap();
    let stream = object.as_stream().unwrap();
    parse_image_source(&doc, &stream.dict, ImageInput::Stream(stream), held).unwrap()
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
    let whole = parsed(&objects, 0);
    assert_eq!((whole.width, whole.height), (1500, 1500));
    let small = parsed(&objects, BUDGET + BUDGET / 2);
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
    let (_, rects) = crate::content::stencil::path(&doc, &dict, &samples, 0).unwrap();
    assert!(rects > 100_000, "{rects}");
    let (_, fewer) = crate::content::stencil::path(&doc, &dict, &samples, 1 << 21).unwrap();
    assert!(fewer <= 1 << 12, "{fewer}");
}

/// La cuenta no baja al salir de un formulario: la imagen que se pinta después
/// de los anidados ve lo que ellos gastaron.
#[test]
fn nested_forms_share_one_count_that_only_grows() {
    const SIDE: usize = 4000;
    let samples = vec![0x80u8; SIDE * SIDE];
    let form = |body: &[u8], xobjects: &str| {
        let dict = format!(
            "/Type /XObject /Subtype /Form /BBox [0 0 1 1] \
             /Resources << /XObject << {xobjects} >> >>"
        );
        stream(&dict, body)
    };
    // Objetos 5 y 6, los formularios; del 7 al 10, las imágenes.
    let mut objects = vec![
        form(b"/A Do /F Do", "/A 7 0 R /F 6 0 R"),
        form(b"/B Do /C Do", "/B 8 0 R /C 9 0 R"),
    ];
    for _ in 0..4 {
        objects.push(gray_image(SIDE, "", &samples));
    }
    let resources = "<< /XObject << /F 5 0 R /D 10 0 R >> >>";
    let scene = page(b"/F Do /D Do", resources, &objects).unwrap();
    let widths: Vec<u32> = scene.images.iter().map(|i| i.width).collect();
    assert_eq!(widths[..3], [4000; 3]);
    assert!(widths[3] < 4000, "{widths:?}");
}
