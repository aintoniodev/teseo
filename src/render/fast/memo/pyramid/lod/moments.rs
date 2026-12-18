//! Texeles con momentos y su composición.
//!
//! Promediar el color de un área antes de una fusión no lineal sesga el
//! resultado: la media de |a−b| (Difference) no es |media a − media b|. Cada
//! texel guarda, además de la media del RGBA premultiplicado, la media de sus
//! cuadrados, y la composición evalúa la fusión sobre la dispersión del área
//! con una transformada sin olor (puntos a ±k desviaciones de cada entrada).

use super::super::super::types::Sample;
use crate::scene::Blend;

/// Media del RGBA premultiplicado en el área del texel (0..4) y media de sus
/// cuadrados (4..8).
pub(super) type Texel = [f32; 8];

pub(super) const EMPTY: Texel = [0.0; 8];

/// Separación (en desviaciones) de los puntos de la transformada. Con 2/√π la
/// media de |a−b| entre dos gaussianas independientes iguales sale exacta, que
/// es el caso que más pesa (la fusión Difference).
const SIGMA_REACH: f32 = std::f32::consts::FRAC_2_SQRT_PI;
/// Desviación por debajo de la cual el texel se trata como uniforme.
const SPREAD_EPSILON: f32 = 1e-4;

/// Compone `src` (premultiplicado) sobre `dst` (premultiplicado) con `mode`.
///
/// Es la fórmula de composición de ISO 32000 (11.3.6) escrita en colores
/// premultiplicados, para no deshacer el alfa en el caso normal.
#[inline(always)]
pub(super) fn over(dst: &mut Sample, src: Sample, mode: Blend) {
    let sa = src[3].clamp(0.0, 1.0);
    if sa <= 0.0 {
        return;
    }
    let da = dst[3];
    if mode == Blend::Normal || da <= 0.0 {
        for ch in 0..3 {
            dst[ch] = src[ch] + dst[ch] * (1.0 - sa);
        }
        dst[3] = sa + da * (1.0 - sa);
        return;
    }
    let cb = [dst[0] / da, dst[1] / da, dst[2] / da].map(|c| c.clamp(0.0, 1.0));
    let cs = [src[0] / sa, src[1] / sa, src[2] / sa].map(|c| c.clamp(0.0, 1.0));
    let blended = crate::render::blend::blend(mode, cb, cs);
    for ch in 0..3 {
        dst[ch] = (1.0 - da) * src[ch] + (1.0 - sa) * dst[ch] + sa * da * blended[ch];
    }
    dst[3] = sa + da - sa * da;
}

/// Compone texeles con momentos. Las dos entradas se suponen independientes
/// (son copias distintas del grupo); se desplaza el color recto de cada una
/// con el alfa en su media, que es lo que sesga las fusiones.
#[inline(always)]
pub(super) fn over_moments(dst: &mut Texel, src: Texel, mode: Blend) {
    if src[3] <= 0.0 {
        return;
    }
    if dst[3] <= 0.0 {
        *dst = src;
        return;
    }
    let (dm, ds) = mean_and_spread(dst);
    let (sm, ss) = mean_and_spread(&src);
    if ds.iter().chain(&ss).all(|&d| d <= SPREAD_EPSILON) {
        let mut mean = dm;
        over(&mut mean, sm, mode);
        *dst = with_moments(mean, mean.map(|c| c * c));
        return;
    }
    let dstep = straight_step(dm, ds);
    let sstep = straight_step(sm, ss);
    let points = [
        (shifted(dm, dstep, 1.0), sm),
        (shifted(dm, dstep, -1.0), sm),
        (dm, shifted(sm, sstep, 1.0)),
        (dm, shifted(sm, sstep, -1.0)),
    ];
    let mut mean = [0.0f32; 4];
    let mut square = [0.0f32; 4];
    for (mut d, s) in points {
        over(&mut d, s, mode);
        for ch in 0..4 {
            mean[ch] += 0.25 * d[ch];
            square[ch] += 0.25 * d[ch] * d[ch];
        }
    }
    *dst = with_moments(mean, square);
}

