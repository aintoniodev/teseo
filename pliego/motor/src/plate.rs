//! Láminas: busca el marco de una ilustración por su filete más tenue.

use crate::js::{at8, light, round};
use crate::paper::{FOLD_WIDTH, Paper, interpolate_fold};
use crate::types::{Bounds, Corners, Line, Point};

const SAMPLES: usize = 60;

/// Los litógrafos dejan a veces un filete mucho más débil que el dibujo.
/// Vota por una cresta continua aunque nunca cruce el umbral de tinta; cada
/// sección da como mucho un voto por recta.
fn ridge(lines: &[Vec<Point>], center: f64, depth: usize) -> Option<Line> {
    if (lines.iter().filter(|r| !r.is_empty()).count() as f64) < SAMPLES as f64 * 0.62 {
        return None;
    }
    let (mut best, mut m, mut b) = (0f64, 0f64, 0f64);
    let mut votes = vec![0u8; depth + 1];
    for a in -60..=60 {
        let slope = a as f64 / 660.0;
        votes.fill(0);
        for row in lines {
            let mut previous = -1f64;
            for p in row {
                let bin = round(p.y - (p.x - center) * slope);
                if bin == previous || bin <= 0.0 || bin >= depth as f64 {
                    continue;
                }
                let k = bin as usize;
                votes[k] = votes[k].wrapping_add(1);
                previous = bin;
            }
        }
        for i in 1..depth {
            let score = votes[i] as f64 + 0.68 * (votes[i - 1] as f64 + votes[i + 1] as f64);
            if score > best {
                best = score;
                m = slope;
                b = i as f64 - slope * center;
            }
        }
    }
    if best < SAMPLES as f64 * 0.52 {
        return None;
    }
    for tolerance in [2.2, 1.5, 1.25] {
        let (mut n, mut sx, mut sy, mut xy, mut xx) = (0f64, 0f64, 0f64, 0f64, 0f64);
        for row in lines {
            let mut distance = tolerance;
            let mut found: Option<&Point> = None;
            for p in row {
                let d = (p.y - m * p.x - b).abs();
                if d < distance {
                    distance = d;
                    found = Some(p);
                }
            }
            let Some(p) = found else { continue };
            n += 1.0;
            sx += p.x;
            sy += p.y;
            xx += p.x * p.x;
            xy += p.x * p.y;
        }
        if n < SAMPLES as f64 * 0.62 {
            return None;
        }
        m = (xy - (sx * sy) / n) / (xx - (sx * sx) / n);
        b = (sy - m * sx) / n;
    }
    Some(Line { m, b })
}

pub struct Plate {
    pub angle: f64,
    pub corners: Corners,
    pub bounds: Bounds,
}

pub fn plate(lightness: &[u8], w: usize, h: usize, print: &Bounds, stock: &Paper) -> Option<Plate> {
    let sheet = &stock.frame;
    let white = light(stock.color[0], stock.color[1], stock.color[2]);
    let (wf, hf) = (w as f64, h as f64);
    let pw = (print.right - print.left) * wf;
    let ph = (print.bottom - print.top) * hf;
    if pw < 0.38 * wf || ph < 0.32 * hf {
        return None;
    }
    let edge = |vertical: bool, target: f64, inset: f64| -> Option<Line> {
        let depth = if vertical { wf } else { hf };
        let stride = if vertical { 1i64 } else { w as i64 };
        let span = if vertical { ph } else { pw };
        let center = if vertical {
            ((print.top + print.bottom) * hf) / 2.0
        } else {
            ((print.left + print.right) * wf) / 2.0
        };
        let origin = target * depth;
        let min = 4f64
            .max(((if vertical { sheet.left } else { sheet.top }) * depth).ceil() + 4.0)
            .max((origin - inset).floor());
        let max = (depth - 4.0)
            .min(((if vertical { sheet.right } else { sheet.bottom }) * depth).floor() - 4.0)
            .min((origin + inset).ceil());
        let mut lines: Vec<Vec<Point>> = Vec::with_capacity(SAMPLES);
        for i in 0..SAMPLES {
            let pos = (center + ((i as f64 + 0.5) / SAMPLES as f64 - 0.5) * span * 0.79).floor();
            let start = if vertical { pos * wf } else { pos } as i64;
            let mut row = Vec::new();
            let mut j = min;
            while j < max {
                let p = start + j as i64 * stride;
                let v = at8(lightness, p);
                if v >= 239.0 || v > at8(lightness, p - stride) || v >= at8(lightness, p + stride) {
                    j += 1.0;
                    continue;
                }
                let before = at8(lightness, p - 3 * stride);
                let after = at8(lightness, p + 3 * stride);
                let shoulder = before.min(after);
                if shoulder < 191.0 || shoulder - v < 16.0 {
                    j += 1.0;
                    continue;
                }
                if vertical {
                    let fold = &stock.folds[if j < wf / 2.0 { 0 } else { 1 }];
                    let d = j.min(wf - j) / wf;
                    if let Some(f) = fold
                        && d < FOLD_WIDTH
                        && interpolate_fold(f, d, pos / hf) < white * 0.71
                    {
                        j += 1.0;
                        continue;
                    }
                }
                let a = (shoulder - at8(lightness, p - stride)).max(0.0);
                let b = (shoulder - at8(lightness, p + stride)).max(0.0);
                let y = j + 0.5 + (b - a) / (a + shoulder - v + b);
                row.push(Point { x: pos + 0.5, y });
                j += 1.0;
            }
            lines.push(row);
        }
        ridge(&lines, center, depth as usize)
    };
    let a = edge(true, print.left, 0.13 * pw)?;
    let b = edge(true, print.right, 0.13 * pw)?;
    if (a.m - b.m).abs() > 0.035 {
        return None;
    }
    let c = edge(false, print.top, 0.17 * ph)?;
    let d = edge(false, print.bottom, 0.17 * ph)?;
    if (c.m - d.m).abs() > 0.035 {
        return None;
    }
    let slope = (a.m + b.m - c.m - d.m) / 4.0;
    if slope.abs() > 0.087
        || (a.m - slope)
            .abs()
            .max((b.m - slope).abs())
            .max((c.m + slope).abs())
            .max((d.m + slope).abs())
            > 0.035
    {
        return None;
    }
    let rad = slope.atan();
    let (sin, cos) = rad.sin_cos();
    let cross = |v: &Line, u: &Line| {
        let x = (u.b * v.m + v.b) / (1.0 - u.m * v.m);
        let y = u.m * x + u.b;
        Point {
            x: 0.5 + ((x - wf / 2.0) * cos - (y - hf / 2.0) * sin) / wf,
            y: 0.5 + ((y - hf / 2.0) * cos + (x - wf / 2.0) * sin) / hf,
        }
    };
    let corners = [cross(&a, &c), cross(&b, &c), cross(&b, &d), cross(&a, &d)];
    let [tl, tr, br, bl] = corners;
    let bounds = Bounds {
        left: (tl.x + bl.x) / 2.0,
        right: (tr.x + br.x) / 2.0,
        top: (tl.y + tr.y) / 2.0,
        bottom: (bl.y + br.y) / 2.0,
    };
    if (bounds.right - bounds.left) * wf < 0.78 * pw
        || (bounds.bottom - bounds.top) * hf < 0.71 * ph
    {
        return None;
    }
    Some(Plate {
        angle: crate::js::fixed2((rad * 180.0) / std::f64::consts::PI),
        corners,
        bounds,
    })
}
