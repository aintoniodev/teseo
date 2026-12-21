//! Comprobación por muestreo de que el solapamiento de las agujas es al azar.
//!
//! `1 − exp(−área)` es la cobertura esperada solo si las agujas se solapan al
//! azar; con agujas ordenadas (peines, abanicos, copias) es falso en los dos
//! sentidos y ninguna condición local barata lo descarta. Así que se contrasta
//! la hipótesis en una muestra: en `LINES` filas y `LINES` columnas de píxeles
//! fijas, repartidas a intervalos regulares por toda la página, hay
//! `POINTS` puntos por píxel en posiciones fijas. Cada aguja que cruza una
//! línea cubre el tramo de la línea que corta y marca los puntos que caen
//! dentro: los puntos marcados son la unión (regla no nula, todas las agujas
//! tienen el mismo sentido), es decir, la cobertura **exacta** de la línea.
//! Se compara, por tramos de `SEGMENT` píxeles, con la cobertura del modelo en
//! esos mismos píxeles.
//!
//! Límite conocido (cifras en `docs/medidas/fidelidad1.md`): con `LINES` líneas
//! por eje, una estructura ordenada de menos de la página entre `LINES` de
//! lado cabe entre dos líneas de muestra y puede escaparse; y como el tramo es
//! de `SEGMENT` píxeles, una estructura ordenada que ocupe menos de una quinta
//! parte de la página de lado se diluye por debajo del umbral (un peine de
//! 100×100 px dentro de una bola de agujas da 0,34; el de 200×200, 0,55).
//! La decisión no depende de los hilos: marcar es una unión de bits y el
//! modelo se suma en enteros.

use super::{Grid, Sheets, UNIT};

/// Líneas de muestra por eje.
const LINES: usize = 32;
/// Píxeles de cada tramo que se compara.
const SEGMENT: usize = 512;
/// Cobertura mínima, en el modelo o en lo exacto, para que un tramo cuente.
const MIN_INK: f64 = 0.1;
/// Suelo de `1 − cobertura`: una cobertura exacta de 1 no da área infinita.
const FLOOR: f64 = 0.001;
/// Mayor `|ln(área exacta / área del modelo)|` admitido en un tramo con tinta,
/// con el área equivalente `−ln(1 − cobertura)`.
pub(super) const MAX_SEGMENT_DIFFERENCE: f64 = 0.34;
/// Media con signo máxima admitida de ese logaritmo entre los tramos con tinta.
pub(super) const MAX_MEAN_DIFFERENCE: f64 = 0.23;

/// Puntos de muestra por píxel, en `(i + 0,5) / POINTS`.
const POINTS: usize = 8;

/// Puntos marcados de cada línea de muestra de un hilo: primero las filas,
/// luego las columnas.
#[derive(Default)]
pub(super) struct Samples {
    lines: Vec<Vec<u64>>,
}

/// Separación, en píxeles, entre líneas de muestra de un eje de `size`.
fn spacing(size: usize) -> usize {
    (size / LINES).max(1)
}

/// Posición, en píxeles, de la línea de muestra `k` de un eje de `size`.
fn line_at(k: usize, size: usize) -> usize {
    let step = spacing(size);
    (k * step + step / 2).min(size.saturating_sub(1))
}

impl Samples {
    /// Anota los cortes de un triángulo (en píxeles) con las líneas.
    pub(super) fn push(&mut self, tri: &[crate::geom::Point; 3], grid: Grid) {
        if self.lines.is_empty() {
            let words = |size: usize| (size * POINTS).div_ceil(64);
            self.lines = (0..LINES)
                .map(|_| vec![0; words(grid.width)])
                .chain((0..LINES).map(|_| vec![0; words(grid.height)]))
                .collect();
        }
        let p = tri.map(|q| [q.x, q.y]);
        self.cut(&p, 0, grid.height, grid.width);
        self.cut(&p, 1, grid.width, grid.height);
    }

    /// Une las marcas de otro hilo.
    pub(super) fn merge(&mut self, other: &Samples) {
        if self.lines.is_empty() {
            self.lines = other.lines.clone();
            return;
        }
        for (mine, theirs) in self.lines.iter_mut().zip(&other.lines) {
            for (a, b) in mine.iter_mut().zip(theirs) {
                *a |= b;
            }
        }
    }

    fn cut(&mut self, p: &[[f64; 2]; 3], axis: usize, size: usize, across: usize) {
        let step = spacing(size) as f64;
        let first_line = (step / 2.0).floor() + 0.5;
        let mut span = [(f64::INFINITY, f64::NEG_INFINITY); LINES];
        for i in 0..3 {
            let (a, b) = (p[i], p[(i + 1) % 3]);
            let (ya, yb) = (a[1 - axis], b[1 - axis]);
            let (lo, hi) = (ya.min(yb), ya.max(yb));
            // Rectas `lo <= c < hi`, con `c = primera + k · paso`.
            let from = ((lo - first_line) / step).ceil().max(0.0);
            let to = (((hi - first_line) / step).ceil().min(LINES as f64)) as usize;
            if from >= to as f64 {
                continue;
            }
            let from = from as usize;
            let slope = (b[axis] - a[axis]) / (yb - ya);
            let mut x = a[axis] + (first_line + from as f64 * step - ya) * slope;
            for cell in &mut span[from..to] {
                cell.0 = cell.0.min(x);
                cell.1 = cell.1.max(x);
                x += step * slope;
            }
        }
        for (k, &(low, high)) in span.iter().enumerate() {
            if high > low {
                mark(
                    &mut self.lines[axis * LINES + k],
                    low,
                    high.min(across as f64),
                );
            }
        }
    }
}

