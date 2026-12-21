//! El papel: color, grano, borde de la hoja, iluminación y sombra del lomo.

use crate::js::{at8, clamp, jmin, light, round, wrap8};
use crate::surround::surround;
use crate::types::{Bounds, Img, Rgb};

/// Estimación del papel de una página.
#[derive(Clone, Debug)]
pub struct Paper {
    pub color: Rgb,
    pub grain: f64,
    pub frame: Bounds,
    pub rim: Option<Bounds>,
    /// Campo de iluminación RGB de baja frecuencia (`ACROSS` x `DOWN` x 3).
    pub field: Vec<u8>,
    /// Mapas de fondo del lomo, izquierdo y derecho.
    pub folds: [Option<Vec<u8>>; 2],
}

pub const ACROSS: usize = 36;
pub const DOWN: usize = 48;
const COLUMNS: usize = 192;
const ROWS: usize = 72;
pub const FOLD_WIDTH: f64 = 0.22;

/// Descarta franjas continuas de negro o blanco puro pegadas al borde.
fn rim(luma: &[u8], w: usize, h: usize) -> Option<Bounds> {
    let side = |vertical: bool, reverse: bool| -> f64 {
        let depth = if vertical { w } else { h } as f64;
        let span = if vertical { h } else { w } as f64;
        let lines = 72usize;
        let mut tones = [0u8; 72];
        let (mut dark, mut bright) = (false, false);
        let mut d = 0usize;
        while (d as f64) < depth * 0.055 {
            let pos = if reverse { depth as usize - 1 - d } else { d };
            for (i, tone) in tones.iter_mut().enumerate() {
                let t = (span * (0.06 + (0.88 * (i as f64 + 0.5)) / lines as f64)).floor() as usize;
                let idx = if vertical { t * w + pos } else { pos * w + t };
                *tone = luma.get(idx).copied().unwrap_or(0);
            }
            tones.sort_unstable();
            if d == 0 {
                dark = tones[66] < 58;
                bright = tones[4] == 255;
                if !dark && !bright {
                    return 0.0;
                }
            }
            if (dark && tones[2] < 135) || (bright && tones[4] >= 254) {
                d += 1;
                continue;
            }
            if d == 0 || (bright && (d < 2 || tones[46] > 250)) {
                return 0.0;
            }
            return (d as f64 + if dark { 1.4 } else { 0.8 }) / depth;
        }
        0.0
    };
    let left = side(true, false);
    let right = 1.0 - side(true, true);
    let top = side(false, false);
    let bottom = 1.0 - side(false, true);
    if left != 0.0 || right < 1.0 || top != 0.0 || bottom < 1.0 {
        Some(Bounds {
            left,
            top,
            right,
            bottom,
        })
    } else {
        None
    }
}

/// Percentil sobre un histograma: primer nivel donde se agota `rank`.
pub fn quantile(hist: &[u32], mut rank: f64) -> usize {
    let mut i = 0;
    while i < 255 {
        rank -= hist[i] as f64;
        if rank > 0.0 {
            i += 1;
        } else {
            break;
        }
    }
    i
}

pub struct Sample {
    pub luma: Vec<u8>,
    pub color: Rgb,
    pub grain: f64,
    pub digital: bool,
}

