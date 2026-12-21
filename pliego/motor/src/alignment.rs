//! Medida de la página: ángulo, bloque impreso, marco y desplazamiento.

use crate::js::{at8, clamp, fixed2, jmax, light, round, trunc_i, wrap8};
use crate::paper::{
    FOLD_WIDTH, Paper, describe, interpolate_fold, paper_row, photographed_paper, sample,
};
use crate::plate::plate;
use crate::projection::{Geometry, Scene, project};
use crate::rules::measure_rules;
use crate::sheet::{Capture, find_sheet};
use crate::tone::{Ink, ink_profile};
use crate::types::{Bounds, Corners, Img, Rgb};

pub const RADIANS: f64 = std::f64::consts::PI / 180.0;

/// Resultado de medir una página. Los ángulos están en grados, positivos en
/// sentido horario; los desplazamientos, en porcentaje del ancho de página.
#[derive(Clone, Debug)]
pub struct Analysis {
    pub angle: f32,
    pub shift: f32,
    pub unrotated_shift: f32,
    /// La medida es dudosa y conviene que una persona la revise.
    pub review: bool,
    pub paper: Rgb,
    pub stock: Option<Paper>,
    pub ink: Option<Ink>,
    /// Bloque impreso en fracciones de la página.
    pub print: Option<Bounds>,
    /// Caja del marco o del texto, en fracciones de la página.
    pub bbox: Option<Bounds>,
    pub ruled: bool,
    pub capture: Option<Capture>,
    pub corners: Option<Corners>,
    pub aspect: f64,
}

/// Opciones de la medida. Los valores por defecto reproducen el original.
#[derive(Clone, Copy, Debug, Default)]
pub struct MeasureOptions {
    /// Afina el ángulo con un ajuste parabólico alrededor del mejor puntaje.
    pub parabolic: bool,
}

#[derive(Clone, Copy, Debug)]
struct AxisFit {
    angle: f64,
    confidence: f64,
    gain: f64,
    distinct: f64,
}

struct Scorer<'a> {
    xs: &'a [f32],
    ys: &'a [f32],
    skip: f64,
    projection: Vec<f32>,
}

impl Scorer<'_> {
    fn score(&mut self, degrees: f64) -> f64 {
        self.projection.fill(0.0);
        let slope = (degrees * RADIANS).tan();
        let len = self.projection.len() as i64;
        let mut i = 0f64;
        let n = self.xs.len() as f64;
        while i < n {
            let idx = i as usize;
            let row = self.ys[idx] as f64 + self.xs[idx] as f64 * slope;
            let k = row as i64;
            if k >= 0 && k < len {
                let p = &mut self.projection[k as usize];
                *p = (*p as f64 + (1.0 - (row - k as f64))) as f32;
            }
            if k + 1 >= 0 && k + 1 < len {
                let p = &mut self.projection[(k + 1) as usize];
                *p = (*p as f64 + (row - k as f64)) as f32;
            }
            i += self.skip;
        }
        let mut sum = 0f64;
        for i in 1..self.projection.len() {
            let a = self.projection[i] as f64;
            sum += a * (a + self.projection[i - 1] as f64);
        }
        sum
    }
}

