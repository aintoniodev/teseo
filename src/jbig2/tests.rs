//! Flujos mínimos escritos a mano y un codificador MQ para ida y vuelta.

use super::bitmap::{Bitmap, Budget};
use super::generic;
use super::huffman::{Bits, Table};
use super::mq::{Context, Integer, Mq};
use super::{decode, segments};

/// Bits de mayor a menor peso, a partir de `0` y `1`; lo demás se ignora.
fn bits(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| matches!(b, b'0' | b'1')).collect();
    digits
        .chunks(8)
        .map(|byte| (0..8).fold(0, |v, i| (v << 1) | u8::from(byte.get(i) == Some(&b'1'))))
        .collect()
}

fn segment(number: u8, kind: u8, referred: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, 0, number, kind, (referred.len() as u8) << 5];
    out.extend_from_slice(referred);
    out.push(1);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn page_info(width: u32, height: u32) -> Vec<u8> {
    let mut data = words(&[width, height, 0, 0]);
    data.extend_from_slice(&[0, 0, 0]);
    segment(1, 48, &[], &data)
}

fn region_info(width: u32, height: u32) -> Vec<u8> {
    let mut data = words(&[width, height, 0, 0]);
    data.push(0);
    data
}

/// Dos filas de 8 en MMR: la primera blanca y la segunda negra.
fn mmr_page() -> Vec<u8> {
    let mut region = region_info(8, 2);
    region.push(1);
    region.extend(bits("1  001 00110101 000101"));
    let mut out = page_info(8, 2);
    out.extend(segment(2, 39, &[], &region));
    out
}

/// Un diccionario Huffman con un símbolo de 8×2: una fila negra y otra blanca.
fn dictionary() -> Vec<u8> {
    let mut data = vec![0, 1];
    data.extend(words(&[1, 1]));
    // Altura 2 (B.4), anchura 8 (B.2), fuera de banda y mapa sin comprimir (B.1).
    let mut body = bits("10  1110 101  111111  0 0000");
    body.extend_from_slice(&[0xff, 0x00]);
    // Ninguno de los heredados y uno nuevo (B.1).
    body.extend(bits("0 0000  0 0001"));
    data.extend(body);
    segment(1, 0, &[], &data)
}

/// Una región de texto Huffman que pone ese símbolo arriba a la izquierda.
fn text_page() -> Vec<u8> {
    let mut data = region_info(16, 4);
    // Huffman, esquina superior izquierda, tablas B.6, B.8 y B.11.
    data.extend_from_slice(&[0, 0x11, 0, 0]);
    data.extend(words(&[1]));
    let mut runs = vec!["0000"; 35];
    runs[1] = "0001";
    // Longitudes de los códigos, la del único símbolo y el relleno del byte.
    let mut head = runs.concat();
    head.push('0');
    while !head.len().is_multiple_of(8) {
        head.push('0');
    }
    // STRIPT, DT, FS = 0, símbolo 0 y fin de tira.
    head.push_str("0  0  00 0000000  0  01");
    data.extend(bits(&head));
    let mut out = page_info(16, 4);
    out.extend(segment(2, 6, &[1], &data));
    out
}

#[test]
fn mmr_region_comes_out_inverted() {
    assert_eq!(decode(&mmr_page(), &[], 100).unwrap(), [0xff, 0x00]);
}

