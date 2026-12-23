use super::{Cap, Filter, decode, full_name, parse};
use crate::error::Error;
use crate::syntax::{Dict, Obj};

fn filter(name: &str, parms: &[(&str, i64)]) -> Filter {
    let mut dict = Dict::new();
    for &(key, value) in parms {
        dict.insert(key.as_bytes().to_vec(), Obj::Int(value));
    }
    Filter {
        name: name.as_bytes().to_vec(),
        parms: dict,
    }
}

fn run(name: &str, parms: &[(&str, i64)], input: &[u8]) -> Result<Vec<u8>, Error> {
    decode(&[filter(name, parms)], input, Cap::strict(1 << 24))
}

fn sample(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (((i * i) % 251) ^ (i / 7)) as u8)
        .collect()
}

/// zlib con bloques sin comprimir.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut blocks = data.chunks(0xffff).peekable();
    while let Some(block) = blocks.next() {
        out.push(u8::from(blocks.peek().is_none()));
        let len = block.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), &x| {
        let a = (a + u32::from(x)) % 65521;
        (a, (b + a) % 65521)
    });
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// zlib muy compresible: un cero y `repeats` copias de 258 bytes.
fn zlib_bomb(repeats: usize) -> Vec<u8> {
    let mut bits = BitWriter::default();
    bits.lsb(0b011, 3);
    bits.msb(0b0011_0000, 8);
    for _ in 0..repeats {
        bits.msb(0b1100_0101, 8);
        bits.msb(0, 5);
    }
    bits.msb(0, 7);
    let mut out = vec![0x78, 0x01];
    out.extend(bits.finish());
    out.extend_from_slice(&[0; 4]);
    out
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bit: u32,
}

impl BitWriter {
    fn push(&mut self, one: bool) {
        if self.bit.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if one && let Some(last) = self.bytes.last_mut() {
            *last |= 1 << (self.bit % 8);
        }
        self.bit += 1;
    }

    fn lsb(&mut self, value: u32, count: u32) {
        (0..count).for_each(|i| self.push(value >> i & 1 != 0));
    }