pub fn sample(img: &Img, bounds: Option<&Bounds>) -> Sample {
    let (w, h) = (img.w, img.h);
    let data = &img.data;
    let mut luma = vec![0u8; w * h];
    let mut hist = [0u32; 256];
    let dx = bounds.map_or(1.0, |b| b.right - b.left);
    let dy = bounds.map_or(1.0, |b| b.bottom - b.top);
    let (wf, hf) = (w as f64, h as f64);
    let left = wf * (bounds.map_or(0.0, |b| b.left) + dx * 0.1);
    let right = wf * (bounds.map_or(1.0, |b| b.right) - dx * 0.1);
    let top = hf * (bounds.map_or(0.0, |b| b.top) + dy * 0.15);
    let bottom = hf * (bounds.map_or(1.0, |b| b.bottom) - dy * 0.15);
    let mut count = 0f64;
    for y in 0..h {
        let yf = y as f64;
        let inside_y = yf > top && yf < bottom;
        for x in 0..w {
            let p = y * w + x;
            let i = p * 4;
            let value = round(light(
                data[i] as f64,
                data[i + 1] as f64,
                data[i + 2] as f64,
            ));
            luma[p] = value as u8;
            if inside_y && (x as f64) > left && (x as f64) < right {
                hist[value as usize] += 1;
                count += 1.0;
            }
        }
    }
    let peak = quantile(&hist, count * 0.78) as f64;
    let mut color = [0f64; 3];
    let (mut n, mut variation, mut white, mut solid) = (0f64, 0f64, 0f64, 0f64);
    let mut y = top.ceil();
    while y < bottom {
        let mut x = left.ceil();
        while x < right {
            let p = y as i64 * w as i64 + x as i64;
            let c = at8(&luma, p);
            let wi = w as i64;
            if c == at8(&luma, p - 1)
                && c == at8(&luma, p - wi)
                && c == at8(&luma, p + wi)
                && c == at8(&luma, p + 1)
            {
                solid += 1.0;
            }
            if (c - peak).abs() <= 5.0 && p >= 0 && ((p as usize) * 4 + 2) < data.len() {
                let i = p as usize * 4;
                for k in 0..3 {
                    color[k] += data[i + k] as f64;
                }
                if data[i] == 255 && data[i + 1] == 255 && data[i + 2] == 255 {
                    white += 1.0;
                }
                variation += jmin(6.0, (c - at8(&luma, p - 1)).abs());
                n += 1.0;
            }
            x += 2.0;
        }
        y += 2.0;
    }
    for c in &mut color {
        *c = if n > 0.0 { round(*c / n) } else { peak };
    }
    let grain = jmin(3.4, (variation / n.max(1.0)) * 1.25);
    let digital = solid > count * 0.132
        || (white > n * 0.84 && white > count * 0.055)
        || (grain < 0.16 && n > count * 0.025);
    Sample {
        luma,
        color,
        grain,
        digital,
    }
}

struct Probe {
    matte: bool,
    inset: f64,
}

/// Busca la hoja física dentro de un paspartú oscuro o claro.
fn leaf(luma: &[u8], w: usize, h: usize, white: f64) -> Bounds {
    let probe = |horizontal: bool, reverse: bool| -> Probe {
        let depth = if horizontal { h } else { w } as f64;
        let span = if horizontal { w } else { h } as f64;
        let mut samples = [0u8; 80];
        let (mut start, mut surface, mut border) = (0f64, 0f64, 0f64);
        let (mut last_shadow, mut gap, mut transition, mut previous) = (0f64, 0f64, 0f64, 0f64);
        let span_start = (depth * 0.003).ceil();
        let run = (round(depth * 0.005)).max(3.0);
        let mut d = 0f64;
        while d < depth * 0.26 {
            let p = if reverse { depth - 1.0 - d } else { d };
            for (i, s) in samples.iter_mut().enumerate() {
                let q = (span * (0.21 + (0.58 * i as f64) / 80.0)).floor();
                let idx = if horizontal {
                    p * w as f64 + q
                } else {
                    q * w as f64 + p
                };
                *s = if idx >= 0.0 {
                    luma.get(idx as usize).copied().unwrap_or(0)
                } else {
                    0
                };
            }
            samples.sort_unstable();
            let (dark, mid, bright) = (samples[8] as f64, samples[40] as f64, samples[71] as f64);
            if d >= span_start
                && d < span_start + run
                && mid < white * 0.88
                && (bright < 0.45 * white || bright - dark < 22.0)
            {
                border += 1.0;
            }
            if d < depth * 0.072 && bright < white * 0.885 {
                last_shadow = d + 1.0;
            }
            if previous != 0.0
                && mid - previous > white * 0.058
                && bright - dark < 60.0
                && mid > white * 0.77
                && d < depth * 0.1
            {
                transition = d;
            }
            previous = mid;
            if dark > white * 0.855 && mid > white * 0.896 && bright > white * 0.9 {
                if surface == 0.0 {
                    start = d;
                }
                surface += 1.0;
            } else {
                surface = 0.0;
            }
            if surface >= run && (gap == 0.0 || start <= last_shadow + 2.0 * run) {
                gap = start + round(run * 0.55);
                if d > depth * 0.072 {
                    break;
                }
            }
            if gap != 0.0 && d > depth * 0.075 {
                break;
            }
            d += 1.0;
        }
        if transition != 0.0
            && (gap == 0.0 || (gap > depth * 0.18 && gap - transition > depth * 0.046))
        {
            gap = transition + round(run * 0.55);
        }
        if gap == 0.0
            && last_shadow > depth * 0.012
            && last_shadow < depth * 0.06
            && border >= run * 0.72
        {
            gap = last_shadow;
        }
        Probe {
            matte: border >= run * 0.72 && gap > depth * 0.008,
            inset: gap / depth,
        }
    };
    let top = probe(true, false);
    let bottom = probe(true, true);
    let left = probe(false, false);
    let right = probe(false, true);
    let framed = (top.matte && bottom.matte) || (left.matte && right.matte);
    let cut = |e: &Probe| {
        if framed && (e.matte || e.inset < 0.093) {
            e.inset
        } else {
            0.0
        }
    };
    Bounds {
        left: cut(&left),
        top: cut(&top),
        right: 1.0 - cut(&right),
        bottom: 1.0 - cut(&bottom),
    }
}