#[test]
fn text_uses_symbols_from_the_globals() {
    let out = decode(&text_page(), &dictionary(), 100).unwrap();
    assert_eq!(out, [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
}

/// El primer diccionario está cortado: sin él, el símbolo 0 del texto sería
/// el del segundo, que es otro. No se dibuja texto.
#[test]
fn a_broken_dictionary_leaves_no_text_instead_of_another() {
    let mut cut = vec![0, 1];
    cut.extend(words(&[2, 2]));
    cut.extend(bits("10  1110 101"));
    let mut text = text_page();
    let at = text
        .windows(3)
        .position(|w| w == [6, 0x20, 1])
        .expect("cabecera del texto");
    text.splice(at + 1..at + 3, [0x40, 3, 1]);
    let globals = [segment(3, 0, &[], &cut), dictionary()].concat();
    let whole = decode(&text_page(), &dictionary(), 100).unwrap();
    assert_ne!(whole, [0xff; 8]);
    // Sin nada que dibujar, el error es el del diccionario cortado.
    assert!(decode(&text, &globals, 100).is_err());
}

#[test]
fn a_file_header_in_front_is_tolerated() {
    let mut file = vec![
        0x97, 0x4a, 0x42, 0x32, 0x0d, 0x0a, 0x1a, 0x0a, 1, 0, 0, 0, 1,
    ];
    file.extend(mmr_page());
    assert_eq!(decode(&file, &[], 100).unwrap(), [0xff, 0x00]);
    assert_eq!(segments::parse(&file).len(), 2);
}

#[test]
fn a_cut_stream_keeps_the_page_and_nothing_is_an_error() {
    let mut cut = mmr_page();
    cut.extend(segment(3, 6, &[9], &[0; 4]));
    cut.truncate(cut.len() - 2);
    assert_eq!(decode(&cut, &[], 100).unwrap(), [0xff, 0x00]);
    assert!(decode(&[], &[], 100).is_err());
    assert!(decode(b"hola", &[], 100).is_err());
}

#[test]
fn enormous_sizes_are_refused_before_reserving() {
    let huge = page_info(u32::MAX - 1, u32::MAX - 1);
    assert!(decode(&huge, &[], usize::MAX / 2).is_err());
    let mut page = page_info(8, 2);
    page.extend(segment(2, 39, &[], &{
        let mut region = region_info(1 << 30, 1 << 30);
        region.push(1);
        region
    }));
    // La región no cabe: queda la página, vacía, y por tanto el error.
    assert!(decode(&page, &[], 1 << 40).is_err());
}

#[test]
fn damaged_streams_never_panic() {
    let samples = [mmr_page(), [dictionary(), text_page()].concat()];
    let mut state = 3u32;
    for round in 0..4000 {
        let mut broken = samples[round % 2].clone();
        for _ in 0..1 + round % 5 {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let at = (state >> 8) as usize % broken.len();
            broken[at] ^= (state >> 24) as u8;
        }
        broken.truncate(broken.len() - round % 7);
        drop(decode(&broken, &[], 1 << 16));
    }
}

#[test]
fn standard_huffman_tables() {
    let value = |table: u8, text: &str| {
        let data = bits(text);
        Table::standard(table)
            .unwrap()
            .decode(&mut Bits::new(&data))
            .unwrap()
    };
    assert_eq!(value(1, "10 00000001"), Some(17));
    assert_eq!(value(2, "111111"), None);
    assert_eq!(
        value(3, "11111111 00000000000000000000000000000001"),
        Some(-258)
    );
    assert_eq!(value(14, "101"), Some(-1));
    assert_eq!(
        value(15, "1111111 00000000000000000000000000000010"),
        Some(27)
    );
    for number in 1..=15 {
        assert!(Table::standard(number).is_ok());
    }
    assert!(Table::standard(16).is_err());
}

#[test]
fn custom_huffman_table() {
    // Tramos de 0 a 4 y de 4 a 8, con fuera de banda; prefijos de 2 bits.
    let mut data = vec![0b0001_0011];
    data.extend(words(&[0, 8]));
    data.extend(bits("01 10  10 10  00  11  11"));
    let table = Table::parse(&data).unwrap();
    let body = bits("0 11  10 01  111  110 00000000000000000000000000000000");
    let mut reader = Bits::new(&body);
    let got: Vec<_> = (0..4).map(|_| table.decode(&mut reader).unwrap()).collect();
    assert_eq!(got, [Some(3), Some(5), None, Some(8)]);
}

/// El codificador de E.2, solo para las pruebas.
struct Encoder {
    out: Vec<u8>,
    a: u32,
    c: u32,
    ct: u32,
}

/// La tabla E.1, repetida aquí para que el codificador no dependa del
/// decodificador.
const QE: [u16; 47] = [
    0x5601, 0x3401, 0x1801, 0x0ac1, 0x0521, 0x0221, 0x5601, 0x5401, 0x4801, 0x3801, 0x3001, 0x2401,
    0x1c01, 0x1601, 0x5601, 0x5401, 0x5101, 0x4801, 0x3801, 0x3401, 0x3001, 0x2801, 0x2401, 0x2201,
    0x1c01, 0x1801, 0x1601, 0x1401, 0x1201, 0x1101, 0x0ac1, 0x09c1, 0x08a1, 0x0521, 0x0441, 0x02a1,
    0x0221, 0x0141, 0x0111, 0x0085, 0x0049, 0x0025, 0x0015, 0x0009, 0x0005, 0x0001, 0x5601,
];
const NMPS: [u8; 47] = [
    1, 2, 3, 4, 5, 38, 7, 8, 9, 10, 11, 12, 13, 29, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
    27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 45, 46,
];
const NLPS: [u8; 47] = [
    1, 6, 9, 12, 29, 33, 6, 14, 14, 14, 17, 18, 20, 21, 14, 14, 15, 16, 17, 18, 19, 19, 20, 21, 22,
    23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 46,
];

impl Encoder {
    fn new() -> Self {
        Self {
            out: vec![0],
            a: 0x8000,
            c: 0,
            ct: 12,
        }
    }

    fn bit(&mut self, context: &mut Context, bit: u8) {
        let (state, mps) = (usize::from(*context >> 1), *context & 1);
        let qe = u32::from(QE[state]);
        self.a -= qe;
        if bit == mps {
            if self.a & 0x8000 != 0 {
                self.c += qe;
                return;
            }
            if self.a < qe {
                self.a = qe;
            } else {
                self.c += qe;
            }
            *context = NMPS[state] << 1 | mps;
        } else {
            if self.a < qe {
                self.c += qe;
            } else {
                self.a = qe;
            }
            let switch = u8::from(matches!(state, 0 | 6 | 14));
            *context = NLPS[state] << 1 | (mps ^ switch);
        }
        while self.a & 0x8000 == 0 {
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.ct == 0 {
                self.byte_out();
            }
        }
    }

    fn byte_out(&mut self) {
        let last = self.out.len() - 1;
        if self.out[last] != 0xff && self.c >= 0x800_0000 {
            self.out[last] += 1;
            if self.out[last] == 0xff {
                self.c &= 0x7ff_ffff;
            }
        }
        let (shift, ct) = if self.out[self.out.len() - 1] == 0xff {
            (20, 7)
        } else {
            (19, 8)
        };
        self.out.push((self.c >> shift) as u8);
        self.c &= (1 << shift) - 1;
        self.ct = ct;
    }

    fn finish(mut self) -> Vec<u8> {
        let top = self.c + self.a;
        self.c |= 0xffff;
        if self.c >= top {
            self.c -= 0x8000;
        }
        for _ in 0..2 {
            self.c <<= self.ct;
            self.byte_out();
        }
        self.out.extend_from_slice(&[0xff, 0xac]);
        self.out.split_off(1)
    }
}

fn pseudo_random(len: usize, bias: u32) -> Vec<u8> {
    let mut state = 11u32;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            u8::from((state >> 16).is_multiple_of(bias))
        })
        .collect()
}

