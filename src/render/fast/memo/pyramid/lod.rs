//! Caché de texturas por nivel de detalle para la cadena de grupos repetidos.
//!
//! Cada nivel de la cadena se dibuja una vez en una textura a su tamaño
//! proyectado en la página, con supermuestreo. La textura de un nivel se compone
//! remuestreando (bilineal) la del nivel inferior con cada colocación de la
//! plantilla, y la página remuestrea la del nivel superior: el coste es una
//! pasada de texeles por nivel y no depende del número de hojas. El nodo base
//! (las hojas, que no son grupos) se integra por área evaluándolo punto a punto.
//!
//! Es una aproximación: solo se usa cuando todo cabe en texturas acotadas y la
//! composición se puede hacer por capas sin cambiar la semántica; si no, se
//! vuelve al estimador puntual.

mod moments;

use super::super::types::Sample;
use super::plan::{MaskRef, Plan, RootKind, RootOp};
use super::render::{
    EvalCtx, RunState, Timings, Worker, eval_base_point, eval_root_op, mask_value,
};
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, Scene};
use crate::view::View;
use moments::{EMPTY, Texel, over, over_moments, point_texel, premultiplied, scaled};
use std::ops::Range;
use std::time::Instant;

/// Texeles por píxel proyectado en cada lado de una textura.
const SUPERSAMPLE: f64 = 2.0;
/// Lado mínimo de una textura. Los niveles hondos se ven diminutos, pero cada
/// texel se reutiliza en miles de copias: su error de muestreo se vuelve sesgo
/// del color medio si la textura es demasiado basta.
const MIN_SIDE: usize = 32;
/// Lado máximo de cualquier textura; por encima se usa el estimador puntual.
const MAX_SIDE: f64 = 4096.0;
/// Muestras por lado con que se integra el nodo base entero, repartidas entre
/// sus texeles (entre 2 y 16 por texel y lado).
const BASE_SAMPLES_PER_SIDE: f64 = 128.0;
/// Filas a partir de las cuales una pasada se reparte entre hilos.
const PARALLEL_ROWS: usize = 64;

/// Textura de texeles con momentos sobre un rectángulo de su espacio.
struct Texture {
    /// Del espacio del nodo a coordenadas de texel (centro del texel 0 en 0).
    to_texel: Matrix,
    width: usize,
    height: usize,
    rows: Vec<Vec<Texel>>,
}

impl Texture {
    fn new(bbox: &Rect, rows: Vec<Vec<Texel>>) -> Self {
        let height = rows.len();
        let width = rows.first().map_or(0, Vec::len);
        let sx = width as f64 / bbox.width();
        let sy = height as f64 / bbox.height();
        let to_texel = Matrix::new(
            sx,
            0.0,
            0.0,
            sy,
            -bbox.x0() * sx - 0.5,
            -bbox.y0() * sy - 0.5,
        );
        Self {
            to_texel,
            width,
            height,
            rows,
        }
    }

    /// Rectángulo (abierto) donde el remuestreo no es nulo, en coordenadas de texel.
    fn texel_rect(&self) -> Rect {
        Rect::new(-1.0, -1.0, self.width as f64, self.height as f64)
    }

    #[inline(always)]
    fn at(&self, ix: isize, iy: isize) -> Texel {
        if ix < 0 || iy < 0 || ix >= self.width as isize || iy >= self.height as isize {
            return EMPTY;
        }
        self.rows[iy as usize][ix as usize]
    }

    /// Remuestreo bilineal en coordenadas de texel, con borde vacío: el filtro
    /// de tienda reparte cada texel sin perder ni ganar cobertura, también en
    /// los bordes del grupo, que así quedan suavizados.
    #[inline(always)]
    fn fetch(&self, u: f64, v: f64) -> Texel {
        if !(u > -1.0 && u < self.width as f64 && v > -1.0 && v < self.height as f64) {
            return EMPTY;
        }
        let x0 = u.floor();
        let y0 = v.floor();
        let tx = (u - x0) as f32;
        let ty = (v - y0) as f32;
        let (ix, iy) = (x0 as isize, y0 as isize);
        let (a, b) = (self.at(ix, iy), self.at(ix + 1, iy));
        let (c, d) = (self.at(ix, iy + 1), self.at(ix + 1, iy + 1));
        let mut out = EMPTY;
        for ch in 0..8 {
            let top = a[ch] + (b[ch] - a[ch]) * tx;
            let bottom = c[ch] + (d[ch] - c[ch]) * tx;
            out[ch] = top + (bottom - top) * ty;
        }
        out
    }
}

