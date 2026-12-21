//! Fondo del escáner: busca la cubierta y el borde de la hoja.

use crate::js::{atf, round};
use crate::types::{Bounds, Img};

struct Profile {
    gray: Vec<f64>,
    tint: Vec<f64>,
}

/// Perfil de gris (percentil alto, que ignora las líneas de texto) y de tinte
/// (mediana) a lo largo de una dirección, muestreando por el centro.
fn profile(img: &Img, luma: &[u8], vertical: bool, from: f64, to: f64) -> Profile {
    let (width, height) = (img.w, img.h);
    let length = if vertical { height } else { width };
    let mut gray = vec![0f64; length];
    let mut tint = vec![0f64; length];
    let mut samples = [0usize; 48];
    for (j, s) in samples.iter_mut().enumerate() {
        let at = from + ((to - from) * (j as f64 + 0.5)) / 48.0;
        *s = if vertical {
            (at * width as f64).floor() as usize
        } else {
            (at * height as f64).floor() as usize * width
        };
    }
    let mut lights = [0u8; 48];
    let mut warm = [0i16; 48];
    for i in 0..length {
        let start = if vertical { i * width } else { i };
        for j in 0..48 {
            let k = start + samples[j];
            lights[j] = luma.get(k).copied().unwrap_or(0);
            let (r, b) = (
                img.data.get(4 * k).copied().unwrap_or(0),
                img.data.get(4 * k + 2).copied().unwrap_or(0),
            );
            warm[j] = r as i16 - b as i16;
        }
        lights.sort_unstable();
        warm.sort_unstable();
        gray[i] = lights[36] as f64;
        tint[i] = warm[24] as f64;
    }
    Profile { gray, tint }
}

/// Cubierta exterior y primer tramo continuo de papel más allá de ella.
fn cover(p: &Profile, reverse: bool, white: f64) -> Option<f64> {
    let n = p.gray.len() as i64;
    let at = |i: i64| if reverse { n - 1 - i } else { i };
    let run = round(n as f64 * 0.006).max(3.0);
    let black = atf(&p.gray, at((run * 3.0) as i64)) < white * 0.48;
    let min_cover = round(run * 0.6).max(3.0);
    let (mut trough, mut paper_by, mut darkest, mut clear) = (0f64, -1f64, 255f64, 0f64);
    let mut i = 0i64;
    while (i as f64) < n as f64 * 0.485 {
        let g = atf(&p.gray, at(i));
        if g < white * 0.54 {
            if trough == 0.0 {
                darkest = 255.0;
            }
            darkest = darkest.min(g);
            trough += 1.0;
            if trough >= min_cover {
                paper_by = i as f64 + run * if darkest < white * 0.4 { 18.0 } else { 8.0 };
            }
            clear = 0.0;
        } else {
            trough = 0.0;
            if (i as f64) > paper_by {
                i += 1;
                continue;
            }
            if g > white * 0.875 {
                clear += 1.0;
            } else {
                clear = 0.0;
            }
            if clear >= run {
                if (i as f64) < n as f64 * 0.135 {
                    return None;
                }
                let change =
                    atf(&p.tint, at(i + (3.0 * run) as i64)) - atf(&p.tint, at((3.0 * run) as i64));
                if black || change.abs() > 15.0 {
                    return Some(i as f64 / n as f64);
                }
                return None;
            }
        }
        i += 1;
    }
    None
}

/// Pliegue entre dos páginas: franja oscura estrecha seguida de papel.
fn seam(p: &Profile, reverse: bool, white: f64) -> f64 {
    let n = p.gray.len() as i64;
    let v = |d: i64| atf(&p.gray, if reverse { n - 1 - d } else { d });
    let radius = round(n as f64 * 0.002).max(2.0) as i64;
    let mut darkest = white * 0.89;
    let mut fold = 0i64;
    let mut d = radius;
    while (d as f64) < n as f64 * 0.12 {
        let low = (v(d - radius) + v(d) * 2.0 + v(d + radius)) / 4.0;
        if low < darkest && v(d + radius * 7) > low + 8.0 {
            darkest = low;
            fold = d;
        }
        d += 1;
    }
    if fold == 0 {
        return 0.0;
    }
    let mut end = fold + radius;
    while (end as f64) < fold as f64 + 0.035 * n as f64 && v(end) < white * 0.87 {
        end += 1;
    }
    (end + radius) as f64 / n as f64
}

fn end_of_bed(p: &Profile, reverse: bool, white: f64, warmth: f64) -> f64 {
    let n = p.gray.len() as i64;
    let at = |d: i64| if reverse { n - 1 - d } else { d };
    let gap = round(n as f64 * 0.009).max(3.0) as i64;
    let (mut cut, mut best) = (0i64, 0f64);
    let mut d = gap;
    while (d as f64) < n as f64 * 0.38 {
        let past = at(d - gap);
        let next = at(d + gap);
        let (gn, g2) = (atf(&p.gray, next), atf(&p.gray, at(d + gap * 2)));
        if gn < white * 0.78 || g2 < white * 0.77 {
            d += 1;
            continue;
        }
        let color = atf(&p.tint, next) - atf(&p.tint, past);
        let bright = gn - atf(&p.gray, past);
        let score =
            bright.min(55.0) + (color * 2.0).min(65.0) - (atf(&p.tint, next) - warmth).abs() * 2.0;
        if score > best && (bright > 36.0 || color > 15.0) {
            best = score;
            cut = d + gap;
        }
        d += 1;
    }
    cut as f64 / n as f64
}

/// Devuelve los límites de la hoja y si se devolvió el de respaldo tal cual
/// (el original compara por identidad).
pub fn surround(img: &Img, luma: &[u8], white: f64, fallback: &Bounds) -> (Bounds, bool) {
    let framed = fallback.top > 0.0 && fallback.bottom < 1.0;
    let across = profile(img, luma, false, 0.36, 0.675);
    if !framed {
        let l = cover(&across, false, white);
        let r = cover(&across, true, white);
        if l.is_some() || r.is_some() {
            let left = l.unwrap_or_else(|| seam(&across, false, white));
            let right = 1.0 - r.unwrap_or_else(|| seam(&across, true, white));
            let w = right - left;
            if w > 0.38 {
                let down = profile(img, luma, true, left + 0.18 * w, right - 0.18 * w);
                let probe = round(
                    img.w as f64
                        * if l.is_some() {
                            left + 0.035
                        } else {
                            right - 0.035
                        },
                );
                let warm = atf(&across.tint, probe as i64);
                let top = end_of_bed(&down, false, white, warm);
                let bottom = 1.0 - end_of_bed(&down, true, white, warm);
                if top > 0.0 && bottom < 1.0 && bottom - top > 0.39 {
                    return (
                        Bounds {
                            left,
                            top,
                            right,
                            bottom,
                        },
                        false,
                    );
                }
            }
        }
    } else {
        let left = if fallback.left < 0.05 {
            fallback.left.max(seam(&across, false, white))
        } else {
            fallback.left
        };
        let right = if fallback.right > 0.95 {
            fallback.right.min(1.0 - seam(&across, true, white))
        } else {
            fallback.right
        };
        return (
            Bounds {
                left,
                right,
                ..*fallback
            },
            false,
        );
    }
    (*fallback, true)
}