#[test]
fn arithmetic_bits_round_trip() {
    for bias in [2, 7, 300] {
        let wanted = pseudo_random(20_000, bias);
        let mut encoder = Encoder::new();
        let mut contexts = [0; 4];
        for (i, &bit) in wanted.iter().enumerate() {
            encoder.bit(&mut contexts[i % 4], bit);
        }
        let data = encoder.finish();
        let mut mq = Mq::new(&data);
        let mut contexts = [0; 4];
        let got: Vec<u8> = (0..wanted.len())
            .map(|i| mq.bit(&mut contexts[i % 4]))
            .collect();
        assert!(got == wanted, "sesgo {bias}");
    }
}

#[test]
fn integers_and_out_of_band() {
    // S = 0, prefijo 0 y el 3; S = 1, prefijo 0 y el 0: fuera de banda.
    let mut encoder = Encoder::new();
    let mut contexts = [0; 512];
    let mut previous = 1usize;
    for (i, &bit) in [0, 0, 1, 1, 1, 0, 0, 0].iter().enumerate() {
        if i == 4 {
            previous = 1;
        }
        encoder.bit(&mut contexts[previous], bit);
        previous = (previous << 1) | usize::from(bit);
    }
    let data = encoder.finish();
    let (mut mq, mut integer) = (Mq::new(&data), Integer::default());
    assert_eq!(integer.decode(&mut mq), Some(3));
    assert_eq!(integer.decode(&mut mq), None);
}

/// La ventana seguida de los adaptativos en su sitio y el camino píxel a píxel
/// han de dar lo mismo.
#[test]
fn both_template_paths_agree() {
    let data: Vec<u8> = pseudo_random(4000, 2)
        .chunks(8)
        .map(|c| c.iter().fold(0, |v, &b| (v << 1) | b))
        .collect();
    let (width, height) = (37, 23);
    let mut budget = Budget::new();
    let none = Bitmap::new(width, height, 0, &mut budget).unwrap();
    for template in 0..4 {
        for typical in [false, true] {
            let mut run = |skip: Option<&Bitmap>| {
                let params = generic::Params {
                    width,
                    height,
                    template,
                    typical,
                    adaptive: generic::nominal(template),
                    skip,
                };
                let mut contexts = vec![0; generic::CONTEXTS];
                generic::decode(&mut Mq::new(&data), &mut contexts, &params, &mut budget).unwrap()
            };
            assert_eq!(
                run(None),
                run(Some(&none)),
                "plantilla {template} {typical}"
            );
        }
    }
}
