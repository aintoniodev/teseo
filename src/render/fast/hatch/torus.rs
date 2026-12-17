//! Área cerrada de la intersección de tres franjas sobre el toro.
//!
//! La relación de frecuencias fija `θ0 + θ1 + θ2 = δ (mod 1)`. Cada familia
//! pinta en un intervalo de longitud `p_f`, así que el área triple sale de la
//! suma de dos varillas que es la integral cerrada de una función cuadrática a
//! trozos.

/// CDF de la suma de dos uniformes en `[0, a]` y `[0, b]`.
pub(super) fn uniform_sum_cdf(t: f64, a: f64, b: f64) -> f64 {
    let small = a.min(b);
    let large = a.max(b);
    let total = a + b;
    if t <= 0.0 {
        0.0
    } else if t >= total {
        a * b
    } else if t <= small {
        0.5 * t * t
    } else if t <= large {
        small * t - 0.5 * small * small
    } else {
        let rest = total - t;
        a * b - 0.5 * rest * rest
    }
}

/// Antiderivada de `uniform_sum_cdf` que vale cero en `t = 0`.
fn uniform_sum_primitive(t: f64, a: f64, b: f64) -> f64 {
    let small = a.min(b);
    let large = a.max(b);
    let total = a + b;
    if t <= 0.0 {
        return 0.0;
    }
    if t >= total {
        let at_total = 0.5 * a * b * total;
        return at_total + a * b * (t - total);
    }
    if t <= small {
        return t * t * t / 6.0;
    }
    let at_small = small * small * small / 6.0;
    if t <= large {
        return at_small + 0.5 * (small * t * t - small * small * t);
    }
    let at_large = at_small + 0.5 * (small * large * large - small * small * large);
    let rest = total - t;
    at_large + a * b * (t - large) + (rest * rest * rest - small * small * small) / 6.0
}

/// Área de `{θ0∈[0,p0), θ1∈[0,p1), θ2∈[0,p2) : θ0+θ1+θ2 = delta}`.
///
/// `delta` se interpreta módulo uno.
pub(super) fn torus_intersection(p0: f64, p1: f64, p2: f64, delta: f64) -> f64 {
    let d = delta.rem_euclid(1.0);
    let mut area = 0.0;
    for k in [0.0, 1.0, 2.0] {
        area += uniform_sum_cdf(d + k, p0, p1) - uniform_sum_cdf(d + k - p2, p0, p1);
    }
    area
}

/// Integral de `torus_intersection(p0, p1, p2, t) - p0*p1*p2` desde 0 hasta `delta`.
///
/// Es periódica y continua porque la media sobre un periodo de la resta es cero.
pub(super) fn torus_covariation_primitive(p0: f64, p1: f64, p2: f64, delta: f64) -> f64 {
    let d = delta.rem_euclid(1.0);
    let mut integral = 0.0;
    for k in [0.0, 1.0, 2.0] {
        integral += uniform_sum_primitive(d + k, p0, p1) - uniform_sum_primitive(k, p0, p1);
        integral -=
            uniform_sum_primitive(d + k - p2, p0, p1) - uniform_sum_primitive(k - p2, p0, p1);
    }
    integral - p0 * p1 * p2 * d
}

/// Media de la covariación `D = T - p0*p1*p2` cuando `delta` recorre
/// `delta_start + t * span`, con `t` de 0 a 1.
pub(super) fn torus_covariation_average(
    p0: f64,
    p1: f64,
    p2: f64,
    delta_start: f64,
    span: f64,
) -> f64 {
    if span == 0.0 {
        return torus_intersection(p0, p1, p2, delta_start) - p0 * p1 * p2;
    }
    let start = torus_covariation_primitive(p0, p1, p2, delta_start);
    let end = torus_covariation_primitive(p0, p1, p2, delta_start + span);
    (end - start) / span
}