/// Alinea los cruces de subpíxel al principio y al final de los trazos. Las
/// dos polaridades van separadas para que una fila de líneas finas puntúe como
/// el texto en negrita. El texto horizontal tiene prioridad.
fn axis(
    lightness: &[u8],
    w: usize,
    h: usize,
    vertical: bool,
    region: &Bounds,
    checking: Option<f64>,
    opts: &MeasureOptions,
) -> Option<AxisFit> {
    let span = if vertical { h } else { w } as f64;
    let depth = if vertical { w } else { h } as f64;
    let step = round(span / 480.0).max(1.0) as usize;
    let stride = if vertical { 1usize } else { w };
    let start = ((if vertical { region.left } else { region.top }) * depth)
        .ceil()
        .max(1.0) as usize;
    let end = (((if vertical {
        region.right
    } else {
        region.bottom
    }) * depth)
        .floor()
        .min(depth - 1.0))
    .max(0.0) as usize;
    let first = ((if vertical { region.top } else { region.left }) * span)
        .ceil()
        .max(0.0) as usize;
    let last = ((if vertical {
        region.bottom
    } else {
        region.right
    }) * span)
        .floor()
        .max(0.0) as usize;
    let pad = (span * if vertical { 0.065 } else { 0.17 }).ceil() + 4.0;
    let length = depth + pad * 2.0;
    let mut along: Vec<f64> = Vec::new();
    let mut across: Vec<f64> = Vec::new();
    let mut j = first;
    while j < last {
        let mut p = if vertical {
            j * w + start
        } else {
            start * w + j
        };
        for k in start..end {
            if p >= stride && p < lightness.len() {
                let a = lightness[p - stride] as f64;
                let b = lightness[p] as f64;
                if !((a < 158.0) == (b < 158.0) || (a - b).abs() < 15.0) {
                    along.push((j as f64 - span / 2.0) * if vertical { -1.0 } else { 1.0 });
                    across.push(
                        k as f64 - 1.0
                            + (158.0 - a) / (b - a)
                            + pad
                            + if b > a { length } else { 0.0 },
                    );
                }
            }
            p += stride;
        }
        j += step;
    }
    if along.len() < 150 {
        return None;
    }
    let xs: Vec<f32> = along.iter().map(|&v| v as f32).collect();
    let ys: Vec<f32> = across.iter().map(|&v| v as f32).collect();
    let skip = (xs.len() as f64 / 21000.0).max(1.0);
    let plen = 2 * (length as usize);
    let mut scorer = Scorer {
        xs: &xs,
        ys: &ys,
        skip,
        projection: vec![0.0; plen],
    };
    let mut scores: Vec<f64> = Vec::with_capacity(101);
    let (mut best, mut base) = (0f64, 0f64);
    for i in -50..=50 {
        let value = scorer.score(i as f64 / 10.0);
        scores.push(value);
        if value > best {
            best = value;
            base = i as f64 / 10.0;
        }
    }
    let zero = scores[50];
    let mut sorted = scores.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let typical = sorted[50];
    let mut wide: Vec<(f64, f64)> = Vec::new();
    let wide_search = checking.is_none_or(|c| c.abs() >= 4.7);
    if !vertical && wide_search && (base.abs() >= 4.7 || best < typical * 1.32) {
        for k in 26..=90 {
            for degrees in [-(k as f64) / 5.0, k as f64 / 5.0] {
                let value = scorer.score(degrees);
                wide.push((degrees, value));
                if value > best {
                    best = value;
                    base = degrees;
                }
            }
        }
    }
    let mut angle = base;
    let mut fine = [0f64; 21];
    for k in -10..=10i32 {
        let a = base + k as f64 / 100.0;
        let value = scorer.score(a);
        fine[(k + 10) as usize] = value;
        if value > best {
            best = value;
            angle = a;
        }
    }
    if opts.parabolic {
        // Ajuste parabólico por tres puntos alrededor del mejor puntaje de la
        // rejilla fina, cuando este no está en el borde de la ventana.
        let kbest = ((angle - base) * 100.0).round() as i32;
        if (-9..=9).contains(&kbest) {
            let i = (kbest + 10) as usize;
            let (a, b, c) = (fine[i - 1], fine[i], fine[i + 1]);
            let denom = a - 2.0 * b + c;
            if denom < 0.0 {
                let offset = 0.5 * (a - c) / denom;
                if offset.abs() <= 1.0 {
                    angle += offset / 100.0;
                }
            }
        }
    }
    let mut runner = f64::NEG_INFINITY;
    for (i, &s) in scores.iter().enumerate() {
        if (i as f64 / 10.0 - 5.0 - angle).abs() > 0.45 {
            runner = jmax(runner, s);
        }
    }
    for &(degrees, value) in &wide {
        if (degrees - angle).abs() > 0.45 {
            runner = runner.max(value);
        }
    }
    let gain = best / zero;
    let confidence = best / typical;
    let distinct = best / runner;
    if checking.is_none()
        && angle.abs() >= 4.99
        && (vertical || angle.abs() >= 17.98 || confidence < 1.58 || gain < 1.4 || distinct < 1.18)
    {
        return None;
    }
    if confidence < 1.08 || distinct < 1.018 {
        return None;
    }
    Some(AxisFit {
        angle,
        confidence,
        gain,
        distinct,
    })
}

