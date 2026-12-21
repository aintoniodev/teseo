//! Comprobación por muestreo de que el solapamiento de las agujas es al azar.
//!
//! `1 − exp(−área)` es la cobertura esperada solo si las agujas se solapan al
//! azar; con agujas ordenadas (peines, abanicos, copias) es falso en los dos
//! sentidos y ninguna condición local barata lo descarta. Así que se contrasta
//! la hipótesis en una muestra: en unas filas y columnas de píxeles fijas,
//! repartidas a intervalos regulares por toda la página, cada aguja que las
//! cruza deja su intervalo; la unión de intervalos de una línea es la
//! cobertura **exacta** de la regla no nula (todas las agujas tienen el mismo
//! sentido) y se compara, por tramos de `SEGMENT` píxeles, con la del modelo
//! en esos mismos píxeles.
//!
//! Límite conocido: una estructura ordenada que quepa entre dos líneas de
//! muestra, más pequeña que `1 / LINES` de la página, puede escaparse.
//! La decisión no depende de los hilos: los intervalos son los mismos y se
//! ordenan antes de unirlos, y el modelo se suma en enteros.

use super::{Grid, Sheets, UNIT};

/// Líneas de muestra por eje.
const LINES: usize = 8;
/// Intervalos máximos por hilo: pasado esto el trazado no se comprueba y se
/// descarta (nunca se dibuja sin comprobar).
const MAX_INTERVALS: usize = 1 << 20;
/// Píxeles de cada tramo que se compara.
const SEGMENT: usize = 128;
/// Cobertura mínima, en el modelo o en lo exacto, para que un tramo cuente.
const MIN_INK: f64 = 0.1;
/// Suelo de `1 − cobertura`: una cobertura exacta de 1 no da área infinita.
const FLOOR: f64 = 0.001;
/// Mayor `|ln(área exacta / área del modelo)|` admitido en un tramo con tinta,
/// con el área equivalente `−ln(1 − cobertura)`.
pub(super) const MAX_SEGMENT_DIFFERENCE: f64 = 0.85;
/// Media con signo máxima admitida de ese logaritmo entre los tramos con tinta.
pub(super) const MAX_MEAN_DIFFERENCE: f64 = 0.3;

/// Intervalos que las agujas de un hilo dejan en las líneas de muestra:
/// primero las filas, luego las columnas.
#[derive(Default)]
pub(super) struct Samples {
    lines: Vec<Vec<[f32; 2]>>,
    count: usize,
    overflow: bool,
}

/// Posición, en píxeles, de la línea de muestra `k` de un eje de `size`.
fn line_at(k: usize, size: usize) -> usize {
    (((2 * k + 1) * size) / (2 * LINES)).min(size.saturating_sub(1))
}

/// Intervalo de un triángulo con la recta `c` en el eje `axis` (0: recta
/// horizontal `y = c`, 1: vertical `x = c`), como posiciones sobre el otro.
fn cut(p: &[[f64; 2]; 3], axis: usize, c: f64) -> Option<[f32; 2]> {
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    for i in 0..3 {
        let (a, b) = (p[i], p[(i + 1) % 3]);
        if (a[1 - axis] <= c) != (b[1 - axis] <= c) {
            let t = (c - a[1 - axis]) / (b[1 - axis] - a[1 - axis]);
            let at = a[axis] + t * (b[axis] - a[axis]);
            low = low.min(at);
            high = high.max(at);
        }
    }
    (high > low).then_some([low as f32, high as f32])
}

impl Samples {
    /// Anota los cortes de un triángulo (en píxeles) con las líneas.
    pub(super) fn push(&mut self, tri: &[crate::geom::Point; 3], grid: Grid) {
        if self.lines.is_empty() {
            self.lines = vec![Vec::new(); 2 * LINES];
        }
        let p = tri.map(|q| [q.x, q.y]);
        for (axis, size, across) in [(0, grid.height, grid.width), (1, grid.width, grid.height)] {
            // Rango del eje que cruza el triángulo, para no probar las ocho.
            let (lo, hi) = p
                .iter()
                .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), q| {
                    (l.min(q[1 - axis]), h.max(q[1 - axis]))
                });
            let first = ((lo / size as f64 * LINES as f64 - 0.5).floor().max(0.0)) as usize;
            for k in first..LINES {
                let c = line_at(k, size) as f64 + 0.5;
                if c > hi {
                    break;
                }
                if c < lo {
                    continue;
                }
                if let Some([a, b]) = cut(&p, axis, c) {
                    let (a, b) = (a.max(0.0), b.min(across as f32));
                    if b > a {
                        if self.count >= MAX_INTERVALS {
                            self.overflow = true;
                            return;
                        }
                        self.lines[axis * LINES + k].push([a, b]);
                        self.count += 1;
                    }
                }
            }
        }
    }

    pub(super) fn overflowed(&self) -> bool {
        self.overflow
    }
}

/// Cobertura exacta por píxel de una línea de `size` píxeles: unión de los
/// intervalos de todos los hilos.
fn exact_coverage(parts: &[&Vec<[f32; 2]>], size: usize) -> Vec<f64> {
    // Orden por píxel de inicio sin ordenar todo: cubetas y orden dentro.
    let mut counts = vec![0usize; size + 1];
    let bucket = |s: f32| (s.max(0.0) as usize).min(size - 1);
    for part in parts {
        for iv in part.iter() {
            counts[bucket(iv[0]) + 1] += 1;
        }
    }
    for i in 0..size {
        counts[i + 1] += counts[i];
    }
    let starts = counts.clone();
    let mut sorted = vec![[0.0f32; 2]; counts[size]];
    for part in parts {
        for iv in part.iter() {
            let b = bucket(iv[0]);
            sorted[counts[b]] = *iv;
            counts[b] += 1;
        }
    }
    for b in 0..size {
        sorted[starts[b]..starts[b + 1]]
            .sort_unstable_by(|x, y| x[0].total_cmp(&y[0]).then(x[1].total_cmp(&y[1])));
    }
    let mut cover = vec![0.0f64; size];
    let mut add = |a: f64, b: f64| {
        let mut p = a as usize;
        while p < size && (p as f64) < b {
            cover[p] += b.min(p as f64 + 1.0) - a.max(p as f64);
            p += 1;
        }
    };
    let mut run: Option<(f64, f64)> = None;
    for iv in sorted {
        let (a, b) = (f64::from(iv[0]), f64::from(iv[1]));
        match run {
            Some((s, e)) if a <= e => run = Some((s, e.max(b))),
            Some((s, e)) => {
                add(s, e);
                run = Some((a, b));
            }
            None => run = Some((a, b)),
        }
    }
    if let Some((s, e)) = run {
        add(s, e);
    }
    cover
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
    samples: &[Samples],
    sheets: &[Sheets],
    grid: Grid,
    segments: &[usize],
) -> Vec<Statistic> {
    let mut acc = vec![(0.0f64, 0.0f64, 0usize); segments.len()];
    for axis in 0..2 {
        let size = if axis == 0 { grid.width } else { grid.height };
        let other = if axis == 0 { grid.height } else { grid.width };
        for k in 0..LINES {
            let parts: Vec<&Vec<[f32; 2]>> = samples
                .iter()
                .filter_map(|s| s.lines.get(axis * LINES + k))
                .collect();
            let exact = exact_coverage(&parts, size);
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
pub(super) fn compare(samples: &[Samples], sheets: &[Sheets], grid: Grid) -> Statistic {
    compare_by(samples, sheets, grid, &[SEGMENT])[0]
}
