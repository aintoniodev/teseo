//! Decodificación de un bloque de código (ISO/IEC 15444-1, anexo D): planos
//! de bits con las tres pasadas y sus modos.

use super::mq::{CTX_RUN, CTX_UNIFORM, Contexts, Mq, Raw};

/// Modos del estilo de bloque (tabla A.19).
pub(crate) const BYPASS: u8 = 0x01;
pub(crate) const RESET: u8 = 0x02;
pub(crate) const TERMINATE_ALL: u8 = 0x04;
pub(crate) const CAUSAL: u8 = 0x08;
pub(crate) const SEGMENTATION: u8 = 0x20;

/// Sub-banda: decide las tablas de contexto. `HL` es paso alto horizontal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BandKind {
    Ll,
    Hl,
    Lh,
    Hh,
}

/// Trozo de datos que termina un decodificador, con sus pasadas.
#[derive(Debug, Default, Clone)]
pub(crate) struct Segment {
    pub passes: u32,
    pub data: Vec<u8>,
}

/// Lo que hace falta para decodificar un bloque.
pub(crate) struct BlockInput<'a> {
    pub width: usize,
    pub height: usize,
    pub band: BandKind,
    pub style: u8,
    /// Planos de bits que se codifican, ya sin los planos a cero.
    pub planes: u32,
    pub segments: &'a [Segment],
}

/// Bits de cada muestra: qué vecinos son ya significativos (0-7), el signo de
/// los cuatro que comparten lado (8-11) y el estado propio.
const W: u16 = 1;
const E: u16 = 2;
const N: u16 = 4;
const S: u16 = 8;
const NW: u16 = 16;
const NE: u16 = 32;
const SW: u16 = 64;
const SE: u16 = 128;
const NEIGHBOURS: u16 = 0xFF;
const SIGNIFICANT: u16 = 1 << 12;
const VISITED: u16 = 1 << 13;
const REFINED: u16 = 1 << 14;

const fn bit(mask: u16, which: u16) -> u8 {
    (mask & which != 0) as u8
}

/// Contexto de codificación de ceros (tabla D.1) según los vecinos.
const fn zero_context(band: BandKind, mask: u16) -> u8 {
    let mut h = bit(mask, W) + bit(mask, E);
    let mut v = bit(mask, N) + bit(mask, S);
    let d = bit(mask, NW) + bit(mask, NE) + bit(mask, SW) + bit(mask, SE);
    if matches!(band, BandKind::Hh) {
        let hv = h + v;
        return match (d, hv) {
            (3.., _) => 8,
            (2, 1..) => 7,
            (2, 0) => 6,
            (1, 2..) => 5,
            (1, 1) => 4,
            (1, 0) => 3,
            (0, 2..) => 2,
            (0, 1) => 1,
            _ => 0,
        };
    }
    if matches!(band, BandKind::Hl) {
        (h, v) = (v, h);
    }
    match (h, v, d) {
        (2.., _, _) => 8,
        (1, 1.., _) => 7,
        (1, 0, 1..) => 6,
        (1, 0, 0) => 5,
        (0, 2.., _) => 4,
        (0, 1, _) => 3,
        (0, 0, 2..) => 2,
        (0, 0, 1) => 1,
        _ => 0,
    }
}

const fn zero_table(band: BandKind) -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut mask = 0;
    while mask < 256 {
        table[mask] = zero_context(band, mask as u16);
        mask += 1;
    }
    table
}

const ZERO: [[u8; 256]; 4] = [
    zero_table(BandKind::Ll),
    zero_table(BandKind::Hl),
    zero_table(BandKind::Lh),
    zero_table(BandKind::Hh),
];

/// Contexto y bit de inversión del signo (tablas D.2 y D.3).
fn sign_context(flags: u16) -> (usize, u8) {
    let side = |significant: u16, negative: u16| -> i32 {
        if flags & significant == 0 {
            0
        } else if flags & negative != 0 {
            -1
        } else {
            1
        }
    };
    let h = (side(W, W << 8) + side(E, E << 8)).clamp(-1, 1);
    let v = (side(N, N << 8) + side(S, S << 8)).clamp(-1, 1);
    let flip = u8::from(h < 0 || (h == 0 && v < 0));
    let (h, v) = if flip == 1 { (-h, -v) } else { (h, v) };
    let context = match (h, v) {
        (1, 1) => 13,
        (1, 0) => 12,
        (1, _) => 11,
        (0, 1) => 10,
        _ => 9,
    };
    (context, flip)
}

