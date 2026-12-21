//! Hoja lejana: vota por la posición de los bordes en toda la fotografía.

use crate::js::{at8, jmax, jmin, middle};
use crate::types::{Img, Point};

#[derive(Clone, Copy)]
pub struct Hue {
    r: f64,
    g: f64,
    b: f64,
}

/// Dirección de color del papel frente a lo que lo rodea: la luminosidad sola
/// no distingue una hoja blanca de un escritorio pálido.
fn paper_direction(img: &Img) -> Option<Hue> {
    let (w, h) = (img.w as f64, img.h as f64);
    let data = &img.data;
    let tone = |inner: bool| -> (f64, f64, f64) {
        let (mut reds, mut greens, mut blues) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..64 {
            let angle = (i as f64 * std::f64::consts::PI) / 32.0;
            let radius = (if inner { 0.065 } else { 0.365 }) + 0.035 * (i as f64 * 2.13).sin();
            let x = (w * (0.5 + radius * angle.cos())).floor();
            let y = (h * (0.5 + radius * angle.sin())).floor();
            let k = 4 * (y as i64 * img.w as i64 + x as i64);
            let (r, g, b) = (at8(data, k), at8(data, k + 1), at8(data, k + 2));
            let l = (r + g + b) / 3.0;
            reds.push(r - l);
            greens.push(g - l);
            blues.push(b - l);
        }
        (middle(&mut reds), middle(&mut greens), middle(&mut blues))
    };
    let mid = tone(true);
    let outer = tone(false);
    let (r, g, b) = (mid.0 - outer.0, mid.1 - outer.1, mid.2 - outer.2);
    let length = (r * r + g * g + b * b).sqrt();
    if length > 8.0 {
        Some(Hue {
            r: r / length,
            g: g / length,
            b: b / length,
        })
    } else {
        None
    }
}

#[derive(Clone, Copy)]
struct Mark {
    x: f64,
    y: f64,
    weight: f64,
}

#[derive(Clone, Copy)]
pub struct Edge {
    pub m: f64,
    pub b: f64,
    pub start: f64,
    pub end: f64,
}

