//! Árboles de etiquetas (ISO/IEC 15444-1, B.10.2) y los bits de las
//! cabeceras de paquete (B.10.1).

/// Bits con un cero de relleno detrás de cada byte `FF`.
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    byte: u8,
    left: u32,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            byte: 0,
            left: 0,
        }
    }

    /// `None` si los datos se han acabado.
    pub(crate) fn bit(&mut self) -> Option<u32> {
        if self.left == 0 {
            let stuffed = self.byte == 0xFF;
            self.byte = *self.data.get(self.pos)?;
            self.pos += 1;
            self.left = if stuffed { 7 } else { 8 };
        }
        self.left -= 1;
        Some(u32::from(self.byte >> self.left) & 1)
    }

    pub(crate) fn number(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Some(value)
    }

    /// Bytes gastados al terminar la cabecera.
    pub(crate) fn finish(self) -> usize {
        self.pos + usize::from(self.left < 8 && self.byte == 0xFF)
    }
}

#[derive(Debug, Clone, Copy)]
struct Node {
    value: u32,
    low: u32,
}

/// Árbol sobre una rejilla de hojas; cada nivel reduce a la mitad.
#[derive(Debug)]
pub(crate) struct TagTree {
    nodes: Vec<Node>,
    /// Inicio y ancho de cada nivel, de las hojas a la raíz.
    levels: Vec<(usize, usize)>,
}

impl TagTree {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let mut levels = Vec::new();
        let (mut w, mut h, mut start) = (width.max(1), height.max(1), 0);
        loop {
            levels.push((start, w));
            start += w * h;
            if w == 1 && h == 1 {
                break;
            }
            (w, h) = (w.div_ceil(2), h.div_ceil(2));
        }
        let empty = Node {
            value: u32::MAX,
            low: 0,
        };
        Self {
            nodes: vec![empty; start],
            levels,
        }
    }

    /// Indica si el valor de la hoja `(x, y)` es menor que `threshold`,
    /// leyendo los bits que hagan falta. `None` si los datos se acaban.
    pub(crate) fn below(
        &mut self,
        (x, y): (usize, usize),
        threshold: u32,
        bits: &mut Bits<'_>,
    ) -> Option<bool> {
        let mut low = 0;
        for level in (0..self.levels.len()).rev() {
            let (start, width) = self.levels[level];
            let node = &mut self.nodes[start + (y >> level) * width + (x >> level)];
            low = low.max(node.low);
            while low < threshold && low < node.value {
                if bits.bit()? == 1 {
                    node.value = low;
                } else {
                    low += 1;
                }
            }
            node.low = low;
        }
        Some(self.nodes[y * self.levels[0].1 + x].value < threshold)
    }
}
