//! Modos de mezcla del PDF (ISO 32000, 11.3.5) en `f32`.

use crate::scene::Blend;

/// Mezcla `source` sobre `backdrop` según el modo, canal a canal.
#[inline]
pub fn blend(mode: Blend, backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3] {
    match mode {
        Blend::Normal => source,
        Blend::Multiply => separable(backdrop, source, |b, s| b * s),
        Blend::Screen => separable(backdrop, source, |b, s| b + s - b * s),
        Blend::Overlay => separable(backdrop, source, |b, s| {
            if b <= 0.5 {
                2.0 * b * s
            } else {
                1.0 - 2.0 * (1.0 - b) * (1.0 - s)
            }
        }),
        Blend::Darken => separable(backdrop, source, |b, s| b.min(s)),
        Blend::Lighten => separable(backdrop, source, |b, s| b.max(s)),
        Blend::ColorDodge => separable(backdrop, source, |b, s| {
            if b <= 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }),
        Blend::ColorBurn => separable(backdrop, source, |b, s| {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }),
        Blend::HardLight => separable(backdrop, source, |b, s| {
            if s <= 0.5 {
                2.0 * b * s
            } else {
                1.0 - 2.0 * (1.0 - b) * (1.0 - s)
            }
        }),
        Blend::SoftLight => separable(backdrop, source, |b, s| {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }),
        Blend::Difference => separable(backdrop, source, |b, s| (b - s).abs()),
        Blend::Exclusion => separable(backdrop, source, |b, s| b + s - 2.0 * b * s),
        Blend::Hue => set_lum(set_sat(source, sat(backdrop)), lum(backdrop)),
        Blend::Saturation => set_lum(set_sat(backdrop, sat(source)), lum(backdrop)),
        Blend::Color => set_lum(source, lum(backdrop)),
        Blend::Luminosity => set_lum(backdrop, lum(source)),
    }
}

#[inline]
fn separable(backdrop: [f32; 3], source: [f32; 3], f: impl Fn(f32, f32) -> f32) -> [f32; 3] {
    [
        f(backdrop[0], source[0]).clamp(0.0, 1.0),
        f(backdrop[1], source[1]).clamp(0.0, 1.0),
        f(backdrop[2], source[2]).clamp(0.0, 1.0),
    ]
}

/// Luminosidad de un color RGB.
#[inline]
pub fn lum(c: [f32; 3]) -> f32 {
    0.30 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

#[inline]
fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut out = c;
    if n < 0.0 {
        let denom = l - n;
        if denom != 0.0 {
            for v in &mut out {
                *v = l + ((*v - l) * l) / denom;
            }
        }
    }
    if x > 1.0 {
        let denom = x - l;
        if denom != 0.0 {
            for v in &mut out {
                *v = l + ((*v - l) * (1.0 - l)) / denom;
            }
        }
    }
    out
}

#[inline]
fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

#[inline]
fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

#[inline]
fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let mut order = [0usize, 1, 2];
    if c[order[0]].total_cmp(&c[order[1]]) == std::cmp::Ordering::Greater {
        order.swap(0, 1);
    }
    if c[order[1]].total_cmp(&c[order[2]]) == std::cmp::Ordering::Greater {
        order.swap(1, 2);
    }
    if c[order[0]].total_cmp(&c[order[1]]) == std::cmp::Ordering::Greater {
        order.swap(0, 1);
    }
    let min_i = order[0];
    let mid_i = order[1];
    let max_i = order[2];
    let c_min = c[min_i];
    let c_mid = c[mid_i];
    let c_max = c[max_i];
    let mut out = [0.0f32; 3];
    if c_max > c_min {
        out[mid_i] = (c_mid - c_min) * s / (c_max - c_min);
        out[max_i] = s;
    }
    out
}
