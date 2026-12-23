//! Ondículas inversas 5/3 y 9/7 (ISO/IEC 15444-1, anexo F).

use crate::pool;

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

/// Filas que se filtran a la vez en horizontal, una por carril.
const ROWS: usize = 8;

/// Filas mínimas de una banda: con menos no compensa otro hilo.
const BAND: usize = 64;

/// Filtra las filas de `rows`, de `width` muestras que empiezan en `x0`.
fn horizontal<T: Sample>(rows: &mut [T], width: usize, x0: usize) {
    let mut line: Vec<[T; ROWS]> = Vec::new();
    let mut copy = vec![T::default(); width * ROWS];
    let mut blocks = rows.chunks_exact_mut(width * ROWS);
    for block in &mut blocks {
        copy.copy_from_slice(block);
        filter(
            &mut line,
            (x0, width),
            |i| std::array::from_fn(|r| copy[r * width + i]),
            |i, lane: [T; ROWS]| {
                for (r, value) in lane.into_iter().enumerate() {
                    block[r * width + i] = value;
                }
            },
        );
    }
    let mut line: Vec<[T; 1]> = Vec::new();
    for row in blocks.into_remainder().chunks_exact_mut(width) {
        copy[..width].copy_from_slice(row);
        filter(&mut line, (x0, width), |i| [copy[i]], |i, [v]| row[i] = v);
    }
}

/// Las filas `from..` de la imagen, con copia de las `EXTEND` vecinas de arriba
/// y de abajo tal como estaban antes de filtrar.
struct Band<'a, T> {
    rows: &'a mut [T],
    from: usize,
    above: Vec<T>,
    below: Vec<T>,
}

/// Filtra las columnas de una banda de una imagen de `height` filas que empieza
/// en la fila `y0`. Da lo mismo que filtrarlas enteras: lo que se estropea en
/// los extremos de cada tramo no pasa de los márgenes.
fn vertical<T: Sample>(band: Band<'_, T>, width: usize, (y0, height): (usize, usize)) {
    let Band {
        rows,
        from,
        above,
        below,
    } = band;
    let count = rows.len() / width;
    if height == 1 {
        for value in rows.iter_mut() {
            if y0 % 2 == 1 {
                *value = value.lone_odd();
            }
        }
        return;
    }
    let mut line: Vec<[T; LANES]> = Vec::with_capacity(count + 2 * EXTEND);
    for left in (0..width).step_by(LANES) {
        let lanes = LANES.min(width - left);
        line.clear();
        for k in 0..count + 2 * EXTEND {
            let at = (from + k) as isize - EXTEND as isize;
            let y = reflect(at, height);
            let source = if y < from {
                &above[(y + above.len() / width - from) * width..]
            } else if y >= from + count {
                &below[(y - from - count) * width..]
            } else {
                &rows[(y - from) * width..]
            };
            let mut lane = [T::default(); LANES];
            lane[..lanes].copy_from_slice(&source[left..left + lanes]);
            line.push(lane);
        }
        T::lift(&mut line, y0 + from + EXTEND);
        for (row, lane) in rows.chunks_exact_mut(width).zip(&line[EXTEND..]) {
            row[left..left + lanes].copy_from_slice(&lane[..lanes]);
        }
    }
}

/// Parte la imagen en bandas de al menos `rows` filas.
fn bands<T: Sample>(data: &mut [T], width: usize, rows: usize) -> Vec<Band<'_, T>> {
    let height = data.len() / width;
    let mut out = Vec::new();
    let (mut rest, mut from) = (data, 0);
    let mut above = Vec::new();
    while from < height {
        // La última se queda con el resto, para que ninguna sea diminuta.
        let count = if height - from < 2 * rows {
            height - from
        } else {
            rows
        };
        let (mine, after) = rest.split_at_mut(count * width);
        let below = after[..after.len().min(EXTEND * width)].to_vec();
        let next = mine[mine.len().saturating_sub(EXTEND * width)..].to_vec();
        out.push(Band {
            rows: mine,
            from,
            above: std::mem::replace(&mut above, next),
            below,
        });
        (rest, from) = (after, from + count);
    }
    out
}

/// Deshace un nivel sobre `data`, ya entrelazado, de `width` x `height` cuya
/// esquina está en `(x0, y0)`: primero las filas y luego las columnas, por
/// bandas entre los hilos.
pub(crate) fn inverse<T: Sample>(
    data: &mut [T],
    (width, height): (usize, usize),
    (x0, y0): (usize, usize),
) {
    if width == 0 || height == 0 {
        return;
    }
    let data = &mut data[..width * height];
    let rows = BAND.max(
        height
            .div_ceil(pool::thread_count() * 2)
            .next_multiple_of(ROWS),
    );
    let jobs: Vec<&mut [T]> = data.chunks_mut(width * rows).collect();
    pool::for_each_job(jobs, |band| horizontal(band, width, x0));
    pool::for_each_job(bands(data, width, rows), |band| {
        vertical(band, width, (y0, height));
    });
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

    #[test]
    fn bands_give_the_same_as_whole_columns() {
        let (width, height) = (35, 101);
        let image: Vec<f32> = (0..width * height)
            .map(|i| ((i * 7919) % 511) as f32 - 255.0)
            .collect();
        for y0 in [0, 1] {
            let mut whole = image.clone();
            let mut split = image.clone();
            for part in super::bands(&mut whole, width, height) {
                super::vertical(part, width, (y0, height));
            }
            let parts = super::bands(&mut split, width, 8);
            assert!(parts.len() > 8);
            for part in parts.into_iter().rev() {
                super::vertical(part, width, (y0, height));
            }
            assert!(
                whole
                    .iter()
                    .zip(&split)
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
    }
}
