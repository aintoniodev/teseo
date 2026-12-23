//! El decodificador aritmético MQ (anexo E) y sus enteros (anexo A).

/// `(Qe, siguiente tras MPS, siguiente tras LPS, intercambia el MPS)` (tabla
/// E.1).
const STATES: [(u16, u8, u8, u8); 47] = [
    (0x5601, 1, 1, 1),
    (0x3401, 2, 6, 0),
    (0x1801, 3, 9, 0),
    (0x0ac1, 4, 12, 0),
    (0x0521, 5, 29, 0),
    (0x0221, 38, 33, 0),
    (0x5601, 7, 6, 1),
    (0x5401, 8, 14, 0),
    (0x4801, 9, 14, 0),
    (0x3801, 10, 14, 0),
    (0x3001, 11, 17, 0),
    (0x2401, 12, 18, 0),
    (0x1c01, 13, 20, 0),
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
    (0x1c01, 25, 22, 0),
    (0x1801, 26, 23, 0),
    (0x1601, 27, 24, 0),
    (0x1401, 28, 25, 0),
    (0x1201, 29, 26, 0),
    (0x1101, 30, 27, 0),
    (0x0ac1, 31, 28, 0),
    (0x09c1, 32, 29, 0),
    (0x08a1, 33, 30, 0),
    (0x0521, 34, 31, 0),
    (0x0441, 35, 32, 0),
    (0x02a1, 36, 33, 0),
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

/// Un contexto: el estado por dos más el símbolo más probable.
pub(super) type Context = u8;

pub(super) struct Mq<'a> {
    data: &'a [u8],
    at: usize,
    c: u32,
    a: u32,
    ct: u32,
}

impl<'a> Mq<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        let mut mq = Self {
            data,
            at: 0,
            c: u32::from(data.first().copied().unwrap_or(0xff)) << 16,
            a: 0x8000,
            ct: 0,
        };
        mq.byte_in();
        mq.c <<= 7;
        mq.ct -= 7;
        mq
    }

    /// Pasado el final se leen unos, como ante un marcador.
    fn byte_in(&mut self) {
        let byte = |i: usize| self.data.get(i).copied().unwrap_or(0xff);
        let next = byte(self.at + 1);
        if byte(self.at) != 0xff {
            self.at += 1;
            self.c = self.c.wrapping_add(u32::from(next) << 8);
            self.ct = 8;
        } else if next > 0x8f {
            self.c = self.c.wrapping_add(0xff00);
            self.ct = 8;
        } else {
            self.at += 1;
            self.c = self.c.wrapping_add(u32::from(next) << 9);
            self.ct = 7;
        }
    }

    #[inline]
    pub(super) fn bit(&mut self, context: &mut Context) -> u8 {
        let (qe, nmps, nlps, switch) = STATES[usize::from(*context >> 1)];
        let qe = u32::from(qe);
        let mps = *context & 1;
        self.a -= qe;
        let lps;
        if (self.c >> 16) < qe {
            // Camino del menos probable, con su posible intercambio.
            lps = self.a >= qe;
            self.a = qe;
        } else {
            self.c -= qe << 16;
            if self.a & 0x8000 != 0 {
                return mps;
            }
            lps = self.a < qe;
        }
        let bit = if lps {
            *context = (nlps << 1) | (mps ^ switch);
            mps ^ 1
        } else {
            *context = (nmps << 1) | mps;
            mps
        };
        self.renormalize();
        bit
    }

    #[inline]
    fn renormalize(&mut self) {
        loop {
            if self.ct == 0 {
                self.byte_in();
            }
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.a & 0x8000 != 0 {
                return;
            }
        }
    }
}

/// Los 512 contextos de un procedimiento de enteros (IADH, IAFS…).
#[derive(Clone)]
pub(super) struct Integer([Context; 512]);

impl Default for Integer {
    fn default() -> Self {
        Self([0; 512])
    }
}

impl Integer {
    /// El entero siguiente; `None` es fuera de banda.
    pub(super) fn decode(&mut self, mq: &mut Mq<'_>) -> Option<i64> {
        let mut previous = 1usize;
        let mut bit = |mq: &mut Mq<'_>| {
            let d = mq.bit(&mut self.0[previous]);
            let next = (previous << 1) | usize::from(d);
            previous = if previous < 256 {
                next
            } else {
                (next & 511) | 256
            };
            d
        };
        let negative = bit(mq) == 1;
        let mut ones = 0;
        while ones < 5 && bit(mq) == 1 {
            ones += 1;
        }
        let (width, base) = [(2, 0), (4, 4), (6, 20), (8, 84), (12, 340), (32, 4436)][ones];
        let mut value = 0i64;
        for _ in 0..width {
            value = (value << 1) | i64::from(bit(mq));
        }
        value += base;
        match (negative, value) {
            (true, 0) => None,
            (true, v) => Some(-v),
            (false, v) => Some(v),
        }
    }
}

/// El procedimiento IAID de `length` bits.
pub(super) fn symbol_id(mq: &mut Mq<'_>, contexts: &mut [Context], length: u32) -> usize {
    let mut previous = 1usize;
    for _ in 0..length {
        previous = (previous << 1) | usize::from(mq.bit(&mut contexts[previous]));
    }
    previous - (1 << length)
}
