//! Páginas sintéticas deterministas para pruebas y para el banco de medidas.
//!
//! Se dibujan como una lista de primitivas (rectángulos y discos) y cada
//! píxel se evalúa con submuestreo sobre la página girada, de modo que la
//! verdad de referencia (la misma página recta, limpia y sin ruido) no pasa
//! por ningún remuestreo. El generador solo usa `std` y no tiene estado
//! global: la misma `Spec` produce siempre los mismos bytes.

use crate::Raster;

/// Qué contiene la página.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Párrafos de texto.
    Text,
    /// Texto dentro de un marco con filetes.
    Ruled,
    /// Un grabado enmarcado con un pie de texto.
    Illustration,
    /// Mitad texto, mitad grabado.
    Mixed,
}

/// Fotografía sobre una mesa en lugar de un escaneo plano.
#[derive(Clone, Copy, Debug)]
pub struct Desk {
    /// Deformación de perspectiva, 0 a 1.
    pub perspective: f64,
    /// Fracción del lienzo que ocupa la página.
    pub fill: f64,
}

/// Parámetros de una página sintética.
#[derive(Clone, Debug)]
pub struct Spec {
    pub width: u32,
    pub height: u32,
    /// Giro de la página en grados, positivo en sentido horario.
    pub skew: f64,
    pub style: Style,
    pub paper: [u8; 3],
    /// Gris de la tinta.
    pub ink: u8,
    /// Sombra de lomo y degradado de iluminación, 0 a 1.
    pub shadow: f64,
    /// Manchas de amarilleo, 0 a 1.
    pub stain: f64,
    /// Desviación típica del ruido, en niveles de gris.
    pub noise: f64,
    /// Opacidad de la tinta del reverso que se transparenta, 0 a 0,3.
    pub bleed: f64,
    pub desk: Option<Desk>,
    pub seed: u64,
}

impl Spec {
    pub fn new(width: u32, height: u32, style: Style, seed: u64) -> Spec {
        Spec {
            width,
            height,
            skew: 0.0,
            style,
            paper: [238, 232, 214],
            ink: 38,
            shadow: 0.0,
            stain: 0.0,
            noise: 0.0,
            bleed: 0.0,
            desk: None,
            seed,
        }
    }
}

/// Escaneo degradado y su verdad de referencia.
pub struct Page {
    pub scan: Raster,
    /// La misma página recta, con papel liso y sin ruido.
    pub truth: Raster,
    /// Giro real de la página en grados, positivo en sentido horario. En las
    /// fotografías es la media de la dirección de los cuatro bordes.
    pub angle: f64,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.unit()
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

#[derive(Clone, Copy)]
enum Shape {
    Rect {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
    },
    Ring {
        cx: f64,
        cy: f64,
        inner: f64,
        outer: f64,
    },
}

const CELL: f64 = 8.0;

struct Drawing {
    shapes: Vec<Shape>,
    cells: Vec<Vec<u32>>,
    columns: usize,
    rows: usize,
}

impl Drawing {
    fn new(shapes: Vec<Shape>, width: f64, height: f64) -> Drawing {
        let columns = (width / CELL).ceil() as usize + 1;
        let rows = (height / CELL).ceil() as usize + 1;
        let mut cells = vec![Vec::new(); columns * rows];
        for (n, shape) in shapes.iter().enumerate() {
            let (x0, y0, x1, y1) = match *shape {
                Shape::Rect { x0, y0, x1, y1 } => (x0, y0, x1, y1),
                Shape::Ring { cx, cy, outer, .. } => {
                    (cx - outer, cy - outer, cx + outer, cy + outer)
                }
            };
            let c0 = ((x0 / CELL).floor().max(0.0) as usize).min(columns - 1);
            let c1 = ((x1 / CELL).floor().max(0.0) as usize).min(columns - 1);
            let r0 = ((y0 / CELL).floor().max(0.0) as usize).min(rows - 1);
            let r1 = ((y1 / CELL).floor().max(0.0) as usize).min(rows - 1);
            for r in r0..=r1 {
                for c in c0..=c1 {
                    cells[r * columns + c].push(n as u32);
                }
            }
        }
        Drawing {
            shapes,
            cells,
            columns,
            rows,
        }
    }

