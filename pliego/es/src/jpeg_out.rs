//! Codificador JPEG base (SOF0) con tablas estándar de IJG y Huffman del
//! anexo K, en 4:2:0 o 4:4:4.
//!
//! Cada fila de MCU se convierte a planos YCbCr en tiras reutilizadas, así que
//! no se reserva memoria por bloque. La DCT es la AAN en coma flotante con el
//! escalado fundido en la cuantización. Para imágenes grandes se reparten
//! tramos de filas de MCU entre hilos y se unen con marcadores de reinicio.

use crate::{Error, Result};
use std::ops::Range;
use teseo::image::Image;

/// Submuestreo de la crominancia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subsampling {
    /// 4:2:0, la crominancia a media resolución en ambos ejes.
    Chroma420,
    /// 4:4:4, sin submuestreo.
    Full444,
}

/// Parámetros de la codificación.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JpegOptions {
    /// Calidad de 1 a 100, con el escalado de las tablas de IJG.
    pub quality: u8,
    pub subsampling: Subsampling,
    /// Hilos a usar; 0 elige según los núcleos y el tamaño de la imagen.
    pub threads: usize,
}

impl Default for JpegOptions {
    fn default() -> Self {
        Self {
            quality: 85,
            subsampling: Subsampling::Chroma420,
            threads: 0,
        }
    }
}

/// Píxeles por hilo por debajo de los cuales no compensa repartir el trabajo.
const MIN_PIXELS_PER_THREAD: usize = 1 << 19;

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[rustfmt::skip]
const QUANT_LUMA: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61,
    12, 12, 14, 19, 26, 58, 60, 55,
    14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62,
    18, 22, 37, 56, 68, 109, 103, 77,
    24, 35, 55, 64, 81, 104, 113, 92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103, 99,
];

#[rustfmt::skip]
const QUANT_CHROMA: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99,
    18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_VALUES: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7D];
#[rustfmt::skip]
const AC_LUMA_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
#[rustfmt::skip]
const AC_CHROMA_VALUES: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

/// Factores de escala de la DCT AAN, uno por fila o columna.
const AAN_SCALE: [f32; 8] = [
    1.0,
    1.387_039_8,
    1.306_563,
    1.175_875_6,
    1.0,
    0.785_694_96,
    0.541_196_1,
    0.275_899_4,
];

/// Tabla de Huffman lista para codificar: código y longitud por símbolo.
struct Huffman {
    code: [u16; 256],
    size: [u8; 256],
}

impl Huffman {
    fn new(bits: &[u8; 16], values: &[u8]) -> Self {
        let mut table = Huffman {
            code: [0; 256],
            size: [0; 256],
        };
        let mut code = 0u32;
        let mut index = 0;
        for (length, &count) in (1u8..).zip(bits) {
            for _ in 0..count {
                let symbol = usize::from(values[index]);
                table.code[symbol] = code as u16;
                table.size[symbol] = length;
                code += 1;
                index += 1;
            }
            code <<= 1;
        }
        table
    }
}

/// Todo lo que no depende de la imagen: cuantización y tablas.
struct Tables {
    luma_quant: [u8; 64],
    chroma_quant: [u8; 64],
    /// Inversa del divisor de cada coeficiente, en orden natural, con el
    /// escalado de la DCT AAN incluido.
    luma_recip: [f32; 64],
    chroma_recip: [f32; 64],
    dc: [Huffman; 2],
    ac: [Huffman; 2],
}

impl Tables {
    fn new(quality: u8) -> Self {
        let luma_quant = scaled_quant(&QUANT_LUMA, quality);
        let chroma_quant = scaled_quant(&QUANT_CHROMA, quality);
        Self {
            luma_recip: reciprocals(&luma_quant),
            chroma_recip: reciprocals(&chroma_quant),
            luma_quant,
            chroma_quant,
            dc: [
                Huffman::new(&DC_LUMA_BITS, &DC_VALUES),
                Huffman::new(&DC_CHROMA_BITS, &DC_VALUES),
            ],
            ac: [
                Huffman::new(&AC_LUMA_BITS, &AC_LUMA_VALUES),
                Huffman::new(&AC_CHROMA_BITS, &AC_CHROMA_VALUES),
            ],
        }
    }
}

