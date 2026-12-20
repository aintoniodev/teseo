use super::*;

/// Escritor de bits con el relleno `00` tras `FF`.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    pending: u32,
    count: u32,
}

impl Bits {
    fn put(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            self.pending = self.pending << 1 | (value >> i & 1);
            self.count += 1;
            if self.count == 8 {
                let byte = self.pending as u8;
                self.out.push(byte);
                if byte == 0xFF {
                    self.out.push(0);
                }
                (self.pending, self.count) = (0, 0);
            }
        }
    }

    fn flush(&mut self) {
        while self.count != 0 {
            self.put(1, 1);
        }
    }
}

struct Picture {
    width: usize,
    height: usize,
    /// Identificador y submuestreo de cada componente.
    components: Vec<(u8, usize, usize)>,
    restart: usize,
    adobe: Option<u8>,
    /// Un barrido por componente en vez de uno entrelazado.
    separate: bool,
}

impl Default for Picture {
    fn default() -> Self {
        Picture {
            width: 8,
            height: 8,
            components: vec![(1, 1, 1)],
            restart: 0,
            adobe: None,
            separate: false,
        }
    }
}

fn marker(out: &mut Vec<u8>, kind: u8, body: &[u8]) {
    out.extend([0xFF, kind]);
    out.extend((body.len() as u16 + 2).to_be_bytes());
    out.extend(body);
}

/// Categoría y bits extra de un valor.
fn magnitude(value: i32) -> (u32, u32) {
    let size = 32 - value.unsigned_abs().leading_zeros();
    let bits = if value < 0 {
        value - 1 + (1 << size)
    } else {
        value
    };
    (size, bits as u32)
}

impl Picture {
    /// Codifica bloques lisos: `value(componente, x, y)` da la muestra del
    /// bloque `(x, y)` de ese componente.
    fn encode(&self, value: impl Fn(usize, usize, usize) -> u8) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        if let Some(kind) = self.adobe {
            marker(
                &mut out,
                0xEE,
                &[b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, kind],
            );
        }
        let mut quant = vec![0u8];
        quant.extend([1u8; 64]);
        marker(&mut out, 0xDB, &quant);
        // DC: categorías 0..=11 con 4 bits. AC: solo el fin de bloque, 1 bit.
        let mut dc = vec![0x00, 0, 0, 0, 12];
        dc.extend([0u8; 12]);
        dc.extend(0..12u8);
        marker(&mut out, 0xC4, &dc);
        let mut ac = vec![0x10, 1];
        ac.extend([0u8; 15]);
        ac.push(0);
        marker(&mut out, 0xC4, &ac);
        if self.restart != 0 {
            marker(&mut out, 0xDD, &(self.restart as u16).to_be_bytes());
        }
        let mut frame = vec![8];
        frame.extend((self.height as u16).to_be_bytes());
        frame.extend((self.width as u16).to_be_bytes());
        frame.push(self.components.len() as u8);
        for &(id, h, v) in &self.components {
            frame.extend([id, (h << 4 | v) as u8, 0]);
        }
        marker(&mut out, 0xC0, &frame);
        let all: Vec<usize> = (0..self.components.len()).collect();
        if self.separate {
            for part in all {
                self.scan(&mut out, &[part], &value);
            }
        } else {
            self.scan(&mut out, &all, &value);
        }
        out.extend([0xFF, 0xD9]);
        out
    }

    fn scan(&self, out: &mut Vec<u8>, parts: &[usize], value: &impl Fn(usize, usize, usize) -> u8) {
        let mut header = vec![parts.len() as u8];
        for &part in parts {
            header.extend([self.components[part].0, 0]);
        }
        header.extend([0, 63, 0]);
        marker(out, 0xDA, &header);
        let h_max = self.components.iter().map(|c| c.1).max().unwrap();
        let v_max = self.components.iter().map(|c| c.2).max().unwrap();
        let single = parts.len() == 1;
        let (wide, high) = if single {
            let (_, h, v) = self.components[parts[0]];
            (
                (self.width * h).div_ceil(h_max).div_ceil(8),
                (self.height * v).div_ceil(v_max).div_ceil(8),
            )
        } else {
            (
                self.width.div_ceil(8 * h_max),
                self.height.div_ceil(8 * v_max),
            )
        };
        let mut bits = Bits::default();
        let mut last = [0i32; 4];
        for mcu in 0..wide * high {
            if self.restart != 0 && mcu != 0 && mcu % self.restart == 0 {
                bits.flush();
                let index = (mcu / self.restart - 1) % 8;
                bits.out.extend([0xFF, 0xD0 + index as u8]);
                last = [0; 4];
            }
            for &part in parts {
                let (_, h, v) = self.components[part];
                let (h, v) = if single { (1, 1) } else { (h, v) };
                for block in 0..h * v {
                    let x = mcu % wide * h + block % h;
                    let y = mcu / wide * v + block / h;
                    let dc = (i32::from(value(part, x, y)) - 128) * 8;
                    let (size, extra) = magnitude(dc - last[part]);
                    last[part] = dc;
                    bits.put(size, 4);
                    bits.put(extra, size);
                    bits.put(0, 1);
                }
            }
        }
        bits.flush();
        out.extend(bits.out);
    }
}