fn has_paper(img: &Img, frame: &Bounds, color: &Rgb) -> bool {
    let (w, h) = (img.w as f64, img.h as f64);
    let (mut matches, mut total, mut filled) = (0f64, 0f64, 0f64);
    for y in 0..40 {
        for x in 0..40 {
            let row =
                ((frame.top + ((frame.bottom - frame.top) * (y as f64 + 0.5)) / 40.0) * h).floor();
            let col =
                ((frame.left + ((frame.right - frame.left) * (x as f64 + 0.5)) / 40.0) * w).floor();
            let p = 4 * (row as i64 * img.w as i64 + col as i64);
            let dist = (at8(&img.data, p) - color[0]).abs()
                + (at8(&img.data, p + 1) - color[1]).abs()
                + (at8(&img.data, p + 2) - color[2]).abs();
            if dist < 54.0 {
                filled += 1.0;
            }
            if !(2..=37).contains(&y) && (6..=33).contains(&x) {
                if dist < 90.0 {
                    matches += 1.0;
                }
                total += 1.0;
            }
        }
    }
    matches >= 0.59 * total && filled > 0.28 * 1600.0
}

/// Campo de iluminación RGB. Interpola a través de tinta y láminas, nunca a
/// través del fondo del escáner.
fn illumination(img: &Img, luma: &[u8], color: &Rgb, frame: &Bounds) -> Vec<u8> {
    let (w, h) = (img.w, img.h);
    let data = &img.data;
    let mut field = vec![0f32; ACROSS * DOWN * 3];
    let mut weights = vec![0f32; ACROSS * DOWN];
    let mut hist = [0u32; 256];
    let white = light(color[0], color[1], color[2]);
    let (wf, hf) = (w as f64, h as f64);
    for y in 0..DOWN {
        let yf = y as f64;
        let start = round(((yf - 0.6) * hf) / (DOWN - 1) as f64).max((frame.top * hf).ceil());
        let end = round(((yf + 0.6) * hf) / (DOWN - 1) as f64).min((frame.bottom * hf).floor());
        for x in 0..ACROSS {
            let xf = x as f64;
            let left = round(((xf - 0.6) * wf) / (ACROSS - 1) as f64).max((frame.left * wf).ceil());
            let right =
                round(((xf + 0.6) * wf) / (ACROSS - 1) as f64).min((frame.right * wf).floor());
            if end <= start || right <= left {
                continue;
            }
            let k = y * ACROSS + x;
            hist.fill(0);
            let mut total = 0f64;
            let mut row = start;
            while row < end {
                let mut col = left;
                while col < right {
                    hist[luma[row as usize * w + col as usize] as usize] += 1;
                    total += 1.0;
                    col += 2.0;
                }
                row += 2.0;
            }
            let reference = quantile(&hist, total * 0.77) as f64;
            if reference < white * 0.78 || reference > white + 23.0 {
                continue;
            }
            let (mut n, mut r, mut g, mut b) = (0f64, 0f64, 0f64, 0f64);
            let mut row = start;
            while row < end {
                let mut col = left;
                while col < right {
                    let p = row as usize * w + col as usize;
                    if (luma[p] as f64 - reference).abs() <= 6.0 {
                        let i = 4 * p;
                        r += data[i] as f64;
                        g += data[i + 1] as f64;
                        b += data[i + 2] as f64;
                        n += 1.0;
                    }
                    col += 2.0;
                }
                row += 2.0;
            }
            if n < 3f64.max(total * 0.17) {
                continue;
            }
            r /= n;
            g /= n;
            b /= n;
            let tint = (r - g - ((color[0] - color[1]) * reference) / white).abs()
                + (g - b - ((color[1] - color[2]) * reference) / white).abs();
            if tint > 22.0 {
                continue;
            }
            weights[k] = clamp(n / (0.52 * total)) as f32;
            field[k * 3] = r as f32;
            field[k * 3 + 1] = g as f32;
            field[k * 3 + 2] = b as f32;
        }
    }
    let mut out = vec![0u8; field.len()];
    for y in 0..DOWN {
        for x in 0..ACROSS {
            let (mut r, mut g, mut b, mut sum) = (0f64, 0f64, 0f64, 0f64);
            for j in y.saturating_sub(4)..=(y + 4).min(DOWN - 1) {
                for i in x.saturating_sub(4)..=(x + 4).min(ACROSS - 1) {
                    let k = j * ACROSS + i;
                    let d = (x as f64 - i as f64).powi(2) + (y as f64 - j as f64).powi(2);
                    let t = weights[k] as f64 / ((1.0 + d) * (1.0 + d));
                    r += t * field[k * 3] as f64;
                    g += t * field[k * 3 + 1] as f64;
                    b += t * field[k * 3 + 2] as f64;
                    sum += t;
                }
            }
            let at = 3 * (y * ACROSS + x);
            let base = 0.04;
            out[at] = wrap8(round((r + base * color[0]) / (sum + base)));
            out[at + 1] = wrap8(round((g + base * color[1]) / (sum + base)));
            out[at + 2] = wrap8(round((b + base * color[2]) / (sum + base)));
        }
    }
    out
}