/// Escala una tabla base como `jpeg_set_quality` de IJG.
fn scaled_quant(base: &[u8; 64], quality: u8) -> [u8; 64] {
    let quality = u32::from(quality.clamp(1, 100));
    let scale = if quality < 50 {
        5000 / quality
    } else {
        200 - quality * 2
    };
    base.map(|q| ((u32::from(q) * scale + 50) / 100).clamp(1, 255) as u8)
}

fn reciprocals(quant: &[u8; 64]) -> [f32; 64] {
    let mut out = [0.0; 64];
    for (i, slot) in out.iter_mut().enumerate() {
        let scale = AAN_SCALE[i / 8] * AAN_SCALE[i % 8] * 8.0;
        *slot = 1.0 / (f32::from(quant[i]) * scale);
    }
    out
}

/// Escritor de bits con relleno de bytes `0xFF 0x00`.
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    count: u32,
}

impl BitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            acc: 0,
            count: 0,
        }
    }

    /// Añade `length` bits (hasta 32) de `bits`, que no debe tener otros.
    #[inline(always)]
    fn put(&mut self, bits: u32, length: u32) {
        self.acc = (self.acc << length) | u64::from(bits);
        self.count += length;
        if self.count >= 32 {
            self.count -= 32;
            let word = (self.acc >> self.count) as u32;
            // Hay algún byte 0xFF si alguno de `!word` es cero.
            let inverted = !word;
            let has_zero_byte = inverted.wrapping_sub(0x0101_0101) & !inverted & 0x8080_8080 != 0;
            if has_zero_byte {
                for byte in word.to_be_bytes() {
                    self.out.push(byte);
                    if byte == 0xFF {
                        self.out.push(0);
                    }
                }
            } else {
                self.out.extend_from_slice(&word.to_be_bytes());
            }
        }
    }

    /// Completa el último byte con unos y devuelve lo escrito.
    fn finish(mut self) -> Vec<u8> {
        let pad = (8 - self.count % 8) % 8;
        if pad > 0 {
            self.acc = (self.acc << pad) | ((1u64 << pad) - 1);
            self.count += pad;
        }
        while self.count >= 8 {
            self.count -= 8;
            let byte = (self.acc >> self.count) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0);
            }
        }
        self.out
    }
}

/// DCT directa de 8x8 en coma flotante (AAN), con la entrada ya centrada.
#[inline(always)]
fn dct(block: &mut [f32; 64]) {
    for i in 0..8 {
        let d = |k: usize| block[i + 8 * k];
        let (t0, t7) = (d(0) + d(7), d(0) - d(7));
        let (t1, t6) = (d(1) + d(6), d(1) - d(6));
        let (t2, t5) = (d(2) + d(5), d(2) - d(5));
        let (t3, t4) = (d(3) + d(4), d(3) - d(4));
        let out = aan(t0, t1, t2, t3, t4, t5, t6, t7);
        for (k, value) in out.into_iter().enumerate() {
            block[i + 8 * k] = value;
        }
    }
    for row in block.as_chunks_mut::<8>().0 {
        let d = |k: usize| row[k];
        let (t0, t7) = (d(0) + d(7), d(0) - d(7));
        let (t1, t6) = (d(1) + d(6), d(1) - d(6));
        let (t2, t5) = (d(2) + d(5), d(2) - d(5));
        let (t3, t4) = (d(3) + d(4), d(3) - d(4));
        let out = aan(t0, t1, t2, t3, t4, t5, t6, t7);
        row.copy_from_slice(&out);
    }
}

/// Mariposa de la AAN a partir de las sumas y diferencias simétricas.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn aan(t0: f32, t1: f32, t2: f32, t3: f32, t4: f32, t5: f32, t6: f32, t7: f32) -> [f32; 8] {
    let t10 = t0 + t3;
    let t13 = t0 - t3;
    let t11 = t1 + t2;
    let t12 = t1 - t2;
    let z1 = (t12 + t13) * 0.707_106_77;
    let e10 = t4 + t5;
    let e11 = t5 + t6;
    let e12 = t6 + t7;
    let z5 = (e10 - e12) * 0.382_683_43;
    let z2 = 0.541_196_1 * e10 + z5;
    let z4 = 1.306_563 * e12 + z5;
    let z3 = e11 * 0.707_106_77;
    let z11 = t7 + z3;
    let z13 = t7 - z3;
    [
        t10 + t11,
        z11 + z4,
        t13 + z1,
        z13 - z2,
        t10 - t11,
        z13 + z2,
        t13 - z1,
        z11 - z4,
    ]
}

