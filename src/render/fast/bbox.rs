//! Cajas en píxeles de cada operación, calculadas en paralelo.

use super::canvas::pixel_box;
use super::clip::{CLIP_EMPTY, CLIP_NONE};
use super::flatten::Region;
use super::glyphs::GlyphBBoxes;
use super::plan::Context;
use super::plan::{Plan, Step, intersect_bounds, op_state};
use super::tiny::invertible;
use crate::content::parallel::RunBoxes;
use crate::geom::Rect;
use crate::pool;
use crate::scene::{GlyphRun, Op, Paint, PathData, PathId, PathRef, Scene, StrokeStyle};
use crate::shading::ShadingKind;
use crate::view::View;

fn empty() -> Region {
    Region {
        x0: 0,
        y0: 0,
        x1: 0,
        y1: 0,
    }
}

fn clip_bounds(plan: &Plan, clip_id: u32) -> Result<Option<Rect>, ()> {
    if clip_id == CLIP_EMPTY {
        return Err(());
    }
    if clip_id == CLIP_NONE {
        return Ok(None);
    }
    match plan.clip_links.get(clip_id as usize) {
        Some(link) => Ok(Some(link.bounds)),
        None => Err(()),
    }
}

fn finalize(rect: Rect, ctx: &Context, clip: Option<Rect>, width: u32, height: u32) -> Region {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return empty();
    }
    let bounds = intersect_bounds(Some(rect), ctx.bounds);
    let bounds = intersect_bounds(bounds, clip);
    match bounds {
        Some(r) if r.width() > 0.0 && r.height() > 0.0 => pixel_box(r, width, height),
        _ => empty(),
    }
}

/// Un trazo de ancho cero dibuja un píxel de dispositivo: la caja de una línea
/// horizontal o vertical no puede quedar vacía, y las uniones sobresalen.
fn hairline_pad(rect: Rect, style: &StrokeStyle) -> Rect {
    if style.width != 0.0 {
        return rect;
    }
    let miter = if style.miter_limit.is_finite() {
        style.miter_limit.abs().clamp(2.0, 1e4)
    } else {
        1e4
    };
    let pad = 1.0 + 0.5 * miter;
    Rect::new(
        rect.x0() - pad,
        rect.y0() - pad,
        rect.x1() + pad,
        rect.y1() + pad,
    )
}

fn lookup_path<'a>(
    scene: &'a Scene,
    path: PathId,
    path_override: Option<(PathId, &'a PathData)>,
) -> Option<PathRef<'a>> {
    if let Some((pid, data)) = path_override
        && pid == path
    {
        return Some(data.path_ref());
    }
    scene.paths.get(path)
}

/// Caja en unidades de texto de lo que pinta una serie; `None` sin tinta.
fn run_union(glyph_bbox: &GlyphBBoxes, scene: &Scene, glyph_run: &GlyphRun) -> Option<Rect> {
    let dense = glyph_bbox.dense();
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    for gi in glyph_run.glyphs.start..glyph_run.glyphs.end {
        let Some(item) = scene.glyphs.get(gi as usize) else {
            continue;
        };
        let bbox = match dense {
            Some(d) if (item.glyph.0 as usize) < d.len() => d[item.glyph.0 as usize],
            _ => glyph_bbox.get(item.glyph),
        };
        let Some(bbox) = bbox else {
            continue;
        };
        any = true;
        let x = f64::from(item.x);
        min_x = min_x.min(x + bbox.x0());
        max_x = max_x.max(x + bbox.x1());
        min_y = min_y.min(bbox.y0());
        max_y = max_y.max(bbox.y1());
    }
    any.then(|| Rect::new(min_x, min_y, max_x, max_y))
}

