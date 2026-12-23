//! Flujos construidos por un codificador mínimo: ondícula 5/3, una capa, un
//! recinto por resolución, con teselas y transformada de color.

use super::block::tests::{encode, samples};
use super::block::{BandKind, Segment};
use super::{Decoded, Error};

/// Coeficientes de una señal cuya primera muestra está en `origin` (F.4).
/// La imagen entera.
pub(super) fn decode(data: &[u8]) -> Result<Decoded, Error> {
    super::decode(data, None)
}

fn forward(x: &mut [i32], origin: usize) {
    let len = x.len();
    if len == 1 {
        if origin % 2 == 1 {
            x[0] *= 2;
        }
        return;
    }
    let source = x.to_vec();
    let at = |i: isize| {
        let period = 2 * (len as isize - 1);
        let m = i.rem_euclid(period);
        source[m.min(period - m) as usize]
    };
    let odd = |i: isize| (i + origin as isize) & 1 == 1;
    let high = |i: isize| at(i) - ((at(i - 1) + at(i + 1)) >> 1);
    for (i, out) in x.iter_mut().enumerate() {
        let i = i as isize;
        *out = if odd(i) {
            high(i)
        } else {
            at(i) + ((high(i - 1) + high(i + 1) + 2) >> 2)
        };
    }
}

type Rect = [usize; 4];

fn half(r: Rect) -> Rect {
    r.map(|v| v.div_ceil(2))
}

/// Un nivel: transforma `data` (el rectángulo `r`) y devuelve LL, HL, LH, HH.
fn split(data: &mut [i32], r: Rect) -> [(Rect, Vec<i32>); 4] {
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    for x in 0..w {
        let mut column: Vec<i32> = (0..h).map(|y| data[y * w + x]).collect();
        forward(&mut column, r[1]);
        (0..h).for_each(|y| data[y * w + x] = column[y]);
    }
    for row in data.chunks_exact_mut(w) {
        forward(row, r[0]);
    }
    [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(ox, oy)| {
        let rect = [
            (r[0] + 1 - ox) / 2,
            (r[1] + 1 - oy) / 2,
            (r[2] + 1 - ox) / 2,
            (r[3] + 1 - oy) / 2,
        ];
        let mut out = Vec::new();
        for y in rect[1]..rect[3] {
            for x in rect[0]..rect[2] {
                out.push(data[(2 * y + oy - r[1]) * w + 2 * x + ox - r[0]]);
            }
        }
        (rect, out)
    })
}

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    used: u32,
    room: u32,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            if self.used == self.room {
                self.room = if self.out.last() == Some(&0xFF) { 7 } else { 8 };
                self.out.push(0);
                self.used = 0;
            }
            self.used += 1;
            *self.out.last_mut().unwrap() |= (((value >> i) & 1) as u8) << (self.room - self.used);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.out.last() == Some(&0xFF) {
            self.out.push(0);
        }
        self.out
    }
}

fn put_passes(bits: &mut Bits, n: u32) {
    match n {
        1 => bits.put(0, 1),
        2 => bits.put(2, 2),
        3..=5 => bits.put(0b1100 | (n - 3), 4),
        6..=36 => bits.put((0b1111 << 5) | (n - 6), 9),
        _ => bits.put((0x1FF << 7) | (n - 37), 16),
    }
}

