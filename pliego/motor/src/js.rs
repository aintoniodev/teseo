//! Utilidades que reproducen la semántica numérica de JavaScript, de la que
//! depende el resultado del motor original (redondeos, `toFixed`, escrituras
//! en arrays tipados).

/// `Math.round`: los empates van hacia +infinito.
#[inline]
pub fn round(x: f64) -> f64 {
    let f = x.floor();
    if x - f >= 0.5 { f + 1.0 } else { f }
}

/// `Number(x.toFixed(2))`. `toFixed` desempata hacia la mayor magnitud, y el
/// formato de Rust lo haría hacia el par.
pub fn fixed2(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let neg = x < 0.0;
    let a = x.abs();
    let exact = format!("{a:.40}");
    let value = match exact.split_once('.') {
        Some((int, frac)) if frac.len() > 2 => {
            let tail = &frac.as_bytes()[2..];
            let tie = tail[0] == b'5' && tail[1..].iter().all(|&c| c == b'0');
            if tie {
                let hundredths: f64 = format!("{int}{}", &frac[..2]).parse().unwrap_or(0.0);
                (hundredths + 1.0) / 100.0
            } else {
                format!("{a:.2}").parse().unwrap_or(a)
            }
        }
        _ => a,
    };
    if neg { -value } else { value }
}

/// Almacenamiento en un `Uint8ClampedArray`: satura y redondea al par.
#[inline]
pub fn clamped(x: f64) -> u8 {
    if x.is_nan() || x <= 0.0 {
        return 0;
    }
    if x >= 255.0 {
        return 255;
    }
    let f = x.floor();
    let d = x - f;
    let r = if d < 0.5 {
        f
    } else if d > 0.5 {
        f + 1.0
    } else if f % 2.0 == 0.0 {
        f
    } else {
        f + 1.0
    };
    r as u8
}

/// Almacenamiento en un `Uint8Array` (módulo 256, truncando).
#[inline]
pub fn wrap8(x: f64) -> u8 {
    if !x.is_finite() {
        return 0;
    }
    (x.trunc().rem_euclid(256.0)) as u8
}

/// `Math.min(1, Math.max(0, x))` propagando NaN como JavaScript.
#[inline]
pub fn clamp(x: f64) -> f64 {
    if x.is_nan() { x } else { x.clamp(0.0, 1.0) }
}

/// `Math.min` y `Math.max` propagan NaN, a diferencia de `f64::min`.
#[inline]
pub fn jmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

#[inline]
pub fn jmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

/// Truthiness de un número en JavaScript.
#[inline]
pub fn truthy(x: f64) -> bool {
    x != 0.0 && !x.is_nan()
}

/// `x | 0` para valores en rango razonable.
#[inline]
pub fn trunc_i(x: f64) -> i64 {
    x as i64
}

/// Lectura con semántica de array tipado: fuera de rango es `undefined`, que
/// aquí se representa como NaN para que las comparaciones sean falsas.
#[inline]
pub fn at8(buf: &[u8], i: i64) -> f64 {
    if i >= 0 && (i as usize) < buf.len() {
        f64::from(buf[i as usize])
    } else {
        f64::NAN
    }
}

/// Mediana por posición `len >> 1` tras ordenar, como `values.sort()[len >> 1]`.
pub fn middle(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    values[values.len() >> 1]
}

/// Luminosidad ponderada del original.
#[inline]
pub fn light(r: f64, g: f64, b: f64) -> f64 {
    (r * 3.0 + g * 6.0 + b) / 10.0
}

/// Lectura de un `f64` con semántica de array tipado.
#[inline]
pub fn atf(buf: &[f64], i: i64) -> f64 {
    if i >= 0 && (i as usize) < buf.len() {
        buf[i as usize]
    } else {
        f64::NAN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redondeo_como_js() {
        assert_eq!(round(0.5), 1.0);
        assert_eq!(round(-0.5), 0.0);
        assert_eq!(round(-1.5), -1.0);
        assert_eq!(round(2.4999999999999996), 2.0);
    }

    #[test]
    fn fixed2_desempata_hacia_arriba() {
        assert_eq!(fixed2(0.125), 0.13);
        assert_eq!(fixed2(-0.125), -0.13);
        assert_eq!(fixed2(1.005), 1.0);
        assert_eq!(fixed2(1.2345), 1.23);
        assert_eq!(fixed2(-1.366), -1.37);
    }

    #[test]
    fn saturado_al_par() {
        assert_eq!(clamped(0.5), 0);
        assert_eq!(clamped(1.5), 2);
        assert_eq!(clamped(2.5), 2);
        assert_eq!(clamped(300.0), 255);
        assert_eq!(clamped(f64::NAN), 0);
    }
}
