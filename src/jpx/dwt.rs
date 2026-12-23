//! Ondículas inversas 5/3 y 9/7 (ISO/IEC 15444-1, anexo F).

/// Muestras de extensión simétrica a cada lado.
const EXTEND: usize = 4;

/// Columnas que se filtran a la vez, para no recorrer la memoria a saltos.
const LANES: usize = 16;

const ALPHA: f32 = -1.586_134_3;
const BETA: f32 = -0.052_980_117;
const GAMMA: f32 = 0.882_911_1;
const DELTA: f32 = 0.443_506_85;
const K: f32 = 1.230_174_1;

/// Los coeficientes de una ondícula y su reconstrucción en una dimensión.
pub(crate) trait Sample: Copy + Default + Send + Sync {
    /// Filtra `line`, cuyo índice `k` es la coordenada `start + k`.
    fn lift<const L: usize>(line: &mut [[Self; L]], start: usize);
    /// Una señal de una sola muestra en coordenada impar.
    fn lone_odd(self) -> Self;
}

/// `x[k] = f(x[k], x[k-1], x[k+1])` en las coordenadas de paridad `parity`.
#[inline]
fn step<T: Copy, const L: usize>(
    line: &mut [[T; L]],
    start: usize,
    parity: usize,
    f: impl Fn(T, T, T) -> T,
) {
    let mut k = 1 + ((start + 1 + parity) & 1);
    while k + 1 < line.len() {
        let (before, after) = (line[k - 1], line[k + 1]);
        for ((x, a), b) in line[k].iter_mut().zip(before).zip(after) {
            *x = f(*x, a, b);
        }
        k += 2;
    }
}

impl Sample for i32 {
    fn lift<const L: usize>(line: &mut [[i32; L]], start: usize) {
        step(line, start, 0, |x, a, b| {
            x.wrapping_sub(a.wrapping_add(b).wrapping_add(2) >> 2)
        });
        step(line, start, 1, |x, a, b| {
            x.wrapping_add(a.wrapping_add(b) >> 1)
        });
    }

    fn lone_odd(self) -> Self {
        self / 2
    }
}

impl Sample for f32 {
    fn lift<const L: usize>(line: &mut [[f32; L]], start: usize) {
        for (k, lane) in line.iter_mut().enumerate() {
            let scale = if (start + k).is_multiple_of(2) {
                K
            } else {
                1.0 / K
            };
            for x in lane {
                *x *= scale;
            }
        }
        step(line, start, 0, |x, a, b| x - DELTA * (a + b));
        step(line, start, 1, |x, a, b| x - GAMMA * (a + b));
        step(line, start, 0, |x, a, b| x - BETA * (a + b));
        step(line, start, 1, |x, a, b| x - ALPHA * (a + b));
    }

    fn lone_odd(self) -> Self {
        self / 2.0
    }
}

/// Índice de la señal de `len` muestras que ocupa `at` tras extenderla (F.3.7).
fn reflect(at: isize, len: usize) -> usize {
    let period = 2 * (len as isize - 1);
    let m = at.rem_euclid(period);
    m.min(period - m) as usize
}

/// Reconstruye `L` señales de `len` muestras que empiezan en `origin`.
fn filter<T: Sample, const L: usize>(
    line: &mut Vec<[T; L]>,
    (origin, len): (usize, usize),
    load: impl Fn(usize) -> [T; L],
    mut store: impl FnMut(usize, [T; L]),
) {
    if len == 1 {
        let value = load(0);
        store(
            0,
            if origin % 2 == 1 {
                value.map(T::lone_odd)
            } else {
                value
            },
        );
        return;
    }
    line.clear();
    line.extend((0..len + 2 * EXTEND).map(|k| load(reflect(k as isize - EXTEND as isize, len))));
    // Solo importa la paridad de la primera coordenada: `EXTEND` es par.
    T::lift(line, origin + EXTEND);
    for (i, value) in line[EXTEND..EXTEND + len].iter().enumerate() {
        store(i, *value);
    }
}

/// Deshace un nivel sobre `data`, ya entrelazado, de `width` x `height` cuya
/// esquina está en `(x0, y0)`: primero las filas y luego las columnas.
pub(crate) fn inverse<T: Sample>(
    data: &mut [T],
    (width, height): (usize, usize),
    (x0, y0): (usize, usize),
) {
    if width == 0 || height == 0 {
        return;
    }
    let mut line: Vec<[T; 1]> = Vec::new();
    for row in data.chunks_exact_mut(width).take(height) {
        let copy = row.to_vec();
        filter(&mut line, (x0, width), |i| [copy[i]], |i, [v]| row[i] = v);
    }
    let mut line: Vec<[T; LANES]> = Vec::new();
    let mut columns = vec![[T::default(); LANES]; height];
    for left in (0..width).step_by(LANES) {
        let count = LANES.min(width - left);
        for (y, lane) in columns.iter_mut().enumerate() {
            let at = y * width + left;
            lane[..count].copy_from_slice(&data[at..at + count]);
        }
        filter(
            &mut line,
            (y0, height),
            |i| columns[i],
            |i, lane| {
                let at = i * width + left;
                data[at..at + count].copy_from_slice(&lane[..count]);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{ALPHA, BETA, DELTA, GAMMA, K, inverse, reflect};

    /// La transformada directa 9/7 en una dimensión (F.4.8).
    fn forward(x: &[f32], origin: usize) -> Vec<f32> {
        let len = x.len();
        let mut line: Vec<f32> = (0..len + 8)
            .map(|k| x[reflect(k as isize - 4, len)])
            .collect();
        for (parity, factor) in [(1, ALPHA), (0, BETA), (1, GAMMA), (0, DELTA)] {
            for k in 1..line.len() - 1 {
                if (origin + k) % 2 == parity {
                    line[k] += factor * (line[k - 1] + line[k + 1]);
                }
            }
        }
        (0..len)
            .map(|i| {
                line[i + 4]
                    * if (origin + i).is_multiple_of(2) {
                        1.0 / K
                    } else {
                        K
                    }
            })
            .collect()
    }

    #[test]
    fn irreversible_inverts_the_forward_transform() {
        for (width, height, x0, y0) in [(17, 9, 0, 0), (2, 5, 1, 1), (40, 33, 3, 6), (6, 2, 1, 0)] {
            let image: Vec<f32> = (0..width * height)
                .map(|i| ((i * 37 + i / width * 11) % 251) as f32 - 125.0)
                .collect();
            let mut data = image.clone();
            for x in 0..width {
                let column: Vec<f32> = (0..height).map(|y| data[y * width + x]).collect();
                for (y, v) in forward(&column, y0).into_iter().enumerate() {
                    data[y * width + x] = v;
                }
            }
            for row in data.chunks_exact_mut(width) {
                let out = forward(row, x0);
                row.copy_from_slice(&out);
            }
            inverse(&mut data, (width, height), (x0, y0));
            for (a, b) in data.iter().zip(&image) {
                assert!((a - b).abs() < 0.01, "{width}x{height}: {a} {b}");
            }
        }
    }
}