#[allow(clippy::too_many_arguments)]
fn distant_edge(
    img: &Img,
    light: &[u8],
    vertical: bool,
    reverse: bool,
    from: f64,
    to: f64,
    hue: Option<Hue>,
    expected: Option<f64>,
) -> Option<Edge> {
    let (w, h) = (img.w as i64, img.h as i64);
    let data = &img.data;
    let depth = if vertical { w } else { h };
    let span = if vertical { h } else { w } as f64;
    let step: i64 = (if vertical { 1 } else { w }) * if reverse { -1 } else { 1 };
    let radius = crate::js::round((w.max(h) as f64) / 500.0).max(2.0) as i64;
    let n = 80usize;
    let mut points: Vec<Mark> = Vec::new();
    let l = |i: i64| at8(light, i);
    let dt = |i: i64| at8(data, i);
    for i in 0..n {
        let t = (from + ((to - from) * (i as f64 + 0.5)) / n as f64).floor() as i64;
        let start =
            (if vertical { t * w } else { t }) + if reverse { (depth - 1) * step.abs() } else { 0 };
        let mut samples: Vec<Mark> = Vec::new();
        let mut d = 4 * radius;
        while (d as f64) < depth as f64 * 0.62 {
            let p = start + d * step;
            let a = p - radius * step;
            let b = p + radius * step;
            let lb = l(b);
            let la = l(a);
            if lb < 130.0
                || la > lb + if hue.is_some() { 36.0 } else { 16.0 }
                || (l(b + step * 2 * radius) - lb).abs() > 18.0
                || (l(a - step * 2 * radius) - la).abs() > 20.0
            {
                d += 1;
                continue;
            }
            let (mut rise, mut drop, mut max, mut min) = (0f64, 0f64, -255f64, 255f64);
            for c in 0..3 {
                let edge = dt(4 * b + c) - dt(4 * a + c);
                let far = dt(4 * (b + step * radius * 2) + c) - dt(4 * (a - step * radius * 2) + c);
                max = jmax(max, jmin(edge, far));
                min = jmin(min, jmax(edge, far));
                rise += jmax(0.0, jmin(edge, far));
                drop += jmax(0.0, -edge);
            }
            let tint = match hue {
                Some(hu) => {
                    (dt(b * 4) - dt(a * 4)) * hu.r
                        + (dt(b * 4 + 1) - dt(a * 4 + 1)) * hu.g
                        + (dt(b * 4 + 2) - dt(a * 4 + 2)) * hu.b
                }
                None => 0.0,
            };
            if tint < 5.0 && (rise < 8.0 || drop > rise * 1.45) {
                d += 1;
                continue;
            }
            let contrast = (l(p) - l(p - step)).abs();
            let lightness = jmin(1.0, jmax(0.3, (lb - 120.0) / 60.0));
            let dir = if vertical { w } else { 1 };
            if (l(a + dir) - la).abs() + (l(a - dir) - la).abs() > 14.0 {
                d += 1;
                continue;
            }
            let intensity = jmin(1.0, rise / 23.0);
            let evidence = if hue.is_some() {
                0.84 * jmin(1.0, jmax(0.0, tint) / 12.0) + 0.16 * intensity
            } else {
                intensity
            };
            let weight = evidence
                * (0.24 + 0.76 * jmin(1.0, jmax(0.0, max - min) / 13.0))
                * (0.72 + 0.28 * jmin(1.0, contrast / 12.0))
                * lightness;
            match samples.last_mut() {
                Some(last) if (d as f64) - last.y < (radius * 4) as f64 => {
                    if weight > last.weight {
                        last.weight = weight;
                        last.y = d as f64;
                    }
                }
                _ => samples.push(Mark {
                    x: t as f64 + 0.5,
                    y: d as f64,
                    weight,
                }),
            }
            d += 1;
        }
        samples.sort_by(|a, b| {
            b.weight
                .partial_cmp(&a.weight)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for mark in samples.iter().take(7) {
            let mut mark = *mark;
            if reverse {
                mark.y = depth as f64 - mark.y;
            }
            points.push(mark);
        }
    }
    if (points.len() as f64) < n as f64 * 0.148 {
        return None;
    }
    let (wf, hf) = (w as f64, h as f64);
    let tol = 2f64.max(wf.max(hf) * 0.0035);
    let mid = (from + to) / 2.0;
    let reach = span * 0.4;
    let len = ((depth as f64 + 2.0 * reach) / tol).ceil() as usize + 4;
    let mut hist = vec![0f32; len];
    let dm = (tol * 1.3) / (to - from);
    if dm.is_nan() || dm <= 0.0 || !dm.is_finite() {
        return None;
    }
    let (mut best, mut m, mut b) = (0f64, 0f64, 0f64);
    let mut slope = -0.65;
    while slope < 0.65 {
        hist.fill(0.0);
        for p in &points {
            let z = (p.y - slope * (p.x - mid) + reach) / tol;
            let k = z as i64;
            if k >= 0 && (k as usize) < len {
                hist[k as usize] =
                    (hist[k as usize] as f64 + (1.0 - z + k as f64) * p.weight) as f32;
            }
            if k + 1 >= 0 && ((k + 1) as usize) < len {
                hist[(k + 1) as usize] =
                    (hist[(k + 1) as usize] as f64 + (z - k as f64) * p.weight) as f32;
            }
        }
        for k in 1..len - 1 {
            let mut score = hist[k] as f64 + 0.5 * (hist[k - 1] as f64 + hist[k + 1] as f64);
            if let Some(e) = expected {
                score *=
                    (1.0 - ((tol * k as f64 - reach - e).abs() / depth as f64) * 3.75).max(0.2);
            }
            if !vertical {
                score *= (1.0 - slope.abs() * 0.66).max(0.65);
            }
            if score > best {
                best = score;
                m = slope;
                b = tol * k as f64 - reach - m * mid;
            }
        }
        slope += dm;
    }
    if best < n as f64 * 0.045 {
        return None;
    }
    for range in [1.6 * tol, tol, tol * 0.7] {
        let (mut k, mut xx, mut xy, mut x, mut y) = (0f64, 0f64, 0f64, 0f64, 0f64);
        for p in &points {
            if (p.y - m * p.x - b).abs() > range {
                continue;
            }
            k += 1.0;
            xx += p.x * p.x;
            xy += p.x * p.y;
            x += p.x;
            y += p.y;
        }
        if k < n as f64 * if vertical { 0.135 } else { 0.24 } {
            return None;
        }
        let denominator = k * xx - x * x;
        if denominator <= 0.0 {
            return None;
        }
        m = (k * xy - x * y) / denominator;
        if m.abs() > 0.7 {
            return None;
        }
        b = (y - m * x) / k;
    }
    let extents: Vec<&Mark> = points
        .iter()
        .filter(|p| (p.y - m * p.x - b).abs() < tol)
        .collect();
    if extents.len() < 2 || extents[extents.len() - 1].x - extents[0].x < (to - from) * 0.16 {
        return None;
    }
    Some(Edge {
        m,
        b,
        start: extents[0].x,
        end: extents[extents.len() - 1].x,
    })
}

pub struct Edges {
    pub left: Edge,
    pub right: Edge,
    pub top: Edge,
    pub bottom: Edge,
}

pub fn distant_edges(img: &Img, light: &[u8]) -> Option<Edges> {
    let (w, h) = (img.w as f64, img.h as f64);
    let hue = paper_direction(img);
    let left = distant_edge(img, light, true, false, h * 0.16, h * 0.84, hue, None)?;
    let right = distant_edge(img, light, true, true, h * 0.16, h * 0.84, hue, None)?;
    if (left.m - right.m).abs() > 0.55 {
        return None;
    }
    let a = left.b + left.m * h * 0.5;
    let z = right.b + right.m * h * 0.5;
    if z - a < 0.115 * w || a < 0.0 || z > w {
        return None;
    }
    let from = a + (z - a) * 0.14;
    let to = z - (z - a) * 0.14;
    let top = distant_edge(
        img,
        light,
        false,
        false,
        from,
        to,
        hue,
        Some(left.start.min(right.start)),
    )?;
    let bottom = distant_edge(
        img,
        light,
        false,
        true,
        from,
        to,
        hue,
        Some(left.end.max(right.end)),
    )?;
    if (top.m - bottom.m).abs() > 0.55 {
        return None;
    }
    Some(Edges {
        left,
        right,
        top,
        bottom,
    })
}

/// Rechaza alineaciones dentro de una ilustración o un bloque de texto: en los
/// cuatro bordes debe sobrevivir el mismo escalón de color fuera del borde.
pub fn reliable_surround(img: &Img, light: &[u8], pts: &[Point; 4]) -> bool {
    let data = &img.data;
    let (w, h) = (img.w as i64, img.h as i64);
    let side = |i: usize| {
        let (a, b) = (pts[i], pts[(i + 1) % 4]);
        ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
    };
    let unit = side(0).min(side(1)).min(side(2)).min(side(3));
    if side(0) * side(1) > (w * h) as f64 * 0.55
        || unit < (w.min(h) as f64) * 0.195
        || side(0) / side(2) > 1.75
        || side(2) / side(0) > 1.75
        || side(1) / side(3) > 1.75
        || side(3) / side(1) > 1.75
    {
        return false;
    }
    let mut colors: [Vec<f64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let mut deltas: Vec<[f64; 3]> = Vec::new();
    let (mut dark, mut total, mut obscured, mut variance) = (0f64, 0f64, 0f64, 0f64);
    for i in 0..4 {
        let (a, b) = (pts[i], pts[(i + 1) % 4]);
        let dx = (a.y - b.y) / side(i);
        let dy = (b.x - a.x) / side(i);
        let mut changes: [Vec<f64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut ok = 0f64;
        let r = 2f64.max(unit * 0.017);
        for j in 0..36 {
            let f = (j as f64 + 1.0) / 37.0;
            let x = a.x * (1.0 - f) + b.x * f;
            let y = a.y * (1.0 - f) + b.y * f;
            let at = |s: f64| -> i64 {
                let col = (x + dx * s * r).floor();
                let row = (y + dy * s * r).floor();
                if col >= 0.0 && col < w as f64 && row >= 0.0 && row < h as f64 {
                    row as i64 * w + col as i64
                } else {
                    -1
                }
            };
            let (inside, outside, away) = (at(1.0), at(-1.0), at(-2.7));
            if inside < 0 || outside < 0 || away < 0 {
                continue;
            }
            for (k, channel) in changes.iter_mut().enumerate() {
                channel.push(at8(data, 4 * inside + k as i64) - at8(data, 4 * outside + k as i64));
            }
            let inner = at8(light, inside);
            let outer = at8(light, outside);
            let away_l = at8(light, away);
            if outer < 95.0 {
                dark += 1.0;
            }
            if (away_l - outer).abs() > 30.0 {
                obscured += 1.0;
            }
            variance += (away_l - outer).abs().min(40.0);
            if inner < 125.0 || inner + 36.0 < outer || (away_l - outer).abs() > 24.0 {
                continue;
            }
            let (mut rise, mut drop, mut lo, mut hi) = (0f64, 0f64, 255f64, -255f64);
            for k in 0..3 {
                let aa = at8(data, 4 * inside + k) - at8(data, 4 * outside + k);
                let zz = at8(data, 4 * inside + k) - at8(data, 4 * away + k);
                lo = lo.min(aa.max(zz));
                hi = hi.max(aa.min(zz));
                rise += aa.min(zz).max(0.0);
                drop += (-aa).max(0.0);
            }
            if (rise > 9.0 && drop < 1.36 * rise) || hi - lo > 12.0 {
                ok += 1.0;
                for k in 0..3 {
                    colors[k as usize].push(at8(data, 4 * outside + k));
                }
            }
        }
        if ok < 18.0 {
            return false;
        }
        let rgb: Vec<f64> = changes.iter_mut().map(|a| middle(a)).collect();
        let l = (rgb[0] + rgb[1] + rgb[2]) / 3.0;
        deltas.push([rgb[0] - l, rgb[1] - l, rgb[2] - l]);
        total += ok;
    }
    if total < 36.0 * 4.0 * 0.8
        || obscured > 7.0
        || (dark > 7.0 && dark < 132.0)
        || variance > 900.0
    {
        return false;
    }
    let mut med = [0f64; 3];
    for k in 0..3 {
        let mut a: Vec<f64> = deltas.iter().map(|s| s[k]).collect();
        a.sort_by(|x, y| x.total_cmp(y));
        med[k] = (a[1] + a[2]) * 0.5;
    }
    let energy: f64 = med.iter().map(|m| m * m).sum();
    if energy > 90.0
        && deltas
            .iter()
            .any(|side| side.iter().zip(med.iter()).fold(0.0, |v, (c, m)| v + c * m) < 0.2 * energy)
    {
        return false;
    }
    for channel in &mut colors {
        channel.sort_by(|a, b| a.total_cmp(b));
        let hi = channel
            .get((total * 0.82).floor() as usize)
            .copied()
            .unwrap_or(f64::NAN);
        let lo = channel
            .get((total * 0.18).floor() as usize)
            .copied()
            .unwrap_or(f64::NAN);
        if hi - lo > 65.0 {
            return false;
        }
    }
    true
}
