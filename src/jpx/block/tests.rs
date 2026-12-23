//! Un codificador mínimo (anexos C y D) para probar el decodificador en
//! todos sus modos.

use super::*;
use crate::jpx::mq::{CTX_RUN, CTX_UNIFORM};

/// Codificador MQ (C.2) con la misma tabla de estados que el decodificador.
struct Encoder {
    c: u32,
    a: u32,
    ct: u32,
    out: Vec<u8>,
}

impl Encoder {
    fn new() -> Self {
        Self {
            c: 0,
            a: 0x8000,
            ct: 12,
            out: vec![0],
        }
    }

    fn encode(&mut self, contexts: &mut Contexts, cx: usize, symbol: u8) {
        let (qe, mps) = contexts.probability(cx);
        self.a -= qe;
        if symbol == mps {
            if self.a & 0x8000 != 0 {
                self.c += qe;
                return;
            }
            if self.a < qe {
                self.a = qe;
            } else {
                self.c += qe;
            }
            contexts.adapt(cx, true);
        } else {
            if self.a < qe {
                self.c += qe;
            } else {
                self.a = qe;
            }
            contexts.adapt(cx, false);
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
        let mut last = *self.out.last().unwrap();
        if last != 0xFF && self.c >= 0x800_0000 {
            last += 1;
            *self.out.last_mut().unwrap() = last;
            if last == 0xFF {
                self.c &= 0x7FF_FFFF;
            }
        }
        let (shift, ct) = if last == 0xFF { (20, 7) } else { (19, 8) };
        self.out.push((self.c >> shift) as u8);
        self.c &= (1 << shift) - 1;
        self.ct = ct;
    }

    fn finish(mut self) -> Vec<u8> {
        let top = self.c + self.a;
        self.c |= 0xFFFF;
        if self.c >= top {
            self.c -= 0x8000;
        }
        for _ in 0..2 {
            self.c <<= self.ct;
            self.byte_out();
        }
        if self.out.last() == Some(&0xFF) {
            self.out.pop();
        }
        self.out.split_off(1)
    }
}

fn raw_bytes(bits: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < bits.len() {
        let room = if out.last() == Some(&0xFF) { 7 } else { 8 };
        let mut byte = 0u8;
        for i in 0..room {
            byte = (byte << 1) | bits.get(at + i).copied().unwrap_or(1);
        }
        at += room;
        out.push(byte);
    }
    out
}

/// Lo que un segmento lleva: símbolos aritméticos o bits en crudo.
struct Writer {
    mq: Encoder,
    raw: Vec<u8>,
    is_raw: bool,
}

impl Writer {
    fn put(&mut self, contexts: &mut Contexts, cx: usize, symbol: u8) {
        if self.is_raw {
            self.raw.push(symbol);
        } else {
            self.mq.encode(contexts, cx, symbol);
        }
    }
}

struct Source<'a> {
    values: &'a [i32],
    plane: u32,
}

impl Source<'_> {
    fn bit(&self, at: usize) -> u8 {
        ((self.values[at].unsigned_abs() >> self.plane) & 1) as u8
    }
}

/// Codifica una muestra que aún no era significativa.
fn zero_coding(
    block: &mut Block,
    out: &mut Writer,
    src: &Source<'_>,
    (x, y): (usize, usize),
    skip_bit: bool,
) {
    let at = block.at(x, y);
    let index = y * block.width + x;
    let bit = src.bit(index);
    if !skip_bit {
        let cx = usize::from(block.zero[usize::from(block.flags[at] & NEIGHBOURS)]);
        out.put(&mut block.contexts, cx, bit);
    }
    if bit == 0 {
        return;
    }
    let negative = u8::from(src.values[index] < 0);
    let (cx, flip) = sign_context(block.flags[at]);
    let symbol = if out.is_raw {
        negative
    } else {
        negative ^ flip
    };
    out.put(&mut block.contexts, cx, symbol);
    block.become_significant(x, y, negative, src.plane);
}

fn pass(block: &mut Block, out: &mut Writer, src: &Source<'_>, kind: u32) {
    stripes!(block, x, top, rows, {
        let mut first = top;
        if kind == 0 && rows == 4 && block.quiet_column(x, top) {
            let found = (top..top + 4).find(|&y| src.bit(y * block.width + x) == 1);
            out.put(&mut block.contexts, CTX_RUN, u8::from(found.is_some()));
            let Some(y) = found else {
                continue;
            };
            out.put(&mut block.contexts, CTX_UNIFORM, ((y - top) / 2) as u8);
            out.put(&mut block.contexts, CTX_UNIFORM, ((y - top) % 2) as u8);
            zero_coding(block, out, src, (x, y), true);
            first = y + 1;
        }
        for y in first..top + rows {
            let at = block.at(x, y);
            let flags = block.flags[at];
            match kind {
                1 if flags & SIGNIFICANT == 0 && flags & NEIGHBOURS != 0 => {
                    zero_coding(block, out, src, (x, y), false);
                    block.flags[at] |= VISITED;
                }
                2 if flags & (SIGNIFICANT | VISITED) == SIGNIFICANT => {
                    let cx = if flags & REFINED != 0 {
                        16
                    } else {
                        14 + usize::from(flags & NEIGHBOURS != 0)
                    };
                    let bit = src.bit(y * block.width + x);
                    out.put(&mut block.contexts, cx, bit);
                    block.flags[at] |= REFINED;
                }
                0 => {
                    if flags & (SIGNIFICANT | VISITED) == 0 {
                        zero_coding(block, out, src, (x, y), false);
                    }
                    block.flags[at] &= !VISITED;
                }
                _ => {}
            }
        }
    });
}