/// Lo que un bloque pone en la cabecera y en el cuerpo del paquete.
fn put_block(bits: &mut Bits, body: &mut Vec<u8>, coded: Option<(u32, Vec<Segment>)>, mb: u32) {
    let Some((planes, segments)) = coded else {
        bits.put(0, 1);
        return;
    };
    bits.put(1, 1);
    bits.put(0, mb - planes);
    bits.put(1, 1);
    put_passes(bits, segments.iter().map(|s| s.passes).sum());
    let needed = segments
        .iter()
        .map(|s| {
            let size = usize::BITS - s.data.len().leading_zeros();
            size.saturating_sub(s.passes.ilog2())
        })
        .max()
        .unwrap();
    let length_bits = needed.max(3);
    for _ in 3..length_bits {
        bits.put(1, 1);
    }
    bits.put(0, 1);
    for s in &segments {
        bits.put(s.data.len() as u32, length_bits + s.passes.ilog2());
        body.extend_from_slice(&s.data);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Setup {
    pub(crate) size: (usize, usize),
    pub(crate) tile: usize,
    pub(crate) levels: usize,
    pub(crate) components: usize,
    pub(crate) colour: bool,
    pub(crate) modes: u8,
    /// 0 LRCP, 4 CPRL.
    pub(crate) order: u8,
    /// Marcadores `SOP` y `EPH` alrededor de cada cabecera.
    pub(crate) marked: bool,
    /// Cabeceras de paquete: 0 con los datos, 1 en `PPT`, 2 en `PPM`.
    pub(crate) packed: u8,
    /// Desplazamiento de la región de interés.
    pub(crate) roi: u8,
    /// Un `POC`: la resolución 0 en LRCP y el resto en CPRL.
    pub(crate) changes: bool,
    /// Esquina de la imagen y de la primera tesela en la rejilla.
    pub(crate) origin: (usize, usize),
    pub(crate) tile_origin: (usize, usize),
    /// Submuestreo de los componentes que siguen al primero.
    pub(crate) sub: (usize, usize),
    pub(crate) signed: bool,
    /// Cuantización derivada: solo se escribe el paso de `LL`.
    pub(crate) derived: bool,
}

const MB: u32 = 14;

/// Las sub-bandas de un componente de una tesela, por resolución.
fn bands(mut data: Vec<i32>, mut r: Rect, levels: usize) -> Vec<Vec<(BandKind, Rect, Vec<i32>)>> {
    let mut out = Vec::new();
    for _ in 0..levels {
        let [ll, hl, lh, hh] = split(&mut data, r);
        out.push(vec![
            (BandKind::Hl, hl.0, hl.1),
            (BandKind::Lh, lh.0, lh.1),
            (BandKind::Hh, hh.0, hh.1),
        ]);
        r = half(r);
        data = ll.1;
    }
    out.push(vec![(BandKind::Ll, r, data)]);
    out.reverse();
    out
}

/// Cabecera y datos de un paquete.
fn packet(
    setup: &Setup,
    bands: &[(BandKind, Rect, Vec<i32>)],
    resolution: usize,
) -> (Vec<u8>, Vec<u8>) {
    // Derivada, cada resolución por encima de la primera tiene un plano menos.
    let mb = if setup.derived {
        MB + 1 - resolution.max(1) as u32
    } else {
        MB
    };
    let mut bits = Bits::default();
    let mut body = Vec::new();
    bits.put(1, 1);
    for (kind, r, values) in bands {
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        if values.is_empty() {
            continue;
        }
        // Un solo bloque: la sub-banda cabe en una celda de 64.
        assert!(r[0] / 64 == (r[2] - 1) / 64 && r[1] / 64 == (r[3] - 1) / 64);
        // Una de cada tres muestras es la región de interés (anexo H).
        let values: Vec<i32> = values
            .iter()
            .enumerate()
            .map(|(i, &v)| if i % 3 == 0 { v << setup.roi } else { v })
            .collect();
        let coded = values
            .iter()
            .any(|&v| v != 0)
            .then(|| encode(&values, (w, h), *kind, setup.modes));
        put_block(&mut bits, &mut body, coded, mb + u32::from(setup.roi));
    }
    let mut header = bits.finish();
    if setup.marked {
        header.extend([0xFF, 0x92]);
    }
    (header, body)
}

/// Cabeceras aparte (vacío si van con los datos) y datos de una tesela.
fn tile_data(setup: &Setup, image: &[Vec<i32>], rect: Rect) -> (Vec<u8>, Vec<u8>) {
    let mut planes: Vec<Vec<i32>> = image
        .iter()
        .enumerate()
        .map(|(c, plane)| {
            let whole = component_rect(image_rect(setup), step(setup, c));
            let part = component_rect(rect, step(setup, c));
            let width = whole[2] - whole[0];
            (part[1]..part[3])
                .flat_map(|y| {
                    let row = (y - whole[1]) * width;
                    plane[row + part[0] - whole[0]..row + part[2] - whole[0]].to_vec()
                })
                .map(|v| v - 128)
                .collect()
        })
        .collect();
    if setup.colour {
        let [r, g, b, ..] = planes.as_mut_slice() else {
            panic!("faltan componentes");
        };
        for ((r, g), b) in r.iter_mut().zip(g).zip(b) {
            let y = (*r + 2 * *g + *b) >> 2;
            (*r, *g, *b) = (y, *b - *g, *r - *g);
        }
    }
    let split: Vec<_> = planes
        .into_iter()
        .enumerate()
        .map(|(c, p)| bands(p, component_rect(rect, step(setup, c)), setup.levels))
        .collect();
    let mut order: Vec<(usize, usize)> = (0..=setup.levels)
        .flat_map(|r| (0..setup.components).map(move |c| (r, c)))
        .collect();
    if setup.order == 4 {
        order.sort_by_key(|&(r, c)| (c, r));
    }
    if setup.changes {
        order.sort_by_key(|&(r, c)| if r == 0 { (0, 0, c) } else { (1, c, r) });
    }
    // Una resolución sin muestras no tiene recintos ni paquetes (B.6).
    order.retain(|&(r, c)| {
        let whole = component_rect(rect, step(setup, c));
        let low = (0..setup.levels - r).fold(whole, |rect, _| half(rect));
        low[2] > low[0] && low[3] > low[1]
    });
    let (mut headers, mut data) = (Vec::new(), Vec::new());
    for (number, (r, c)) in order.into_iter().enumerate() {
        let (header, body) = packet(setup, &split[c][r], r);
        if setup.marked {
            data.extend([0xFF, 0x91, 0, 4, 0, number as u8]);
        }
        if setup.packed == 0 {
            data.extend(header);
        } else {
            headers.extend(header);
        }
        data.extend(body);
    }
    (headers, data)
}

fn marker(out: &mut Vec<u8>, code: u16, body: &[u8]) {
    out.extend(code.to_be_bytes());
    out.extend((body.len() as u16 + 2).to_be_bytes());
    out.extend(body);
}

pub(crate) fn codestream(setup: &Setup, image: &[Vec<i32>]) -> Vec<u8> {
    let [x0, y0, x1, y1] = image_rect(setup);
    let (tx0, ty0) = setup.tile_origin;
    let mut out = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [x1, y1, x0, y0, setup.tile, setup.tile, tx0, ty0] {
        siz.extend((v as u32).to_be_bytes());
    }
    siz.extend((setup.components as u16).to_be_bytes());
    for c in 0..setup.components {
        let (dx, dy) = step(setup, c);
        siz.extend([7 | u8::from(setup.signed) << 7, dx as u8, dy as u8]);
    }
    marker(&mut out, 0xFF51, &siz);
    let flags = if setup.marked { 6 } else { 0 };
    let cod = [flags, setup.order, 0, 1, u8::from(setup.colour)];
    let style = [setup.levels as u8, 4, 4, setup.modes, 1];
    marker(&mut out, 0xFF52, &[cod, style].concat());
    let top = ((MB - 1) as u8) << 3;
    let mut qcd = vec![0x40];
    if setup.derived {
        qcd = vec![0x41, top, 0];
    } else {
        qcd.extend(std::iter::repeat_n(top, 1 + 3 * setup.levels));
    }
    marker(&mut out, 0xFF5C, &qcd);
    if setup.roi > 0 {
        for c in 0..setup.components {
            marker(&mut out, 0xFF5E, &[c as u8, 0, setup.roi]);
        }
    }
    if setup.changes {
        let all = setup.components as u8;
        let first = [0, 0, 0, 1, 1, all, 0];
        let rest = [1, 0, 0, 1, setup.levels as u8 + 1, all, 4];
        marker(&mut out, 0xFF5F, &[first, rest].concat());
    }
    let across = (x1 - tx0).div_ceil(setup.tile);
    let mut parts = Vec::new();
    let mut packed_main = vec![0u8];
    for index in 0..across * (y1 - ty0).div_ceil(setup.tile) {
        let x = tx0 + index % across * setup.tile;
        let y = ty0 + index / across * setup.tile;
        let rect = [
            x.max(x0),
            y.max(y0),
            (x + setup.tile).min(x1),
            (y + setup.tile).min(y1),
        ];
        let (headers, data) = tile_data(setup, image, rect);
        let mut extra = Vec::new();
        if setup.packed == 1 {
            marker(&mut extra, 0xFF61, &[&[0], headers.as_slice()].concat());
        } else if setup.packed == 2 {
            packed_main.extend((headers.len() as u32).to_be_bytes());
            packed_main.extend(headers);
        }
        let mut sot = (index as u16).to_be_bytes().to_vec();
        sot.extend(((data.len() + extra.len()) as u32 + 14).to_be_bytes());
        sot.extend([0, 1]);
        marker(&mut parts, 0xFF90, &sot);
        parts.extend(extra);
        parts.extend([0xFF, 0x93]);
        parts.extend(data);
    }
    if setup.packed == 2 {
        marker(&mut out, 0xFF60, &packed_main);
    }
    out.extend(parts);
    out.extend([0xFF, 0xD9]);
    out
}

fn picture(setup: &Setup) -> Vec<Vec<i32>> {
    (0..setup.components)
        .map(|c| {
            let [x0, y0, x1, y1] = component_rect(image_rect(setup), step(setup, c));
            let (width, height) = (x1 - x0, y1 - y0);
            let noise = samples(width * height, 9 + c as u32);
            noise
                .iter()
                .enumerate()
                .map(|(i, &v)| (((i % width) * 5 + c * 40) as i32 + v / 8).rem_euclid(256))
                .collect()
        })
        .collect()
}

pub(crate) const BASE: Setup = Setup {
    size: (37, 29),
    tile: 64,
    levels: 3,
    components: 3,
    colour: true,
    modes: 0,
    order: 0,
    marked: false,
    packed: 0,
    roi: 0,
    changes: false,
    origin: (0, 0),
    tile_origin: (0, 0),
    sub: (1, 1),
    signed: false,
    derived: false,
};

/// Submuestreo del componente `c`.
fn step(setup: &Setup, c: usize) -> (usize, usize) {
    if c == 0 { (1, 1) } else { setup.sub }
}

fn component_rect(r: Rect, (dx, dy): (usize, usize)) -> Rect {
    [
        r[0].div_ceil(dx),
        r[1].div_ceil(dy),
        r[2].div_ceil(dx),
        r[3].div_ceil(dy),
    ]
}

fn image_rect(setup: &Setup) -> Rect {
    let (x, y) = setup.origin;
    [x, y, x + setup.size.0, y + setup.size.1]
}

/// Teselas, progresiones, modos y tamaños degenerados.
fn shapes() -> Vec<Setup> {
    vec![
        BASE,
        Setup { tile: 13, ..BASE },
        Setup {
            order: 4,
            modes: 0x3F,
            ..BASE
        },
        Setup {
            levels: 0,
            components: 1,
            colour: false,
            ..BASE
        },
        Setup {
            size: (1, 1),
            levels: 2,
            ..BASE
        },
        Setup {
            size: (64, 3),
            levels: 5,
            components: 2,
            colour: false,
            ..BASE
        },
    ]
}

/// Marcadores opcionales, rejillas desplazadas y cuantización.
fn extras() -> Vec<Setup> {
    vec![
        Setup {
            marked: true,
            tile: 20,
            ..BASE
        },
        Setup {
            packed: 1,
            marked: true,
            tile: 20,
            ..BASE
        },
        Setup {
            packed: 2,
            tile: 13,
            ..BASE
        },
        Setup { roi: 12, ..BASE },
        Setup {
            changes: true,
            tile: 20,
            ..BASE
        },
        Setup {
            sub: (2, 2),
            colour: false,
            tile: 16,
            ..BASE
        },
        Setup {
            sub: (3, 2),
            colour: false,
            origin: (7, 5),
            tile_origin: (2, 3),
            tile: 16,
            ..BASE
        },
        Setup {
            origin: (33, 71),
            tile_origin: (30, 60),
            tile: 17,
            ..BASE
        },
        Setup {
            signed: true,
            ..BASE
        },
        Setup {
            derived: true,
            levels: 4,
            ..BASE
        },
    ]
}

#[test]
fn lossless_streams_round_trip() {
    for (case, setup) in shapes().iter().chain(&extras()).enumerate() {
        let image = picture(setup);
        let got = decode(&codestream(setup, &image)).unwrap();
        assert_eq!((got.width, got.height), setup.size);
        for (plane, want) in got.components.iter().zip(&image) {
            let got: Vec<i32> = plane.data.words().into_iter().map(i32::from).collect();
            let wrong: Vec<(usize, usize)> = (0..want.len())
                .filter(|&i| got[i] != want[i])
                .map(|i| (i % setup.size.0, i / setup.size.0))
                .collect();
            assert!(
                wrong.is_empty(),
                "caso {case}: {} distintos, {:?}",
                wrong.len(),
                &wrong[..1]
            );
        }
    }
}

#[test]
fn jp2_boxes_wrap_the_codestream() {
    let image = picture(&BASE);
    let stream = codestream(&BASE, &image);
    let mut file = vec![0, 0, 0, 12];
    file.extend(b"jP  \r\n\x87\n");
    file.extend([0, 0, 0, 23]);
    file.extend(b"jp2h");
    file.extend([0, 0, 0, 15]);
    file.extend(b"colr\x01\0\0\0\0\0\x10");
    file.extend([0, 0, 0, 0]);
    file.extend(b"jp2c");
    file.extend(&stream);
    let got = decode(&file).unwrap();
    assert_eq!(got.header.colour, Some(super::ColourSpec::Enumerated(16)));
    assert_eq!(got.components.len(), 3);
}

/// Cortado o con bytes cambiados: se dibuja lo que se pueda, sin pánicos.
#[test]
fn damaged_streams_never_panic() {
    let setup = Setup {
        tile: 16,
        modes: 0x3F,
        ..BASE
    };
    let stream = codestream(&setup, &picture(&setup));
    for cut in (0..stream.len()).step_by(37) {
        if let Ok(got) = decode(&stream[..cut]) {
            assert_eq!(got.width, 37);
        }
    }
    let half = decode(&stream[..stream.len() / 2]).unwrap();
    assert_eq!(half.components.len(), 3);
    let mut state = 12345u32;
    for _ in 0..3000 {
        let mut broken = stream.clone();
        for _ in 0..3 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = (state >> 7) as usize % broken.len();
            // Casi siempre en las cabeceras, que es donde está el peligro.
            let at = if state & 1 == 0 { at % 120 } else { at };
            broken[at] = (state >> 24) as u8;
        }
        if let Ok(got) = decode(&broken) {
            assert_eq!(got.components.is_empty(), got.width == 0);
        }
    }
}

#[test]
fn absurd_sizes_are_refused() {
    let mut stream = codestream(&BASE, &picture(&BASE));
    // Xsiz e Ysiz de 4 000 millones.
    stream[8..16].copy_from_slice(&[0xEE; 8]);
    assert!(decode(&stream).is_err());
    assert!(decode(b"\xFF\x4F").is_err());
    assert!(decode(b"no es un JPEG 2000").is_err());
}

/// Sin cuerpo tras la cabecera no hay coeficientes: gris medio, no lo que
/// saldría de decodificar unos.
#[test]
fn a_cut_packet_adds_nothing() {
    let setup = Setup {
        levels: 0,
        components: 1,
        colour: false,
        ..BASE
    };
    let stream = codestream(&setup, &picture(&setup));
    let body = stream.windows(2).position(|w| w == [0xFF, 0x93]).unwrap() + 2;
    // Con las cabeceras aparte se sabe cuánto ocupan.
    let aside = Setup { packed: 1, ..setup };
    let image = picture(&setup);
    let (header, _) = tile_data(&aside, &image, image_rect(&setup));
    let got = decode(&stream[..body + header.len()]).unwrap();
    assert!(got.components[0].data.words().iter().all(|&v| v == 128));
}

mod hostile;