fn angle_of(lightness: &[u8], w: usize, h: usize, frame: &Bounds, opts: &MeasureOptions) -> f64 {
    let region = Bounds {
        top: 0.034f64.max(frame.top + 0.016),
        bottom: 0.966f64.min(frame.bottom - 0.016),
        left: 0.065f64.max(frame.left + 0.014),
        right: 0.935f64.min(frame.right - 0.014),
    };
    let horizontal = axis(lightness, w, h, false, &region, None, opts);
    let vertical = axis(lightness, w, h, true, &region, None, opts);
    let out = |a: f64| if opts.parabolic { a } else { fixed2(a) };
    if let (Some(hz), Some(vt)) = (horizontal, vertical)
        && (hz.angle - vt.angle).abs() < 0.24
        && vt.confidence > 1.23
        && vt.distinct > 1.08
        && hz.gain > 1.025
        && hz.confidence < 1.2
    {
        return out(hz.angle);
    }
    let mut chosen = horizontal;
    let mut chose_vertical = false;
    if let Some(vt) = vertical
        && vt.confidence > 1.32
        && vt.distinct > 1.09
        && horizontal.is_none_or(|hz| hz.confidence < 1.25 && vt.confidence > hz.confidence * 1.5)
    {
        chosen = Some(vt);
        chose_vertical = true;
    }
    let Some(chosen) = chosen else { return 0.0 };
    if chosen.gain < 1.009 || (chosen.confidence < 1.15 && chosen.distinct < 1.055) {
        return 0.0;
    }
    if chosen.angle.abs() > 1.2 && chosen.confidence < 1.22 && chosen.distinct < 1.1 {
        return 0.0;
    }
    if chosen.angle.abs() > 2.0 && chosen.distinct < 1.42 {
        let range = region.bottom - region.top;
        let (mut agreement, mut conflict) = (0, 0);
        for j in 0..3 {
            let band = Bounds {
                top: region.top + (range * j as f64) / 3.0,
                bottom: region.top + (range * (j + 1) as f64) / 3.0,
                ..region
            };
            let Some(band) = axis(
                lightness,
                w,
                h,
                chose_vertical,
                &band,
                Some(chosen.angle),
                opts,
            ) else {
                continue;
            };
            if band.confidence < 1.13 {
                continue;
            }
            if (band.angle - chosen.angle).abs() < 0.45 {
                agreement += 1;
            } else if band.confidence > 1.28 && (band.angle - chosen.angle).abs() > 1.4 {
                conflict += 1;
            }
        }
        if agreement < 2 || conflict > 0 {
            return 0.0;
        }
    }
    out(chosen.angle)
}