/// Sombra del lomo: seguimiento del valle a lo largo de la página.
fn binding(
    luma: &[u8],
    w: usize,
    h: usize,
    white: f64,
    right: bool,
    inset: f64,
) -> Option<Vec<u8>> {
    let at = |d: f64| -> usize {
        if right {
            (w as f64 - d - 1.0) as usize
        } else {
            d as usize
        }
    };
    let pitch = (w as f64 * FOLD_WIDTH) / (COLUMNS - 1) as f64;
    let mut curves = vec![0u8; COLUMNS * ROWS];
    let mut valleys = [-1i32; ROWS];
    let (mut shaded, mut found) = (0f64, 0f64);
    let first = ((inset * (COLUMNS - 1) as f64) / FOLD_WIDTH).floor();
    let bound = (h as f64 * 0.018).ceil() as i64;
    for j in 0..ROWS {
        let y = round((j as f64 * h as f64) / (ROWS - 1) as f64) as i64;
        let from = (y - bound).max(1);
        let to = (y + bound).min(h as i64 - 1);
        let line = &mut curves[j * COLUMNS..(j + 1) * COLUMNS];
        for (d, cell) in line.iter_mut().enumerate() {
            let x = at(round(d as f64 * pitch));
            let mut peak = 0f64;
            let mut p = from * w as i64 + x as i64;
            while p < to * w as i64 {
                let v = at8(luma, p - w as i64) + 2.0 * at8(luma, p) + at8(luma, p + w as i64);
                peak = if v > peak { v } else { peak };
                p += w as i64;
            }
            *cell = wrap8(round(peak / 4.0));
        }
        let line = &curves[j * COLUMNS..(j + 1) * COLUMNS];
        let ln = |i: i64| -> f64 { at8(line, i) };
        let first_i = first as i64;
        let dim = ln(first_i + 2) < white * 0.88 && ln(first_i + 6) < white * 0.9;
        if dim {
            shaded += 1.0;
        }
        let mut valley = -1i64;
        let mut low = white * 0.865;
        let mut i = first_i;
        while (i as f64) < COLUMNS as f64 * 0.58 {
            let v = (ln((i - 3).max(0)) + ln((i - 1).max(0)) + ln(i) + ln(i + 1) + ln(i + 3)) / 5.0;
            if v < low && ln(i + 6) < white * 0.94 && (i < first_i + 5 || ln(i - 5) < white * 0.945)
            {
                low = v;
                valley = i;
            }
            if valley >= 0 && (v > low + white * 0.16 || v > white * 0.89) {
                break;
            }
            i += 1;
        }
        if valley >= 0 && (dim || low < white * 0.84) && ln(valley + 60) > low + white * 0.105 {
            valleys[j] = valley as i32;
            found += 1.0;
        }
    }
    if shaded < ROWS as f64 * 0.48 && found < ROWS as f64 * 0.45 {
        return None;
    }
    let mut map = vec![0u8; COLUMNS * ROWS];
    let reliable = found >= ROWS as f64 * 0.42;
    let mut good: Vec<i32> = valleys.iter().copied().filter(|&d| d >= 0).collect();
    good.sort_unstable();
    let center = good.get(good.len() / 2).copied().unwrap_or(0);
    for j in 0..ROWS {
        let curve = &curves[j * COLUMNS..(j + 1) * COLUMNS];
        let mut nearby: Vec<i32> = valleys[j.saturating_sub(4)..(j + 5).min(ROWS)]
            .iter()
            .copied()
            .filter(|&d| d >= 0)
            .collect();
        nearby.sort_unstable();
        let mut median = nearby.get(nearby.len() / 2).copied().unwrap_or(center);
        if nearby.is_empty() {
            for gap in 5..ROWS {
                let below = if j >= gap { valleys[j - gap] } else { -1 };
                let adjacent = if below >= 0 {
                    below
                } else if j + gap < ROWS {
                    valleys[j + gap]
                } else {
                    -1
                };
                if adjacent >= 0 {
                    median = adjacent;
                    break;
                }
            }
        }
        let observed = valleys[j];
        let mut trough: i64 = if reliable {
            if (observed - median).abs() < 6 && observed >= 0 {
                observed as i64
            } else {
                median as i64
            }
        } else {
            first as i64
        };
        if trough > 0 && at8(curve, trough) < white * 0.32 {
            trough = (trough - 2).max(0);
        }
        let mut bg = 0f64;
        for d in trough.max(0) as usize..COLUMNS {
            bg = (bg - 0.3).max(curve[d] as f64);
            map[j * COLUMNS + d] = wrap8(round(bg));
        }
    }
    let mut stable = map.clone();
    let mut neighbors = [0u8; 7];
    for j in 3..ROWS - 3 {
        for d in 0..COLUMNS {
            let k = j * COLUMNS + d;
            for (i, n) in neighbors.iter_mut().enumerate() {
                *n = map[k + i * COLUMNS - 3 * COLUMNS];
            }
            neighbors.sort_unstable();
            let median = neighbors[3] as f64;
            let v = map[k] as f64;
            if v < median - 9.0 || (v > median + 13.0 && median < white * 0.46) {
                stable[k] = neighbors[3];
            }
        }
    }
    Some(stable)
}

