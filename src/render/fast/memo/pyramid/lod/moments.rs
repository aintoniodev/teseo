//! Texeles con momentos y su composición.
//!
//! Promediar el color de un área antes de una fusión no lineal sesga el
//! resultado: la media de |a−b| (Difference) no es |media a − media b|. Cada
//! texel guarda, además de la media del RGBA premultiplicado, la media de sus
//! cuadrados, y la composición evalúa la fusión sobre la dispersión del área
//! con una transformada sin olor (puntos a ±k desviaciones de cada entrada).

use super::super::super::types::Sample;
use crate::scene::Blend;
use crate::sys::F4;

/// Media del RGBA premultiplicado en el área del texel (0..4) y media de sus
/// cuadrados (4..8).
pub(super) type Texel = [f32; 8];

pub(super) const EMPTY: Texel = [0.0; 8];

/// Separación (en desviaciones) de los puntos de la transformada. Con 2/√π la
/// media de |a−b| entre dos gaussianas independientes iguales sale exacta, que
/// es el caso que más pesa (la fusión Difference).
const SIGMA_REACH: f32 = std::f32::consts::FRAC_2_SQRT_PI;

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

/// Recorta los cuatro carriles a [0, 1].
#[inline(always)]
fn unit(v: F4) -> F4 {
    v.max(F4::splat(0.0)).min(F4::splat(1.0))
}

/// Luminosidad de los tres primeros carriles.
#[inline(always)]
fn lum(v: F4) -> f32 {
    0.30 * v.lane::<0>() + 0.59 * v.lane::<1>() + 0.11 * v.lane::<2>()
}

/// Compone texeles con momentos. Las dos entradas se suponen independientes
/// (son copias distintas del grupo); se desplaza el color recto de cada una
/// con el alfa en su media, que es lo que sesga las fusiones.
///
/// Los cuatro puntos (destino ±, fuente ±) se evalúan ya en color recto, con
/// los canales en carriles: la fórmula de ISO 32000 (11.3.6) queda sin
/// divisiones por punto.
#[inline(always)]
pub(super) fn over_moments(dst: &mut Texel, src: Texel, mode: Blend) {
    let sa = src[3].min(1.0);
    if sa <= 0.0 {
        return;
    }
    let da = dst[3];
    if da <= 0.0 {
        *dst = src;
        return;
    }
    let (inv_da, inv_sa) = (1.0 / da, 1.0 / sa);
    let (dm, sm) = (F4::load(dst, 0), F4::load(&src, 0));
    // Varianza de cada canal en color recto; el cuarto carril (alfa) no se
    // dispersa: la composición lo trata como constante.
    let variance = |mean: F4, square: F4, inv: f32| {
        (square - mean * mean)
            .max(F4::splat(0.0))
            .scale(inv * inv)
            .with_lane::<3>(0.0)
    };
    // En el cuarto carril, el alfa entre sí mismo: 1.
    let cb = unit(dm.scale(inv_da));
    let cs = unit(sm.scale(inv_sa));
    let vb = variance(dm, F4::load(dst, 4), inv_da);
    let vs = variance(sm, F4::load(&src, 4), inv_sa);
    let weights = [(1.0 - sa) * da, (1.0 - da) * sa, sa * da];
    let [wb, ws, wm] = weights;
    // Los modos bilineales tienen media y segundo momento exactos con
    // entradas independientes; los demás, por la transformada.
    let [mean, square] = match mode {
        Blend::Normal => bilinear(cb, vb, cs, vs, [wb, ws + wm, 0.0]),
        Blend::Multiply => bilinear(cb, vb, cs, vs, [wb, ws, wm]),
        Blend::Screen => bilinear(cb, vb, cs, vs, [wb + wm, ws + wm, -wm]),
        _ => {
            let db = straight_step(cb, vb.sqrt());
            let ds = straight_step(cs, vs.sqrt());
            let points = [
                (unit(cb + db), cs),
                (unit(cb - db), cs),
                (cb, unit(cs + ds)),
                (cb, unit(cs - ds)),
            ];
            // Un cuerpo sin saltos por modo, para que los carriles vayan juntos.
            match mode {
                Blend::Difference => accumulate(&points, weights, F4::abs_diff),
                Blend::Luminosity => accumulate(&points, weights, |b, s| set_lum(b, lum(s))),
                Blend::Color => accumulate(&points, weights, |b, s| set_lum(s, lum(b))),
                _ => accumulate(&points, weights, |b, s| general_blend(mode, b, s)),
            }
        }
    };
    mean.store(dst, 0);
    square.store(dst, 4);
}