/// Máscara de tinta solo para medir; los componentes pequeños se excluyen de
/// las medidas, nunca se borran del escaneo.
fn find_ink(img: &Img, luma: &[u8], stock: &Paper) -> (Vec<u8>, Vec<u8>) {
    let (w, h) = (img.w, img.h);
    let data = &img.data;
    let (field, folds, frame, color) = (&stock.field, &stock.folds, &stock.frame, &stock.color);
    let mut row = vec![0f32; w * 3];
    let mut lightness = vec![255u8; w * h];
    let mut ink = vec![0u8; w * h];
    let (wf, hf) = (w as f64, h as f64);
    let first = (wf * frame.left.max(stock.rim.map_or(0.0, |r| r.left)))
        .ceil()
        .max(1.0) as usize;
    let last = ((wf * frame.right.min(stock.rim.map_or(1.0, |r| r.right)))
        .floor()
        .min(wf - 1.0))
    .max(0.0) as usize;
    let guard = 0.016f64.min((frame.bottom - frame.top) * 0.022);
    let start = (hf * 0.021f64.max(frame.top + guard)).ceil().max(1.0) as usize;
    let end = ((hf * 0.979f64.min(frame.bottom - guard))
        .floor()
        .min(hf - 1.0))
    .max(0.0) as usize;
    let white = light(color[0], color[1], color[2]);
    for y in start..end {
        let fy = (y as f64 + 0.5) / hf;
        paper_row(field, fy, &mut row, 0.0, wf);
        for x in first..last {
            let p = y * w + x;
            let dist = x.min(w - 1 - x) as f64 / wf;
            let map = folds[if (x as f64) < wf / 2.0 { 0 } else { 1 }].as_deref();
            let k = x * 3;
            let mut bg = light(row[k] as f64, row[k + 1] as f64, row[k + 2] as f64);
            if let Some(m) = map
                && dist < FOLD_WIDTH
            {
                bg = bg.min(interpolate_fold(m, dist, fy));
            }
            if bg < 34f64.min(white * 0.17) {
                continue;
            }
            let v = luma[p] as f64 / bg;
            lightness[p] = wrap8(round(255.0 * v).min(255.0));
            let i = p * 4;
            let (r, g, b) = (data[i] as f64, data[i + 1] as f64, data[i + 2] as f64);
            let (rr, rg, rb) = (row[k] as f64, row[k + 1] as f64, row[k + 2] as f64);
            let chroma = (r - g - v * (rr - rg))
                .abs()
                .max((g - b - v * (rg - rb)).abs());
            if v < 0.46 + 0.29 * clamp((bg / white - 0.4) * 2.5)
                || (chroma > 45.0 && bg > white * 0.86)
            {
                ink[p] = 1;
            }
        }
    }
    (ink, lightness)
}

/// Componentes conexos (8 vecinos) sobre índices lineales, como el original:
/// un vecino en el borde de una fila salta a la fila contigua.
fn components(ink: &mut [u8], w: usize, h: usize, stock: &Paper) -> f64 {
    let (frame, folds) = (&stock.frame, &stock.folds);
    let white = light(stock.color[0], stock.color[1], stock.color[2]);
    let (wf, hf) = (w as f64, h as f64);
    let mut queue = vec![0u32; w * h];
    let min_size = round(wf * hf * 0.000006).max(5.0);
    let wi = w as i64;
    let neighbours = [-wi - 1, -wi, -wi + 1, -1, 1, wi - 1, wi, wi + 1];
    let len = ink.len() as i64;
    let mut count = 0f64;
    let mut i = w;
    while i + w < ink.len() {
        if ink[i] != 1 {
            i += 1;
            continue;
        }
        let (mut head, mut tail) = (0usize, 1usize);
        let (mut x0, mut x1, mut y0, mut y1) = (w, 0usize, h, 0usize);
        queue[0] = i as u32;
        ink[i] = 2;
        while head < tail {
            let p = queue[head] as usize;
            head += 1;
            let y = p / w;
            let x = p - y * w;
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
            for nb in neighbours {
                let q = p as i64 + nb;
                if q >= 0 && q < len && ink[q as usize] == 1 {
                    queue[tail] = q as u32;
                    tail += 1;
                    ink[q as usize] = 2;
                }
            }
        }
        let (x0f, x1f, y0f, y1f) = (x0 as f64, x1 as f64, y0 as f64, y1 as f64);
        let near = (x0f / wf - frame.left).min(frame.right - x1f / wf);
        let edge = near < 0.052;
        let scratch = edge
            && (y1f - y0f > 0.59 * hf
                || (near < 0.033 && y1f - y0f > (hf * 0.024).max((x1f - x0f) * 6.0)))
            && x1f - x0f < 0.026 * wf;
        let rim =
            frame.top > 0.065 && frame.bottom < 0.935 && near < 0.043 && x1f - x0f < 0.022 * wf;
        let cx = (x0f + x1f + 1.0) / (2.0 * wf);
        let fold = folds[if cx < 0.5 { 0 } else { 1 }].as_deref();
        let tailf = tail as f64;
        let shadow = match fold {
            Some(f) => {
                near < 0.055
                    && tailf < 0.00022 * wf * hf
                    && interpolate_fold(f, cx.min(1.0 - cx), (y0f + y1f + 1.0) / (2.0 * hf))
                        < white
                            * if near < 0.025 && x1f - x0f < wf * 0.01 {
                                0.88
                            } else {
                                0.7
                            }
            }
            None => false,
        };
        let speck = shadow || (near < 0.009 && tailf < 0.00007 * wf * hf);
        let sliver = (y1f < hf * 0.034 || y0f > hf * 0.966) && edge;
        if tailf < min_size || scratch || sliver || speck || rim {
            for &q in &queue[..tail] {
                ink[q as usize] = 0;
            }
        } else {
            count += tailf;
        }
        i += 1;
    }
    count
}