fn decode(data: &[u8], transform: Option<bool>) -> Result<Vec<u8>, Error> {
    let decoder = Decoder::new(data)?;
    let row = decoder.width() * decoder.components();
    let mut out = vec![0; row * decoder.height()];
    let mut next = 0;
    decoder.decode(transform, &mut |y, line| {
        assert_eq!(y, next);
        next += 1;
        out[y * row..][..row].copy_from_slice(line);
    })?;
    assert_eq!(next * row, out.len());
    Ok(out)
}

#[test]
fn gray_blocks_with_restarts() {
    let value = |_, x: usize, y: usize| (x * 40 + y * 90 + 3) as u8;
    for restart in [0, 1, 2, 3] {
        let picture = Picture {
            width: 37,
            height: 19,
            restart,
            ..Picture::default()
        };
        let pixels = decode(&picture.encode(value), None).unwrap();
        for y in 0..19 {
            for x in 0..37 {
                assert_eq!(
                    pixels[y * 37 + x],
                    value(0, x / 8, y / 8),
                    "{x},{y} {restart}"
                );
            }
        }
    }
}

#[test]
fn every_subsampling_places_each_block() {
    for (h, v) in [
        (1, 1),
        (2, 1),
        (1, 2),
        (2, 2),
        (4, 1),
        (1, 4),
        (3, 2),
        (4, 4),
    ] {
        for separate in [false, true] {
            let picture = Picture {
                width: 50,
                height: 41,
                components: vec![(b'R', h, v), (b'G', 1, 1), (b'B', 1, 1)],
                separate,
                ..Picture::default()
            };
            let value = |part: usize, x: usize, y: usize| (part * 60 + x * 7 + y * 11) as u8;
            let pixels = decode(&picture.encode(value), None).unwrap();
            for y in 0..41 {
                for x in 0..50 {
                    let got = &pixels[(y * 50 + x) * 3..][..3];
                    let chroma = |part| value(part, x / h / 8, y / v / 8);
                    assert_eq!(
                        got,
                        [value(0, x / 8, y / 8), chroma(1), chroma(2)],
                        "{x},{y} {h}x{v} {separate}"
                    );
                }
            }
        }
    }
}

#[test]
fn color_transforms() {
    let mut picture = Picture {
        components: vec![(1, 1, 1), (2, 1, 1), (3, 1, 1)],
        ..Picture::default()
    };
    let flat = |values: [u8; 4]| move |part: usize, _, _| values[part];
    let data = picture.encode(flat([76, 85, 255, 0]));
    assert_eq!(decode(&data, None).unwrap()[..3], [254, 0, 0]);
    assert_eq!(decode(&data, Some(false)).unwrap()[..3], [76, 85, 255]);
    picture.adobe = Some(0);
    let data = picture.encode(flat([76, 85, 255, 0]));
    assert_eq!(decode(&data, Some(true)).unwrap()[..3], [76, 85, 255]);

    picture.components.push((4, 1, 1));
    picture.adobe = Some(2);
    let data = picture.encode(flat([76, 85, 255, 40]));
    assert_eq!(decode(&data, None).unwrap()[..4], [1, 255, 255, 40]);
    picture.adobe = None;
    let data = picture.encode(flat([76, 85, 255, 40]));
    assert_eq!(decode(&data, None).unwrap()[..4], [76, 85, 255, 40]);
}

#[test]
fn a_single_frequency_matches_the_cosine() {
    let mut block = [0; 64];
    block[1] = 200;
    let pixels = idct::transform(&block);
    for (i, &pixel) in pixels.iter().enumerate() {
        let angle = (2 * (i % 8) + 1) as f64 * std::f64::consts::PI / 16.0;
        let expected = 128.0 + 200.0 * angle.cos() / (4.0 * std::f64::consts::SQRT_2);
        assert_eq!(f64::from(pixel), expected.round());
    }
}

#[test]
fn bad_data_is_an_error() {
    let picture = Picture {
        width: 64,
        height: 64,
        restart: 2,
        ..Picture::default()
    };
    let data = picture.encode(|_, x, y| (x * 9 + y) as u8);
    for end in 0..data.len() - 3 {
        assert!(decode(&data[..end], None).is_err(), "cortado en {end}");
    }
    for position in 0..data.len() {
        for byte in [0, 1, 0x7F, 0xFF] {
            let mut broken = data.clone();
            broken[position] = byte;
            if Decoder::new(&broken).is_ok_and(|d| d.width() * d.height() <= 1 << 16) {
                let _ignored = decode(&broken, None);
            }
        }
    }
    let mut huge = picture.encode(|_, _, _| 0);
    let frame = huge.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    huge[frame + 5..frame + 9].copy_from_slice(&[0x3F, 0xFF, 0x3F, 0xFF]);
    assert!(decode_header_only(&huge).is_err());
    let mut progressive = data.clone();
    progressive[frame_marker(&data) + 1] = 0xC2;
    assert!(matches!(
        Decoder::new(&progressive),
        Err(Error::Unsupported(_))
    ));
}

fn frame_marker(data: &[u8]) -> usize {
    data.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap()
}

/// Decodifica sin reservar la salida, para cabeceras enormes.
fn decode_header_only(data: &[u8]) -> Result<(), Error> {
    Decoder::new(data)?.decode(None, &mut |_, _| {})
}
