//! Decodificador aritmético MQ (ISO/IEC 15444-1, anexo C) y lector de bits en
//! crudo de las pasadas sin codificación aritmética (D.6).

/// Una fila de la tabla C.2: probabilidad, siguiente estado tras el símbolo
/// más probable, tras el menos probable y si este cambia el más probable.
struct State {
    qe: u16,
    nmps: u8,
    nlps: u8,
    switch: bool,
}

macro_rules! states {
    ($(($qe:literal, $mps:literal, $lps:literal, $sw:literal)),* $(,)?) => {
        [$(State { qe: $qe, nmps: $mps, nlps: $lps, switch: $sw != 0 }),*]
    };
}

const STATES: [State; 47] = states![
    (0x5601, 1, 1, 1),
    (0x3401, 2, 6, 0),
    (0x1801, 3, 9, 0),
    (0x0AC1, 4, 12, 0),
    (0x0521, 5, 29, 0),
    (0x0221, 38, 33, 0),
    (0x5601, 7, 6, 1),
    (0x5401, 8, 14, 0),
    (0x4801, 9, 14, 0),
    (0x3801, 10, 14, 0),
    (0x3001, 11, 17, 0),
    (0x2401, 12, 18, 0),
    (0x1C01, 13, 20, 0),
    (0x1601, 29, 21, 0),
    (0x5601, 15, 14, 1),
    (0x5401, 16, 14, 0),
    (0x5101, 17, 15, 0),
    (0x4801, 18, 16, 0),
    (0x3801, 19, 17, 0),
    (0x3401, 20, 18, 0),
    (0x3001, 21, 19, 0),
    (0x2801, 22, 19, 0),
    (0x2401, 23, 20, 0),
    (0x2201, 24, 21, 0),
    (0x1C01, 25, 22, 0),
    (0x1801, 26, 23, 0),
    (0x1601, 27, 24, 0),
    (0x1401, 28, 25, 0),
    (0x1201, 29, 26, 0),
    (0x1101, 30, 27, 0),
    (0x0AC1, 31, 28, 0),
    (0x09C1, 32, 29, 0),
    (0x08A1, 33, 30, 0),
    (0x0521, 34, 31, 0),
    (0x0441, 35, 32, 0),
    (0x02A1, 36, 33, 0),
    (0x0221, 37, 34, 0),
    (0x0141, 38, 35, 0),
    (0x0111, 39, 36, 0),
    (0x0085, 40, 37, 0),
    (0x0049, 41, 38, 0),
    (0x0025, 42, 39, 0),
    (0x0015, 43, 40, 0),
    (0x0009, 44, 41, 0),
    (0x0005, 45, 42, 0),
    (0x0001, 45, 43, 0),
    (0x5601, 46, 46, 0),
];

/// Contextos de la codificación de bloques (tabla D.7).
pub(crate) const CONTEXTS: usize = 19;
pub(crate) const CTX_RUN: usize = 17;
pub(crate) const CTX_UNIFORM: usize = 18;

/// Estado adaptativo de cada contexto: índice en la tabla y símbolo más
/// probable, juntos en un byte (`índice << 1 | mps`).
#[derive(Clone)]
pub(crate) struct Contexts([u8; CONTEXTS]);

impl Contexts {
    pub(crate) fn new() -> Self {
        let mut states = [0u8; CONTEXTS];
        states[0] = 4 << 1;
        states[CTX_RUN] = 3 << 1;
        states[CTX_UNIFORM] = 46 << 1;
        Self(states)
    }

    /// La probabilidad del contexto y su símbolo, para el codificador de
    /// prueba.
    #[cfg(test)]
    pub(crate) fn probability(&self, cx: usize) -> (u32, u8) {
        let state = &STATES[usize::from(self.0[cx] >> 1)];
        (u32::from(state.qe), self.0[cx] & 1)
    }

    #[cfg(test)]
    pub(crate) fn adapt(&mut self, cx: usize, more_probable: bool) {
        let mps = self.0[cx] & 1;
        let state = &STATES[usize::from(self.0[cx] >> 1)];
        self.0[cx] = if more_probable {
            (state.nmps << 1) | mps
        } else {
            (state.nlps << 1) | (mps ^ u8::from(state.switch))
        };
    }
}

/// Decodificador MQ sobre un segmento. Pasado su final entran unos (C.3.4).
pub(crate) struct Mq<'a> {
    data: &'a [u8],
    pos: usize,
    c: u32,
    a: u32,
    ct: u32,
}

impl<'a> Mq<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut mq = Self {
            data,
            pos: 0,
            c: 0,
            a: 0x8000,
            ct: 0,
        };
        mq.c = u32::from(mq.byte(0)) << 16;
        mq.byte_in();
        mq.c <<= 7;
        mq.ct -= 7;
        mq
    }

    fn byte(&self, at: usize) -> u8 {
        self.data.get(at).copied().unwrap_or(0xFF)
    }

    fn byte_in(&mut self) {
        if self.byte(self.pos) == 0xFF {
            let next = self.byte(self.pos + 1);
            if next > 0x8F {
                self.c = self.c.wrapping_add(0xFF00);
                self.ct = 8;
            } else {
                self.pos += 1;
                self.c = self.c.wrapping_add(u32::from(next) << 9);
                self.ct = 7;
            }
        } else {
            self.pos += 1;
            self.c = self.c.wrapping_add(u32::from(self.byte(self.pos)) << 8);
            self.ct = 8;
        }
    }

    /// Un símbolo en el contexto `cx` (figura C.15).
    #[inline]
    pub(crate) fn decode(&mut self, contexts: &mut Contexts, cx: usize) -> u8 {
        let slot = &mut contexts.0[cx];
        let mps = *slot & 1;
        let state = &STATES[usize::from(*slot >> 1)];
        let qe = u32::from(state.qe);
        self.a -= qe;
        let upper = (self.c >> 16) >= qe;
        if upper {
            self.c -= qe << 16;
            if self.a & 0x8000 != 0 {
                return mps;
            }
        }
        // El intervalo menor se intercambia con el mayor (C.3.2).
        let exchanged = self.a < qe;
        let most_probable = upper != exchanged;
        if !upper {
            self.a = qe;
        }
        let symbol = if most_probable {
            *slot = (state.nmps << 1) | mps;
            mps
        } else {
            *slot = (state.nlps << 1) | (mps ^ u8::from(state.switch));
            mps ^ 1
        };
        self.renormalize();
        symbol
    }

    fn renormalize(&mut self) {
        loop {
            if self.ct == 0 {
                self.byte_in();
            }
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.a & 0x8000 != 0 {
                break;
            }
        }
    }
}

/// Bits en crudo, con un cero de relleno detrás de cada byte `FF`.
pub(crate) struct Raw<'a> {
    data: &'a [u8],
    pos: usize,
    byte: u8,
    left: u32,
}

impl<'a> Raw<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            byte: 0,
            left: 0,
        }
    }

    #[inline]
    pub(crate) fn bit(&mut self) -> u8 {
        if self.left == 0 {
            let stuffed = self.byte == 0xFF;
            self.byte = self.data.get(self.pos).copied().unwrap_or(0xFF);
            self.pos += 1;
            self.left = if stuffed { 7 } else { 8 };
        }
        self.left -= 1;
        (self.byte >> self.left) & 1
    }
}