#[inline(always)]
fn mean_and_spread(texel: &Texel) -> (Sample, Sample) {
    let mut mean = [0.0f32; 4];
    let mut spread = [0.0f32; 4];
    for ch in 0..4 {
        mean[ch] = texel[ch];
        spread[ch] = (texel[4 + ch] - texel[ch] * texel[ch]).max(0.0).sqrt();
    }
    (mean, spread)
}

/// Paso de cada canal en color recto: `SIGMA_REACH` desviaciones, recortado
/// para que los dos puntos simétricos queden en [0, 1] y la media se conserve.
#[inline(always)]
fn straight_step(mean: Sample, spread: Sample) -> [f32; 3] {
    let a = mean[3];
    let mut out = [0.0f32; 3];
    if a <= 0.0 {
        return out;
    }
    for ch in 0..3 {
        let c = (mean[ch] / a).clamp(0.0, 1.0);
        let s = spread[ch] / a;
        if s > 0.0 {
            out[ch] = SIGMA_REACH.min(c / s).min((1.0 - c) / s) * s;
        }
    }
    out
}

/// Desplaza el color recto de cada canal en `sign·step`, con el alfa fijo.
#[inline(always)]
fn shifted(mean: Sample, step: [f32; 3], sign: f32) -> Sample {
    let a = mean[3];
    let mut out = mean;
    for ch in 0..3 {
        out[ch] = (mean[ch] + sign * step[ch] * a).clamp(0.0, a);
    }
    out
}

#[inline(always)]
fn with_moments(mean: Sample, square: Sample) -> Texel {
    [
        mean[0], mean[1], mean[2], mean[3], square[0], square[1], square[2], square[3],
    ]
}

/// Escala un texel por un factor de opacidad constante en su área.
#[inline(always)]
pub(super) fn scaled(texel: Texel, factor: f32) -> Texel {
    let f2 = factor * factor;
    let mut out = texel;
    for ch in 0..4 {
        out[ch] *= factor;
        out[4 + ch] *= f2;
    }
    out
}

#[inline(always)]
pub(super) fn premultiplied(straight: Sample) -> Sample {
    let a = straight[3].clamp(0.0, 1.0);
    [straight[0] * a, straight[1] * a, straight[2] * a, a]
}

/// Texel de una sola muestra puntual.
#[inline(always)]
pub(super) fn point_texel(premul: Sample) -> Texel {
    with_moments(premul, premul.map(|c| c * c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_texels_compose_like_points() {
        let dst = [0.2, 0.4, 0.1, 0.8];
        let src = [0.3, 0.1, 0.5, 0.6];
        for mode in [Blend::Normal, Blend::Multiply, Blend::Difference] {
            let mut expected = dst;
            over(&mut expected, src, mode);
            let mut texel = point_texel(dst);
            over_moments(&mut texel, point_texel(src), mode);
            for ch in 0..4 {
                assert!((texel[ch] - expected[ch]).abs() < 1e-6, "{mode:?}");
            }
        }
    }

    #[test]
    fn spread_raises_difference_of_equal_means() {
        // Mitad negro y mitad blanco contra gris: la media de |a−b| es 0,5,
        // mientras que la diferencia de medias es 0.
        let black_white = [0.5, 0.5, 0.5, 1.0, 0.5, 0.5, 0.5, 1.0];
        let mut dst = point_texel([0.5, 0.5, 0.5, 1.0]);
        over_moments(&mut dst, black_white, Blend::Difference);
        assert!(dst[0] > 0.2, "{}", dst[0]);
        let mut flat = point_texel([0.5, 0.5, 0.5, 1.0]);
        over_moments(
            &mut flat,
            point_texel([0.5, 0.5, 0.5, 1.0]),
            Blend::Difference,
        );
        assert!(flat[0].abs() < 1e-6);
    }

    #[test]
    fn normal_blend_keeps_the_mean() {
        let spread_src = [0.3, 0.3, 0.3, 0.6, 0.15, 0.15, 0.15, 0.36];
        let dst = point_texel([0.2, 0.4, 0.1, 0.8]);
        let mut texel = dst;
        over_moments(&mut texel, spread_src, Blend::Normal);
        let mut expected = [0.2, 0.4, 0.1, 0.8];
        over(&mut expected, [0.3, 0.3, 0.3, 0.6], Blend::Normal);
        for ch in 0..4 {
            assert!((texel[ch] - expected[ch]).abs() < 1e-5);
        }
    }
}