fn margin(counts: &[u32], reverse: bool, threshold: f64) -> i64 {
    let length = counts.len() as i64;
    let window = ((length as f64 * 0.012).ceil()).max(3.0) as i64;
    let at = |i: i64| if reverse { length - 1 - i } else { i };
    let c = |i: i64| counts.get(at(i) as usize).copied().unwrap_or(0) as f64;
    let mut sum = 0f64;
    for i in 0..length {
        sum += c(i);
        if i >= window {
            sum -= c(i - window);
        }
        if sum >= threshold {
            let mut k = (i - window + 1).max(0);
            while k < i && c(k) == 0.0 {
                k += 1;
            }
            return at(k);
        }
    }
    -1
}

/// Ignora un folio suelto o una marca de lápiz en el margen para el diseño
/// común. Sigue en la imagen original y en los límites de seguridad.
fn block(counts: &[u32], threshold: f64, amount: f64, vertical: bool) -> (f64, f64) {
    let start = margin(counts, false, threshold);
    let end = margin(counts, true, threshold);
    let len = counts.len() as i64;
    let trim = |from: i64, step: i64| -> i64 {
        let mut sum = 0f64;
        let mut gap = 0f64;
        let mut d = 0i64;
        while (d as f64) < len as f64 * if vertical { 0.12 } else { 0.17 } {
            let i = from + d * step;
            if i < 0 || i >= len {
                break;
            }
            let c = counts[i as usize] as f64;
            sum += c;
            if sum > (len as f64 * 0.7).min(amount * if vertical { 0.009 } else { 0.006 }) {
                break;
            }
            gap = if c != 0.0 { 0.0 } else { gap + 1.0 };
            if gap > len as f64 * if vertical { 0.012 } else { 0.023 } {
                let mut j = i + step;
                while j >= 0 && j < len && counts[j as usize] == 0 {
                    j += step;
                }
                if j >= 0 && j < len && ((j - from).abs() as f64) < len as f64 * 0.17 {
                    return j;
                }
                break;
            }
            d += 1;
        }
        from
    };
    let first = trim(start, 1);
    let last = trim(end, -1);
    (first as f64 / len as f64, (last + 1) as f64 / len as f64)
}

