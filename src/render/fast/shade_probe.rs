//! Cuántas muestras por píxel pide un sombreado de función, a partir de unas
//! sondas de 3×3 por píxel repartidas por lo visible.
//!
//! El error de tomar pocas muestras no depende de cuánto cambia el color dentro
//! del píxel, sino de cuánto se aparta de cambiar en línea recta: la regla del
//! punto medio es exacta en un degradado y su error cae con el cuadrado del
//! número de muestras por lado.

/// Cambio de un canal dentro del píxel a partir del cual no basta una muestra.
const FLAT: f32 = 0.05;
/// Cambio a partir del cual se sospecha un salto, aunque el centro coincida con
/// la media.
const STEEP: f32 = 0.25;
/// Distancia entre el centro y la media de las sondas hasta la que el color se
/// tiene por suave. El error de la regla del punto medio cae con el cuadrado de
/// las muestras por lado: con `SMOOTH_GRID` no pasa de un cuarto de esto, poco
/// más de un nivel de 8 bits.
const BENT: f32 = 0.02;
const SMOOTH_GRID: usize = 2;
/// Sondas de un píxel entero.
const PROBES: usize = 9;
/// Muestras por lado con saltos o con bordes de dominio.
const DENSE_GRID: usize = 10;

/// Lo que dicen las sondas de un píxel.
#[derive(Default)]
struct Probe {
    painted: bool,
    partial: bool,
    /// Faltan sondas por caer fuera del `/BBox`: la del centro no está donde
    /// debe.
    cut: bool,
    spread: f32,
    bend: f32,
}

fn probe(samples: &[Option<[f32; 3]>]) -> Probe {
    let mut out = Probe {
        cut: samples.len() < PROBES,
        ..Probe::default()
    };
    let (mut low, mut high, mut sum) = ([1.0f32; 3], [0.0f32; 3], [0.0f32; 3]);
    for sample in samples {
        let Some(color) = sample else {
            out.partial = true;
            continue;
        };
        out.painted = true;
        for ch in 0..3 {
            low[ch] = low[ch].min(color[ch]);
            high[ch] = high[ch].max(color[ch]);
            sum[ch] += color[ch];
        }
    }
    out.partial &= out.painted;
    if !out.painted {
        return out;
    }
    let center = samples.get(samples.len() / 2).copied().flatten();
    for ch in 0..3 {
        out.spread = out.spread.max(high[ch] - low[ch]);
        if let (false, Some(center)) = (out.partial || out.cut, center) {
            let mean = sum[ch] / samples.len() as f32;
            out.bend = out.bend.max((mean - center[ch]).abs());
        }
    }
    out
}

/// Muestras por lado del píxel. `groups` son los píxeles sondeados con el tramo
/// de `results` que les toca; sin ninguno, lo más fino.
pub(super) fn grid_for(groups: &[(i32, i32, u32, u32)], results: &[Option<[f32; 3]>]) -> usize {
    let (mut painted, mut varied, mut partial) = (0usize, 0usize, 0usize);
    let (mut spread, mut bend, mut cut) = (0.0f32, 0.0f32, false);
    for &(_, _, start, count) in groups {
        let found = probe(&results[start as usize..(start + count) as usize]);
        painted += usize::from(found.painted);
        partial += usize::from(found.partial);
        varied += usize::from(found.painted && found.spread > FLAT);
        spread = spread.max(found.spread);
        bend = bend.max(found.bend);
        cut |= found.cut;
    }
    if groups.is_empty() || partial * 2 >= groups.len() {
        return DENSE_GRID;
    }
    if painted == 0 || varied * 2 < painted {
        return 1;
    }
    if partial == 0 && !cut && spread <= STEEP && bend <= BENT {
        SMOOTH_GRID
    } else {
        DENSE_GRID
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Una sonda de 3×3 con `f` sobre el píxel, en [0, 1] por cada eje.
    fn grid_of(f: impl Fn(f32, f32) -> f32) -> usize {
        let results: Vec<_> = (0..9)
            .map(|k| {
                let at = |i: usize| (i as f32 + 0.5) / 3.0;
                Some([f(at(k % 3), at(k / 3)); 3])
            })
            .collect();
        grid_for(&[(0, 0, 0, 9)], &results)
    }

    #[test]
    fn a_smooth_gradient_needs_few_samples_however_steep() {
        assert_eq!(grid_of(|x, _| 0.4 + 0.02 * x), 1);
        assert_eq!(grid_of(|x, y| 0.2 + 0.2 * x + 0.1 * y), SMOOTH_GRID);
    }

    #[test]
    fn jumps_and_fine_waves_keep_the_dense_grid() {
        assert_eq!(grid_of(|x, _| if x < 0.6 { 0.1 } else { 0.9 }), DENSE_GRID);
        assert_eq!(grid_of(|x, _| if x < 0.6 { 0.4 } else { 0.55 }), DENSE_GRID);
        let wave = |x: f32, _| 0.5 + 0.4 * (x * std::f32::consts::TAU).cos();
        assert_eq!(grid_of(wave), DENSE_GRID);
    }

    #[test]
    fn a_domain_edge_or_nothing_to_probe_keeps_the_dense_grid() {
        let results = [Some([0.5; 3]), None];
        assert_eq!(grid_for(&[(0, 0, 0, 2)], &results), DENSE_GRID);
        assert_eq!(grid_for(&[], &[]), DENSE_GRID);
        let cut = [Some([0.2; 3]), Some([0.3; 3]), Some([0.4; 3])];
        assert_eq!(grid_for(&[(0, 0, 0, 3)], &cut), DENSE_GRID);
    }
}