/// Una colocación de una textura dentro de la rejilla que se está dibujando.
struct Placement<'a> {
    texture: &'a Texture,
    /// De la rejilla del destino (píxeles o texeles) a texeles de la fuente.
    grid_to_texel: Matrix,
    alpha: f32,
    mask: Option<MaskRef>,
    blend: Blend,
}

/// Una pasada: compone las colocaciones en cada texel (o píxel) del destino,
/// evaluando en su centro.
struct Pass<'a> {
    width: usize,
    height: usize,
    /// De la rejilla del destino al espacio del nodo (para máscaras y recorte).
    grid_to_node: Matrix,
    /// Recorte del nodo (su `BBox`) cuando la rejilla no se limita a él, con
    /// las unidades del nodo que mide una celda de la rejilla.
    clip: Option<(Rect, f64)>,
    placements: &'a [Placement<'a>],
    masks: &'a [super::plan::MaskDef],
}

impl Pass<'_> {
    /// Compone todas las colocaciones en la fila de centros a altura `y`.
    fn compose(&self, y: f64, line: &mut [Texel]) {
        line.fill(EMPTY);
        let span = match &self.clip {
            Some((rect, cell)) => {
                let grown = Rect::new(
                    rect.x0() - cell,
                    rect.y0() - cell,
                    rect.x1() + cell,
                    rect.y1() + cell,
                );
                clip_span(&self.grid_to_node, y, line.len(), &grown)
            }
            None => 0..line.len(),
        };
        for placement in self.placements {
            let m = &placement.grid_to_texel;
            let inside = clip_span(m, y, line.len(), &placement.texture.texel_rect());
            let start = m.apply(Point::new(0.5, y));
            let first = span.start.max(inside.start);
            let last = span.end.min(inside.end);
            for (k, out) in line.iter_mut().enumerate().take(last).skip(first) {
                let kf = k as f64;
                let sample = placement
                    .texture
                    .fetch(start.x + m.a * kf, start.y + m.b * kf);
                if sample[3] <= 0.0 {
                    continue;
                }
                let factor = match placement.mask {
                    None => placement.alpha,
                    Some(mask) => {
                        let p = self.grid_to_node.apply(Point::new(kf + 0.5, y));
                        placement.alpha * self.mask_at(mask, p)
                    }
                };
                if factor > 0.0 {
                    over_moments(out, scaled(sample, factor.min(1.0)), placement.blend);
                }
            }
        }
        if let Some((rect, cell)) = &self.clip {
            for (k, out) in line.iter_mut().enumerate().take(span.end).skip(span.start) {
                let p = self.grid_to_node.apply(Point::new(k as f64 + 0.5, y));
                let coverage = rect_coverage(rect, *cell, p);
                // El píxel mezcla contenido y vacío: media y segundo momento
                // escalan igual.
                *out = out.map(|c| c * coverage);
            }
        }
    }

    fn mask_at(&self, mask: MaskRef, p: Point) -> f32 {
        let run = RunState {
            origin: p,
            dir: Point::new(1.0, 0.0),
            t: 0.0,
        };
        mask_value(self.masks, mask, run)
    }

    /// Dibuja la pasada entera como textura sobre `bbox`.
    fn texture(&self, bbox: &Rect) -> Texture {
        let row = |row: usize| {
            let mut line = vec![EMPTY; self.width];
            self.compose(row as f64 + 0.5, &mut line);
            line
        };
        let rows = if self.height >= PARALLEL_ROWS {
            pool::parallel_map(self.height, row)
        } else {
            (0..self.height).map(row).collect()
        };
        Texture::new(bbox, rows)
    }
}

/// Cobertura aproximada de una celda de lado `cell` centrada en `p` por `rect`:
/// producto de las rampas de un lado a cada borde.
#[inline]
fn rect_coverage(rect: &Rect, cell: f64, p: Point) -> f32 {
    let ramp = |d: f64| (0.5 + d / cell).clamp(0.0, 1.0);
    let x = ramp(p.x - rect.x0()).min(ramp(rect.x1() - p.x));
    let y = ramp(p.y - rect.y0()).min(ramp(rect.y1() - p.y));
    (x * y) as f32
}

