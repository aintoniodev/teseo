//! Hoja sobre una mesa: bordes, esquinas y proporciones de la página fotografiada.

use crate::distant::{distant_edges, reliable_surround};
use crate::js::{at8, fixed2, round};
use crate::types::{Bounds, Corners, Img, Line, Point};

#[derive(Clone, Copy, Debug)]
pub struct Capture {
    pub aspect: f64,
    pub scale: f64,
    pub frame: Bounds,
}

#[derive(Clone, Debug)]
pub struct Sheet {
    pub corners: Corners,
    pub bounds: Bounds,
    pub angle: f64,
    pub capture: Capture,
}

/// Busca desde cada borde exterior un escalón de color con papel dentro.
fn edge(img: &Img, light: &[u8], white: f64, vertical: bool, reverse: bool) -> Option<Line> {
    let (w, h) = (img.w as i64, img.h as i64);
    let data = &img.data;
    let span = if vertical { h } else { w };
    let depth = if vertical { w } else { h };
    let step: i64 = (if vertical { 1 } else { w }) * if reverse { -1 } else { 1 };
    let radius = round(depth as f64 * 0.002).max(1.0) as i64;
    let n = 64usize;
    let mut points: Vec<Point> = Vec::new();
    let l = |i: i64| at8(light, i);
    let dt = |i: i64| at8(data, i);
    for i in 0..n {
        let t = (span as f64 * (0.215 + (0.57 * (i as f64 + 0.5)) / n as f64)).floor() as i64;
        let start =
            (if vertical { t * w } else { t }) + if reverse { (depth - 1) * step.abs() } else { 0 };
        let base = start + step * (depth as f64 * 0.008).floor() as i64;
        let desk = l(base);
        let (mut best, mut at) = (0f64, 0i64);
        let mut d = radius * 3;
        while (d as f64) < depth as f64 * 0.405 {
            let p = start + step * d;
            let lo = p - step * radius;
            let hi = p + step * radius;
            let inside = l(hi);
            let outside = l(lo);
            if inside < (125f64).max(0.74 * white)
                || outside - desk > 48.0
                || desk - outside > 106.0
            {
                d += 1;
                continue;
            }
            let noise = (l(hi + step * radius * 2) - inside).abs();
            if noise > 24.0 || (l(lo - step * radius * 2) - outside).abs() > 65.0 {
                d += 1;
                continue;
            }
            let (a, b) = (4 * lo, 4 * hi);
            let contrast = (dt(b) - dt(a)).abs()
                + (dt(b + 1) - dt(a + 1)).abs()
                + (dt(b + 2) - dt(a + 2)).abs();
            if contrast < 24.0 || (dt(b) - dt(b + 2)).abs() > 72.0 {
                d += 1;
                continue;
            }
            let far_l = 4 * (p - step * radius * 3);
            let far_r = 4 * (p + step * radius * 3);
            let mut stable = 0f64;
            for k in 0..3 {
                let rise = dt(b + k) - dt(a + k);
                let far_rise = dt(far_r + k) - dt(far_l + k);
                if rise * far_rise > 0.0 {
                    stable += rise.abs().min(far_rise.abs());
                }
            }
            if stable < 14.0 {
                d += 1;
                continue;
            }
            let gradient = (l(p) - l(p - step)).abs();
            let mx = dt(b).max(dt(b + 1)).max(dt(b + 2));
            let mn = dt(b).min(dt(b + 1)).min(dt(b + 2));
            let bias = mx - mn;
            let score = stable - bias.min(32.0) * 1.5 - noise * 1.5
                + (gradient * 1.6).min(stable * 0.7)
                - (outside - desk).abs() * 0.62
                - (60.0 * d as f64) / depth as f64;
            if score > best {
                best = score;
                at = d;
            }
            d += 1;
        }
        if at != 0 {
            points.push(Point {
                x: t as f64 + 0.5,
                y: if reverse {
                    (depth - at) as f64
                } else {
                    at as f64
                },
            });
        }
    }
    if (points.len() as f64) < n as f64 * 0.37 {
        return None;
    }
    let tol = 1.65f64.max(depth as f64 * 0.0026);
    let (mut support, mut m, mut b) = (0f64, 0f64, 0f64);
    let mut i = 0;
    while i < points.len() {
        let a = points[i];
        let mut j = i + 10;
        while j < points.len() {
            let z = points[j];
            let slope = (z.y - a.y) / (z.x - a.x);
            if slope.abs() <= 0.58 {
                let intercept = a.y - slope * a.x;
                let hits = points
                    .iter()
                    .filter(|p| (p.y - slope * p.x - intercept).abs() < tol)
                    .count() as f64;
                if hits > support {
                    support = hits;
                    m = slope;
                    b = intercept;
                }
            }
            j += 2;
        }
        i += 2;
    }
    if support < n as f64 * 0.34 {
        return None;
    }
    for range in [tol, 1.25f64.max(tol * 0.55)] {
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
        if k < n as f64 * 0.31 {
            return None;
        }
        m = (k * xy - x * y) / (k * xx - x * x);
        b = (y - m * x) / k;
    }
    Some(Line { m, b })
}

