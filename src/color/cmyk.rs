//! `DeviceCMYK` sin perfil a RGB.
//!
//! ISO 32000 deja la conversión al dispositivo. La resta del negro (10.4) da un
//! cian y un negro que ningún lector de uso corriente enseña, así que se
//! interpola entre los colores de las 16 mezclas sin medias tintas. Son medidos:
//! la mediana, canal a canal, de lo que pintan PDFium, Poppler y PDFKit con
//! parches propios. El 0 % es blanco puro y el 400 %, negro puro.

use std::cell::Cell;

thread_local! {
    /// Si este hilo está construyendo el grupo de una máscara de luminosidad.
    static DEVICE: Cell<bool> = const { Cell::new(false) };
}

/// Si ahora `to_rgb` usa la fórmula de dispositivo de `backdrop`. Lo que se
/// guarde convertido debe distinguirlo.
pub(crate) fn device_formula() -> bool {
    DEVICE.get()
}

/// Devuelve el modo que había al soltarse.
pub(crate) struct Formula(bool);

impl Drop for Formula {
    fn drop(&mut self) {
        DEVICE.set(self.0);
    }
}

/// En una máscara de luminosidad manda la norma (ISO 32000-1, 11.5.3): el
/// negro puro vale cero, y con los colores medidos no.
#[must_use]
pub(crate) fn use_device_formula(on: bool) -> Formula {
    Formula(DEVICE.replace(on))
}

/// El color de cada esquina; el bit 0 del índice es el cian, el 1 el magenta,
/// el 2 el amarillo y el 3 el negro.
const MEASURED: [[u8; 3]; 16] = [
    [255, 255, 255],
    [0, 173, 239],
    [236, 2, 140],
    [46, 48, 146],
    [255, 241, 1],
    [0, 165, 79],
    [237, 29, 36],
    [54, 53, 57],
    [35, 31, 32],
    [0, 7, 36],
    [28, 0, 0],
    [0, 0, 2],
    [25, 26, 0],
    [0, 11, 0],
    [25, 0, 0],
    [0, 0, 0],
];

/// Las esquinas en 0..1, con un cuarto carril de relleno para vectorizar.
const CORNERS: [[f32; 4]; 16] = {
    let mut out = [[0.0; 4]; 16];
    let mut i = 0;
    while i < 16 {
        let mut c = 0;
        while c < 3 {
            out[i][c] = MEASURED[i][c] as f32 / 255.0;
            c += 1;
        }
        i += 1;
    }
    out
};

#[inline(always)]
fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

/// Interpolación multilineal; las tintas se recortan a 0..1.
#[inline]
pub(crate) fn to_rgb(inks: [f32; 4]) -> [f32; 3] {
    if device_formula() {
        return backdrop(inks);
    }
    let [c, m, y, k] = inks.map(|v| v.clamp(0.0, 1.0));
    let cyan: [[f32; 4]; 8] = std::array::from_fn(|i| mix(CORNERS[2 * i], CORNERS[2 * i + 1], c));
    let magenta: [[f32; 4]; 4] = std::array::from_fn(|i| mix(cyan[2 * i], cyan[2 * i + 1], m));
    let yellow: [[f32; 4]; 2] = std::array::from_fn(|i| mix(magenta[2 * i], magenta[2 * i + 1], y));
    let [r, g, b, _] = mix(yellow[0], yellow[1], k);
    [r, g, b]
}

/// La fórmula de dispositivo: con ella el negro vale luminancia cero.
pub(crate) fn backdrop([c, m, y, k]: [f32; 4]) -> [f32; 3] {
    [c, m, y].map(|ink| 1.0 - (ink.clamp(0.0, 1.0) + k.clamp(0.0, 1.0)).min(1.0))
}

/// Filas de muestras CMYK de 8 bits a RGB de 8.
pub(crate) struct Bytes {
    /// La tinta de cada muestra posible, ya pasada por `/Decode`.
    inks: [[f32; 256]; 4],
    /// El último píxel: en las zonas lisas se repite.
    last: ([u16; 4], [u8; 3]),
}

impl Bytes {
    pub(crate) fn new(decode: &[(f64, f64)]) -> Self {
        let inks = std::array::from_fn(|channel| {
            let (low, high) = decode.get(channel).copied().unwrap_or((0.0, 1.0));
            std::array::from_fn(|v| (low + v as f64 * (high - low) / 255.0) as f32)
        });
        let mut new = Self {
            inks,
            last: ([0; 4], [0; 3]),
        };
        new.last.1 = new.convert([0; 4]);
        new
    }

    fn convert(&self, pixel: [u16; 4]) -> [u8; 3] {
        let inks = std::array::from_fn(|i| self.inks[i][usize::from(pixel[i] & 0xff)]);
        to_rgb(inks).map(|v| (v * 255.0 + 0.5) as u8)
    }

    pub(crate) fn row(&mut self, samples: &[u16], out: &mut Vec<u8>) {
        for &pixel in samples.as_chunks::<4>().0 {
            if pixel != self.last.0 {
                self.last = (pixel, self.convert(pixel));
            }
            out.extend_from_slice(&self.last.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Bytes, to_rgb};

    fn bytes(inks: [f32; 4]) -> [u8; 3] {
        to_rgb(inks).map(|v| (v * 255.0 + 0.5) as u8)
    }

    #[test]
    fn no_ink_is_white_and_all_inks_are_black() {
        assert_eq!(bytes([0.0; 4]), [255, 255, 255]);
        assert_eq!(bytes([1.0; 4]), [0, 0, 0]);
        assert_eq!(bytes([-1.0, 0.0, 0.0, 0.0]), [255, 255, 255]);
        assert_eq!(bytes([2.0; 4]), [0, 0, 0]);
    }

    #[test]
    fn pure_inks_are_the_measured_corners_and_halves_lie_between() {
        assert_eq!(bytes([1.0, 0.0, 0.0, 0.0]), [0, 173, 239]);
        assert_eq!(bytes([0.0, 0.0, 0.0, 1.0]), [35, 31, 32]);
        assert_eq!(bytes([0.5, 0.0, 0.0, 0.0]), [128, 214, 247]);
    }

    #[test]
    fn rows_apply_decode() {
        // `/Decode [1 0]`, como los JPEG CMYK de Adobe: 255 es sin tinta.
        let mut converter = Bytes::new(&[(1.0, 0.0); 4]);
        let mut out = Vec::new();
        converter.row(&[255, 255, 255, 255, 0, 0, 0, 0], &mut out);
        assert_eq!(out, [255, 255, 255, 0, 0, 0]);
    }
}