/// Marca los puntos de muestra dentro de `[low, high)`.
fn mark(bits: &mut [u64], low: f64, high: f64) {
    let scale = POINTS as f64;
    let first = (low.max(0.0) * scale - 0.5).ceil().max(0.0) as usize;
    let end = ((high * scale - 0.5).ceil().max(0.0) as usize).min(bits.len() * 64);
    for i in first..end {
        bits[i / 64] |= 1 << (i % 64);
    }
}

/// Cobertura exacta por píxel de una línea de `size` píxeles.
fn exact_coverage(bits: &[u64], size: usize) -> Vec<f64> {
    (0..size)
        .map(|pixel| {
            let marked = (pixel * POINTS..(pixel + 1) * POINTS)
                .filter(|&i| bits[i / 64] >> (i % 64) & 1 == 1)
                .count();
            marked as f64 / POINTS as f64
        })
        .collect()
}

/// Cobertura del modelo por píxel de la línea `index` del eje `axis`.
fn model_coverage(sheets: &[Sheets], grid: Grid, axis: usize, index: usize) -> Vec<f64> {
    let (width, height) = (grid.width, grid.height);
    let size = if axis == 0 { width } else { height };
    (0..size)
        .map(|i| {
            let mut sum = 0u32;
            for s in sheets {
                let (flat, tall) = if axis == 0 {
                    (s.flat[index * width + i], s.tall[i * height + index])
                } else {
                    (s.flat[i * width + index], s.tall[index * height + i])
                };
                sum = sum.saturating_add(flat).saturating_add(tall);
            }
            1.0 - (-f64::from(sum) / f64::from(UNIT)).exp()
        })
        .collect()
}

/// Área mínima que se suma a ambos lados para que un tramo casi vacío no dispare la razón.
const QUIET: f64 = 0.05;
/// Área equivalente, `−ln(1 − cobertura)`, con un suelo para la cobertura plena.
fn gain(coverage: f64) -> f64 {
    ((1.0 + FLOOR) / (1.0 - coverage + FLOOR)).ln()
}

/// Estadísticos de la comparación entre lo exacto y el modelo.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Statistic {
    /// Mayor `|ln(área exacta / área del modelo)|` en un tramo con tinta.
    pub(super) segment: f64,
    /// Media con signo de ese logaritmo entre los tramos con tinta.
    pub(super) mean: f64,
}

impl Statistic {
    pub(super) fn passes(self) -> bool {
        self.segment <= MAX_SEGMENT_DIFFERENCE && self.mean.abs() <= MAX_MEAN_DIFFERENCE
    }
}

/// Compara lo exacto con el modelo en todas las líneas de muestra, con tramos
/// de `segment` píxeles.
pub(super) fn compare_by(
    samples: &Samples,
    sheets: &[Sheets],
    grid: Grid,
    segments: &[usize],
) -> Vec<Statistic> {
    let mut acc = vec![(0.0f64, 0.0f64, 0usize); segments.len()];
    for axis in 0..2 {
        let size = if axis == 0 { grid.width } else { grid.height };
        let other = if axis == 0 { grid.height } else { grid.width };
        for k in 0..LINES {
            let Some(bits) = samples.lines.get(axis * LINES + k) else {
                return vec![Statistic::default(); segments.len()];
            };
            let exact = exact_coverage(bits, size);
            let model = model_coverage(sheets, grid, axis, line_at(k, other));
            for (&segment, (worst, sum, n)) in segments.iter().zip(&mut acc) {
                for (e, m) in exact.chunks(segment).zip(model.chunks(segment)) {
                    let (e, m) = (
                        e.iter().sum::<f64>() / e.len() as f64,
                        m.iter().sum::<f64>() / m.len() as f64,
                    );
                    if e.max(m) >= MIN_INK {
                        let ratio = ((gain(e) + QUIET) / (gain(m) + QUIET)).ln();
                        *worst = worst.max(ratio.abs());
                        *sum += ratio;
                        *n += 1;
                    }
                }
            }
        }
    }
    acc.into_iter()
        .map(|(worst, sum, n)| Statistic {
            segment: worst,
            mean: if n == 0 { 0.0 } else { sum / n as f64 },
        })
        .collect()
}

/// Compara lo exacto con el modelo con los tramos de `SEGMENT` píxeles.
pub(super) fn compare(samples: &Samples, sheets: &[Sheets], grid: Grid) -> Statistic {
    compare_by(samples, sheets, grid, &[SEGMENT])[0]
}