/// Dos filetes enfrentados: el centro ponderado del trazo evita que la página
/// oscile un píxel al cambiar la inclinación.
fn rules(counts: &[u32], extent: f64, first: f64, last: f64) -> Option<[f64; 2]> {
    let n = counts.len();
    let strongest = |from: f64, to: f64| -> Option<f64> {
        let (mut peak, mut position) = (0f64, 0f64);
        let lo = ((n as f64 * from).floor()).max(2.0) as usize;
        let hi = (n as f64 - 2.0).min(n as f64 * to);
        let mut i = lo;
        while (i as f64) < hi {
            let value = (counts[i - 1] + counts[i] + counts[i + 1]) as f64;
            if value > peak {
                peak = value;
                position = (i as f64 + 0.5 + (counts[i + 1] as f64 - counts[i - 1] as f64) / value)
                    / n as f64;
            }
            i += 1;
        }
        if peak > extent * 0.56 {
            Some(position)
        } else {
            None
        }
    };
    let a = strongest(first - 0.004, first + 0.026)?;
    let b = strongest(last - 0.026, last + 0.004)?;
    if b - a > 0.45 { Some([a, b]) } else { None }
}

struct Limits {
    print: Bounds,
    bbox: Bounds,
    ruled: bool,
    corners: Option<Corners>,
    clipped: bool,
    shift: f64,
    unrotated_shift: f64,
}

fn limits(ink: &[u8], lightness: &[u8], w: usize, h: usize, angle: f64, amount: f64) -> Limits {
    let (sin, cos) = (angle * RADIANS).sin_cos();
    let mut columns = vec![0u32; w];
    let mut rows_c = vec![0u32; h];
    let mut aligned = vec![0u32; w];
    let mut levels = vec![0u32; h];
    let mid_x = (w as f64 - 1.0) / 2.0;
    let mid_y = (h as f64 - 1.0) / 2.0;
    let (mut above, mut below) = (h as f64, 0f64);
    for y in 0..h {
        let dy = y as f64 - mid_y;
        for x in 0..w {
            if ink[y * w + x] == 0 {
                continue;
            }
            let dx = x as f64 - mid_x;
            let col = round(dx * cos - dy * sin + mid_x);
            let row = dx * sin + dy * cos + mid_y;
            columns[x] += 1;
            rows_c[y] += 1;
            if col >= 0.0 && col < w as f64 {
                aligned[col as usize] += 1;
            }
            if row >= 0.0 && row < h as f64 - 1.0 {
                levels[round(row) as usize] += 1;
            }
            above = above.min(row);
            below = below.max(row);
        }
    }
    let threshold = 10f64.max((h as f64 * 0.052).min(amount * 0.00055));
    let (a, b) = block(&columns, threshold, amount, false);
    let (left, right) = block(&aligned, threshold, amount, false);
    let (top, bottom) = block(&levels, threshold, amount, true);
    let print = Bounds {
        left: a,
        right: b,
        top: margin(&rows_c, false, threshold) as f64 / h as f64,
        bottom: (margin(&rows_c, true, threshold) + 1) as f64 / h as f64,
    };
    let x = rules(&aligned, h as f64, left, right);
    let y = rules(&levels, w as f64, top, bottom);
    let ruled = x.is_some() && y.is_some();
    let edges = match (x, y) {
        (Some(x), Some(y)) => Bounds {
            left: x[0],
            right: x[1],
            top: y[0],
            bottom: y[1],
        },
        _ => Bounds {
            left,
            right,
            top,
            bottom,
        },
    };
    let frame = if ruled {
        measure_rules(lightness, w, h, angle * RADIANS, &edges)
    } else {
        None
    };
    let bbox = frame.as_ref().map_or(edges, |f| f.bounds);
    let center = |l: f64, r: f64| fixed2((1.0 - l - r) * 50.0);
    let clipped = above < 0.0 || below >= h as f64;
    Limits {
        print,
        bbox,
        ruled,
        corners: frame.and_then(|f| f.corners),
        clipped,
        shift: center(bbox.left, bbox.right),
        unrotated_shift: center(a, b),
    }
}