/// Caja en píxeles de una serie a partir de su caja en unidades de texto.
fn run_box(
    union: Option<Rect>,
    glyph_run: &GlyphRun,
    ctx: &Context,
    clip: Option<Rect>,
    width: u32,
    height: u32,
) -> Region {
    let Some(union) = union else {
        return empty();
    };
    let rect = union.transform_bbox(&glyph_run.to_node.then(ctx.node_to_device));
    finalize(rect, ctx, clip, width, height)
}

/// Cajas de las series de un bloque, para que las calcule el hilo que lo
/// interpreta y no quien lo entrega en orden.
impl RunBoxes for GlyphBBoxes {
    fn run_boxes(&self, scene: &Scene) -> Vec<Option<Rect>> {
        let runs = scene.runs.iter();
        runs.map(|run| run_union(self, scene, run)).collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn op_box(
    glyph_bbox: &GlyphBBoxes,
    scene: &Scene,
    op: &Op,
    ctx: &Context,
    clip: Option<Rect>,
    width: u32,
    height: u32,
    path_override: Option<(PathId, &PathData)>,
) -> Region {
    match *op {
        Op::Fill { path, to_node, .. } => {
            let to_mat = scene.matrices[to_node.index()];
            if !invertible(&to_mat) {
                return empty();
            }
            let Some(data) = lookup_path(scene, path, path_override) else {
                return empty();
            };
            let Some(rect) = data.bbox() else {
                return empty();
            };
            let m = to_mat.then(ctx.node_to_device);
            finalize(rect.transform_bbox(&m), ctx, clip, width, height)
        }
        Op::Stroke {
            path,
            to_node,
            style,
            ..
        } => {
            let to_mat = scene.matrices[to_node.index()];
            if !invertible(&to_mat) {
                return empty();
            }
            let Some(data) = lookup_path(scene, path, path_override) else {
                return empty();
            };
            let Some(rect) = data.bbox() else {
                return empty();
            };
            let Some(style) = scene.strokes.get(style.index()) else {
                return empty();
            };
            let margin = style.width.abs() * (style.miter_limit.abs().max(2.0) + 1.0);
            let expanded = Rect::new(
                rect.x0() - margin,
                rect.y0() - margin,
                rect.x1() + margin,
                rect.y1() + margin,
            );
            let m = to_mat.then(ctx.node_to_device);
            let device = expanded.transform_bbox(&m);
            finalize(hairline_pad(device, style), ctx, clip, width, height)
        }
        Op::Shade {
            shading, to_node, ..
        } => {
            let to_mat = scene.matrices[to_node.index()];
            if !invertible(&to_mat) {
                return empty();
            }
            let Some(shade) = scene.shadings.get(shading.index()) else {
                return empty();
            };
            let local = if let Some(bbox) = shade.bbox {
                Some(bbox)
            } else if let ShadingKind::LatticeMesh { vertices, .. } = &shade.kind {
                vertices.bounds()
            } else {
                None
            };
            let m = to_mat.then(ctx.node_to_device);
            let Some(local) = local else {
                let full_rect = Rect::new(0.0, 0.0, width as f64, height as f64);
                return finalize(full_rect, ctx, clip, width, height);
            };
            finalize(local.transform_bbox(&m), ctx, clip, width, height)
        }
        Op::Image { image, to_node, .. } => {
            let to_mat = scene.matrices[to_node.index()];
            if !invertible(&to_mat) {
                return empty();
            }
            let Some(img) = scene.images.get(image.index()) else {
                return empty();
            };
            if img.width == 0 || img.height == 0 {
                return empty();
            }
            let unit = Rect::new(0.0, 0.0, 1.0, 1.0);
            let m = to_mat.then(ctx.node_to_device);
            finalize(unit.transform_bbox(&m), ctx, clip, width, height)
        }
        Op::Glyphs { run, .. } => {
            let Some(glyph_run) = scene.runs.get(run.index()) else {
                return empty();
            };
            if glyph_run.glyphs.start >= glyph_run.glyphs.end {
                return empty();
            }
            if !invertible(&glyph_run.to_node) {
                return empty();
            }
            let union = run_union(glyph_bbox, scene, glyph_run);
            run_box(union, glyph_run, ctx, clip, width, height)
        }
        Op::Child { .. } => empty(),
    }
}

fn step_box(plan: &Plan, scene: &Scene, view: &View, index: usize) -> Region {
    if plan.stroke_fast.contains_key(&(index as u32)) {
        return Region {
            x0: 0,
            y0: 0,
            x1: view.width as i32,
            y1: view.height as i32,
        };
    }
    let Step::Draw { op, ctx, clip } = plan.steps[index] else {
        return empty();
    };
    let context = &plan.contexts[ctx as usize];
    let _ = op_state(&op);
    let _ = matches!(&scene.paints.first(), Some(Paint::Rgb(_)));
    let clip_rect = match clip_bounds(plan, clip) {
        Ok(r) => r,
        Err(()) => return empty(),
    };
    op_box(
        &plan.glyph_bbox,
        scene,
        &op,
        context,
        clip_rect,
        view.width,
        view.height,
        None,
    )
}

/// Caja de una operación suelta en el nodo raíz, como en `try_prepare`.
pub(super) fn simple_op_box(
    glyph_bbox: &GlyphBBoxes,
    scene: &Scene,
    op: &Op,
    view: &View,
    path_override: Option<(PathId, &PathData)>,
    run_boxes: &[Option<Rect>],
) -> Region {
    let ctx = Context {
        node_to_device: view.page_to_pixel,
        in_cell: false,
        depth: 0,
        bounds: None,
    };
    if let Op::Glyphs { run, .. } = *op
        && let Some(&union) = run_boxes.get(run.index())
        && let Some(glyph_run) = scene.runs.get(run.index())
        && invertible(&glyph_run.to_node)
    {
        return run_box(union, glyph_run, &ctx, None, view.width, view.height);
    }
    op_box(
        glyph_bbox,
        scene,
        op,
        &ctx,
        None,
        view.width,
        view.height,
        path_override,
    )
}

/// Calcula en paralelo la caja de píxeles de cada paso.
pub(super) fn compute_boxes(plan: &Plan, scene: &Scene, view: &View) -> Vec<Region> {
    if plan.steps.is_empty() {
        return Vec::new();
    }
    // Pocos pasos: repartirlos cuesta más que calcularlos, y despertar hilos
    // puede tardar milisegundos.
    if plan.steps.len() <= PARALLEL_BOX_STEPS {
        return (0..plan.steps.len())
            .map(|i| step_box(plan, scene, view, i))
            .collect();
    }
    pool::parallel_map(plan.steps.len(), |i| step_box(plan, scene, view, i))
}

/// Pasos a partir de los cuales las cajas se calculan en paralelo.
const PARALLEL_BOX_STEPS: usize = 2_000;

fn pack_region(r: Region) -> [u16; 4] {
    [
        r.x0.clamp(0, i32::from(u16::MAX)) as u16,
        r.y0.clamp(0, i32::from(u16::MAX)) as u16,
        r.x1.clamp(0, i32::from(u16::MAX)) as u16,
        r.y1.clamp(0, i32::from(u16::MAX)) as u16,
    ]
}

/// Como `compute_simple_boxes`, pero con cada caja empaquetada en cuatro u16.
pub(super) fn compute_simple_boxes_compact(
    scene: &Scene,
    glyph_bbox: &GlyphBBoxes,
    view: &View,
) -> Vec<[u16; 4]> {
    let ops = &scene.nodes[scene.root.index()].ops;
    if ops.is_empty() {
        return Vec::new();
    }
    let ctx = Context {
        node_to_device: view.page_to_pixel,
        in_cell: false,
        depth: 0,
        bounds: None,
    };
    pool::parallel_map(ops.len(), |i| {
        pack_region(op_box(
            glyph_bbox,
            scene,
            &ops[i],
            &ctx,
            None,
            view.width,
            view.height,
            None,
        ))
    })
}