/// Plano de una tira de MCU: muestras de 8 bits con su ancho.
struct Strip {
    data: Vec<u8>,
    stride: usize,
}

impl Strip {
    fn new(stride: usize, rows: usize) -> Self {
        Self {
            data: vec![0; stride * rows],
            stride,
        }
    }
}

/// Geometría de la imagen respecto a las MCU.
struct Layout {
    width: usize,
    height: usize,
    subsampled: bool,
    mcu_size: usize,
    mcus_x: usize,
    mcus_y: usize,
}

impl Layout {
    fn padded_width(&self) -> usize {
        self.mcus_x * self.mcu_size
    }
}

/// Estado de un hilo: tiras de planos y escritor de bits.
struct Worker<'a> {
    image: &'a Image,
    layout: &'a Layout,
    tables: &'a Tables,
    y: Strip,
    cb: Strip,
    cr: Strip,
    /// Crominancia a resolución completa antes de promediar (solo 4:2:0).
    full_cb: Strip,
    full_cr: Strip,
}

impl<'a> Worker<'a> {
    fn new(image: &'a Image, layout: &'a Layout, tables: &'a Tables) -> Self {
        let stride = layout.padded_width();
        let rows = layout.mcu_size;
        let (cb, cr, full_cb, full_cr) = if layout.subsampled {
            (
                Strip::new(stride / 2, rows / 2),
                Strip::new(stride / 2, rows / 2),
                Strip::new(stride, rows),
                Strip::new(stride, rows),
            )
        } else {
            (
                Strip::new(stride, rows),
                Strip::new(stride, rows),
                Strip::new(0, 0),
                Strip::new(0, 0),
            )
        };
        Self {
            image,
            layout,
            tables,
            y: Strip::new(stride, rows),
            cb,
            cr,
            full_cb,
            full_cr,
        }
    }

    /// Convierte a YCbCr las filas de la fila de MCU `mcu_row`, replicando el
    /// borde derecho e inferior hasta completar las MCU.
    fn load_strip(&mut self, mcu_row: usize) {
        let layout = self.layout;
        let stride = layout.padded_width();
        let first = mcu_row * layout.mcu_size;
        for r in 0..layout.mcu_size {
            let row = first + r;
            if row >= layout.height {
                // Debajo de la imagen se repite la última fila convertida.
                let from = (r - 1) * stride;
                self.y.data.copy_within(from..from + stride, r * stride);
                if layout.subsampled {
                    self.full_cb
                        .data
                        .copy_within(from..from + stride, r * stride);
                    self.full_cr
                        .data
                        .copy_within(from..from + stride, r * stride);
                } else {
                    self.cb.data.copy_within(from..from + stride, r * stride);
                    self.cr.data.copy_within(from..from + stride, r * stride);
                }
                continue;
            }
            let src = &self.image.rgb[row * layout.width * 3..(row + 1) * layout.width * 3];
            let range = r * stride..r * stride + stride;
            let (cb_strip, cr_strip) = if layout.subsampled {
                (&mut self.full_cb, &mut self.full_cr)
            } else {
                (&mut self.cb, &mut self.cr)
            };
            convert_row(
                src,
                &mut self.y.data[range.clone()],
                &mut cb_strip.data[range.clone()],
                &mut cr_strip.data[range],
            );
        }
        if layout.subsampled {
            downsample(&self.full_cb, &mut self.cb);
            downsample(&self.full_cr, &mut self.cr);
        }
    }

