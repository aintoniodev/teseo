//! Al quitar `n` niveles, la muestra `k` de la banda baja está en el píxel
//! `2^n k` de la imagen entera, pero quien la dibuja la pone en el centro de los
//! `2^n` píxeles que cubre. Se remuestrea en esos centros.

use super::{Plane, Samples};

/// Cuántas muestras hay que desplazar un eje: `origin` es la esquina del
/// componente entero, que con origen impar cambia de lado.
pub(super) fn offset(origin: u32, levels: u32) -> f32 {
    let step = 1u64 << levels.min(24);
    let first = u64::from(origin).div_ceil(step) * step - u64::from(origin);
    ((step - 1) as f32 / 2.0 - first as f32) / step as f32
}

/// Interpolación de cuatro puntos en `k + offset`, repitiendo los bordes.
struct Shift {
    base: isize,
    weights: [f32; 4],
}

impl Shift {
    fn new(offset: f32) -> Self {
        let base = offset.floor();
        let f = offset - base;
        Self {
            base: base as isize,
            weights: [
                -f * (f - 1.0) * (f - 2.0) / 6.0,
                (f + 1.0) * (f - 1.0) * (f - 2.0) / 2.0,
                -(f + 1.0) * f * (f - 2.0) / 2.0,
                (f + 1.0) * f * (f - 1.0) / 6.0,
            ],
        }
    }

    fn line<T: Copy + Into<u32>>(&self, line: &[T], max: f32, out: &mut [u32]) {
        let last = line.len() as isize - 1;
        for (k, slot) in out.iter_mut().enumerate() {
            let sum: f32 = (0..4)
                .map(|j| {
                    let at = (k as isize + self.base + j - 1).clamp(0, last);
                    let value: u32 = line[at as usize].into();
                    self.weights[j as usize] * value as f32
                })
                .sum();
            *slot = sum.round().clamp(0.0, max) as u32;
        }
    }
}

fn apply<T: Copy + Into<u32>>(
    data: &mut [T],
    (width, height): (usize, usize),
    (across, down): (Shift, Shift),
    max: f32,
    narrow: impl Fn(u32) -> T,
) {
    let mut out = vec![0u32; width.max(height)];
    let mut line = Vec::with_capacity(width.max(height));
    for row in data.chunks_exact_mut(width) {
        line.clear();
        line.extend_from_slice(row);
        across.line(&line, max, &mut out[..width]);
        for (slot, &value) in row.iter_mut().zip(&out) {
            *slot = narrow(value);
        }
    }
    for x in 0..width {
        line.clear();
        line.extend(data[x..].iter().step_by(width).copied());
        down.line(&line, max, &mut out[..height]);
        for (slot, &value) in data[x..].iter_mut().step_by(width).zip(&out) {
            *slot = narrow(value);
        }
    }
}

/// Desplaza el plano `(x, y)` muestras.
pub(super) fn shift(plane: &mut Plane, (x, y): (f32, f32)) {
    let size = (plane.width, plane.height);
    if size.0 == 0 || size.1 == 0 {
        return;
    }
    let max = ((1u32 << plane.depth.min(16)) - 1) as f32;
    let shifts = (Shift::new(x), Shift::new(y));
    match &mut plane.data {
        Samples::Byte(data) => apply(data, size, shifts, max, |v| v as u8),
        Samples::Word(data) => apply(data, size, shifts, max, |v| v as u16),
    }
}

#[cfg(test)]
mod tests {
    use super::{offset, shift};
    use crate::jpx::{Plane, Samples};

    #[test]
    fn samples_move_to_the_centre_of_what_they_cover() {
        // Un nivel: un cuarto de muestra; con origen impar, al otro lado.
        assert_eq!(offset(0, 1), 0.25);
        assert_eq!(offset(1, 1), -0.25);
        assert_eq!(offset(0, 2), 0.375);
        let ramp: Vec<u8> = (0..8).map(|i| i * 20).collect();
        let mut plane = Plane {
            depth: 8,
            dx: 1,
            dy: 1,
            origin: (0, 0),
            width: 8,
            height: 1,
            data: Samples::Byte(ramp),
        };
        shift(&mut plane, (0.25, 0.25));
        assert_eq!(&plane.data.words()[1..6], [25, 45, 65, 85, 105]);
    }
}