struct Block {
    width: usize,
    height: usize,
    /// `width + 2` por `height + 2`, con un borde que nadie lee.
    flags: Vec<u16>,
    stride: usize,
    /// El doble de cada magnitud, para guardar el punto medio (E.1.1.2).
    values: Vec<u64>,
    zero: &'static [u8; 256],
    causal: bool,
    contexts: Contexts,
}

/// Recorre las muestras por franjas de cuatro filas (D.1).
macro_rules! stripes {
    ($block:expr, $x:ident, $top:ident, $rows:ident, $body:block) => {
        let mut $top = 0;
        while $top < $block.height {
            let $rows = 4.min($block.height - $top);
            for $x in 0..$block.width {
                $body
            }
            $top += 4;
        }
    };
}

impl Block {
    fn at(&self, x: usize, y: usize) -> usize {
        (y + 1) * self.stride + x + 1
    }

    /// Marca la muestra como significativa y avisa a sus ocho vecinas.
    fn become_significant(&mut self, x: usize, y: usize, negative: u8, plane: u32) {
        let (at, stride) = (self.at(x, y), self.stride);
        let negative = u16::from(negative);
        self.values[y * self.width + x] = 3 << plane;
        let f = &mut self.flags;
        f[at] |= SIGNIFICANT | (negative << 15);
        f[at - 1] |= E | (negative * (E << 8));
        f[at + 1] |= W | (negative * (W << 8));
        f[at + stride] |= N | (negative * (N << 8));
        f[at + stride - 1] |= NE;
        f[at + stride + 1] |= NW;
        // Con causalidad vertical la franja de arriba no ve a esta (D.7).
        if !(self.causal && y.is_multiple_of(4)) {
            f[at - stride] |= S | (negative * (S << 8));
            f[at - stride - 1] |= SE;
            f[at - stride + 1] |= SW;
        }
    }

    fn sign(&mut self, mq: &mut Mq<'_>, at: usize) -> u8 {
        let (context, flip) = sign_context(self.flags[at]);
        mq.decode(&mut self.contexts, context) ^ flip
    }

    fn propagation(&mut self, mq: &mut Mq<'_>, plane: u32) {
        stripes!(self, x, top, rows, {
            for y in top..top + rows {
                let at = self.at(x, y);
                let flags = self.flags[at];
                if flags & SIGNIFICANT != 0 || flags & NEIGHBOURS == 0 {
                    continue;
                }
                let context = usize::from(self.zero[usize::from(flags & NEIGHBOURS)]);
                if mq.decode(&mut self.contexts, context) == 1 {
                    let negative = self.sign(mq, at);
                    self.become_significant(x, y, negative, plane);
                }
                self.flags[at] |= VISITED;
            }
        });
    }

    fn propagation_raw(&mut self, raw: &mut Raw<'_>, plane: u32) {
        stripes!(self, x, top, rows, {
            for y in top..top + rows {
                let at = self.at(x, y);
                let flags = self.flags[at];
                if flags & SIGNIFICANT != 0 || flags & NEIGHBOURS == 0 {
                    continue;
                }
                if raw.bit() == 1 {
                    let negative = raw.bit();
                    self.become_significant(x, y, negative, plane);
                }
                self.flags[at] |= VISITED;
            }
        });
    }

    /// Pasada de refinamiento; `next` da cada bit según su contexto.
    fn refinement(&mut self, plane: u32, mut next: impl FnMut(&mut Contexts, usize) -> u8) {
        stripes!(self, x, top, rows, {
            for y in top..top + rows {
                let at = self.at(x, y);
                let flags = self.flags[at];
                if flags & (SIGNIFICANT | VISITED) != SIGNIFICANT {
                    continue;
                }
                let context = if flags & REFINED != 0 {
                    16
                } else {
                    14 + usize::from(flags & NEIGHBOURS != 0)
                };
                let bit = next(&mut self.contexts, context);
                let value = &mut self.values[y * self.width + x];
                let half = 1u64 << plane;
                *value = if bit == 1 {
                    *value + half
                } else {
                    value.saturating_sub(half)
                };
                self.flags[at] |= REFINED;
            }
        });
    }