/// Página fotografiada: ya se localizó por sus cuatro bordes y no se vuelve
/// a buscar el fondo de escáner.
pub fn photographed_paper(img: &Img, bounds: &Bounds) -> Option<Paper> {
    let s = sample(img, Some(bounds));
    let color = s.color;
    if light(color[0], color[1], color[2]) < 122.0
        || color[0].max(color[1]).max(color[2]) - color[0].min(color[1]).min(color[2]) > 94.0
    {
        return None;
    }
    let field = illumination(img, &s.luma, &color, bounds);
    Some(Paper {
        color,
        grain: s.grain,
        frame: Bounds {
            left: 0.0,
            right: 1.0,
            top: 0.0,
            bottom: 1.0,
        },
        rim: None,
        field,
        folds: [None, None],
    })
}

pub fn describe(img: &Img, luma: &[u8], mut color: Rgb, grain: f64) -> Option<Paper> {
    let white = light(color[0], color[1], color[2]);
    let (w, h) = (img.w, img.h);
    let spread = color[0].max(color[1]).max(color[2]) - color[0].min(color[1]).min(color[2]);
    if white < 112.0 || color[0].min(color[1]).min(color[2]) < 65.0 || spread > 105.0 {
        return None;
    }
    let initial = leaf(luma, w, h, white);
    let (mut frame, fell_back) = surround(img, luma, white, &initial);
    let mut is_initial = fell_back;
    let original_color = color;
    if frame.right - frame.left < 0.78 || frame.bottom - frame.top < 0.7 {
        let x0 = (w as f64 * frame.left).ceil() as usize;
        let x1 = (w as f64 * frame.right).floor() as usize;
        let y0 = (h as f64 * frame.top).ceil() as usize;
        let y1 = (h as f64 * frame.bottom).floor() as usize;
        let mut hist = [0u32; 256];
        let mut count = 0f64;
        for y in (y0..y1).step_by(3) {
            for x in (x0..x1).step_by(3) {
                hist[luma[y * w + x] as usize] += 1;
                count += 1.0;
            }
        }
        let peak = quantile(&hist, count * 0.84) as f64;
        let mut rgb = [0f64; 3];
        let mut n = 0f64;
        for y in (y0..y1).step_by(3) {
            for x in (x0..x1).step_by(3) {
                let k = y * w + x;
                if (luma[k] as f64 - peak).abs() > 4.0 {
                    continue;
                }
                for c in 0..3 {
                    rgb[c] += img.data[4 * k + c] as f64;
                }
                n += 1.0;
            }
        }
        if n > 0.0 {
            color = [round(rgb[0] / n), round(rgb[1] / n), round(rgb[2] / n)];
        }
    }
    for y in [
        (h as f64 * 0.008).floor() as usize,
        (h as f64 * 0.992).floor() as usize,
    ] {
        let mut bright = 0;
        for j in 0..40 {
            let p = (y * w + ((j as f64 + 0.5) * w as f64 / 40.0).floor() as usize) * 4;
            let (r, g, b) = (img.data[p], img.data[p + 1], img.data[p + 2]);
            if r.max(g).max(b) as i32 - r.min(g).min(b) as i32 > 105 {
                bright += 1;
            }
        }
        if bright > 24 {
            return None;
        }
    }
    if !has_paper(img, &frame, &color) {
        if is_initial || !has_paper(img, &initial, &original_color) {
            return None;
        }
        frame = initial;
        color = original_color;
        is_initial = true;
    }
    let _ = is_initial;
    let field = illumination(img, luma, &color, &frame);
    let trim = rim(luma, w, h);
    let folds = [
        if frame.left != 0.0 {
            None
        } else {
            binding(luma, w, h, white, false, trim.map_or(0.0, |t| t.left))
        },
        if frame.right < 1.0 {
            None
        } else {
            binding(luma, w, h, white, true, 1.0 - trim.map_or(1.0, |t| t.right))
        },
    ];
    Some(Paper {
        color,
        grain,
        frame,
        field,
        folds,
        rim: trim,
    })
}