    /// Codifica las filas de MCU de `rows` y devuelve los bytes del barrido.
    fn encode(&mut self, rows: Range<usize>) -> Vec<u8> {
        let layout = self.layout;
        let pixels = rows.len() * layout.mcu_size * layout.padded_width();
        let mut writer = BitWriter::new(pixels / 4 + 64);
        let mut pred = [0i32; 3];
        let mut coefs = [0i16; 64];
        for mcu_row in rows {
            self.load_strip(mcu_row);
            for mcu_x in 0..layout.mcus_x {
                let t = self.tables;
                if layout.subsampled {
                    let base = mcu_x * 16;
                    for (dy, dx) in [(0, 0), (0, 8), (8, 0), (8, 8)] {
                        let at = dy * self.y.stride + base + dx;
                        transform(&self.y, at, &t.luma_recip, &mut coefs);
                        emit(&mut writer, &coefs, &mut pred[0], &t.dc[0], &t.ac[0]);
                    }
                    let at = mcu_x * 8;
                    transform(&self.cb, at, &t.chroma_recip, &mut coefs);
                    emit(&mut writer, &coefs, &mut pred[1], &t.dc[1], &t.ac[1]);
                    transform(&self.cr, at, &t.chroma_recip, &mut coefs);
                    emit(&mut writer, &coefs, &mut pred[2], &t.dc[1], &t.ac[1]);
                } else {
                    let at = mcu_x * 8;
                    transform(&self.y, at, &t.luma_recip, &mut coefs);
                    emit(&mut writer, &coefs, &mut pred[0], &t.dc[0], &t.ac[0]);
                    transform(&self.cb, at, &t.chroma_recip, &mut coefs);
                    emit(&mut writer, &coefs, &mut pred[1], &t.dc[1], &t.ac[1]);
                    transform(&self.cr, at, &t.chroma_recip, &mut coefs);
                    emit(&mut writer, &coefs, &mut pred[2], &t.dc[1], &t.ac[1]);
                }
            }
        }
        writer.finish()
    }
}

/// RGB entrelazado a tres filas de YCbCr (JFIF, rango completo) con el borde
/// derecho replicado hasta el ancho de la fila de destino.
fn convert_row(src: &[u8], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
    // El desplazamiento lleva el redondeo, y el `- 1` evita que 255 pase a 256.
    const OFFSET: i32 = (128 << 16) + 32768 - 1;
    let pixels = src.len() / 3;
    for (i, p) in src.as_chunks::<3>().0.iter().enumerate() {
        let (r, g, b) = (i32::from(p[0]), i32::from(p[1]), i32::from(p[2]));
        y[i] = ((19595 * r + 38470 * g + 7471 * b + 32768) >> 16) as u8;
        cb[i] = ((-11059 * r - 21709 * g + 32768 * b + OFFSET) >> 16) as u8;
        cr[i] = ((32768 * r - 27439 * g - 5329 * b + OFFSET) >> 16) as u8;
    }
    let last = pixels - 1;
    let (ly, lcb, lcr) = (y[last], cb[last], cr[last]);
    y[pixels..].fill(ly);
    cb[pixels..].fill(lcb);
    cr[pixels..].fill(lcr);
}

/// Promedia cada cuadro de 2x2 de `full` en `half`.
fn downsample(full: &Strip, half: &mut Strip) {
    let stride = full.stride;
    for (r, out) in half.data.chunks_exact_mut(half.stride).enumerate() {
        let top = &full.data[2 * r * stride..(2 * r + 1) * stride];
        let bottom = &full.data[(2 * r + 1) * stride..(2 * r + 2) * stride];
        for (i, slot) in out.iter_mut().enumerate() {
            let sum = u32::from(top[2 * i])
                + u32::from(top[2 * i + 1])
                + u32::from(bottom[2 * i])
                + u32::from(bottom[2 * i + 1]);
            *slot = ((sum + 2) >> 2) as u8;
        }
    }
}

/// DCT y cuantización del bloque de 8x8 que empieza en `at`; deja los
/// coeficientes en orden de zigzag.
#[inline(always)]
fn transform(plane: &Strip, at: usize, recip: &[f32; 64], out: &mut [i16; 64]) {
    let mut block = [0f32; 64];
    for (r, row) in block.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let src = &plane.data[at + r * plane.stride..at + r * plane.stride + 8];
        for (slot, &v) in row.iter_mut().zip(src) {
            *slot = f32::from(v) - 128.0;
        }
    }
    dct(&mut block);
    for (k, slot) in out.iter_mut().enumerate() {
        let n = usize::from(ZIGZAG[k]);
        let v = block[n] * recip[n];
        // Redondeo al más próximo con los empates hacia fuera, como IJG.
        *slot = (v + 0.5f32.copysign(v)) as i16;
    }
}