/// El detector de inclinación ignora el borde superior e inferior, pero allí
/// puede haber un número de página. Protege los trazos pequeños y aislados sin
/// que entren en la alineación del texto.
fn protect_margins(luma: &[u8], w: usize, h: usize, stock: &mut Paper, print: &mut Bounds) {
    let white = light(stock.color[0], stock.color[1], stock.color[2]);
    let inset = (w as f64 * 0.08).ceil() as usize;
    let band = (h as f64 * 0.034).ceil() as usize;
    let marks = |reverse: bool| -> Option<f64> {
        let (mut start, mut ink) = (0usize, 0f64);
        for d in 1..band {
            let y = if reverse { h - 1 - d } else { d };
            let (mut dark, mut paper) = (0f64, 0f64);
            let from = y * w + inset;
            let to = (y + 1) * w;
            if to >= inset && from < to - inset {
                for &l in &luma[from..to - inset] {
                    let l = l as f64;
                    if l < white * 0.67 {
                        dark += 1.0;
                    } else if l > white * 0.86 {
                        paper += 1.0;
                    }
                }
            }
            if dark == 0.0 || dark > w as f64 * 0.18 || paper < w as f64 * 0.62 {
                start = 0;
                ink = 0.0;
                continue;
            }
            if start == 0 {
                start = d;
            }
            ink += dark;
            if d - start >= 2 && ink >= 5f64.max(w as f64 * h as f64 * 0.000004) {
                return Some(start.saturating_sub(2) as f64 / h as f64);
            }
        }
        None
    };
    if stock.frame.top == 0.0
        && let Some(top) = marks(false)
    {
        print.top = print.top.min(top);
        if let Some(r) = stock.rim.as_mut() {
            r.top = r.top.min(top);
        }
    }
    if stock.frame.bottom == 1.0
        && let Some(bottom) = marks(true)
    {
        print.bottom = print.bottom.max(1.0 - bottom);
        if let Some(r) = stock.rim.as_mut() {
            r.bottom = r.bottom.max(1.0 - bottom);
        }
    }
}

fn untouched(color: Rgb, w: usize, h: usize) -> Analysis {
    Analysis {
        angle: 0.0,
        shift: 0.0,
        unrotated_shift: 0.0,
        review: true,
        paper: color,
        stock: None,
        ink: None,
        print: None,
        bbox: None,
        ruled: false,
        capture: None,
        corners: None,
        aspect: w as f64 / h as f64,
    }
}

fn is_framed(frame: &Bounds) -> bool {
    frame.top != 0.0 || frame.left != 0.0 || frame.right < 1.0 || frame.bottom < 1.0
}