/// Media y segundo momento de `p·b + q·s + r·b·s` con `b` y `s`
/// independientes, de medias `mb`, `ms` y varianzas `vb`, `vs`.
#[inline(always)]
fn bilinear(mb: F4, vb: F4, ms: F4, vs: F4, [p, q, r]: [f32; 3]) -> [F4; 2] {
    let bs = mb * ms;
    let mean = mb.scale(p) + ms.scale(q) + bs.scale(r);
    // Segundos momentos de cada entrada.
    let b2 = vb.mul_add(mb, mb);
    let s2 = vs.mul_add(ms, ms);
    let square = b2.scale(p * p)
        + s2.scale(q * q)
        + (b2 * s2).scale(r * r)
        + bs.scale(2.0 * p * q)
        + (b2 * ms).scale(2.0 * p * r)
        + (mb * s2).scale(2.0 * q * r);
    [mean, square]
}

/// Media y media de cuadrados de la fórmula de composición en los cuatro
/// puntos, con pesos (fondo, fuente, fusión). El cuarto carril de la fusión
/// vale 1: con los colores rectos del alfa (1 y 1), la fórmula da ahí el alfa
/// del resultado.
#[inline(always)]
fn accumulate(points: &[(F4, F4); 4], weights: [f32; 3], blend: impl Fn(F4, F4) -> F4) -> [F4; 2] {
    let [wb, ws, wm] = weights;
    let mut mean = F4::splat(0.0);
    let mut square = F4::splat(0.0);
    for &(b, s) in points {
        let mixed = blend(b, s).with_lane::<3>(1.0);
        let out = s.scale(ws) + b.scale(wb) + mixed.scale(wm);
        mean = mean + out;
        square = square.mul_add(out, out);
    }
    [mean.scale(0.25), square.scale(0.25)]
}

/// Los demás modos, con la función general.
#[inline(always)]
fn general_blend(mode: Blend, cb: F4, cs: F4) -> F4 {
    let (b, s) = (cb.to_array(), cs.to_array());
    let out = crate::render::blend::blend(mode, [b[0], b[1], b[2]], [s[0], s[1], s[2]]);
    F4::new([out[0], out[1], out[2], 1.0])
}

/// `SetLum` y `ClipColor` de ISO 32000 (11.3.5.3).
#[inline(always)]
fn set_lum(c: F4, lum: f32) -> F4 {
    let v = c + F4::splat(lum - self::lum(c));
    let [r, g, b, _] = v.to_array();
    let n = r.min(g).min(b);
    let x = r.max(g).max(b);
    // Los dos recortes se encadenan, con los extremos del color antes del
    // primero; cada factor vale 1 cuando no hay que recortar.
    let low = if n < 0.0 { lum / (lum - n) } else { 1.0 };
    let high = if x > 1.0 {
        (1.0 - lum) / (x - lum)
    } else {
        1.0
    };
    let level = F4::splat(lum);
    level.mul_add(v - level, F4::splat(low * high))
}

/// Paso en color recto de cada canal de media `c` y desviación `spread`:
/// `SIGMA_REACH` desviaciones, recortado para que los dos puntos simétricos
/// queden en [0, 1] y la media se conserve.
#[inline(always)]
fn straight_step(c: F4, spread: F4) -> F4 {
    spread.scale(SIGMA_REACH).min(c).min(F4::splat(1.0) - c)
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
    fn lane_blends_match_point_composition() {
        // Sin dispersión, los cuatro puntos coinciden y la composición por
        // carriles debe dar lo mismo que la fórmula general punto a punto.
        let colors = [
            [0.1, 0.5, 0.9, 0.7],
            [0.9, 0.95, 0.2, 0.4],
            [0.0, 0.0, 1.0, 1.0],
            [1.0, 1.0, 0.0, 0.6],
        ];
        for mode in [
            Blend::Normal,
            Blend::Multiply,
            Blend::Screen,
            Blend::Difference,
            Blend::Luminosity,
            Blend::Color,
            Blend::Hue,
            Blend::Overlay,
        ] {
            for (k, &backdrop) in colors.iter().enumerate() {
                let source = colors[3 - k];
                let mut expected = premultiplied(backdrop);
                over(&mut expected, premultiplied(source), mode);
                let mut texel = point_texel(premultiplied(backdrop));
                over_moments(&mut texel, point_texel(premultiplied(source)), mode);
                for ch in 0..4 {
                    let diff = (texel[ch] - expected[ch]).abs();
                    assert!(diff < 1e-5, "{mode:?} {k} {ch}");
                }
            }
        }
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