/// Número de bits que ocupa la magnitud de `value`.
#[inline(always)]
fn category(value: i32) -> u32 {
    32 - value.unsigned_abs().leading_zeros()
}

/// Bits de la magnitud de `value` de `size` bits (complemento a uno si es negativo).
#[inline(always)]
fn magnitude_bits(value: i32, size: u32) -> u32 {
    let v = if value < 0 { value - 1 } else { value };
    (v as u32) & ((1u32 << size) - 1)
}

/// Escribe un bloque: diferencia del DC y coeficientes AC con sus rachas de ceros.
#[inline(always)]
fn emit(writer: &mut BitWriter, coefs: &[i16; 64], pred: &mut i32, dc: &Huffman, ac: &Huffman) {
    let value = i32::from(coefs[0]);
    let diff = value - *pred;
    *pred = value;
    let size = category(diff);
    let symbol = size as usize;
    writer.put(
        (u32::from(dc.code[symbol]) << size) | magnitude_bits(diff, size),
        u32::from(dc.size[symbol]) + size,
    );
    let mut run = 0u32;
    for &coef in &coefs[1..] {
        if coef == 0 {
            run += 1;
            continue;
        }
        while run > 15 {
            writer.put(u32::from(ac.code[0xF0]), u32::from(ac.size[0xF0]));
            run -= 16;
        }
        let value = i32::from(coef);
        let size = category(value);
        let symbol = ((run << 4) | size) as usize;
        writer.put(
            (u32::from(ac.code[symbol]) << size) | magnitude_bits(value, size),
            u32::from(ac.size[symbol]) + size,
        );
        run = 0;
    }
    if run > 0 {
        writer.put(u32::from(ac.code[0]), u32::from(ac.size[0]));
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
    out.extend_from_slice(body);
}

fn quant_segment(out: &mut Vec<u8>, id: u8, quant: &[u8; 64]) {
    let mut body = vec![id];
    body.extend(ZIGZAG.iter().map(|&n| quant[usize::from(n)]));
    segment(out, 0xDB, &body);
}

fn huffman_segment(out: &mut Vec<u8>, class_and_id: u8, bits: &[u8; 16], values: &[u8]) {
    let mut body = vec![class_and_id];
    body.extend_from_slice(bits);
    body.extend_from_slice(values);
    segment(out, 0xC4, &body);
}

fn thread_count(requested: usize, pixels: usize, mcu_rows: usize) -> usize {
    let wanted = if requested == 0 {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        cores.min(pixels / MIN_PIXELS_PER_THREAD)
    } else {
        requested
    };
    wanted.clamp(1, mcu_rows.max(1))
}

/// Codifica `image` como JPEG base con JFIF.
pub fn encode(image: &Image, options: &JpegOptions) -> Result<Vec<u8>> {
    let (width, height) = (image.width as usize, image.height as usize);
    if width == 0 || height == 0 || width > 65535 || height > 65535 {
        return Err(Error::new(format!(
            "dimensiones no admitidas por JPEG: {width}x{height}"
        )));
    }
    if image.rgb.len() != width * height * 3 {
        return Err(Error::new("la imagen no tiene width*height*3 bytes"));
    }
    if !(1..=100).contains(&options.quality) {
        return Err(Error::new("la calidad JPEG debe estar entre 1 y 100"));
    }
    let subsampled = options.subsampling == Subsampling::Chroma420;
    let mcu_size = if subsampled { 16 } else { 8 };
    let layout = Layout {
        width,
        height,
        subsampled,
        mcu_size,
        mcus_x: width.div_ceil(mcu_size),
        mcus_y: height.div_ceil(mcu_size),
    };
    let tables = Tables::new(options.quality);

    let threads = thread_count(options.threads, width * height, layout.mcus_y);
    // El intervalo de reinicio cabe en 16 bits.
    let rows_per_part = if threads == 1 {
        layout.mcus_y
    } else {
        layout
            .mcus_y
            .div_ceil(threads)
            .min(usize::from(u16::MAX) / layout.mcus_x)
            .max(1)
    };
    let parts: Vec<Range<usize>> = (0..layout.mcus_y)
        .step_by(rows_per_part)
        .map(|start| start..(start + rows_per_part).min(layout.mcus_y))
        .collect();

    let scans: Vec<Vec<u8>> = if threads == 1 {
        vec![Worker::new(image, &layout, &tables).encode(0..layout.mcus_y)]
    } else {
        let workers = threads.min(parts.len());
        let mut scans = vec![Vec::new(); parts.len()];
        let done = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..workers)
                .map(|first| {
                    let (layout, tables, parts) = (&layout, &tables, &parts);
                    scope.spawn(move || {
                        let mut worker = Worker::new(image, layout, tables);
                        (first..parts.len())
                            .step_by(workers)
                            .map(|i| (i, worker.encode(parts[i].clone())))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .map_err(|_| Error::new("un hilo del codificador JPEG falló"))
                })
                .collect::<Result<Vec<_>>>()
        })?;
        for (i, scan) in done.into_iter().flatten() {
            scans[i] = scan;
        }
        scans
    };

    let scan_len: usize = scans.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(scan_len + 700 + parts.len() * 2);
    out.extend_from_slice(&[0xFF, 0xD8]);
    // JFIF 1.01, sin unidades y con aspecto 1:1.
    segment(
        &mut out,
        0xE0,
        &[b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0],
    );
    quant_segment(&mut out, 0, &tables.luma_quant);
    quant_segment(&mut out, 1, &tables.chroma_quant);
    let (h, v) = if subsampled { (2, 2) } else { (1, 1) };
    let mut frame = vec![8];
    frame.extend_from_slice(&(height as u16).to_be_bytes());
    frame.extend_from_slice(&(width as u16).to_be_bytes());
    frame.extend_from_slice(&[3, 1, (h << 4) | v, 0, 2, 0x11, 1, 3, 0x11, 1]);
    segment(&mut out, 0xC0, &frame);
    huffman_segment(&mut out, 0x00, &DC_LUMA_BITS, &DC_VALUES);
    huffman_segment(&mut out, 0x10, &AC_LUMA_BITS, &AC_LUMA_VALUES);
    huffman_segment(&mut out, 0x01, &DC_CHROMA_BITS, &DC_VALUES);
    huffman_segment(&mut out, 0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALUES);
    if parts.len() > 1 {
        let interval = rows_per_part * layout.mcus_x;
        segment(&mut out, 0xDD, &(interval as u16).to_be_bytes());
    }
    segment(&mut out, 0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);
    for (i, scan) in scans.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(&[0xFF, 0xD0 + ((i - 1) % 8) as u8]);
        }
        out.extend_from_slice(scan);
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}

