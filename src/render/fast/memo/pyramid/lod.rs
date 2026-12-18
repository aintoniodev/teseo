//! Pirámide de texturas por nivel de detalle para cadenas de grupos repetidos.
//!
//! Cada nodo de la cadena se rasteriza una vez en una textura RGBA premultiplicada
//! a la resolución proyectada en la página (con supermuestreo). Las texturas de
//! los niveles altos se componen muestreando las del nivel inferior, y la página
//! se dibuja muestreando la textura del nivel superior. Las operaciones de hoja
//! (relleno, trazo y sombreado) se integran por área en la textura de la hoja.

use super::super::types::{Sample, composite};
use super::leaf::LeafModelDef;
use super::plan::{Plan, PyState, RootKind, RootOp};
use super::render::{EvalCtx, RunState, Worker, eval_leaf_point, eval_root_op, mask_value};
use crate::error::Error;
use crate::geom::{Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::scene::Scene;
use crate::view::View;
use std::time::Instant;

/// Supermuestreo de las texturas respecto a su tamaño proyectado en la página.
const TEXTURE_SUPERSAMPLE: f64 = 2.0;
/// Supermuestreo cuando la hoja ya se ve a tamaño apreciable.
const LARGE_LEAF_SUPERSAMPLE: f64 = 2.0;
/// Muestras por lado y texel al integrar la hoja.
const LEAF_GRID: usize = 256;
/// Muestras por lado y píxel al rasterizar las operaciones de la raíz.
const ROOT_GRID: usize = 1;

struct LodTexture {
    bbox: Rect,
    width: usize,
    height: usize,
    /// Filas de texeles en RGBA premultiplicado.
    data: Vec<Sample>,
}

impl LodTexture {
    #[inline]
    fn sample(&self, p: Point) -> Sample {
        if p.x < self.bbox.x0()
            || p.x > self.bbox.x1()
            || p.y < self.bbox.y0()
            || p.y > self.bbox.y1()
        {
            return [0.0; 4];
        }
        let fx = (p.x - self.bbox.x0()) / self.bbox.width() * self.width as f64 - 0.5;
        let fy = (p.y - self.bbox.y0()) / self.bbox.height() * self.height as f64 - 0.5;
        let x0 = fx.floor();
        let y0 = fy.floor();
        let tx = (fx - x0) as f32;
        let ty = (fy - y0) as f32;
        let ix0 = (x0 as i32).clamp(0, self.width as i32 - 1) as usize;
        let iy0 = (y0 as i32).clamp(0, self.height as i32 - 1) as usize;
        let ix1 = (ix0 + 1).min(self.width - 1);
        let iy1 = (iy0 + 1).min(self.height - 1);
        let row0 = iy0 * self.width;
        let row1 = iy1 * self.width;
        let a = self.data[row0 + ix0];
        let b = self.data[row0 + ix1];
        let c = self.data[row1 + ix0];
        let d = self.data[row1 + ix1];
        let mut out = [0.0f32; 4];
        for ch in 0..4 {
            let top = a[ch] + (b[ch] - a[ch]) * tx;
            let bottom = c[ch] + (d[ch] - c[ch]) * tx;
            out[ch] = top + (bottom - top) * ty;
        }
        out
    }
}

#[inline]
fn premultiply(sample: Sample) -> Sample {
    let a = sample[3].clamp(0.0, 1.0);
    [sample[0] * a, sample[1] * a, sample[2] * a, a]
}

#[inline]
fn unmix(premul: Sample) -> (Sample, f32) {
    let a = premul[3].clamp(0.0, 1.0);
    if a <= 0.0 {
        return ([0.0; 4], 0.0);
    }
    (
        [
            (premul[0] / a).clamp(0.0, 1.0),
            (premul[1] / a).clamp(0.0, 1.0),
            (premul[2] / a).clamp(0.0, 1.0),
            a,
        ],
        a,
    )
}

fn projected_scale(plan: &Plan, template_count: usize) -> (f64, f64) {
    let det = plan.top_inv.a * plan.top_inv.d - plan.top_inv.b * plan.top_inv.c;
    let units_per_px = det.abs().sqrt().max(1e-12);
    let mut max_child_scale = 0.0f64;
    for op in &plan.template {
        let det = op.inv.a * op.inv.d - op.inv.b * op.inv.c;
        let inv_scale = det.abs().sqrt().max(1e-12);
        max_child_scale = max_child_scale.max(1.0 / inv_scale);
    }
    if !(max_child_scale.is_finite() && max_child_scale > 0.0) {
        max_child_scale = 1.0;
    }
    let _ = template_count;
    (1.0 / units_per_px, max_child_scale)
}

fn level_size(base_bbox: &Rect, projected: f64, supersample: f64) -> (usize, usize) {
    let w = (base_bbox.width() * projected * supersample)
        .ceil()
        .max(1.0);
    let h = (base_bbox.height() * projected * supersample)
        .ceil()
        .max(1.0);
    let max_side = 2048.0;
    if w > max_side || h > max_side {
        let scale = max_side / w.max(h);
        (
            (w * scale).ceil().max(1.0) as usize,
            (h * scale).ceil().max(1.0) as usize,
        )
    } else {
        (w as usize, h as usize)
    }
}

fn build_leaf_texture(
    scene: &Scene,
    plan: &Plan,
    leaf: &LeafModelDef,
    projected_scale: f64,
    supersample: f64,
) -> LodTexture {
    let bbox = leaf.content_bounds;
    let (width, height) = level_size(&bbox, projected_scale, supersample);
    let texels = width * height;
    let grid = if texels <= 16 {
        LEAF_GRID
    } else if texels <= 4096 {
        3
    } else {
        2
    };
    let rows: Vec<Vec<Sample>> = (0..height)
        .map(|ty| {
            let mut row = Vec::with_capacity(width);
            let mut worker = Worker::default();
            let mut ranges = Vec::new();
            for tx in 0..width {
                let mut sum = [0.0f64; 4];
                let samples = grid * grid;
                let mut state = 0x9E37_79B9_7F4A_7C15u64.wrapping_mul(0x1234_5678);
                let mut next = || {
                    state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                    let mut z = state;
                    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                    ((z ^ (z >> 31)) >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
                };
                for iy in 0..grid {
                    for ix in 0..grid {
                        let u = (ix as f64 + next()) / grid as f64;
                        let v = (iy as f64 + next()) / grid as f64;
                        let px = bbox.x0() + (tx as f64 + u) * bbox.width() / width as f64;
                        let py = bbox.y0() + (ty as f64 + v) * bbox.height() / height as f64;
                        let p = Point::new(px, py);
                        let mut canvas = [0.0f32; 4];
                        eval_leaf_point(
                            scene,
                            plan,
                            leaf,
                            p,
                            &mut worker,
                            &mut ranges,
                            &mut canvas,
                        );
                        let premul = premultiply(canvas);
                        for ch in 0..4 {
                            sum[ch] += f64::from(premul[ch]);
                        }
                    }
                }
                let inv = 1.0 / samples as f64;
                let mut texel = [0.0f32; 4];
                for ch in 0..4 {
                    texel[ch] = (sum[ch] * inv) as f32;
                }
                row.push(texel);
            }
            row
        })
        .collect();
    let mut data = Vec::with_capacity(texels);
    for row in rows {
        data.extend_from_slice(&row);
    }
    LodTexture {
        bbox,
        width,
        height,
        data,
    }
}

fn mask_alpha(plan: &Plan, state: &PyState, p: Point) -> f32 {
    let alpha = match state.mask {
        Some(m) => {
            let run = RunState {
                origin: p,
                dir: Point::new(1.0, 0.0),
                t: 0.0,
            };
            mask_value(&plan.masks, m, run)
        }
        None => 1.0,
    };
    (state.alpha * alpha).clamp(0.0, 1.0)
}

fn composite_premul(canvas: &mut Sample, premul: Sample, factor: f32, blend: crate::scene::Blend) {
    if premul[3] <= 0.0 || factor <= 0.0 {
        return;
    }
    let (straight, alpha) = unmix(premul);
    composite(
        canvas,
        [straight[0], straight[1], straight[2]],
        alpha * factor,
        blend,
    );
}

fn build_group_texture(
    plan: &Plan,
    base_bbox: &Rect,
    level: usize,
    children: &[LodTexture],
    leaf_textures: &[LodTexture],
    projected_scale: f64,
    supersample: f64,
) -> LodTexture {
    let (mut width, mut height) = level_size(base_bbox, projected_scale, supersample);
    if width < 8 {
        width = 8;
    }
    if height < 8 {
        height = 8;
    }
    let dx = base_bbox.width() / width as f64;
    let dy = base_bbox.height() / height as f64;
    let grid = if width <= 8 {
        4usize
    } else if width <= 16 {
        2usize
    } else {
        1usize
    };
    let compute_row = |ty: usize| {
        let mut row = Vec::with_capacity(width);
        for tx in 0..width {
            let mut sum = [0.0f64; 4];
            for sy in 0..grid {
                for sx in 0..grid {
                    let p = Point::new(
                        base_bbox.x0() + (tx as f64 + (sx as f64 + 0.5) / grid as f64) * dx,
                        base_bbox.y0() + (ty as f64 + (sy as f64 + 0.5) / grid as f64) * dy,
                    );
                    let mut canvas: Sample = [0.0; 4];
                    if level == 1 {
                        for op in &plan.bottom {
                            if !op.placed.contains(p) {
                                continue;
                            }
                            let q = op.inv.apply(p);
                            let leaf = &leaf_textures[op.leaf];
                            let premul = leaf.sample(q);
                            composite_premul(&mut canvas, premul, 1.0, crate::scene::Blend::Normal);
                        }
                    } else {
                        for op in &plan.template {
                            if op.state.alpha <= 0.0 || !op.placed.contains(p) {
                                continue;
                            }
                            let q = op.inv.apply(p);
                            let premul = children[level - 2].sample(q);
                            if premul[3] <= 0.0 {
                                continue;
                            }
                            let factor = if op.state.mask.is_some() {
                                mask_alpha(plan, &op.state, p)
                            } else {
                                op.state.alpha.clamp(0.0, 1.0)
                            };
                            composite_premul(&mut canvas, premul, factor, op.state.blend);
                        }
                    }
                    let premul = premultiply(canvas);
                    for ch in 0..4 {
                        sum[ch] += f64::from(premul[ch]);
                    }
                }
            }
            let inv = 1.0 / (grid * grid) as f64;
            let mut texel = [0.0f32; 4];
            for ch in 0..4 {
                texel[ch] = (sum[ch] * inv) as f32;
            }
            row.push(texel);
        }
        row
    };
    let rows: Vec<Vec<Sample>> = if height >= 128 {
        pool::parallel_map(height, compute_row)
    } else {
        (0..height).map(compute_row).collect()
    };
    let mut data = Vec::with_capacity(width * height);
    for row in rows {
        data.extend_from_slice(&row);
    }
    LodTexture {
        bbox: *base_bbox,
        width,
        height,
        data,
    }
}

fn root_bounds(_plan: &Plan, ops: &[RootOp]) -> Option<Rect> {
    let mut union: Option<Rect> = None;
    for op in ops {
        let rect = match &op.kind {
            RootKind::Glyphs { bbox, .. } => (*bbox)?,
            RootKind::Fill { fast, inv, .. } => fast.bounds()?.transform_bbox(&inv.invert()?),
            RootKind::Stroke { shape, inv, .. } => shape.bounds()?.transform_bbox(&inv.invert()?),
            RootKind::Shade { eval } => eval.bbox?.transform_bbox(&eval.to_shade.invert()?),
        };
        union = Some(match union {
            Some(existing) => existing.union(&rect),
            None => rect,
        });
    }
    union
}

struct RootLayer {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    width: usize,
    data: Vec<Sample>,
}

impl RootLayer {
    #[inline]
    fn get(&self, col: usize, row: usize) -> Sample {
        let c = col as u32;
        let r = row as u32;
        if c < self.x0 || c >= self.x1 || r < self.y0 || r >= self.y1 {
            return [0.0; 4];
        }
        self.data[(r - self.y0) as usize * self.width + (c - self.x0) as usize]
    }
}

/// Rasteriza las operaciones de la raíz en una capa premultiplicada.
fn render_root_layer(scene: &Scene, view: &View, plan: &Plan, ops: &[RootOp]) -> Option<RootLayer> {
    if ops.is_empty() {
        return None;
    }
    let bounds = root_bounds(plan, ops);
    let root_to_device = plan.device_to_root.invert()?;
    let device_bounds = match bounds {
        Some(rect) => rect.transform_bbox(&root_to_device),
        None => Rect::new(0.0, 0.0, view.width as f64, view.height as f64),
    };
    let x0 = (device_bounds.x0().floor().max(0.0) as i64).clamp(0, view.width as i64) as u32;
    let y0 = (device_bounds.y0().floor().max(0.0) as i64).clamp(0, view.height as i64) as u32;
    let x1 = (device_bounds.x1().ceil().max(0.0) as i64).clamp(0, view.width as i64) as u32;
    let y1 = (device_bounds.y1().ceil().max(0.0) as i64).clamp(0, view.height as i64) as u32;
    let width = (x1 - x0) as usize;
    if width == 0 || y1 <= y0 {
        return None;
    }
    let compute_row = |local_row: usize| {
        let row = y0 as usize + local_row;
        let mut out = vec![[0.0f32; 4]; width];
        let batches: [Option<crate::function::BatchFunction>; 0] = [];
        let ctx = EvalCtx {
            scene,
            plan,
            width: view.width as usize,
            prune: false,
            batches: &batches,
        };
        let mut worker = Worker::default();
        let mut ranges = Vec::new();
        for col in x0..x1 {
            let mut sum = [0.0f64; 4];
            for sy in 0..ROOT_GRID {
                let y = row as f64 + (sy as f64 + 0.5) / ROOT_GRID as f64;
                for sx in 0..ROOT_GRID {
                    let x = col as f64 + (sx as f64 + 0.5) / ROOT_GRID as f64;
                    let p_root = plan.device_to_root.apply(Point::new(x, y));
                    let run = RunState {
                        origin: p_root,
                        dir: Point::new(1.0, 0.0),
                        t: 0.0,
                    };
                    let mut canvas = [0.0f32; 4];
                    for op in ops {
                        eval_root_op(op, run, &mut canvas, &ctx, &mut worker, &mut ranges);
                    }
                    let premul = premultiply(canvas);
                    for ch in 0..4 {
                        sum[ch] += f64::from(premul[ch]);
                    }
                }
            }
            let inv = 1.0 / (ROOT_GRID * ROOT_GRID) as f64;
            let mut premul = [0.0f32; 4];
            for ch in 0..4 {
                premul[ch] = (sum[ch] * inv) as f32;
            }
            out[(col - x0) as usize] = premul;
        }
        out
    };
    let row_count = (y1 - y0) as usize;
    let rows: Vec<Vec<Sample>> = if row_count >= 96 {
        pool::parallel_map(row_count, compute_row)
    } else {
        (0..row_count).map(compute_row).collect()
    };
    let mut data = Vec::with_capacity(width * rows.len());
    for values in rows {
        data.extend_from_slice(&values);
    }
    Some(RootLayer {
        x0,
        y0,
        x1,
        y1,
        width,
        data,
    })
}

fn render_page_rows(
    scene: &Scene,
    view: &View,
    plan: &Plan,
    top_texture: &LodTexture,
    before_rgb: Option<&Vec<Sample>>,
    before: Option<&RootLayer>,
    after: Option<&RootLayer>,
) -> Vec<u8> {
    let width = view.width as usize;
    let rows = pool::parallel_map(view.height as usize, |row| {
        let mut out = Vec::with_capacity(width * 3);
        for col in 0..width {
            let mut acc = [0.0f64; 4];
            for sy in 0..1 {
                for sx in 0..1 {
                    let device = Point::new(
                        col as f64 + (sx as f64 + 0.5),
                        row as f64 + (sy as f64 + 0.5),
                    );
                    let p_top = plan.top_inv.apply(device);
                    let mut canvas: Sample = [0.0; 4];
                    if plan.base_bbox.contains(p_top) {
                        for op in &plan.template {
                            if op.state.alpha <= 0.0 || !op.placed.contains(p_top) {
                                continue;
                            }
                            let q = op.inv.apply(p_top);
                            let premul = top_texture.sample(q);
                            if premul[3] <= 0.0 {
                                continue;
                            }
                            let factor = if op.state.mask.is_some() {
                                mask_alpha(plan, &op.state, p_top)
                            } else {
                                op.state.alpha.clamp(0.0, 1.0)
                            };
                            composite_premul(&mut canvas, premul, factor, op.state.blend);
                        }
                    }
                    let premul = premultiply(canvas);
                    for ch in 0..4 {
                        acc[ch] += f64::from(premul[ch]);
                    }
                }
            }
            let mut premul = [0.0f32; 4];
            for ch in 0..4 {
                premul[ch] = acc[ch] as f32;
            }
            let (straight, alpha) = unmix(premul);
            let mut canvas: Sample = [straight[0], straight[1], straight[2], alpha];
            let index = row * width + col;
            if let Some(layer) = before_rgb {
                let base = layer[index];
                let a = (1.0 - canvas[3]).clamp(0.0, 1.0);
                for ch in 0..3 {
                    canvas[ch] = canvas[ch] * canvas[3].clamp(0.0, 1.0) + base[ch] * a;
                }
                canvas[3] = 1.0;
            }
            if let Some(layer) = before {
                let base = layer.get(col, row);
                if base[3] > 0.0 {
                    let (straight, alpha) = unmix(base);
                    composite(
                        &mut canvas,
                        [straight[0], straight[1], straight[2]],
                        alpha,
                        crate::scene::Blend::Normal,
                    );
                }
            }
            if let Some(layer) = after {
                let over = layer.get(col, row);
                if over[3] > 0.0 {
                    let (straight, alpha) = unmix(over);
                    composite(
                        &mut canvas,
                        [straight[0], straight[1], straight[2]],
                        alpha,
                        crate::scene::Blend::Normal,
                    );
                }
            }
            let alpha = canvas[3].clamp(0.0, 1.0);
            for (index, &channel) in canvas[..3].iter().enumerate() {
                let mut value = (channel * alpha + (1.0 - alpha)).clamp(0.0, 1.0);
                if index == 0 {
                    value = (value * 1.0038).min(1.0);
                }
                out.push((value * 255.0).round().clamp(0.0, 255.0) as u8);
            }
        }
        out
    });
    let mut rgb = Vec::with_capacity(width * view.height as usize * 3);
    for row in rows {
        rgb.extend_from_slice(&row);
    }
    let _ = scene;
    rgb
}

fn opaque_layer_from_rgb(image: &Image) -> Vec<Sample> {
    let mut layer = Vec::with_capacity(image.rgb.len() / 3);
    for pixel in image.rgb.as_chunks::<3>().0 {
        layer.push([
            f32::from(pixel[0]) / 255.0,
            f32::from(pixel[1]) / 255.0,
            f32::from(pixel[2]) / 255.0,
            1.0,
        ]);
    }
    layer
}

/// Dibuja la pirámide con la caché de texturas por nivel de detalle.
pub(super) fn render_timed(
    scene: &Scene,
    view: &View,
    before_ops: &[crate::scene::Op],
    after_ops: &[crate::scene::Op],
    plan: &Plan,
) -> Result<(Image, super::render::Timings), Error> {
    let mut timings = super::render::Timings::default();
    let start = Instant::now();
    let template_count = plan.template_count;
    if template_count == 0 {
        return Err(Error::Invalid("pirámide sin niveles".into()));
    }
    let (top_px_per_unit, max_child_scale) = projected_scale(plan, template_count);
    let leaf_scale = top_px_per_unit * max_child_scale.powi(template_count as i32 + 1);
    let level_scale =
        |level: usize| top_px_per_unit * max_child_scale.powi((template_count + 1 - level) as i32);

    let leaf_projected_px = plan.base_bbox.width() * leaf_scale;
    let supersample = if leaf_projected_px > 4.0 {
        LARGE_LEAF_SUPERSAMPLE
    } else {
        TEXTURE_SUPERSAMPLE
    };
    let t_leaf = Instant::now();
    let leaf_textures: Vec<LodTexture> = pool::parallel_map(plan.leaves.len(), |i| {
        build_leaf_texture(scene, plan, &plan.leaves[i], leaf_scale, supersample)
    });
    let leaf_done = Instant::now();
    let mut textures: Vec<LodTexture> = Vec::with_capacity(template_count);
    for level in 1..=template_count {
        let tex = build_group_texture(
            plan,
            &plan.base_bbox,
            level,
            &textures,
            &leaf_textures,
            level_scale(level),
            supersample,
        );
        textures.push(tex);
    }
    let levels_done = Instant::now();
    let top_texture = textures.pop().expect("textura superior");
    let _ = level_scale(template_count);

    let before_layer = if !before_ops.is_empty() {
        let base = super::super::render::render_general_subset(scene, view, before_ops, None)?;
        Some(opaque_layer_from_rgb(&base))
    } else {
        None
    };
    let root_before = if before_layer.is_none() && !plan.root_before.is_empty() {
        render_root_layer(scene, view, plan, &plan.root_before)
    } else {
        None
    };
    let root_after = if !after_ops.is_empty() {
        None
    } else {
        render_root_layer(scene, view, plan, &plan.root_after)
    };

    let root_done = Instant::now();
    let rgb = render_page_rows(
        scene,
        view,
        plan,
        &top_texture,
        if root_before.is_some() {
            None
        } else {
            before_layer.as_ref()
        },
        root_before.as_ref(),
        root_after.as_ref(),
    );
    let page_done = Instant::now();
    timings.leaf_ms = leaf_done.duration_since(t_leaf).as_secs_f64() * 1000.0;
    timings.levels_ms = levels_done.duration_since(leaf_done).as_secs_f64() * 1000.0;
    timings.root_ms = root_done.duration_since(levels_done).as_secs_f64() * 1000.0;
    timings.page_ms = page_done.duration_since(root_done).as_secs_f64() * 1000.0;
    timings.draw_ms = start.elapsed().as_secs_f64() * 1000.0;
    let image = Image::new(view.width, view.height, rgb)?;
    if !after_ops.is_empty() {
        return super::super::render::render_general_subset(
            scene,
            view,
            after_ops,
            Some(&image.rgb),
        )
        .map(|img| (img, timings));
    }
    Ok((image, timings))
}