/// Índices `k` de la fila cuyo centro `(k + 0.5, y)`, llevado por `m`, cae en `rect`.
fn clip_span(m: &Matrix, y: f64, n: usize, rect: &Rect) -> Range<usize> {
    let p0 = m.apply(Point::new(0.5, y));
    let (mut lo, mut hi) = (0.0f64, n as f64 - 1.0);
    for (start, delta, min, max) in [
        (p0.x, m.a, rect.x0(), rect.x1()),
        (p0.y, m.b, rect.y0(), rect.y1()),
    ] {
        if delta.abs() < 1e-300 {
            if start < min || start > max {
                return 0..0;
            }
            continue;
        }
        let (a, b) = ((min - start) / delta, (max - start) / delta);
        lo = lo.max(a.min(b));
        hi = hi.min(a.max(b));
    }
    if hi.is_nan() || lo.is_nan() || hi < lo {
        return 0..0;
    }
    let first = lo.ceil().max(0.0) as usize;
    let last = (hi.floor() as usize + 1).min(n);
    first..last.max(first)
}

/// Píxeles por unidad del nodo superior y mayor escala de una colocación.
fn projected_scales(plan: &Plan) -> Option<(f64, f64)> {
    let top = plan.top_inv.determinant().abs().sqrt();
    let mut child = 0.0f64;
    for op in &plan.template {
        child = child.max(1.0 / op.inv.determinant().abs().sqrt());
    }
    (top.is_finite() && top > 0.0 && child.is_finite() && child > 0.0).then_some((1.0 / top, child))
}

/// Tamaño en texeles de un rectángulo proyectado a `scale` píxeles por unidad.
fn texture_size(bbox: &Rect, scale: f64) -> Option<(usize, usize)> {
    let w = (bbox.width() * scale * SUPERSAMPLE).ceil().max(1.0);
    let h = (bbox.height() * scale * SUPERSAMPLE).ceil().max(1.0);
    if !(w <= MAX_SIDE && h <= MAX_SIDE) {
        return None;
    }
    Some(((w as usize).max(MIN_SIDE), (h as usize).max(MIN_SIDE)))
}

/// Dibuja el nodo base (nivel 1) evaluando sus hojas punto a punto e
/// integrando por área cada texel. Así las hojas, que no son grupos, se
/// componen con su modo de fusión sobre lo ya dibujado, como manda la norma.
fn base_texture(scene: &Scene, plan: &Plan, scale: f64) -> Option<Texture> {
    let bbox = plan.base_bbox;
    let (width, height) = texture_size(&bbox, scale)?;
    let grid = (BASE_SAMPLES_PER_SIDE / width.min(height) as f64)
        .ceil()
        .clamp(2.0, 16.0) as usize;
    let dx = bbox.width() / width as f64;
    let dy = bbox.height() / height as f64;
    let row = |ty: usize| {
        let mut worker = Worker::default();
        let mut ranges = Vec::new();
        let mut jitter = Jitter::new(ty as u64);
        let mut out = Vec::with_capacity(width);
        for tx in 0..width {
            let mut sum = EMPTY;
            for iy in 0..grid {
                for ix in 0..grid {
                    let u = (ix as f64 + jitter.next()) / grid as f64;
                    let v = (iy as f64 + jitter.next()) / grid as f64;
                    let p = Point::new(
                        bbox.x0() + (tx as f64 + u) * dx,
                        bbox.y0() + (ty as f64 + v) * dy,
                    );
                    let mut canvas = [0.0f32; 4];
                    eval_base_point(scene, plan, p, &mut worker, &mut ranges, &mut canvas);
                    let texel = point_texel(premultiplied(canvas));
                    for ch in 0..8 {
                        sum[ch] += texel[ch];
                    }
                }
            }
            let inv = 1.0 / (grid * grid) as f32;
            out.push(sum.map(|c| c * inv));
        }
        out
    };
    let rows = if height >= PARALLEL_ROWS / 4 {
        pool::parallel_map(height, row)
    } else {
        (0..height).map(row).collect()
    };
    Some(Texture::new(&bbox, rows))
}