    /// Las cuatro muestras de la columna siguen sin codificar y sin vecinos.
    fn quiet_column(&self, x: usize, top: usize) -> bool {
        (top..top + 4)
            .all(|y| self.flags[self.at(x, y)] & (SIGNIFICANT | VISITED | NEIGHBOURS) == 0)
    }

    fn cleanup(&mut self, mq: &mut Mq<'_>, plane: u32) {
        stripes!(self, x, top, rows, {
            let mut first = top;
            if rows == 4 && self.quiet_column(x, top) {
                if mq.decode(&mut self.contexts, CTX_RUN) == 0 {
                    continue;
                }
                let high = mq.decode(&mut self.contexts, CTX_UNIFORM);
                let low = mq.decode(&mut self.contexts, CTX_UNIFORM);
                let y = top + usize::from(high * 2 + low);
                let negative = self.sign(mq, self.at(x, y));
                self.become_significant(x, y, negative, plane);
                first = y + 1;
            }
            for y in first..top + rows {
                let at = self.at(x, y);
                let flags = self.flags[at];
                if flags & (SIGNIFICANT | VISITED) == 0 {
                    let context = usize::from(self.zero[usize::from(flags & NEIGHBOURS)]);
                    if mq.decode(&mut self.contexts, context) == 1 {
                        let negative = self.sign(mq, at);
                        self.become_significant(x, y, negative, plane);
                    }
                }
                self.flags[at] &= !VISITED;
            }
        });
    }

    /// El símbolo `1010` que cierra cada plano (D.5). Si no sale, el flujo
    /// está dañado.
    fn segmentation(&mut self, mq: &mut Mq<'_>) -> bool {
        let mut symbol = 0u8;
        for _ in 0..4 {
            symbol = (symbol << 1) | mq.decode(&mut self.contexts, CTX_UNIFORM);
        }
        symbol == 0xA
    }
}

/// Indica si la pasada `pass` (desde 0) va en crudo (tabla D.9).
pub(crate) fn is_raw(style: u8, pass: u32) -> bool {
    style & BYPASS != 0 && pass >= 10 && !pass.is_multiple_of(3)
}

/// El doble de cada coeficiente, con signo, en `width * height`.
pub(crate) fn decode(input: &BlockInput<'_>) -> Vec<i64> {
    let (width, height) = (input.width, input.height);
    let mut block = Block {
        width,
        height,
        flags: vec![0; (width + 2) * (height + 2)],
        stride: width + 2,
        values: vec![0; width * height],
        zero: &ZERO[input.band as usize],
        causal: input.style & CAUSAL != 0,
        contexts: Contexts::new(),
    };
    run_passes(&mut block, input);
    let mut out = vec![0i64; width * height];
    for (y, row) in out.chunks_exact_mut(width.max(1)).enumerate() {
        for (x, slot) in row.iter_mut().enumerate() {
            let value = block.values[y * width + x] as i64;
            let negative = block.flags[block.at(x, y)] & (1 << 15) != 0;
            *slot = if negative { -value } else { value };
        }
    }
    out
}

/// Recorre las pasadas de todos los segmentos mientras queden planos.
fn run_passes(block: &mut Block, input: &BlockInput<'_>) {
    let planes = input.planes.min(62);
    if planes == 0 {
        return;
    }
    let total = 3 * planes - 2;
    let mut pass = 0;
    for segment in input.segments {
        let count = segment.passes.min(total - pass);
        if count == 0 {
            break;
        }
        let raw_segment = is_raw(input.style, pass);
        let mut mq = Mq::new(if raw_segment { &[] } else { &segment.data });
        let mut raw = Raw::new(if raw_segment { &segment.data } else { &[] });
        for _ in 0..count {
            let plane = planes - 1 - pass.div_ceil(3);
            match (pass % 3, is_raw(input.style, pass)) {
                (1, false) => block.propagation(&mut mq, plane),
                (1, true) => block.propagation_raw(&mut raw, plane),
                (2, false) => block.refinement(plane, |c, cx| mq.decode(c, cx)),
                (2, true) => block.refinement(plane, |_, _| raw.bit()),
                _ => {
                    block.cleanup(&mut mq, plane);
                    if input.style & SEGMENTATION != 0 && !block.segmentation(&mut mq) {
                        return;
                    }
                }
            }
            if input.style & RESET != 0 {
                block.contexts = Contexts::new();
            }
            pass += 1;
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