fn intersection(v: &Line, h: &Line) -> Point {
    let x = (v.b + v.m * h.b) / (1.0 - v.m * h.m);
    Point {
        x,
        y: h.m * x + h.b,
    }
}

/// Recupera las proporciones de un rectángulo inclinado a partir de las dos
/// direcciones ortogonales de la hoja en el espacio de la cámara.
fn aspect(points: &[Point; 4], w: f64, h: f64, measured: f64, distant: bool) -> Option<f64> {
    let c = |p: Point| Point {
        x: p.x - w / 2.0,
        y: p.y - h / 2.0,
    };
    let (a, b, cc, d) = (c(points[0]), c(points[1]), c(points[2]), c(points[3]));
    let (ex, ey) = (b.x - cc.x, b.y - cc.y);
    let (fx, fy) = (d.x - cc.x, d.y - cc.y);
    let gx = a.x - b.x + cc.x - d.x;
    let gy = a.y - b.y + cc.y - d.y;
    let det = ex * fy - fx * ey;
    let p = (gx * fy - fx * gy) / det;
    let q = (ex * gy - gx * ey) / det;
    let u = (1.0 + p) * b.x - a.x;
    let v = (1.0 + p) * b.y - a.y;
    let x = (1.0 + q) * d.x - a.x;
    let y = (1.0 + q) * d.y - a.y;
    let area = w.max(h).powi(2);
    let f2 = -(u * x + v * y) / (p * q);
    let guess = (if distant { 0.86 } else { 1.0 }) * area;
    if distant {
        let cosine = (u * x + v * y + guess * p * q)
            / ((u * u + v * v + guess * p * p) * (x * x + y * y + guess * q * q)).sqrt();
        if cosine.abs() > 0.085 {
            return None;
        }
    } else if !(f2 > 0.3 * area && f2 < 4.0 * area) {
        return Some(measured);
    }
    let trust = if distant {
        if f2 > 0.4 * area && f2 < 2.25 * area {
            ((p * q).abs() * 45.0).min(0.7)
        } else {
            0.0
        }
    } else {
        ((p * q).abs() * 100.0).min(0.85)
    };
    let focal = if trust != 0.0 {
        guess + (f2 - guess) * trust
    } else {
        guess
    };
    let ratio = ((u * u + v * v + focal * p * p) / (x * x + y * y + focal * q * q)).sqrt();
    Some(
        if (ratio / measured - 1.0).abs() < if distant { 0.48 } else { 0.095 } {
            ratio
        } else {
            measured
        },
    )
}

fn close_edges(img: &Img, light: &[u8], white: f64) -> Option<[Line; 4]> {
    if white < 150.0 {
        return None;
    }
    let left = edge(img, light, white, true, false)?;
    let right = edge(img, light, white, true, true)?;
    if (left.m - right.m).abs() > 0.46 {
        return None;
    }
    let top = edge(img, light, white, false, false)?;
    let bottom = edge(img, light, white, false, true)?;
    if (top.m - bottom.m).abs() > 0.46 || (left.m + right.m + top.m + bottom.m).abs() > 0.55 {
        return None;
    }
    Some([left, right, top, bottom])
}