/// Generador fijo de desplazamientos dentro de cada submuestra (SplitMix64).
struct Jitter(u64);

impl Jitter {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1234_5678)
    }

    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

/// Dibuja un nivel de la cadena aplicando la plantilla a la textura del
/// nivel inferior.
fn group_texture(plan: &Plan, scale: f64, below: &Texture) -> Option<Texture> {
    let bbox = plan.base_bbox;
    let (width, height) = texture_size(&bbox, scale)?;
    let grid_to_node = Matrix::new(
        bbox.width() / width as f64,
        0.0,
        0.0,
        bbox.height() / height as f64,
        bbox.x0(),
        bbox.y0(),
    );
    let placements = template_placements(plan, below, grid_to_node);
    let pass = Pass {
        width,
        height,
        grid_to_node,
        clip: None,
        placements: &placements,
        masks: &plan.masks,
    };
    Some(pass.texture(&bbox))
}

fn template_placements<'a>(
    plan: &Plan,
    texture: &'a Texture,
    grid_to_node: Matrix,
) -> Vec<Placement<'a>> {
    plan.template
        .iter()
        .filter(|op| op.state.alpha > 0.0)
        .map(|op| Placement {
            texture,
            grid_to_texel: grid_to_node.then(op.inv).then(texture.to_texel),
            alpha: op.state.alpha.clamp(0.0, 1.0),
            mask: op.state.mask,
            blend: op.state.blend,
        })
        .collect()
}

/// Operaciones de la raíz y los píxeles que pueden tocar.
struct RootOps<'a> {
    ops: &'a [RootOp],
    cols: Range<usize>,
    rows: Range<usize>,
}

impl<'a> RootOps<'a> {
    fn new(view: &View, plan: &Plan, ops: &'a [RootOp]) -> Self {
        let none = Self {
            ops,
            cols: 0..0,
            rows: 0..0,
        };
        if ops.is_empty() {
            return none;
        }
        let full = Rect::new(0.0, 0.0, f64::from(view.width), f64::from(view.height));
        let device = match (root_bounds(ops), plan.device_to_root.invert()) {
            (Some(rect), Some(to_device)) => rect.transform_bbox(&to_device),
            _ => full,
        };
        let Some(device) = device.intersect(&full) else {
            return none;
        };
        let cols =
            device.x0().floor() as usize..(device.x1().ceil() as usize).min(view.width as usize);
        let rows =
            device.y0().floor() as usize..(device.y1().ceil() as usize).min(view.height as usize);
        Self { ops, cols, rows }
    }

    /// Compone las operaciones sobre `canvas` (color recto) en el centro del píxel.
    #[inline]
    fn paint(
        &self,
        ctx: &EvalCtx<'_>,
        col: usize,
        row: usize,
        canvas: &mut Sample,
        worker: &mut RootWorker,
    ) {
        if !self.rows.contains(&row) || !self.cols.contains(&col) {
            return;
        }
        let centre = Point::new(col as f64 + 0.5, row as f64 + 0.5);
        let run = RunState {
            origin: ctx.plan.device_to_root.apply(centre),
            dir: Point::new(1.0, 0.0),
            t: 0.0,
        };
        for op in self.ops {
            eval_root_op(op, run, canvas, ctx, &mut worker.worker, &mut worker.ranges);
        }
    }
}

#[derive(Default)]
struct RootWorker {
    worker: Worker,
    ranges: Vec<Range<usize>>,
}

fn root_bounds(ops: &[RootOp]) -> Option<Rect> {
    let mut union: Option<Rect> = None;
    for op in ops {
        let rect = match &op.kind {
            RootKind::Glyphs { bbox, .. } => (*bbox)?,
            RootKind::Fill { fast, inv, .. } => fast.bounds()?.transform_bbox(&inv.invert()?),
            RootKind::Stroke { shape, inv, .. } => shape.bounds()?.transform_bbox(&inv.invert()?),
            RootKind::Shade { eval } => eval.bbox?.transform_bbox(&eval.to_shade.invert()?),
        };
        union = Some(union.map_or(rect, |u| u.union(&rect)));
    }
    union
}

