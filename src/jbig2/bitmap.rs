//! Mapas de un bit de JBIG2, un byte por píxel (1 es negro), y el presupuesto
//! de trabajo que acota lo que un fichero puede pedir.

use super::bad;
use crate::error::Error;

/// Píxeles de un mapa como mucho.
const MAX_PIXELS: u64 = 1 << 28;
/// Píxeles decodificados y compuestos en todo un flujo como mucho.
const MAX_WORK: u64 = 1 << 30;

/// Lo que queda por gastar.
pub(super) struct Budget(u64);

impl Budget {
    pub(super) fn new() -> Self {
        Self(MAX_WORK)
    }

    pub(super) fn spend(&mut self, units: u64) -> Result<(), Error> {
        self.0 = self
            .0
            .checked_sub(units)
            .ok_or_else(|| bad("demasiado trabajo"))?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Bitmap {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// Operadores de combinación (7.4.1.5); el orden es el de su código.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Op {
    Or,
    And,
    Xor,
    Xnor,
    Replace,
}

impl Op {
    pub(super) fn from_code(code: u8) -> Self {
        match code {
            0 => Op::Or,
            1 => Op::And,
            2 => Op::Xor,
            3 => Op::Xnor,
            _ => Op::Replace,
        }
    }
}

impl Bitmap {
    /// Un mapa de `width` por `height` lleno de `fill`, cargado al presupuesto.
    pub(super) fn new(
        width: u64,
        height: u64,
        fill: u8,
        budget: &mut Budget,
    ) -> Result<Self, Error> {
        let pixels = width.saturating_mul(height);
        if width > MAX_PIXELS || height > MAX_PIXELS || pixels > MAX_PIXELS {
            return Err(bad("mapa demasiado grande"));
        }
        // Una fila vacía también cuesta: sin esto, alturas enormes serían gratis.
        budget.spend(pixels.max(height))?;
        Ok(Self {
            width: width as usize,
            height: height as usize,
            data: vec![fill; pixels as usize],
        })
    }

    #[inline]
    pub(super) fn get(&self, x: i64, y: i64) -> u8 {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return 0;
        }
        self.data[y as usize * self.width + x as usize]
    }

    /// Pinta `source` con su esquina superior izquierda en `(x, y)`; lo que se
    /// salga se recorta.
    pub(super) fn combine(&mut self, source: &Bitmap, x: i64, y: i64, op: Op) {
        let left = (-x).clamp(0, source.width as i64) as usize;
        let top = (-y).clamp(0, source.height as i64) as usize;
        let right = (self.width as i64 - x).clamp(0, source.width as i64) as usize;
        let bottom = (self.height as i64 - y).clamp(0, source.height as i64) as usize;
        if right <= left {
            return;
        }
        for row in top..bottom {
            let from = &source.data[row * source.width..][left..right];
            let at = (y + row as i64) as usize * self.width + (x + left as i64) as usize;
            let to = &mut self.data[at..at + (right - left)];
            let pairs = to.iter_mut().zip(from);
            match op {
                Op::Or => pairs.for_each(|(d, &s)| *d |= s),
                Op::And => pairs.for_each(|(d, &s)| *d &= s),
                Op::Xor => pairs.for_each(|(d, &s)| *d ^= s),
                Op::Xnor => pairs.for_each(|(d, &s)| *d ^= s ^ 1),
                Op::Replace => to.copy_from_slice(from),
            }
        }
    }

    /// El trozo de `width` columnas que empieza en `x`.
    pub(super) fn columns(
        &self,
        x: usize,
        width: usize,
        budget: &mut Budget,
    ) -> Result<Self, Error> {
        let mut out = Self::new(width as u64, self.height as u64, 0, budget)?;
        out.combine(self, -(x as i64), 0, Op::Replace);
        Ok(out)
    }

    /// Filas empaquetadas a un bit, el de mayor peso primero.
    pub(super) fn from_packed(
        packed: &[u8],
        width: usize,
        height: usize,
        budget: &mut Budget,
    ) -> Result<Self, Error> {
        let mut out = Self::new(width as u64, height as u64, 0, budget)?;
        if width == 0 {
            return Ok(out);
        }
        let stride = width.div_ceil(8);
        for (row, bytes) in out.data.chunks_mut(width).zip(packed.chunks(stride)) {
            for (x, pixel) in row.iter_mut().enumerate() {
                *pixel = bytes.get(x / 8).map_or(0, |b| (b >> (7 - x % 8)) & 1);
            }
        }
        Ok(out)
    }
}