fn detect(img: &Img, light: &[u8], white: f64, distant: bool) -> Option<Sheet> {
    let (w, h) = (img.w as f64, img.h as f64);
    let [left, right, top, bottom] = if distant {
        let e = distant_edges(img, light)?;
        [
            Line {
                m: e.left.m,
                b: e.left.b,
            },
            Line {
                m: e.right.m,
                b: e.right.b,
            },
            Line {
                m: e.top.m,
                b: e.top.b,
            },
            Line {
                m: e.bottom.m,
                b: e.bottom.b,
            },
        ]
    } else {
        close_edges(img, light, white)?
    };
    let pts: [Point; 4] = [
        intersection(&left, &top),
        intersection(&right, &top),
        intersection(&right, &bottom),
        intersection(&left, &bottom),
    ];
    if pts.iter().any(|p| {
        !(p.x + p.y).is_finite()
            || p.x < 0.01 * w
            || p.y < 0.01 * h
            || p.x > 0.99 * w
            || p.y > 0.99 * h
    }) {
        return None;
    }
    let length = |i: usize| {
        let (a, b) = (pts[i], pts[(i + 1) % 4]);
        (a.x - b.x).hypot(a.y - b.y)
    };
    let width = (length(0) + length(2)) * 0.5;
    let height = (length(1) + length(3)) * 0.5;
    if pts[0].x >= pts[1].x || pts[0].y >= pts[3].y || pts[3].x >= pts[2].x || pts[1].y >= pts[2].y
    {
        return None;
    }
    if distant {
        if width < w * 0.12
            || height < h * 0.14
            || width * height < w * h * 0.036
            || width / height < 0.32
            || width / height > 3.0
        {
            return None;
        }
        if !reliable_surround(img, light, &pts) {
            return None;
        }
    } else {
        if width < w * 0.385 || height < h * 0.39 || width * height < w * h * 0.19 {
            return None;
        }
        if !consistent_desk(img, light, white, &pts) {
            return None;
        }
    }
    let angle = fixed2(
        ((left.m.atan() + right.m.atan() - top.m.atan() - bottom.m.atan()) * 45.0)
            / std::f64::consts::PI,
    );
    let rad = (angle * std::f64::consts::PI) / 180.0;
    let (sin, cos) = rad.sin_cos();
    let mapped: Vec<Point> = pts
        .iter()
        .map(|p| Point {
            x: 0.5 + ((p.x - w / 2.0) * cos - (p.y - h / 2.0) * sin) / w,
            y: 0.5 + ((p.y - h / 2.0) * cos + (p.x - w / 2.0) * sin) / h,
        })
        .collect();
    let corners: Corners = [mapped[0], mapped[1], mapped[2], mapped[3]];
    let projected = aspect(&pts, w, h, width / height, distant)?;
    if projected == 0.0 || !projected.is_finite() {
        return None;
    }
    let ratio = projected / (w / h);
    let dx = 0.5 * ratio.min(1.0);
    let dy = 0.5 * (1.0 / ratio).min(1.0);
    let scale = 1f64.min(length(0).max(length(1)).max(length(2)).max(length(3)) / w.max(h));
    let columns: Vec<f64> = pts.iter().map(|p| p.x / w).collect();
    let rows: Vec<f64> = pts.iter().map(|p| p.y / h).collect();
    let frame = Bounds {
        left: columns.iter().copied().fold(f64::INFINITY, f64::min),
        right: columns.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        top: rows.iter().copied().fold(f64::INFINITY, f64::min),
        bottom: rows.iter().copied().fold(f64::NEG_INFINITY, f64::max),
    };
    Some(Sheet {
        angle,
        corners,
        capture: Capture {
            aspect: projected,
            scale,
            frame,
        },
        bounds: Bounds {
            left: 0.5 - dx,
            right: 0.5 + dx,
            top: 0.5 - dy,
            bottom: 0.5 + dy,
        },
    })
}

fn consistent_desk(img: &Img, light: &[u8], white: f64, pts: &[Point; 4]) -> bool {
    let (w, h) = (img.w as f64, img.h as f64);
    let wi = img.w as i64;
    let data = &img.data;
    let mut tones: Vec<f64> = Vec::new();
    let mut tints: Vec<f64> = Vec::new();
    for i in 0..4 {
        let mut tone: Vec<f64> = Vec::new();
        let mut tint: Vec<f64> = Vec::new();
        let (a, b) = (pts[i], pts[(i + 1) % 4]);
        let (mut ok, mut paper) = (0, 0);
        for j in 0..50 {
            let t = 0.045 + (0.91 * j as f64) / 49.0;
            let x = a.x + t * (b.x - a.x);
            let y = a.y + t * (b.y - a.y);
            let at = |s: f64| -> i64 {
                (y + s * (h / 2.0 - y)).floor() as i64 * wi + (x + s * (w / 2.0 - x)).floor() as i64
            };
            let inner = at(0.018);
            let outer = at(-0.016);
            let margin = (x / w).min(y / h).min(1.0 - x / w).min(1.0 - y / h);
            let beyond = at(-(0.07f64.min(1.8 * margin)));
            tone.push(at8(light, beyond));
            tint.push(at8(data, beyond * 4) - at8(data, beyond * 4 + 2));
            if at8(light, inner) < white * 0.73 {
                continue;
            }
            let mut difference = 0.0;
            for c in 0..3 {
                difference += (at8(data, 4 * inner + c) - at8(data, 4 * outer + c)).abs();
            }
            if difference >= 23.0 {
                ok += 1;
            }
            if at8(light, outer) > white * 0.9
                && (at8(data, outer * 4) - at8(data, outer * 4 + 2)).abs() < 24.0
            {
                paper += 1;
            }
        }
        if ok < 24 || paper > 36 {
            return false;
        }
        tone.sort_by(|a, b| a.total_cmp(b));
        tint.sort_by(|a, b| a.total_cmp(b));
        tones.push(tone[25]);
        tints.push(tint[25]);
    }
    let range = tones.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - tones.iter().copied().fold(f64::INFINITY, f64::min);
    let cast = tints.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - tints.iter().copied().fold(f64::INFINITY, f64::min);
    !(range > 84.0 || cast > 48.0 || (range > 55.0 && cast > 26.0))
}

pub fn find_sheet(img: &Img, light: &[u8], white: f64, digital: bool) -> Option<Sheet> {
    if img.w.min(img.h) < 340 {
        return None;
    }
    let sheet = detect(img, light, white, false);
    if sheet.is_some() || digital {
        return sheet;
    }
    detect(img, light, white, true)
}