/// Mide una página que ya tiene el tamaño de medida (hasta 1440 px).
pub fn measure(img: &Img, opts: &MeasureOptions) -> Analysis {
    let (w, h) = (img.w, img.h);
    let s = sample(img, None);
    let (luma, color, grain, digital) = (s.luma, s.color, s.grain, s.digital);
    let base = untouched(color, w, h);
    if w < 150 || h < 150 {
        return base;
    }
    let white = light(color[0], color[1], color[2]);
    if let Some(sheet) = find_sheet(
        img,
        &luma,
        white,
        digital && (white > 240.0 || grain < 0.18),
    ) {
        let corrected = project(
            img,
            Scene {
                bounds: &sheet.bounds,
                angle_deg: sheet.angle,
                corners: &sheet.corners,
                paper: color,
                grain: None,
                capture: true,
            },
            Geometry {
                width: w,
                height: h,
                dx: 0.0,
                dy: 0.0,
                sx: 1.0,
                sy: 1.0,
                angle: sheet.angle * RADIANS,
            },
            None,
        );
        if let Some(stock) = photographed_paper(&corrected, &sheet.bounds) {
            let ink = ink_profile(&corrected, stock.color, &sheet.bounds);
            return Analysis {
                angle: sheet.angle as f32,
                review: false,
                paper: stock.color,
                print: Some(sheet.bounds),
                bbox: Some(sheet.bounds),
                capture: Some(sheet.capture),
                corners: Some(sheet.corners),
                ink: Some(ink),
                stock: Some(stock),
                ..base
            };
        }
    }
    if digital && w > h {
        return base;
    }
    let stock = describe(img, &luma, color, grain);
    let level_only = || -> Analysis {
        let spread = color[0].max(color[1]).max(color[2]) - color[0].min(color[1]).min(color[2]);
        if light(color[0], color[1], color[2]) < 162.0 || spread > 72.0 {
            return base.clone();
        }
        let region = Bounds {
            left: 0.08,
            right: 0.92,
            top: 0.08,
            bottom: 0.92,
        };
        let Some(text) = axis(&luma, w, h, false, &region, None, opts) else {
            return base.clone();
        };
        if text.confidence < 1.75 || text.distinct < 1.3 || text.gain < 1.04 {
            return base.clone();
        }
        Analysis {
            angle: (if opts.parabolic {
                text.angle
            } else {
                fixed2(text.angle)
            }) as f32,
            ..base.clone()
        }
    };
    let Some(mut stock) = stock else {
        return level_only();
    };
    let (mut ink, lightness) = find_ink(img, &luma, &stock);
    let amount = components(&mut ink, w, h, &stock);
    let frame = stock.frame;
    if amount < w as f64 * h as f64 * 0.00028 {
        return Analysis {
            stock: if is_framed(&frame) { Some(stock) } else { None },
            ..base
        };
    }
    let mut angle = angle_of(&lightness, w, h, &frame, opts);
    let mut lim = limits(&ink, &lightness, w, h, angle, amount);
    if lim.corners.is_none()
        && !lim.clipped
        && let Some(detected) = plate(&lightness, w, h, &lim.print, &stock)
    {
        angle = detected.angle;
        lim.bbox = detected.bounds;
        lim.corners = Some(detected.corners);
        lim.ruled = true;
        lim.shift = fixed2((1.0 - lim.bbox.left - lim.bbox.right) * 50.0);
    }
    let mut print = lim.print;
    protect_margins(&luma, w, h, &mut stock, &mut print);
    if let Some(corners) = lim.corners {
        let (sin, cos) = (angle * RADIANS).sin_cos();
        for point in corners {
            let x = 0.5 + (point.x - 0.5) * cos + ((point.y - 0.5) * sin * h as f64) / w as f64;
            let y = 0.5 + (point.y - 0.5) * cos - ((point.x - 0.5) * sin * w as f64) / h as f64;
            print.left = print.left.min(x);
            print.right = print.right.max(x);
            print.top = print.top.min(y);
            print.bottom = print.bottom.max(y);
        }
    }
    let span = print.right - print.left;
    let origin = (1.0 - frame.left - frame.right) * 50.0;
    if span > 0.983
        && frame.top == 0.0
        && frame.left == 0.0
        && frame.right == 1.0
        && frame.bottom == 1.0
    {
        return level_only();
    }
    if span > 0.983
        || span < 0.13
        || (lim.shift - origin).abs() > 15.0
        || (lim.unrotated_shift - origin).abs() > 15.0
    {
        return Analysis {
            stock: if is_framed(&frame) { Some(stock) } else { None },
            ..base
        };
    }
    let clipped = lim.clipped;
    let ink_profile = ink_profile(img, stock.color, &frame);
    let _ = (at8, trunc_i);
    Analysis {
        angle: (if clipped { 0.0 } else { angle }) as f32,
        shift: (if clipped {
            lim.unrotated_shift
        } else {
            lim.shift
        }) as f32,
        unrotated_shift: lim.unrotated_shift as f32,
        review: clipped
            || (lim.shift - origin).abs() > 12.0
            || angle.abs() > 3.0
            || print.left < 0.006
            || print.right > 0.994,
        paper: stock.color,
        ink: Some(ink_profile),
        stock: Some(stock),
        print: Some(print),
        bbox: Some(lim.bbox),
        ruled: lim.ruled,
        capture: None,
        corners: if clipped { None } else { lim.corners },
        aspect: w as f64 / h as f64,
    }
}