    fn covers(&self, u: f64, v: f64) -> bool {
        if u < 0.0 || v < 0.0 {
            return false;
        }
        let (c, r) = ((u / CELL) as usize, (v / CELL) as usize);
        if c >= self.columns || r >= self.rows {
            return false;
        }
        self.cells[r * self.columns + c]
            .iter()
            .any(|&n| match self.shapes[n as usize] {
                Shape::Rect { x0, y0, x1, y1 } => u >= x0 && u < x1 && v >= y0 && v < y1,
                Shape::Ring {
                    cx,
                    cy,
                    inner,
                    outer,
                } => {
                    let d = (u - cx).hypot(v - cy);
                    d >= inner && d < outer
                }
            })
    }
}

fn rect(out: &mut Vec<Shape>, x0: f64, y0: f64, x1: f64, y1: f64) {
    out.push(Shape::Rect { x0, y0, x1, y1 });
}

/// Una letra aproximada con trazos rectos, dentro de una celda de ancho `gw`.
fn glyph(out: &mut Vec<Shape>, rng: &mut Rng, x: f64, base: f64, gw: f64, gh: f64, sw: f64) {
    let top = base - gh;
    match rng.below(8) {
        0 => rect(out, x + gw * 0.4, top - gh * 0.3, x + gw * 0.4 + sw, base),
        1 => {
            rect(out, x, top, x + sw, base);
            rect(out, x + gw - sw, top, x + gw, base);
            rect(out, x, top, x + gw, top + sw);
            rect(out, x, base - sw, x + gw, base);
        }
        2 => {
            rect(out, x, top, x + sw, base);
            rect(out, x + gw - sw, top, x + gw, base);
            rect(out, x, top, x + gw, top + sw);
        }
        3 => {
            rect(out, x, top, x + gw, top + sw);
            rect(out, x, top + gh * 0.45, x + gw, top + gh * 0.45 + sw);
            rect(out, x, base - sw, x + gw, base);
            rect(out, x, top, x + sw, top + gh * 0.45);
        }
        4 => {
            rect(out, x + gw * 0.4, top, x + gw * 0.4 + sw, base);
            rect(out, x, top + gh * 0.3, x + gw, top + gh * 0.3 + sw);
        }
        5 => {
            rect(out, x, top, x + sw, base + gh * 0.3);
            rect(out, x, top, x + gw, top + sw);
            rect(out, x + gw - sw, top, x + gw, top + gh * 0.6);
            rect(out, x, top + gh * 0.6, x + gw, top + gh * 0.6 + sw);
        }
        6 => out.push(Shape::Ring {
            cx: x + gw / 2.0,
            cy: top + gh / 2.0,
            inner: gh * 0.28,
            outer: gh * 0.28 + sw,
        }),
        _ => {
            rect(out, x, top, x + sw, base);
            rect(out, x + gw * 0.5, top, x + gw * 0.5 + sw, base);
            rect(out, x, top + gh * 0.5, x + gw, top + gh * 0.5 + sw);
        }
    }
}

/// Una línea de texto de palabras de longitud aleatoria entre `left` y `right`.
fn line(
    out: &mut Vec<Shape>,
    rng: &mut Rng,
    left: f64,
    right: f64,
    base: f64,
    pitch: f64,
    fill: f64,
) {
    let gh = pitch * 0.5;
    let gw = pitch * 0.42;
    let sw = (pitch * 0.07).max(1.0);
    let end = left + (right - left) * fill;
    let mut x = left;
    while x + gw < end {
        for _ in 0..2 + rng.below(7) {
            if x + gw >= end {
                break;
            }
            glyph(out, rng, x, base, gw, gh, sw);
            x += gw * 1.3;
        }
        x += gw * 1.1;
    }
}

fn paragraph(
    out: &mut Vec<Shape>,
    rng: &mut Rng,
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
    pitch: f64,
) {
    let mut y = top + pitch;
    let mut first = true;
    while y < bottom {
        if rng.below(9) == 0 {
            // Fin de párrafo: línea corta y un renglón en blanco.
            let fill = rng.range(0.25, 0.7);
            line(out, rng, left, right, y, pitch, fill);
            y += pitch * 2.0;
            first = true;
            continue;
        }
        let indent = if first { pitch * 1.2 } else { 0.0 };
        line(out, rng, left + indent, right, y, pitch, 1.0);
        first = false;
        y += pitch;
    }
}

fn engraving(
    out: &mut Vec<Shape>,
    rng: &mut Rng,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    thickness: f64,
) {
    rect(out, x0, y0, x1, y0 + thickness);
    rect(out, x0, y1 - thickness, x1, y1);
    rect(out, x0, y0, x0 + thickness, y1);
    rect(out, x1 - thickness, y0, x1, y1);
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let radius = (x1 - x0).min(y1 - y0) * 0.4;
    for k in 1..6 {
        let r = radius * k as f64 / 5.0;
        out.push(Shape::Ring {
            cx,
            cy,
            inner: r,
            outer: r + thickness * 0.8,
        });
    }
    let mut y = y0 + thickness * 3.0;
    while y < y1 - thickness * 3.0 {
        let a = rng.range(x0 + thickness * 3.0, cx);
        let b = rng.range(cx, x1 - thickness * 3.0);
        rect(out, a, y, b, y + thickness * 0.5);
        y += thickness * 3.5;
    }
}

fn layout(style: Style, w: f64, h: f64, rng: &mut Rng) -> Vec<Shape> {
    let mut out = Vec::new();
    let pitch = (h * 0.0235).max(4.0);
    let left = w * rng.range(0.12, 0.16);
    let right = w - w * rng.range(0.12, 0.16);
    let top = h * rng.range(0.09, 0.12);
    let bottom = h - h * rng.range(0.09, 0.12);
    let rule = (h * 0.0016).max(1.0);
    match style {
        Style::Text => paragraph(&mut out, rng, left, right, top, bottom, pitch),
        Style::Ruled => {
            let pad = pitch * 0.8;
            rect(
                &mut out,
                left - pad,
                top - pad,
                right + pad,
                top - pad + rule,
            );
            rect(
                &mut out,
                left - pad,
                bottom + pad - rule,
                right + pad,
                bottom + pad,
            );
            rect(
                &mut out,
                left - pad,
                top - pad,
                left - pad + rule,
                bottom + pad,
            );
            rect(
                &mut out,
                right + pad - rule,
                top - pad,
                right + pad,
                bottom + pad,
            );
            paragraph(&mut out, rng, left, right, top, bottom, pitch);
            let mut y = top + pitch * 6.0;
            while y < bottom {
                rect(&mut out, left - pad, y, right + pad, y + rule);
                y += pitch * 9.0;
            }
        }
        Style::Illustration => {
            let split = top + (bottom - top) * 0.68;
            engraving(&mut out, rng, left, top, right, split, (h * 0.004).max(1.5));
            paragraph(&mut out, rng, left, right, split + pitch, bottom, pitch);
        }
        Style::Mixed => {
            let split = top + (bottom - top) * 0.48;
            paragraph(&mut out, rng, left, right, top, split, pitch);
            engraving(
                &mut out,
                rng,
                left,
                split + pitch,
                right,
                bottom,
                (h * 0.004).max(1.5),
            );
        }
    }
    out
}

fn smooth(a: f64, b: f64, x: f64) -> f64 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hash(x: i64, y: i64, seed: u64) -> f64 {
    let mut z = (x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (y as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64
}

/// Matriz 3 x 3 de la proyección que lleva `from` a `to` (cuatro puntos).
fn homography(from: [(f64, f64); 4], to: [(f64, f64); 4]) -> [f64; 9] {
    let mut m = [[0.0f64; 9]; 8];
    for i in 0..4 {
        let (x, y) = from[i];
        let (u, v) = to[i];
        m[2 * i] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y, u];
        m[2 * i + 1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y, v];
    }
    for col in 0..8 {
        let pivot = (col..8)
            .max_by(|&a, &b| m[a][col].abs().total_cmp(&m[b][col].abs()))
            .unwrap_or(col);
        m.swap(col, pivot);
        let d = m[col][col];
        if d.abs() < 1e-12 {
            continue;
        }
        for v in &mut m[col][col..] {
            *v /= d;
        }
        let pivot_row = m[col];
        for (r, row) in m.iter_mut().enumerate() {
            if r != col {
                let f = row[col];
                for (v, p) in row[col..].iter_mut().zip(&pivot_row[col..]) {
                    *v -= f * p;
                }
            }
        }
    }
    [
        m[0][8], m[1][8], m[2][8], m[3][8], m[4][8], m[5][8], m[6][8], m[7][8], 1.0,
    ]
}

fn apply(h: &[f64; 9], x: f64, y: f64) -> (f64, f64) {
    let s = h[6] * x + h[7] * y + h[8];
    (
        (h[0] * x + h[1] * y + h[2]) / s,
        (h[3] * x + h[4] * y + h[5]) / s,
    )
}

struct Scene {
    w: f64,
    h: f64,
    front: Drawing,
    back: Drawing,
    spec: Spec,
}

impl Scene {
    /// Color del papel plano o fotografiado en el punto `(u, v)` de la página.
    fn page(&self, u: f64, v: f64, degrade: bool) -> [f64; 3] {
        let spec = &self.spec;
        let ink = f64::from(spec.ink);
        let mut c = [
            f64::from(spec.paper[0]),
            f64::from(spec.paper[1]),
            f64::from(spec.paper[2]),
        ];
        let covered = self.front.covers(u, v);
        if degrade {
            let (a, b) = (u / self.w, v / self.h);
            let binding = 1.0 - smooth(0.0, 0.18, a);
            let light = 1.0
                - spec.shadow
                    * (0.55 * binding * binding + 0.25 * b * b + 0.2 * (a - 0.5) * (b - 0.5));
            let blotch = 0.5 + 0.5 * (3.1 * a + 1.0).sin() * (2.3 * b + 0.4).cos();
            c[0] *= light * (1.0 - spec.stain * 0.06 * blotch);
            c[1] *= light * (1.0 - spec.stain * 0.10 * blotch);
            c[2] *= light * (1.0 - spec.stain * 0.28 * blotch);
            if spec.bleed > 0.0 && self.back.covers(self.w - u, v) {
                for k in c.iter_mut() {
                    *k *= 1.0 - spec.bleed;
                }
            }
            if covered {
                let t = light.max(0.4);
                return [ink * t, ink * t, ink * t * 0.97];
            }
        } else if covered {
            return [ink, ink, ink];
        }
        c
    }

    fn desk(&self, x: f64, y: f64) -> [f64; 3] {
        let grain = 0.5 + 0.5 * (y * 0.09 + (x * 0.011).sin() * 3.0).sin();
        let base = 46.0 + 22.0 * grain;
        [base * 1.15, base * 0.88, base * 0.66]
    }
}

fn render(scene: &Scene, degrade: bool, samples: usize, noise: f64, seed: u64) -> (Raster, f64) {
    let (w, h) = (scene.spec.width as usize, scene.spec.height as usize);
    let spec = &scene.spec;
    let (fw, fh) = (scene.w, scene.h);
    // Transformación del lienzo a la página: giro horario `skew` alrededor del
    // centro, o proyección de la mesa.
    let mut rng = Rng(spec.seed ^ 0xD35C);
    let mut angle = if degrade { spec.skew } else { 0.0 };
    let inverse: Option<[f64; 9]> = if degrade && let Some(desk) = spec.desk {
        let (cx, cy) = (
            fw / 2.0 + rng.range(-0.01, 0.01) * fw,
            fh / 2.0 + rng.range(-0.01, 0.01) * fh,
        );
        let (sin, cos) = spec.skew.to_radians().sin_cos();
        let jitter = desk.perspective * 0.05 * fw.min(fh);
        let corners_page = [(0.0, 0.0), (fw, 0.0), (fw, fh), (0.0, fh)];
        let mut quad = [(0.0, 0.0); 4];
        for (k, &(px, py)) in corners_page.iter().enumerate() {
            let (dx, dy) = ((px - fw / 2.0) * desk.fill, (py - fh / 2.0) * desk.fill);
            quad[k] = (
                cx + dx * cos - dy * sin + rng.range(-jitter, jitter),
                cy + dx * sin + dy * cos + rng.range(-jitter, jitter),
            );
        }
        let turn = |dx: f64, dy: f64| (-dx).atan2(dy).to_degrees();
        let level = |a: (f64, f64), b: (f64, f64)| (b.1 - a.1).atan2(b.0 - a.0).to_degrees();
        angle = (level(quad[0], quad[1])
            + level(quad[3], quad[2])
            + turn(quad[3].0 - quad[0].0, quad[3].1 - quad[0].1)
            + turn(quad[2].0 - quad[1].0, quad[2].1 - quad[1].1))
            / 4.0;
        Some(homography(quad, corners_page))
    } else {
        None
    };
    let (sin, cos) = spec.skew.to_radians().sin_cos();
    let mut rgb = vec![0u8; w * h * 3];
    let n = samples.max(1);
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f64; 3];
            for sy in 0..n {
                for sx in 0..n {
                    let px = x as f64 + (sx as f64 + 0.5) / n as f64;
                    let py = y as f64 + (sy as f64 + 0.5) / n as f64;
                    let (u, v) = match &inverse {
                        Some(hm) => apply(hm, px, py),
                        None if degrade => {
                            let (dx, dy) = (px - fw / 2.0, py - fh / 2.0);
                            (
                                dx * cos + dy * sin + fw / 2.0,
                                -dx * sin + dy * cos + fh / 2.0,
                            )
                        }
                        None => (px, py),
                    };
                    let inside = u >= 0.0 && u < fw && v >= 0.0 && v < fh;
                    let c = if inside {
                        scene.page(u, v, degrade)
                    } else if inverse.is_some() {
                        scene.desk(px, py)
                    } else {
                        let mut c = [
                            f64::from(spec.paper[0]),
                            f64::from(spec.paper[1]),
                            f64::from(spec.paper[2]),
                        ];
                        if degrade {
                            c = [c[0] * 0.97, c[1] * 0.97, c[2] * 0.97];
                        }
                        c
                    };
                    for k in 0..3 {
                        acc[k] += c[k];
                    }
                }
            }
            let count = (n * n) as f64;
            let i = (y * w + x) * 3;
            let jitter = if noise > 0.0 {
                let g = |s: u64| {
                    hash(x as i64, y as i64, seed ^ s)
                        + hash(x as i64, y as i64, seed ^ (s + 1))
                        + hash(x as i64, y as i64, seed ^ (s + 2))
                        - 1.5
                };
                [
                    g(11) * noise * 2.0,
                    g(21) * noise * 0.6,
                    g(31) * noise * 0.6,
                ]
            } else {
                [0.0; 3]
            };
            for k in 0..3 {
                let value = acc[k] / count + jitter[0] + if k == 0 { 0.0 } else { jitter[k] };
                rgb[i + k] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    (
        Raster {
            width: w as u32,
            height: h as u32,
            rgb,
        },
        angle,
    )
}

/// Genera la página degradada y su verdad de referencia.
pub fn generate(spec: &Spec) -> Page {
    let (w, h) = (f64::from(spec.width.max(1)), f64::from(spec.height.max(1)));
    let mut rng = Rng(spec.seed);
    let front = Drawing::new(layout(spec.style, w, h, &mut rng), w, h);
    let mut back_rng = Rng(spec.seed ^ 0xBACC);
    let back = Drawing::new(layout(Style::Text, w, h, &mut back_rng), w, h);
    let scene = Scene {
        w,
        h,
        front,
        back,
        spec: spec.clone(),
    };
    let (scan, angle) = render(&scene, true, 3, spec.noise, spec.seed);
    let (truth, _) = render(&scene, false, 3, 0.0, spec.seed);
    Page { scan, truth, angle }
}

/// Páginas pequeñas con cifras de referencia obtenidas del motor original
/// (`tests/oraculo.rs` y `NOTAS.md` explican cómo se reproducen).
pub fn golden() -> Vec<(&'static str, Spec)> {
    let mut text = Spec::new(450, 600, Style::Text, 11);
    text.skew = -2.3;
    text.shadow = 0.5;
    text.stain = 0.6;
    text.noise = 2.5;
    let mut ruled = Spec::new(450, 600, Style::Ruled, 12);
    ruled.skew = 1.4;
    ruled.shadow = 0.4;
    ruled.noise = 2.0;
    let mut engraving = Spec::new(450, 600, Style::Illustration, 13);
    engraving.skew = -0.8;
    engraving.shadow = 0.3;
    engraving.bleed = 0.12;
    engraving.noise = 1.5;
    let mut desk = Spec::new(500, 650, Style::Text, 14);
    desk.skew = 3.0;
    desk.shadow = 0.3;
    desk.noise = 2.0;
    desk.desk = Some(Desk {
        perspective: 0.3,
        fill: 0.84,
    });
    vec![
        ("oro-texto", text),
        ("oro-reglada", ruled),
        ("oro-grabado", engraving),
        ("oro-mesa", desk),
    ]
}