    fn msb(&mut self, value: u32, count: u32) {
        (0..count)
            .rev()
            .for_each(|i| self.push(value >> i & 1 != 0));
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// Codificador LZW de `LZWDecode`, con o sin cambio de ancho adelantado.
fn lzw_encode(data: &[u8], early: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut acc, mut held, mut width) = (0u64, 0u32, 9u32);
    let mut emit = |code: usize, width: u32| {
        acc = acc << width | code as u64;
        held += width;
        while held >= 8 {
            held -= 8;
            out.push((acc >> held) as u8);
        }
    };
    let mut table = std::collections::HashMap::<(usize, u8), usize>::new();
    let mut next = 258;
    let mut current: Option<usize> = None;
    emit(256, width);
    for &byte in data {
        let Some(code) = current else {
            current = Some(usize::from(byte));
            continue;
        };
        if let Some(&longer) = table.get(&(code, byte)) {
            current = Some(longer);
            continue;
        }
        emit(code, width);
        table.insert((code, byte), next);
        next += 1;
        // El decodificador añade cada entrada un código más tarde.
        if next - 1 + early >= 1 << width && width < 12 {
            width += 1;
        }
        if next >= 4094 {
            emit(256, width);
            table.clear();
            next = 258;
            width = 9;
        }
        current = Some(usize::from(byte));
    }
    if let Some(code) = current {
        emit(code, width);
        next += 1;
        if next - 1 + early >= 1 << width && width < 12 {
            width += 1;
        }
    }
    emit(257, width);
    emit(0, 7);
    out
}

#[test]
fn ascii_hex() {
    let out = run("ASCIIHexDecode", &[], b" 48 6F\n6C61 7>ignorado").unwrap();
    assert_eq!(out, b"Hola\x70");
    assert!(run("ASCIIHexDecode", &[], b"4z>").is_err());
    assert_eq!(run("ASCIIHexDecode", &[], b"414").unwrap(), b"A@");
}

#[test]
fn ascii_85() {
    assert_eq!(run("ASCII85Decode", &[], b"<~9jqo^~>").unwrap(), b"Man ");
    assert_eq!(
        run("ASCII85Decode", &[], b"z9j\nqo~>").unwrap(),
        b"\0\0\0\0Man"
    );
    assert!(run("ASCII85Decode", &[], b"9jq{~>").is_err());
    assert!(run("ASCII85Decode", &[], b"uuuuu~>").is_err());
}

#[test]
fn run_length() {
    let out = run("RunLengthDecode", &[], &[2, 1, 2, 3, 254, 9, 128, 7]).unwrap();
    assert_eq!(out, [1, 2, 3, 9, 9, 9]);
    assert_eq!(run("RunLengthDecode", &[], &[5, 1, 2]).unwrap(), [1, 2]);
}

#[test]
fn lzw_round_trip_with_both_early_changes() {
    let data = sample(40_000);
    for early in [0, 1] {
        let encoded = lzw_encode(&data, early);
        let out = run("LZWDecode", &[("EarlyChange", early as i64)], &encoded).unwrap();
        assert_eq!(out, data, "EarlyChange {early}");
        let cut = run(
            "LZWDecode",
            &[("EarlyChange", early as i64)],
            &encoded[..500],
        )
        .unwrap();
        assert!(data.starts_with(&cut));
    }
}

/// Aplica el filtro PNG, alternando los cinco tipos por fila.
fn png_encode(data: &[u8], row: usize, pixel: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut above = vec![0; row];
    for (y, line) in data.chunks(row).enumerate() {
        let tag = y % 5;
        out.push(tag as u8);
        for (i, &value) in line.iter().enumerate() {
            let left = if i >= pixel { line[i - pixel] } else { 0 };
            let up = above[i];
            let corner = if i >= pixel { above[i - pixel] } else { 0 };
            let guess = match tag {
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => {
                    let p = i32::from(left) + i32::from(up) - i32::from(corner);
                    let far = |v: u8| (p - i32::from(v)).abs();
                    if far(left) <= far(up) && far(left) <= far(corner) {
                        left
                    } else if far(up) <= far(corner) {
                        up
                    } else {
                        corner
                    }
                }
                _ => 0,
            };
            out.push(value.wrapping_sub(guess));
        }
        above[..line.len()].copy_from_slice(line);
    }
    out
}

#[test]
fn png_predictors_with_several_shapes() {
    for (colors, bits, columns) in [
        (1usize, 8usize, 17),
        (3, 8, 10),
        (4, 16, 5),
        (1, 1, 33),
        (2, 4, 9),
    ] {
        let row = (colors * bits * columns as usize).div_ceil(8);
        let pixel = (colors * bits).div_ceil(8);
        let data = sample(row * 11);
        let parms = [
            ("Predictor", 15),
            ("Colors", colors as i64),
            ("BitsPerComponent", bits as i64),
            ("Columns", columns),
        ];
        let flate = zlib_stored(&png_encode(&data, row, pixel));
        assert_eq!(run("FlateDecode", &parms, &flate).unwrap(), data);
        let lzw = lzw_encode(&png_encode(&data, row, pixel), 1);
        assert_eq!(run("LZWDecode", &parms, &lzw).unwrap(), data);
    }
}

/// Resta a cada muestra la del mismo color del píxel de la izquierda.
fn tiff_encode(data: &[u8], colors: usize, bits: usize, columns: usize) -> Vec<u8> {
    let row = (colors * bits * columns).div_ceil(8);
    let mut out = data.to_vec();
    for (line, source) in out.chunks_mut(row).zip(data.chunks(row)) {
        let read = |i: usize| -> u32 {
            (0..bits).fold(0, |v, k| {
                let at = i * bits + k;
                v << 1 | u32::from(source[at / 8] >> (7 - at % 8) & 1)
            })
        };
        for i in colors..colors * columns {
            let value = read(i).wrapping_sub(read(i - colors));
            for k in 0..bits {
                let at = i * bits + k;
                let mask = 0x80 >> (at % 8);
                line[at / 8] &= !mask;
                if value >> (bits - 1 - k) & 1 != 0 {
                    line[at / 8] |= mask;
                }
            }
        }
    }
    out
}

#[test]
fn tiff_predictor_with_several_depths() {
    for (colors, bits, columns) in [
        (1usize, 8usize, 13usize),
        (3, 8, 7),
        (3, 16, 4),
        (1, 1, 21),
        (2, 2, 9),
    ] {
        let row = (colors * bits * columns).div_ceil(8);
        let data = sample(row * 6);
        let parms = [
            ("Predictor", 2),
            ("Colors", colors as i64),
            ("BitsPerComponent", bits as i64),
            ("Columns", columns as i64),
        ];
        let encoded = zlib_stored(&tiff_encode(&data, colors, bits, columns));
        let out = run("FlateDecode", &parms, &encoded).unwrap();
        assert_eq!(out, data, "{colors} colores de {bits} bits");
    }
}

#[test]
fn absurd_predictor_parameters_are_errors() {
    for parms in [
        [("Predictor", 12), ("Columns", i64::MAX)],
        [("Predictor", 12), ("Colors", 0)],
        [("Predictor", 2), ("BitsPerComponent", 7)],
        [("Predictor", 9), ("Columns", 1)],
    ] {
        assert!(run("FlateDecode", &parms, &zlib_stored(b"abc")).is_err());
    }
    assert!(run("FlateDecode", &[("Predictor", 12)], &zlib_stored(&[7, 0])).is_err());
}

#[test]
fn chains_apply_in_order_with_their_parameters() {
    let data = sample(3000);
    let flate = zlib_stored(&png_encode(&data, 30, 3));
    let mut hex: Vec<u8> = flate
        .iter()
        .flat_map(|b| format!("{b:02X}").into_bytes())
        .collect();
    hex.push(b'>');
    let mut dict = Dict::new();
    let name = |n: &str| Obj::Name(n.as_bytes().into());
    dict.insert(
        b"Filter".to_vec(),
        Obj::Array([name("AHx"), name("Fl")].into()),
    );
    let mut parms = Dict::new();
    for (key, value) in [("Predictor", 12), ("Colors", 3), ("Columns", 10)] {
        parms.insert(key.as_bytes().to_vec(), Obj::Int(value));
    }
    let items = [Obj::Null, Obj::Dict(parms.into())];
    dict.insert(b"DecodeParms".to_vec(), Obj::Array(items.into()));
    let mut chain = parse(&dict, |o| Ok(o.clone())).unwrap();
    chain
        .iter_mut()
        .for_each(|f| f.name = full_name(&f.name).to_vec());
    assert_eq!(decode(&chain, &hex, Cap::strict(3000)).unwrap(), data);
    assert!(decode(&chain, &hex, Cap::strict(2999)).is_err());
    let cut = decode(&chain, &hex, Cap::truncated(100)).unwrap();
    assert_eq!(cut, data[..100]);
}

#[test]
fn mismatched_parameters_and_unknown_filters_are_errors() {
    let mut dict = Dict::new();
    dict.insert(
        b"Filter".to_vec(),
        Obj::Name(b"FlateDecode".as_slice().into()),
    );
    dict.insert(b"DecodeParms".to_vec(), Obj::Int(3));
    assert!(parse(&dict, |o| Ok(o.clone())).is_err());
    assert!(matches!(
        run("JPXDecode", &[], b""),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn every_filter_respects_the_cap() {
    let bomb = zlib_bomb(100_000);
    for cap in [1000, 5 << 20] {
        let strict = decode(&[filter("FlateDecode", &[])], &bomb, Cap::strict(cap));
        assert!(strict.is_err(), "tope {cap}");
        let cut = decode(&[filter("FlateDecode", &[])], &bomb, Cap::truncated(cap)).unwrap();
        assert_eq!(cut.len(), cap);
    }
    let zeros = vec![b'z'; 100_000];
    let lzw = lzw_encode(&vec![0; 1 << 20], 1);
    let runs: Vec<u8> = [129, 0].repeat(10_000);
    for (name, input) in [
        ("ASCII85Decode", &zeros),
        ("LZWDecode", &lzw),
        ("RunLengthDecode", &runs),
    ] {
        let out = decode(&[filter(name, &[])], input, Cap::strict(1000));
        assert!(out.is_err(), "{name}");
    }
}

fn unhex(text: &str) -> Vec<u8> {
    run("ASCIIHexDecode", &[], text.as_bytes()).unwrap()
}

/// Las mismas filas que generó los vectores con libtiff.
fn fax_rows(width: usize, height: usize, seed: u64) -> Vec<Vec<u8>> {
    const RUNS: [usize; 16] = [
        1, 2, 3, 5, 9, 17, 40, 63, 64, 70, 130, 200, 700, 1800, 2000, 2700,
    ];
    let mut state = seed;
    let mut next = move || {
        state = (state * 1_103_515_245 + 12345) & 0x7fff_ffff;
        (state >> 16) as usize
    };
    let mut rows: Vec<Vec<u8>> = Vec::new();
    for y in 0..height {
        if y > 0 && next() % 5 < 3 {
            let mut row = rows[y - 1].clone();
            for _ in 0..next() % 5 {
                let (i, n) = (next() % width, next() % 5 + 1);
                row[i..width.min(i + n)].iter_mut().for_each(|b| *b ^= 1);
            }
            rows.push(row);
            continue;
        }
        let (mut row, mut bit) = (Vec::new(), 1);
        while row.len() < width {
            let n = if y > 0 {
                RUNS[next() % 16]
            } else {
                next() % 30 + 1
            };
            row.resize(width.min(row.len() + n), bit);
            bit ^= 1;
        }
        rows.push(row);
    }
    rows
}

fn packed(rows: &[Vec<u8>], invert: bool) -> Vec<u8> {
    rows.iter()
        .flat_map(|row| {
            row.chunks(8).map(move |eight| {
                let mut byte = 0;
                for (i, &b) in eight.iter().enumerate() {
                    byte |= b << (7 - i);
                }
                let used = 0xff_u8 << (8 - eight.len());
                if invert { byte ^ used } else { byte }
            })
        })
        .collect()
}

/// Sin los bits de relleno del final de cada fila.
fn trimmed(mut data: Vec<u8>, width: usize) -> Vec<u8> {
    if !width.is_multiple_of(8) {
        let used = 0xff_u8 << (8 - width % 8);
        for row in data.chunks_mut(width.div_ceil(8)) {
            if let Some(last) = row.last_mut() {
                *last &= used;
            }
        }
    }
    data
}

#[test]
fn ccitt_matches_libtiff() {
    for (width, height, seed, vectors) in [
        (37, 12, 1, [(0, SMALL_G31), (4, SMALL_G32), (-1, SMALL_G4)]),
        (5500, 14, 7, [(0, WIDE_G31), (4, WIDE_G32), (-1, WIDE_G4)]),
    ] {
        let rows = fax_rows(width, height, seed);
        for (k, text) in vectors {
            let parms = [("K", k), ("Columns", width as i64), ("Rows", height as i64)];
            let input = unhex(text);
            // libtiff codifica el 0 de la muestra como blanco del fax.
            let white = run("CCITTFaxDecode", &parms, &input).unwrap();
            assert_eq!(trimmed(white, width), packed(&rows, true), "K {k}, {width}");
            let mut black = parms.to_vec();
            black.push(("BlackIs1", 0));
            let mut chain = filter("CCITTFaxDecode", &black);
            chain.parms.insert(b"BlackIs1".to_vec(), Obj::Bool(true));
            let out = decode(&[chain], &input, Cap::strict(1 << 20)).unwrap();
            assert_eq!(trimmed(out, width), packed(&rows, false), "K {k}, {width}");
        }
    }
}

/// Códigos de 8 píxeles: todo blanco y 4 blancos más 4 negros.
const WHITE_8: &str = "10011";
const HALF_8: &str = "1011011";

fn bits_of(codes: &[&str]) -> Vec<u8> {
    let mut out = BitWriter::default();
    codes
        .iter()
        .flat_map(|c| c.bytes())
        .for_each(|c| out.push(c == b'1'));
    out.finish().iter().map(|b| b.reverse_bits()).collect()
}

#[test]
fn ccitt_without_end_of_line_and_byte_aligned() {
    let base = [("Columns", 8), ("Rows", 2)];
    let plain = bits_of(&[WHITE_8, HALF_8]);
    assert_eq!(run("CCITTFaxDecode", &base, &plain).unwrap(), [0xff, 0xf0]);
    let mut aligned = bits_of(&[WHITE_8]);
    aligned.extend(bits_of(&[HALF_8]));
    let mut chain = filter("CCITTFaxDecode", &base);
    chain
        .parms
        .insert(b"EncodedByteAlign".to_vec(), Obj::Bool(true));
    let out = decode(&[chain], &aligned, Cap::strict(100)).unwrap();
    assert_eq!(out, [0xff, 0xf0]);
}

#[test]
fn ccitt_pads_short_data_and_rejects_garbage() {
    let parms = [("Columns", 8), ("Rows", 3)];
    let out = run("CCITTFaxDecode", &parms, &bits_of(&[HALF_8])).unwrap();
    assert_eq!(out, [0xf0, 0xff, 0xff]);
    assert!(run("CCITTFaxDecode", &parms, &[0, 0]).is_err());
    assert!(run("CCITTFaxDecode", &[("Columns", 1 << 40)], &[0]).is_err());
    assert!(run("CCITTFaxDecode", &[("Columns", 0)], &[0]).is_err());
    let endless = [("Columns", 1 << 20), ("Rows", i64::MAX)];
    let out = decode(
        &[filter("CCITTFaxDecode", &endless)],
        &bits_of(&["1"]),
        Cap::strict(1 << 20),
    );
    assert!(out.is_err());
}

#[test]
fn hostile_noise_never_panics() {
    let mut state = 9u32;
    for round in 0..600 {
        let noise: Vec<u8> = (0..round % 97)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        for name in [
            "ASCIIHexDecode",
            "ASCII85Decode",
            "RunLengthDecode",
            "LZWDecode",
        ] {
            drop(run(name, &[], &noise));
        }
        for k in [-1, 0, 2] {
            let parms = [("K", k), ("Columns", i64::from(round % 71 + 1))];
            drop(run("CCITTFaxDecode", &parms, &noise));
        }
    }
}

const SMALL_G31: &str = "0013510c0009a86a8009a93818b001350d5001350d500135ac6e0f70009ad6b1383dc0026b5ac4e0f70009ad6b1383de38009a86a8009a8770f630013512b0a0";
const SMALL_G32: &str = "0019a886000521aa6a00335270316002890cd350019a86a800a6b23720f70019ad6b1383dc002ffc0066b5ac4e0f78e0028888b0019a8770f63001411ac280";
const SMALL_G4: &str = "26a264354d649c818b890cd35e6b23720f7e567fffffac4445c87721ef046b0a002002";
const WIDE_G31: &str = "0013534822b0fc060b92802fa06cd41a020656a14b82270833d4345860b8174066970cf30ca0cc0817a067260c7865ab0d8a0510c0c0bab1f2020cc560df0309c7589a1cc36040c7052e061383f0b5065ea19890141c0c1005c80683005e6690337c2880d8060d0a044010303a704261b350e60338e09a0342811206806182632026814987182ea19980ba055011cc18eb0516fc1a0306806c7ce16b3481a061818373f5a4e19c997067a0300619b448060206520175025605cb8180c328b91c33d60460674e1b2a6e197302fa3e0d9e19838dc0bb82289d88d40651702e3024c1f506e4c32c7aa02f00a120659c32a00b81020409a8bc062a0b5834502d618b05130cb42e1e050c5a817d433e819978c0680c17185e12c69da7061c0c0402e745ca632605c40304c330b9501786600bf83d01c307a80c2b780930c0c060004d4d208ac3f0182e4a00be81b3506808195a852e089c20cf50d16182e05d019a5c33cc328330205e819c9831e196ac362814430302eac7c8083315837c0c271d6268730d81031c14b8184e0fc2d4197a8662405070304017201a0c01799a40cdf0a20360183428110040c0e9c10986cd43980ce382680d0a04481a0186098c809a05261c60ba866602e81540473063ac145bf0680c1a01b1f385acd2068186060dcfd693867265c19e80c01866d1201808194805d40958172e06030ca2e470cf5811819d386ca9b865cc088b47c1b3c33071b817704513b11cd901945c0b8c09307d41b930cb1ea80bc0284819670ca802e04081026a2f018a82d60d140b5862c144c32d0b87814316a05f50cfa0665e301a0305c61784b1a769c187030100b9d17298c9817100c130cc2e5405e19802fe0f4070c1ea030ade024c3030180013534822b0fc060b92802fa06cd41a020656a14b82270833d4345860b8174066970cf30ca0cc0817a067260c7865ab0d8a0510c0c0bab1f2020cc560df0309c7589a1cc36040c7052e061383f0b5065ea19890141c0c1005c80683005e6690337c2880d8060d0a044010303a704261b350e60338e09a0342811206806182632026814987182ea19980ba055011cc18eb0516fc1a0306806c7ce16b3481a061818373f5a4e19c997067a0300619b448060206520175025605cb8180c328b91c33d60460674e1b2a6e19730222d1f06cf0cc1c6e05dc1144ec473640651702e3024c1f506e4c32c7a7601780509032ce195005c0810204d45e031505ac1a2816b122b05130cb42e1e050c5a817d433e819978c0680c17185e12c69da7061c0c0402e745ca632619758304c330b9501786600bf83d01c307a80c2b780930c0c060004d4cd3012a807c3203e012c360009a99a6025500f86407c02586c00135334d36346b96809013e06481c381a017c02586c001350c8e14653380815d1a201f9109798648a6c60004d432301f9102008989804d0c0009a81e55a674b0671c094058e9c0f201130102c9c320300026a0d99809540205a65205bc004d4182906004aab66a21a293890191ecd419c706793dbe0c914044c0da0a80026a04a02cc12b0624e0c4008159d2c3245290619d2ce4e22f310d0d9820004d44344689c1b0701f0c80fb350679388e0786f27b00f2011336e30004d40940595831be01029a00f8640793c";
const WIDE_G32: &str = "0019a9a411587e0305c94017d0366a0d01032b50a5c1138419ea1a2c305c0ba0334b8679865066040bd03393063c32d586c5028860605d58f9010662b06f8184e3ac4d0e61b0206382970309c1f85a832f50cc480a0e060802e40341802f334819be14406c030685022008181d382130d9a873019c704d01a14089034030c131901340a4c38c1750ccc05d02a808e60c75828b7e0d018340363e70b59a40d030c0c1b9fad270ce4cb833d018030cda240301032900ba812b02e5c0c061945c8e19eb023033a70d95370cb9817d1f06cf0cc1c6e05dc1144ec46a0328b817181260fa837261963d501780509032ce195005c0810204d45e031505ac1a2816b0c58289865a170f02862d40bea19f40ccbc6034060b8c2f09634ed3830e06020173a2e5319302e2018261985ca80bc33005fc1e80e183d40615bc0498606030002fffffffffffffffffffffffffffffffffffffffffffffffffffffff90223ffff99bffffffffffffffffffffffffffffc0066a6904561f80c1725005f40d9a834040cad4297044e1067a868b0c1702e80cd2e19e6194198102f40ce4c18f0cb561b140a2181817563e404198ac1be06138eb1343986c0818e0a5c0c2707e16a0cbd433120283818200b900d0600bccd2066f85101b00c1a140880206074e084c366a1cc0671c134068502240d00c304c6404d02930e305d433301740aa0239831d60a2df834060d00d8f9c2d6690340c30306e7eb49c33932e0cf40600c3368900c040ca402ea04ac0b9703018651723867ac08c0ce9c3654dc32e60445a3e0d9e19838dc0bb82289d88e6c80ca2e05c604983ea0dc98658f4ec02f00a120659c32a00b81020409a8bc062a0b5834502d624560a2619685c3c0a18b502fa867d0332f180d0182e30bc258d3b4e0c38180805ce8b94c64c32eb0609866172a02f0cc017f07a03860f501856f012618180c000b10ce0255088888888888888888888888888888888888888888888888888888888888888888888888888888888888888888888890d4c1111111111111111111111111800cd4cd3012a807c3203e012c36000bca6c68e404809f086481c3f0019a86470a3299c040ae8d100fc884bcc32453630002c444444b35021011310e0134300033503cab4ce960ce381280b1d381e4022602059386406000520d987012a88081687291800cd4182906004aab66a21a293890191ecd419c706793dbe0c914044c0da0a8002890255844ac8312720c4088888903c3433a590c914a4830ce964e4e445e6443426cc100033510d11a2706c1c07c3203ecd419e4e2381e1bc9ec03c8044cdb8c0014444481b05ac831be2020534111111219019e4f0";
const WIDE_G4: &str = "26a6520855873c0609722a00b9d0361d41a0840ca3a8525c10a708466750d06c304b817280cd25c339986510cc8102e6819c93060f8659561b0a81488640c0b95633c8810661560dce060a719ac43a19986c2103078292e060a7073c29a832cea19852028270304802e480682600b99994819a7c29101b081834150214010460729c10930d8750e4c06723821d01a0a810a40d04186093192021d029261c8c14ea19870172814a8085cc8319ac141b67c1a0860d041b23e4e14d6652068230c8183727cd68a70ce4991e0ce680c1030cd344500c108194500b95021ac0b92e060861944b91386735810703394e1b0d4cb865998173a33c1b0f86611c65c0b97042a22ec88ca80ca25c0b91810cc1cea0dc930cb23c6a02e60141481964e194600b9020421021d453c060d414d60d06814d618360a0cc32ca11e19c0a4314d40b9d4339d0330de4603410c172308f8436329d94e0c17030420172744b9198c9302e440304986612e4680b9864c0173e0e680e4307350182ad9c04330c1180c7ffffffffffffffffffffffffffffffffffffffffffffffffffffffc8111ffffccdfffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff99dffffff2247ffffffffffe0ffffffff10ce0255088888888888888888888888888888888888888888888888888888888888888888888888888888888888888888888890d4c1111111111111111111111111fff94d8d1c809013e10c90387f120cd0541ca4ce4040ae51a1403f220a5e6432453631888888966a042022621c02686240f2aca674b20ce39025016394e40f201131206c06693e41b30e025510102d0e5239060a483002551b66a44342a4e4482191ecd48338e419e4e6df10c914044f1204ab089590624e4188111111207868674b219229490619d2c9c9c88bcc88684d9822443428d0a720d838888901a0cdb3520cf27223903c37939b081e402264db8c888890360b590637c4040a68222222432033c9e0020020";

// --- Codificador de referencia de T.4 / T.6, escrito a partir de las tablas ---

use super::ccitt::tables::{BLACK_CODES, EXTENDED_CODES, WHITE_CODES};

/// Código de una longitud: relleno (T.4 tabla 3 y 3b) y terminación (tabla 2).
fn t4_run(out: &mut String, mut run: usize, black: bool) {
    let codes = if black { &BLACK_CODES } else { &WHITE_CODES };
    while run >= 2560 {
        out.push_str(EXTENDED_CODES[12]);
        run -= 2560;
    }
    if run >= 1792 {
        let index = (run - 1792) / 64;
        out.push_str(EXTENDED_CODES[index]);
        run -= 1792 + 64 * index;
    } else if run >= 64 {
        out.push_str(codes[63 + run / 64]);
        run %= 64;
    }
    out.push_str(codes[run]);
}

/// Elementos de cambio de una fila de píxeles (1 es negro).
fn change_list(row: &[u8]) -> Vec<usize> {
    (0..row.len())
        .filter(|&x| row[x] != if x > 0 { row[x - 1] } else { 0 })
        .collect()
}

/// Primer cambio de `list` a la derecha de `after`, o el ancho.
fn first_after(list: &[usize], after: i64, width: usize) -> usize {
    list.iter()
        .copied()
        .find(|&x| x as i64 > after)
        .unwrap_or(width)
}

/// Una fila en dos dimensiones (T.6, 2.2): pasos, horizontales y verticales.
fn encode_2d(out: &mut String, row: &[u8], reference: &[u8]) {
    let width = row.len();
    let (changes, ref_changes) = (change_list(row), change_list(reference));
    let (mut a0, mut color) = (-1i64, 0u8);
    while a0 < width as i64 {
        let a1 = first_after(&changes, a0, width);
        let b1 = ref_changes
            .iter()
            .copied()
            .find(|&x| x as i64 > a0 && reference[x] != color)
            .unwrap_or(width);
        let b2 = first_after(&ref_changes, b1 as i64, width);
        if b2 < a1 {
            out.push_str("0001");
            a0 = b2 as i64;
        } else if a1.abs_diff(b1) <= 3 {
            out.push_str(match a1 as i64 - b1 as i64 {
                0 => "1",
                1 => "011",
                2 => "000011",
                3 => "0000011",
                -1 => "010",
                -2 => "000010",
                _ => "0000010",
            });
            a0 = a1 as i64;
            color ^= 1;
        } else {
            let a2 = first_after(&changes, a1 as i64, width);
            out.push_str("001");
            t4_run(out, a1 - a0.max(0) as usize, color == 1);
            t4_run(out, a2 - a1, color == 0);
            a0 = a2 as i64;
        }
    }
}

/// Una fila en una dimensión: carreras alternas, la primera blanca.
fn encode_1d(out: &mut String, row: &[u8]) {
    let (mut at, mut black) = (0, false);
    while at < row.len() {
        let end = (at..row.len())
            .find(|&x| (row[x] == 1) != black)
            .unwrap_or(row.len());
        t4_run(out, end - at, black);
        at = end;
        black = !black;
    }
    if row.is_empty() || row[0] == 1 && at == 0 {
        t4_run(out, 0, false);
    }
}

#[derive(Clone, Copy, Default)]
struct Layout {
    /// `K`: negativo es T.6, cero T.4 1D y positivo T.4 2D.
    k: i64,
    eol: bool,
    byte_align: bool,
    /// Ceros de relleno antes de cada `EOL` para que acabe en frontera de byte.
    fill: bool,
    /// Fin de bloque (`EOFB` o `RTC`).
    end_block: bool,
}

fn to_bytes(bits: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; bits.len().div_ceil(8)];
    for (i, c) in bits.bytes().enumerate() {
        if c == b'1' {
            bytes[i / 8] |= 0x80 >> (i % 8);
        }
    }
    bytes
}

/// Pasa el flujo a bytes, alineando donde `align` diga con ceros.
fn encode_fax(rows: &[Vec<u8>], layout: Layout) -> Vec<u8> {
    const EOL: &str = "000000000001";
    let mut bits = String::new();
    let align = |bits: &mut String| {
        while !bits.len().is_multiple_of(8) {
            bits.push('0');
        }
    };
    let mut reference = vec![0u8; rows.first().map_or(0, Vec::len)];
    for (y, row) in rows.iter().enumerate() {
        if layout.k >= 0 && layout.eol {
            if layout.fill {
                while !(bits.len() + 12).is_multiple_of(8) {
                    bits.push('0');
                }
            }
            bits.push_str(EOL);
        }
        if layout.byte_align && (layout.k < 0 || !layout.eol) {
            align(&mut bits);
        }
        let one_d = layout.k == 0 || layout.k > 0 && y as i64 % layout.k == 0;
        if layout.k > 0 {
            bits.push(if one_d { '1' } else { '0' });
        }
        if layout.k < 0 || layout.k > 0 && !one_d {
            encode_2d(&mut bits, row, &reference);
        } else {
            encode_1d(&mut bits, row);
        }
        reference.clone_from(row);
    }
    if layout.end_block {
        let times = if layout.k < 0 { 2 } else { 6 };
        for _ in 0..times {
            bits.push_str(EOL);
            if layout.k > 0 {
                bits.push('1');
            }
        }
    }
    to_bytes(&bits)
}

/// Filas de prueba: de todo un poco, con carreras de 0, ≥ 64, cambios en el
/// borde derecho y filas idénticas.
fn mixed_rows(width: usize, height: usize, seed: u64) -> Vec<Vec<u8>> {
    let mut state = seed;
    let mut next = move |bound: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((state >> 33) as usize) % bound
    };
    let sizes = [
        1, 2, 3, 6, 7, 9, 31, 63, 64, 65, 127, 128, 200, 1727, 1728, 1729, 2560, 2561,
    ];
    let mut rows: Vec<Vec<u8>> = Vec::new();
    for y in 0..height {
        let row = match (y, next(8)) {
            (0, _) | (_, 0) => {
                let (mut row, mut color) = (Vec::new(), next(2) as u8);
                while row.len() < width {
                    let size = sizes[next(sizes.len())].min(1 + next(width));
                    row.extend(std::iter::repeat_n(color, size));
                    color ^= 1;
                }
                row.truncate(width);
                row
            }
            (_, 1) => vec![0; width],
            (_, 2) => vec![1; width],
            (_, 3 | 4) => rows[y - 1].clone(),
            _ => {
                // La anterior con unos pocos píxeles cambiados, bordes incluidos.
                let mut row = rows[y - 1].clone();
                for _ in 0..1 + next(4) {
                    let at = [0, width - 1, next(width)][next(3)];
                    let end = width.min(at + 1 + next(70));
                    row[at..end].iter_mut().for_each(|b| *b ^= 1);
                }
                row
            }
        };
        rows.push(row);
    }
    rows
}

fn fax_decode(
    layout: Layout,
    width: usize,
    rows: Option<usize>,
    black_is_1: bool,
    input: &[u8],
) -> Vec<u8> {
    let mut parms = vec![("K", layout.k), ("Columns", width as i64)];
    if let Some(rows) = rows {
        parms.push(("Rows", rows as i64));
    }
    let mut chain = filter("CCITTFaxDecode", &parms);
    chain
        .parms
        .insert(b"BlackIs1".to_vec(), Obj::Bool(black_is_1));
    chain
        .parms
        .insert(b"EncodedByteAlign".to_vec(), Obj::Bool(layout.byte_align));
    chain
        .parms
        .insert(b"EndOfLine".to_vec(), Obj::Bool(layout.eol));
    decode(&[chain], input, Cap::strict(1 << 24)).unwrap()
}

const LAYOUTS: [Layout; 11] = [
    Layout {
        k: -1,
        eol: false,
        byte_align: false,
        fill: false,
        end_block: true,
    },
    Layout {
        k: -1,
        eol: false,
        byte_align: false,
        fill: false,
        end_block: false,
    },
    Layout {
        k: -1,
        eol: false,
        byte_align: true,
        fill: false,
        end_block: true,
    },
    Layout {
        k: 0,
        eol: false,
        byte_align: false,
        fill: false,
        end_block: false,
    },
    Layout {
        k: 0,
        eol: false,
        byte_align: true,
        fill: false,
        end_block: false,
    },
    Layout {
        k: 0,
        eol: true,
        byte_align: false,
        fill: false,
        end_block: true,
    },
    Layout {
        k: 0,
        eol: true,
        byte_align: false,
        fill: true,
        end_block: false,
    },
    Layout {
        k: 4,
        eol: true,
        byte_align: false,
        fill: false,
        end_block: true,
    },
    Layout {
        k: 3,
        eol: true,
        byte_align: false,
        fill: true,
        end_block: false,
    },
    Layout {
        k: 0,
        eol: true,
        byte_align: true,
        fill: true,
        end_block: true,
    },
    Layout {
        k: 2,
        eol: false,
        byte_align: true,
        fill: false,
        end_block: false,
    },
];

#[test]
fn ccitt_matches_reference_encoder() {
    for width in [1, 7, 8, 9, 64, 65, 513, 1729, 2600, 5000] {
        for (seed, layout) in LAYOUTS.into_iter().enumerate() {
            let rows = mixed_rows(width, 24, seed as u64 * 31 + width as u64);
            let input = encode_fax(&rows, layout);
            for black_is_1 in [false, true] {
                let want = packed(&rows, !black_is_1);
                for known in [Some(rows.len()), None] {
                    // Sin /Rows solo se sabe parar con el fin de bloque.
                    if known.is_none() && !layout.end_block {
                        continue;
                    }
                    let out = fax_decode(layout, width, known, black_is_1, &input);
                    let got = trimmed(out, width);
                    let stride = width.div_ceil(8);
                    let bad = (0..rows.len()).find(|&y| {
                        got.get(y * stride..(y + 1) * stride)
                            != want.get(y * stride..(y + 1) * stride)
                    });
                    assert_eq!(
                        bad,
                        None,
                        "primera fila distinta: K {} ancho {width} {known:?} BlackIs1 {black_is_1} {:?}",
                        layout.k,
                        bad.map(|y| change_list(&rows[y]))
                    );
                }
            }
        }
    }
}

#[test]
fn ccitt_zero_length_runs_cancel_in_the_reference_line() {
    // Fila 1: H(blanco 2, negro 0), H(blanco 1, negro 2), V0 → negro en 3..5.
    // Fila 2: tres V0 que copian la fila 1 solo si los cambios de la
    // referencia no cuentan la carrera de longitud cero.
    let bits = "001 0111 0000110111 001 000111 11 1  1 1 1  000000000001 000000000001";
    let bits: String = bits.split_whitespace().collect();
    let out = run(
        "CCITTFaxDecode",
        &[("K", -1), ("Columns", 8), ("Rows", 2)],
        &to_bytes(&bits),
    )
    .unwrap();
    assert_eq!(out, [0b1110_0111, 0b1110_0111]);
}

#[test]
fn ccitt_cut_and_corrupt_data_terminate() {
    let rows = mixed_rows(300, 16, 5);
    for layout in LAYOUTS {
        let input = encode_fax(&rows, layout);
        for cut in 0..input.len() {
            drop(fax_decode_lenient(layout, 300, &input[..cut]));
        }
        let mut state = 7u32;
        for _ in 0..200 {
            let mut bad = input.clone();
            for _ in 0..3 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = (state >> 8) as usize % bad.len();
                bad[at] ^= 1 << (state >> 29);
            }
            drop(fax_decode_lenient(layout, 300, &bad));
        }
    }
}

fn fax_decode_lenient(layout: Layout, width: usize, input: &[u8]) -> Result<Vec<u8>, Error> {
    let parms = [("K", layout.k), ("Columns", width as i64)];
    let mut chain = filter("CCITTFaxDecode", &parms);
    chain
        .parms
        .insert(b"EncodedByteAlign".to_vec(), Obj::Bool(layout.byte_align));
    decode(&[chain], input, Cap::strict(1 << 22))
}

#[test]
fn brotli_takes_the_flate_predictors() {
    // `brotli -q 11` de dos filas con el predictor «Up» de PNG.
    let packed = [0x8f, 0x02, 0x80, 0x02, 0x01, 0x02, 0x02, 0x01, 0x01, 0x03];
    let parms = [("Predictor", 12), ("Columns", 2)];
    assert_eq!(run("BrotliDecode", &parms, &packed).unwrap(), [1, 2, 2, 3]);
}

/// JBIG2 junta en una tira todos los símbolos de una altura: pasa del millón
/// de columnas que admite un `CCITTFaxDecode`.
#[test]
fn a_jbig2_strip_can_be_wider_than_a_fax() {
    // Modo horizontal: blanco 0, negro 600 × 2560 + 0, y `V0` hasta el final.
    let codes = format!(
        "001{}{}{}1",
        "00110101",
        "000000011111".repeat(600),
        "0000110111"
    );
    let bytes: Vec<u8> = codes
        .as_bytes()
        .chunks(8)
        .map(|c| (0..8).fold(0, |b, i| b << 1 | u8::from(c.get(i) == Some(&b'1'))))
        .collect();
    let black = 600 * 2560;
    let (out, used) = super::ccitt::decode_mmr(&bytes, black + 80, 1).unwrap();
    assert_eq!(used, bytes.len());
    assert!(out[..black / 8].iter().all(|&b| b == 0xff));
    assert_eq!(out[black / 8..], [0; 10]);
}