/// Lee ancho, alto y componentes de la cabecera de un JPEG sin decodificarlo.
pub fn probe(data: &[u8]) -> Result<(u32, u32, u8)> {
    if data.get(..2) != Some(&[0xFF, 0xD8]) {
        return Err(Error::new("no es un JPEG: falta SOI"));
    }
    let mut pos = 2;
    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            return Err(Error::new("JPEG corrupto: se esperaba un marcador"));
        }
        let marker = data[pos + 1];
        if marker == 0xFF {
            pos += 1;
            continue;
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            pos += 2;
            continue;
        }
        let length = usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let body = data
                .get(pos + 4..pos + 2 + length)
                .filter(|b| b.len() >= 6)
                .ok_or_else(|| Error::new("JPEG corrupto: marco truncado"))?;
            let height = u32::from(u16::from_be_bytes([body[1], body[2]]));
            let width = u32::from(u16::from_be_bytes([body[3], body[4]]));
            return Ok((width, height, body[5]));
        }
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        pos += 2 + length;
    }
    Err(Error::new("JPEG corrupto: no hay marco"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Imagen suave con degradados y una joroba gaussiana, como una foto limpia.
    fn smooth(width: u32, height: u32) -> Image {
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                let fx = x as f32 / width.max(2) as f32;
                let fy = y as f32 / height.max(2) as f32;
                let (dx, dy) = (fx - 0.5, fy - 0.5);
                let bump = (-(dx * dx + dy * dy) * 18.0).exp();
                let r = 40.0 + 150.0 * fx + 60.0 * bump;
                let g = 60.0 + 140.0 * fy;
                let b = 200.0 - 120.0 * fx * fy;
                rgb.extend([r as u8, g as u8, b as u8]);
            }
        }
        Image::new(width, height, rgb).unwrap()
    }

    fn decode(data: &[u8]) -> Image {
        let decoder = teseo::jpeg::Decoder::new(data).expect("cabecera válida");
        assert_eq!(decoder.components(), 3);
        let (w, h) = (decoder.width(), decoder.height());
        let mut rgb = vec![0u8; w * h * 3];
        decoder
            .decode(None, &mut |y, row| {
                rgb[y * w * 3..(y + 1) * w * 3].copy_from_slice(row)
            })
            .expect("datos válidos");
        Image::new(w as u32, h as u32, rgb).unwrap()
    }

    fn psnr(a: &Image, b: &Image) -> f64 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let sum: f64 = a
            .rgb
            .iter()
            .zip(&b.rgb)
            .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
            .sum();
        if sum == 0.0 {
            return 99.0;
        }
        10.0 * (255.0f64 * 255.0 / (sum / a.rgb.len() as f64)).log10()
    }

    fn options(quality: u8, subsampling: Subsampling) -> JpegOptions {
        JpegOptions {
            quality,
            subsampling,
            threads: 1,
        }
    }

    #[test]
    fn huffman_tables_are_complete() {
        for (bits, values) in [
            (&DC_LUMA_BITS, &DC_VALUES[..]),
            (&DC_CHROMA_BITS, &DC_VALUES[..]),
            (&AC_LUMA_BITS, &AC_LUMA_VALUES[..]),
            (&AC_CHROMA_BITS, &AC_CHROMA_VALUES[..]),
        ] {
            let total: usize = bits.iter().map(|&n| usize::from(n)).sum();
            assert_eq!(total, values.len());
            // Desigualdad de Kraft: el código no puede estar sobrecompleto.
            let kraft: f64 = (1..=16)
                .map(|l| f64::from(bits[l - 1]) / f64::from(1u32 << l))
                .sum();
            assert!(kraft < 1.0);
        }
        let mut expected: Vec<u8> = (1..=10u8)
            .flat_map(|size| (0..16u8).map(move |run| (run << 4) | size))
            .collect();
        expected.extend([0x00, 0xF0]);
        expected.sort_unstable();
        for values in [&AC_LUMA_VALUES, &AC_CHROMA_VALUES] {
            let mut sorted = values.to_vec();
            sorted.sort_unstable();
            assert_eq!(sorted, expected);
        }
    }

    #[test]
    fn quality_scaling_matches_ijg() {
        let q50 = scaled_quant(&QUANT_LUMA, 50);
        assert_eq!(q50, QUANT_LUMA);
        assert_eq!(scaled_quant(&QUANT_LUMA, 100), [1; 64]);
        // A calidad 90 la escala es 20: 16 * 20 / 100 redondeado a 3.
        assert_eq!(scaled_quant(&QUANT_LUMA, 90)[0], 3);
        // A calidad 10 la escala es 500 y todo satura en 255 o cerca.
        assert_eq!(scaled_quant(&QUANT_LUMA, 10)[0], 80);
    }

    #[test]
    fn round_trips_odd_sizes_with_both_subsamplings() {
        for sub in [Subsampling::Chroma420, Subsampling::Full444] {
            for (w, h) in [(1, 1), (7, 5), (17, 33), (640, 480)] {
                let image = smooth(w, h);
                let bytes = encode(&image, &options(90, sub)).unwrap();
                let back = decode(&bytes);
                assert_eq!((back.width, back.height), (w, h));
                let quality = psnr(&image, &back);
                // Las imágenes diminutas tienen casi todo borde y submuestreo.
                let floor = if w * h < 100 { 25.0 } else { 35.0 };
                assert!(quality >= floor, "{sub:?} {w}x{h}: {quality:.1} dB");
            }
        }
    }

    #[test]
    fn psnr_grows_with_quality() {
        let image = smooth(257, 193);
        for sub in [Subsampling::Chroma420, Subsampling::Full444] {
            let mut last = 0.0;
            for quality in [10, 30, 50, 70, 90, 98] {
                let bytes = encode(&image, &options(quality, sub)).unwrap();
                let p = psnr(&image, &decode(&bytes));
                assert!(p > last, "{sub:?} q{quality}: {p:.2} no supera {last:.2}");
                last = p;
            }
        }
    }

    #[test]
    fn uniform_and_extreme_values_survive_stuffing() {
        // Blanco, negro y ruido fuerzan los códigos con muchos unos (0xFF).
        let mut state = 12345u32;
        let noise: Vec<u8> = (0..64 * 64 * 3)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                (state >> 24) as u8
            })
            .collect();
        for rgb in [vec![255; 33 * 17 * 3], vec![0; 33 * 17 * 3]] {
            let image = Image::new(33, 17, rgb).unwrap();
            let back = decode(&encode(&image, &options(95, Subsampling::Chroma420)).unwrap());
            assert!(psnr(&image, &back) > 40.0);
        }
        let image = Image::new(64, 64, noise).unwrap();
        for quality in [1, 50, 100] {
            let bytes = encode(&image, &options(quality, Subsampling::Full444)).unwrap();
            let back = decode(&bytes);
            assert_eq!((back.width, back.height), (64, 64));
            // Tras cada 0xFF del barrido tiene que venir un 0x00 o un marcador.
            let sos = bytes.windows(2).position(|p| p == [0xFF, 0xDA]).unwrap();
            let header = usize::from(u16::from_be_bytes([bytes[sos + 2], bytes[sos + 3]]));
            for pair in bytes[sos + 2 + header..].windows(2) {
                if pair[0] == 0xFF {
                    assert!(matches!(pair[1], 0x00 | 0xC0..=0xFE));
                }
            }
        }
    }

    #[test]
    fn threads_give_a_valid_image_close_to_serial() {
        let image = smooth(300, 411);
        for sub in [Subsampling::Chroma420, Subsampling::Full444] {
            let serial = encode(&image, &options(85, sub)).unwrap();
            let threaded = encode(
                &image,
                &JpegOptions {
                    quality: 85,
                    subsampling: sub,
                    threads: 4,
                },
            )
            .unwrap();
            let (a, b) = (decode(&serial), decode(&threaded));
            // Solo cambian los reinicios: los píxeles decodificados coinciden.
            assert_eq!(a, b);
        }
    }

    #[test]
    fn rejects_invalid_input() {
        let image = smooth(8, 8);
        assert!(encode(&image, &options(0, Subsampling::Chroma420)).is_err());
        assert!(encode(&image, &options(101, Subsampling::Chroma420)).is_err());
        let empty = Image::new(0, 0, Vec::new()).unwrap();
        assert!(encode(&empty, &JpegOptions::default()).is_err());
        let wide = Image::new(65536, 1, vec![0; 65536 * 3]).unwrap();
        assert!(encode(&wide, &JpegOptions::default()).is_err());
    }

    #[test]
    fn probe_reads_header() {
        let image = smooth(21, 9);
        let bytes = encode(&image, &JpegOptions::default()).unwrap();
        assert_eq!(probe(&bytes).unwrap(), (21, 9, 3));
        assert!(probe(&bytes[..10]).is_err());
        assert!(probe(b"nada").is_err());
    }

    #[test]
    fn reports_psnr() {
        for (w, h) in [(1, 1), (7, 5), (17, 33), (640, 480)] {
            let image = smooth(w, h);
            let line: Vec<String> = [Subsampling::Chroma420, Subsampling::Full444]
                .into_iter()
                .flat_map(|sub| {
                    [50u8, 75, 90].map(|q| {
                        let back = decode(&encode(&image, &options(q, sub)).unwrap());
                        format!("{sub:?} q{q} {:.1} dB", psnr(&image, &back))
                    })
                })
                .collect();
            println!("{w}x{h}: {}", line.join(", "));
        }
    }

    #[test]
    fn reports_throughput() {
        let image = smooth(2480, 3508);
        let megapixels = f64::from(image.width) * f64::from(image.height) / 1e6;
        for (sub, threads) in [
            (Subsampling::Chroma420, 1),
            (Subsampling::Full444, 1),
            (Subsampling::Chroma420, 0),
        ] {
            let opts = JpegOptions {
                quality: 90,
                subsampling: sub,
                threads,
            };
            let start = Instant::now();
            let bytes = encode(&image, &opts).unwrap();
            let secs = start.elapsed().as_secs_f64();
            println!(
                "{sub:?} hilos={threads}: {:.1} MP/s ({} bytes)",
                megapixels / secs,
                bytes.len()
            );
        }
    }
}
