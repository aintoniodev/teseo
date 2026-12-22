//! Texeles de color premultiplicado y su composición.
//!
//! Cada texel guarda solo la media del RGBA premultiplicado sobre su área y la
//! fusión de un nivel se aplica a esas medias, de abajo arriba. Con fusiones no
//! lineales no es lo mismo que la media de las fusiones punto a punto (el modo
//! exacto), pero es el orden con que la arena calcula la respuesta de estas
//! cadenas de Form repetidas (`_componer` en `medir/referencia.py` de
//! pdf-arena).

use super::super::super::types::Sample;
use crate::scene::Blend;
use crate::sys::F4;

/// RGBA premultiplicado medio en el área del texel.
pub(super) type Texel = [f32; 4];

pub(super) const EMPTY: Texel = [0.0; 4];

/// Compone `src` (premultiplicado) sobre `dst` (premultiplicado) con `mode`.
///
/// Es la fórmula de composición de ISO 32000 (11.3.6) escrita en colores
/// premultiplicados, para no deshacer el alfa en el caso normal.
#[inline(always)]
pub(super) fn over(dst: &mut Texel, src: Texel, mode: Blend) {
    let sa = src[3].min(1.0);
    if sa <= 0.0 {
        return;
    }
    let da = dst[3];
    if da <= 0.0 {
        *dst = src;
        return;
    }
    let (dm, sm) = (F4::load(dst, 0), F4::load(&src, 0));
    if mode == Blend::Normal {
        sm.mul_add(dm, F4::splat(1.0 - sa)).store(dst, 0);
        return;
    }
    match premultiplied_blend(sm, dm, sa, da, mode) {
        Some(out) => out.store(dst, 0),
        None => straight_blend(sm, dm, sa, da, mode).store(dst, 0),
    }
}

/// Los modos de las cadenas, escritos en premultiplicado para no dividir por el
/// alfa de cada lado: `cs (1 − αb) + cb (1 − αs) + αs αb B(Cb, Cs)` con el
/// último término desarrollado. `None` con los demás modos.
#[inline(always)]
fn premultiplied_blend(sm: F4, dm: F4, sa: f32, da: f32, mode: Blend) -> Option<F4> {
    // El cuarto carril, el alfa de la unión, que no todas las fórmulas dan.
    let union = sa + da - sa * da;
    let apart = || sm.scale(1.0 - da) + dm.scale(1.0 - sa);
    let out = match mode {
        Blend::Multiply => apart() + sm * dm,
        Blend::Screen => sm + dm - sm * dm,
        Blend::Difference => {
            let both = sm + dm;
            (both - dm.scale(sa).min(sm.scale(da)).scale(2.0)).with_lane::<3>(union)
        }
        // `SetLum` es homogénea: aplicada a los colores por `αs αb`, con ese
        // tope en el recorte, da `αs αb B`.
        Blend::Luminosity => {
            let mixed = set_lum(dm.scale(sa), lum(sm) * da, sa * da);
            (apart() + mixed).with_lane::<3>(union)
        }
        Blend::Color => {
            let mixed = set_lum(sm.scale(da), lum(dm) * sa, sa * da);
            (apart() + mixed).with_lane::<3>(union)
        }
        _ => return None,
    };
    Some(out)
}

/// Cualquier otro modo, sobre los colores rectos.
#[inline(always)]
fn straight_blend(sm: F4, dm: F4, sa: f32, da: f32, mode: Blend) -> F4 {
    // En el cuarto carril, el alfa entre sí mismo: 1.
    let cb = unit(dm.scale(1.0 / da));
    let cs = unit(sm.scale(1.0 / sa));
    // Con el cuarto carril de la fusión a 1, la fórmula da el alfa resultante.
    let mixed = general_blend(mode, cb, cs).with_lane::<3>(1.0);
    cs.scale((1.0 - da) * sa) + cb.scale((1.0 - sa) * da) + mixed.scale(sa * da)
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

/// Los demás modos, con la función general.
#[inline(always)]
fn general_blend(mode: Blend, cb: F4, cs: F4) -> F4 {
    let (b, s) = (cb.to_array(), cs.to_array());
    let out = crate::render::blend::blend(mode, [b[0], b[1], b[2]], [s[0], s[1], s[2]]);
    F4::new([out[0], out[1], out[2], 1.0])
}

/// `SetLum` y `ClipColor` de ISO 32000 (11.3.5.3), con el blanco en `top`.
#[inline(always)]
fn set_lum(c: F4, lum: f32, top: f32) -> F4 {
    let v = c + F4::splat(lum - self::lum(c));
    let [r, g, b, _] = v.to_array();
    let n = r.min(g).min(b);
    let x = r.max(g).max(b);
    // Los dos recortes se encadenan, con los extremos del color antes del
    // primero; cada factor vale 1 cuando no hay que recortar.
    let low = if n < 0.0 { lum / (lum - n) } else { 1.0 };
    let high = if x > top {
        (top - lum) / (x - lum)
    } else {
        1.0
    };
    let level = F4::splat(lum);
    level.mul_add(v - level, F4::splat(low * high))
}

/// Escala un texel por un factor de opacidad constante en su área.
#[inline(always)]
pub(super) fn scaled(texel: Texel, factor: f32) -> Texel {
    let mut out = EMPTY;
    F4::load(&texel, 0).scale(factor).store(&mut out, 0);
    out
}

#[inline(always)]
pub(super) fn premultiplied(straight: Sample) -> Sample {
    let a = straight[3].clamp(0.0, 1.0);
    [straight[0] * a, straight[1] * a, straight[2] * a, a]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_blends_match_the_general_formula() {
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
                let (ab, as_) = (backdrop[3], source[3]);
                let cb = [backdrop[0], backdrop[1], backdrop[2]];
                let cs = [source[0], source[1], source[2]];
                let mixed = crate::render::blend::blend(mode, cb, cs);
                let mut texel = premultiplied(backdrop);
                over(&mut texel, premultiplied(source), mode);
                for ch in 0..3 {
                    let expected = (1.0 - as_) * ab * cb[ch]
                        + (1.0 - ab) * as_ * cs[ch]
                        + as_ * ab * mixed[ch];
                    assert!((texel[ch] - expected).abs() < 1e-5, "{mode:?} {k} {ch}");
                }
                assert!((texel[3] - (ab + as_ - ab * as_)).abs() < 1e-6);
            }
        }
    }
}