pub fn interpolate_fold(map: &[u8], x: f64, y: f64) -> f64 {
    let xx = (x / FOLD_WIDTH) * (COLUMNS - 1) as f64;
    let yy = y * (ROWS - 1) as f64;
    let col = (xx as i64).min(COLUMNS as i64 - 2);
    let row = (yy as i64).min(ROWS as i64 - 2);
    let p = row * COLUMNS as i64 + col;
    let c = COLUMNS as i64;
    let a = at8(map, p) + (at8(map, p + 1) - at8(map, p)) * (xx - col as f64);
    let b = at8(map, p + c) + (at8(map, p + c + 1) - at8(map, p + c)) * (xx - col as f64);
    a + (b - a) * (yy - row as f64)
}

/// Expande una fila del campo de iluminación a una fila de píxeles.
pub fn paper_row(field: &[u8], y: f64, buffer: &mut [f32], start: f64, width: f64) {
    let yy = y * (DOWN - 1) as f64;
    let j = (yy as i64).clamp(0, DOWN as i64 - 2) as usize;
    let v = yy - j as f64;
    let step = (ACROSS - 1) as f64 / width;
    let mut xx = step * (start + 0.5);
    let len = buffer.len();
    let mut p = 0;
    while p < len {
        let col = (xx as i64).clamp(0, ACROSS as i64 - 2) as usize;
        let k = (j * ACROSS + col) * 3;
        let l = k + ACROSS * 3;
        let f = |i: usize| field[i] as f64;
        let r = f(k) + v * (f(l) - f(k));
        let g = f(k + 1) + v * (f(l + 1) - f(k + 1));
        let b = f(k + 2) + v * (f(l + 2) - f(k + 2));
        let dr = f(k + 3) + v * (f(l + 3) - f(k + 3)) - r;
        let dg = f(k + 4) + v * (f(l + 4) - f(k + 4)) - g;
        let db = f(k + 5) + v * (f(l + 5) - f(k + 5)) - b;
        loop {
            let t = xx - col as f64;
            buffer[p] = (r + t * dr) as f32;
            buffer[p + 1] = (g + t * dg) as f32;
            buffer[p + 2] = (b + t * db) as f32;
            p += 3;
            xx += step;
            if !(p < len && xx < (col + 1) as f64) {
                break;
            }
        }
    }
}