/// Planos de bits y segmentos de un bloque de `width` x `height`.
pub(in crate::jpx) fn encode(
    values: &[i32],
    (width, height): (usize, usize),
    band: BandKind,
    style: u8,
) -> (u32, Vec<Segment>) {
    let planes = 32
        - values
            .iter()
            .map(|v| v.unsigned_abs())
            .max()
            .unwrap()
            .leading_zeros();
    let mut block = Block {
        width,
        height,
        flags: vec![0; (width + 2) * (height + 2)],
        stride: width + 2,
        values: vec![0; width * height],
        zero: &ZERO[band as usize],
        causal: style & CAUSAL != 0,
        contexts: Contexts::new(),
    };
    let total = (3 * planes).saturating_sub(2);
    let mut segments = Vec::new();
    let mut writer = None;
    let mut passes = 0;
    for p in 0..total {
        let raw = is_raw(style, p);
        let out = writer.get_or_insert_with(|| Writer {
            mq: Encoder::new(),
            raw: Vec::new(),
            is_raw: raw,
        });
        let plane = planes - 1 - p.div_ceil(3);
        let kind = match p % 3 {
            0 => 0,
            other => other,
        };
        pass(&mut block, out, &Source { values, plane }, kind);
        if kind == 0 && style & SEGMENTATION != 0 {
            for symbol in [1, 0, 1, 0] {
                out.put(&mut block.contexts, CTX_UNIFORM, symbol);
            }
        }
        if style & RESET != 0 {
            block.contexts = Contexts::new();
        }
        passes += 1;
        let ends = p + 1 == total || style & TERMINATE_ALL != 0 || is_raw(style, p + 1) != raw;
        if ends {
            let out = writer.take().unwrap();
            let data = if raw {
                raw_bytes(&out.raw)
            } else {
                out.mq.finish()
            };
            segments.push(Segment { passes, data });
            passes = 0;
        }
    }
    (planes, segments)
}

/// Valores pseudoaleatorios con muchos ceros, como los de una sub-banda.
pub(in crate::jpx) fn samples(count: usize, seed: u32) -> Vec<i32> {
    let mut state = seed | 1;
    (0..count)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let magnitude = (state >> 8) % (1 << (state % 11));
            let magnitude = if state & 0x60 == 0 {
                magnitude as i32
            } else {
                0
            };
            if state & 0x80 == 0 {
                magnitude
            } else {
                -magnitude
            }
        })
        .collect()
}

#[test]
fn every_mode_round_trips() {
    let bands = [BandKind::Ll, BandKind::Hl, BandKind::Lh, BandKind::Hh];
    for style in [0, BYPASS, RESET, TERMINATE_ALL, CAUSAL, SEGMENTATION, 0x3F] {
        for (i, (width, height)) in [(1, 1), (4, 4), (13, 7), (64, 64), (3, 18)]
            .into_iter()
            .enumerate()
        {
            let values = samples(width * height, 77 + i as u32 + u32::from(style) * 31);
            if values.iter().all(|&v| v == 0) {
                continue;
            }
            let band = bands[i % 4];
            let (planes, segments) = encode(&values, (width, height), band, style);
            let got = decode(&BlockInput {
                width,
                height,
                band,
                style,
                planes,
                segments: &segments,
            });
            let got: Vec<i32> = got.iter().map(|&v| (v / 2) as i32).collect();
            assert_eq!(got, values, "modo {style:#x}, {width}x{height}");
        }
    }
}

#[test]
fn truncated_block_keeps_the_high_planes() {
    let values = samples(256, 5);
    let (planes, mut segments) = encode(&values, (16, 16), BandKind::Ll, TERMINATE_ALL);
    segments.truncate(segments.len() - 6);
    let got = decode(&BlockInput {
        width: 16,
        height: 16,
        band: BandKind::Ll,
        style: TERMINATE_ALL,
        planes,
        segments: &segments,
    });
    for (&v, &g) in values.iter().zip(&got) {
        assert!((i64::from(v) - g / 2).abs() < 4, "{v} {g}");
    }
}
