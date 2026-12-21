//! Filetes impresos: ajuste fino de las cuatro líneas de un marco.

use crate::js::{at8, middle};
use crate::types::{Bounds, Corners, Line, Point};

/// Ajuste en coordenadas de página enderezada. La proyección da un buen punto
/// de partida, pero un filete cónico puede inclinar el pico hacia un extremo;
/// la mediana de pares separados rechaza esquinas, suciedad y letras cercanas.
fn fit(points: &[Point], depth: f64) -> Option<Line> {
    if points.len() < 30 {
        return None;
    }
    let mut slopes = Vec::new();
    for i in 0..points.len() {
        for j in i + 1..points.len() {
            let dx = points[j].x - points[i].x;
            if dx > 0.22 {
                slopes.push((points[j].y - points[i].y) / dx);
            }
        }
    }
    if slopes.is_empty() {
        return None;
    }
    let slope = middle(&mut slopes);
    let mut offsets: Vec<f64> = points.iter().map(|p| p.y - slope * p.x).collect();
    let origin = middle(&mut offsets);
    let (mut xx, mut xy, mut x, mut y, mut n) = (0f64, 0f64, 0f64, 0f64, 0f64);
    for p in points {
        if (p.y - origin - p.x * slope).abs() * depth > 1.65 {
            continue;
        }
        n += 1.0;
        x += p.x;
        y += p.y;
        xx += p.x * p.x;
        xy += p.x * p.y;
    }
    if n < 30.0 || n < points.len() as f64 * 0.72 {
        return None;
    }
    let m = (xy - (x * y) / n) / (xx - (x * x) / n);
    if !m.is_finite() || m.abs() > 0.035 {
        return None;
    }
    Some(Line {
        m,
        b: (y - m * x) / n,
    })
}

pub struct RuleFrame {
    pub bounds: Bounds,
    pub corners: Option<Corners>,
}

pub fn measure_rules(
    lightness: &[u8],
    w: usize,
    h: usize,
    angle: f64,
    bounds: &Bounds,
) -> Option<RuleFrame> {
    let (sin, cos) = angle.sin_cos();
    let (wf, hf) = (w as f64, h as f64);
    let stroke = |vertical: bool, edge: f64, from: f64, to: f64| -> Option<Line> {
        let depth = if vertical { wf } else { hf };
        let span = if vertical { hf } else { wf };
        let mut points = Vec::new();
        let band = (depth * 0.018).ceil() as i64;
        let center = (edge * depth).floor() as i64;
        for i in 0..48 {
            let pos = from + ((to - from) * (i as f64 + 2.0)) / 51.0;
            let t = pos * span - span / 2.0;
            let (mut weight, mut offset, mut width) = (0f64, 0f64, 0f64);
            let (mut closest, mut hit) = (f64::INFINITY, 0f64);
            for j in center - band..=center + band {
                let normal = j as f64 + 0.5 - depth / 2.0;
                let (x, y) = if vertical { (normal, t) } else { (t, normal) };
                let px = (x * cos + y * sin + wf / 2.0).floor();
                let py = (y * cos - x * sin + hf / 2.0).floor();
                let value = if px < 0.0 || px >= wf || py < 0.0 || py >= hf {
                    255.0
                } else {
                    at8(lightness, py as i64 * w as i64 + px as i64)
                };
                if value < 197.0 {
                    let k = 230.0 - value;
                    let u = px + 0.5 - wf / 2.0;
                    let v = py + 0.5 - hf / 2.0;
                    offset += k * if vertical {
                        u * cos - v * sin
                    } else {
                        u * sin + v * cos
                    };
                    weight += k;
                    width += 1.0;
                } else if weight != 0.0 {
                    let mean = 0.5 + offset / (weight * depth);
                    let distance = (mean - edge).abs();
                    if width <= 4f64.max(depth * 0.006) && weight > 85.0 && distance < closest {
                        hit = mean;
                        closest = distance;
                    }
                    weight = 0.0;
                    width = 0.0;
                    offset = 0.0;
                }
            }
            if hit != 0.0 {
                points.push(Point { x: pos, y: hit });
            }
        }
        fit(&points, depth)
    };
    let a = stroke(true, bounds.left, bounds.top, bounds.bottom)?;
    let b = stroke(true, bounds.right, bounds.top, bounds.bottom)?;
    let c = stroke(false, bounds.top, bounds.left, bounds.right)?;
    let d = stroke(false, bounds.bottom, bounds.left, bounds.right)?;
    let intersect = |v: &Line, hz: &Line| {
        let x = (v.b + v.m * hz.b) / (1.0 - v.m * hz.m);
        Point {
            x,
            y: hz.b + x * hz.m,
        }
    };
    let corners = [
        intersect(&a, &c),
        intersect(&b, &c),
        intersect(&b, &d),
        intersect(&a, &d),
    ];
    let [tl, tr, br, bl] = corners;
    let bounds = Bounds {
        left: (tl.x + bl.x) / 2.0,
        right: (tr.x + br.x) / 2.0,
        top: (tl.y + tr.y) / 2.0,
        bottom: (bl.y + br.y) / 2.0,
    };
    let drift = ((tl.x - bl.x).abs() * wf)
        .max((tr.x - br.x).abs() * wf)
        .max((tl.y - tr.y).abs() * hf)
        .max((bl.y - br.y).abs() * hf);
    Some(RuleFrame {
        bounds,
        corners: if drift > 0.65 { Some(corners) } else { None },
    })
}