/// Lleva un color premultiplicado a recto.
#[inline]
fn straight(premul: Sample) -> Sample {
    let a = premul[3].clamp(0.0, 1.0);
    if a <= 0.0 {
        return [0.0; 4];
    }
    [premul[0] / a, premul[1] / a, premul[2] / a, a].map(|c| c.clamp(0.0, 1.0))
}

/// Dibuja la página directamente a RGB sobre fondo blanco: las operaciones de
/// la raíz anteriores, la cadena encima (media de cada píxel) y después las
/// posteriores, evaluadas en el centro del píxel sobre lo ya compuesto.
fn page_rgb(
    ctx: &EvalCtx<'_>,
    pass: &Pass<'_>,
    before: &RootOps<'_>,
    after: &RootOps<'_>,
) -> Vec<u8> {
    let width = pass.width;
    let rows = pool::parallel_map(pass.height, |row| {
        let mut line = vec![EMPTY; width];
        pass.compose(row as f64 + 0.5, &mut line);
        let mut worker = RootWorker::default();
        let mut rgb = Vec::with_capacity(width * 3);
        for (col, texel) in line.iter().enumerate() {
            let mut back = [0.0f32; 4];
            before.paint(ctx, col, row, &mut back, &mut worker);
            let mut canvas = premultiplied(back);
            over(
                &mut canvas,
                [texel[0], texel[1], texel[2], texel[3]],
                Blend::Normal,
            );
            let mut canvas = straight(canvas);
            after.paint(ctx, col, row, &mut canvas, &mut worker);
            let alpha = canvas[3].clamp(0.0, 1.0);
            for &channel in &canvas[..3] {
                let value = channel.clamp(0.0, 1.0) * alpha + (1.0 - alpha);
                rgb.push((value.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
        rgb
    });
    rows.concat()
}

/// Indica si la cadena encaja en las texturas: la plantilla no recorta (el
/// estimador puntual tampoco lo admite) y hay al menos un nivel.
fn supported(plan: &Plan) -> bool {
    let unclipped = plan.template.iter().all(|op| op.state.clips.is_empty());
    unclipped && plan.template_count > 0
}

/// Construye las texturas del nodo base hacia arriba; `None` si no caben.
fn build_levels(scene: &Scene, plan: &Plan, timings: &mut Timings) -> Option<Texture> {
    let (top_scale, child_scale) = projected_scales(plan)?;
    let levels = plan.template_count;
    let level_scale = |level: usize| top_scale * child_scale.powi((levels + 1 - level) as i32);
    let start = Instant::now();
    let mut texture = base_texture(scene, plan, level_scale(1))?;
    let base_done = Instant::now();
    for level in 2..=levels {
        texture = group_texture(plan, level_scale(level), &texture)?;
    }
    timings.leaf_ms = ms(base_done - start);
    timings.levels_ms = ms(base_done.elapsed());
    Some(texture)
}

fn ms(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Dibuja la página con la caché de texturas; `None` si la cadena no encaja y
/// hay que usar el estimador puntual.
pub(super) fn render_timed(
    scene: &Scene,
    view: &View,
    plan: &Plan,
) -> Option<Result<(Image, Timings), Error>> {
    if !supported(plan) {
        return None;
    }
    let start = Instant::now();
    let mut timings = Timings::default();
    let top = build_levels(scene, plan, &mut timings)?;
    let page_start = Instant::now();
    let before = RootOps::new(view, plan, &plan.root_before);
    let after = RootOps::new(view, plan, &plan.root_after);
    let ctx = EvalCtx {
        scene,
        plan,
        width: view.width as usize,
        prune: false,
        batches: &[],
    };
    let placements = template_placements(plan, &top, plan.top_inv);
    let pass = Pass {
        width: view.width as usize,
        height: view.height as usize,
        grid_to_node: plan.top_inv,
        clip: Some((plan.base_bbox, plan.top_inv.determinant().abs().sqrt())),
        placements: &placements,
        masks: &plan.masks,
    };
    let rgb = page_rgb(&ctx, &pass, &before, &after);
    timings.page_ms = ms(page_start.elapsed());
    timings.draw_ms = ms(start.elapsed());
    Some(Image::new(view.width, view.height, rgb).map(|image| (image, timings)))
}
