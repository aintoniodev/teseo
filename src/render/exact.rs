//! Modo exacto: evalúa la página punto a punto sin aceleraciones.

pub mod geometry;
mod hairline;
mod knockout;

use crate::error::Error;
use crate::font;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::render::Options;
use crate::render::blend;
use crate::scene::{
    Blend, ClipId, FillRule, GlyphId, ImageId, Node, NodeId, Op, Paint, PaintId, PathId, RunId,
    Scene, ShadingId, StateId, StrokeId,
};
use crate::shading::ShadingKind;
use crate::view::View;
use geometry::{BoxIndex, FillShape, MeshShape, Run, Scratch, StrokeShape};
use hairline::{HairlineCache, HairlineKey};
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ops::Range;
use std::sync::Arc;

const MAX_DEPTH: usize = 300;
const DEVICE_BYTE_SCALE: f64 = 255.0;

/// Dibuja la escena en modo exacto.
pub fn render(scene: &Scene, view: &View, options: &Options) -> Result<Image, Error> {
    render_with_occlusion(scene, view, options, true)
}

fn render_with_occlusion(
    scene: &Scene,
    view: &View,
    options: &Options,
    occlusion: bool,
) -> Result<Image, Error> {
    render_internal(scene, view, options, occlusion, None)
}

#[cfg(test)]
fn render_with_tiling_choice(
    scene: &Scene,
    view: &View,
    options: &Options,
    tiling_choice: Option<bool>,
) -> Result<Image, Error> {
    render_internal(scene, view, options, true, tiling_choice)
}

fn render_internal(
    scene: &Scene,
    view: &View,
    options: &Options,
    occlusion: bool,
    tiling_choice: Option<bool>,
) -> Result<Image, Error> {
    let (samples, seed) = match options.mode {
        crate::render::Mode::Exact { samples, seed } => (samples, seed),
        crate::render::Mode::Fast => {
            return Err(Error::Invalid("render::exact necesita Mode::Exact".into()));
        }
    };
    if samples == 0 {
        return Err(Error::Invalid(
            "el número de muestras debe ser mayor que cero".into(),
        ));
    }
    scene.validate()?;
    if view.width == 0 || view.height == 0 {
        return Image::new(view.width, view.height, Vec::new());
    }
    let Some(page_to_pixel_inv) = view.page_to_pixel.invert() else {
        let total = (view.width as usize) * (view.height as usize) * 3;
        return Image::new(view.width, view.height, vec![255u8; total]);
    };
    let materialized = crate::render::fast::stream_image::materialize_exact(scene)?;
    let scene = materialized.as_ref().unwrap_or(scene);
    let prepared = prepare(scene)?;
    let settings = RowSettings {
        page_to_pixel: view.page_to_pixel,
        page_to_pixel_inv,
        width: view.width,
        samples,
        seed,
        occlusion,
        tiling_choice,
    };
    let rows = pool::parallel_map(view.height as usize, |row| {
        render_row(scene, &prepared, &settings, row as u32)
    });
    let mut rgb = Vec::with_capacity((view.width as usize) * (view.height as usize) * 3);
    for row in rows {
        rgb.extend_from_slice(&row?);
    }
    Image::new(view.width, view.height, rgb)
}

thread_local! {
    static WORKER: RefCell<Worker> = RefCell::new(Worker::default());
}

struct RowSettings {
    page_to_pixel: Matrix,
    page_to_pixel_inv: Matrix,
    width: u32,
    samples: u32,
    seed: u32,
    occlusion: bool,
    tiling_choice: Option<bool>,
}

fn render_row(
    scene: &Scene,
    prepared: &Prepared,
    settings: &RowSettings,
    row: u32,
) -> Result<Vec<u8>, Error> {
    let width = settings.width;
    let samples = settings.samples;
    let seed = settings.seed;
    let width_usize = width as usize;
    let mut sums = vec![0.0f64; width_usize * 3];
    let mut t_values = vec![0.0f64; width_usize];
    WORKER.with(|cell| {
        let mut worker = cell.borrow_mut();
        if worker.hairline_owner != prepared.id {
            worker.hairlines.clear();
            worker.hairline_owner = prepared.id;
        }
        let mut renderer = Renderer {
            scene,
            prepared,
            worker: &mut worker,
            occlusion: settings.occlusion,
            tiling_choice: settings.tiling_choice,
            page_to_pixel: settings.page_to_pixel,
        };
        for sample in 0..samples {
            let y;
            if samples == 1 {
                y = f64::from(row) + 0.5;
                for (col, t) in t_values.iter_mut().enumerate() {
                    *t = col as f64 + 0.5;
                }
            } else {
                let n = f64::from(samples);
                let s = f64::from(sample);
                let ry = hash_unit(hash_ry(row, seed));
                y = f64::from(row) + frac((s + 0.5) / n + ry);
                let radical = f64::from(sample.reverse_bits()) / 4_294_967_296.0;
                for (col, t) in t_values.iter_mut().enumerate() {
                    let rx = hash_unit(hash_rx(row, col as u32, seed));
                    *t = col as f64 + frac(radical + rx);
                }
            }
            let pixel_run = Run {
                origin: Point::new(0.0, y),
                dir: Point::new(1.0, 0.0),
                t: &t_values,
            };
            let page_run = pixel_run.transform(&settings.page_to_pixel_inv);
            renderer.render_root(&page_run, &mut sums)?;
        }
        Ok::<(), Error>(())
    })?;
    let mut row_bytes = Vec::with_capacity(width_usize * 3);
    let n = f64::from(samples);
    for value in sums {
        let avg = value / n;
        let rounded = avg.round().clamp(0.0, 255.0) as u8;
        row_bytes.push(rounded);
    }
    Ok(row_bytes)
}

fn frac(x: f64) -> f64 {
    x - x.floor()
}

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn hash_unit(h: u64) -> f64 {
    (h >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
}

fn hash_ry(row: u32, seed: u32) -> u64 {
    let key = u64::from(seed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(row).wrapping_mul(0xD1B5_4A32_D192_ED03))
        .wrapping_add(0x243F_6A88_85A3_08D3);
    mix64(key)
}

fn hash_rx(row: u32, col: u32, seed: u32) -> u64 {
    let key = u64::from(seed)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(row).wrapping_mul(0xD1B5_4A32_D192_ED03))
        .wrapping_add(u64::from(col).wrapping_mul(0x94D0_49BB_1331_11EB))
        .wrapping_add(0xB7E1_5162_8AED_2A6B);
    mix64(key)
}

#[derive(Default)]
struct Worker {
    scratch: Scratch,
    frames: Vec<Frame>,
    canvases: Vec<Canvas>,
    /// Copias de los `Arc` de `Prepared`, para no pasar por el cerrojo en
    /// cada tramo.
    hairlines: HashMap<HairlineKey, Arc<StrokeShape>>,
    hairline_owner: u64,
}

#[derive(Default)]
struct Frame {
    cover: Vec<Range<usize>>,
    clip: Vec<Range<usize>>,
    clip_shape: Vec<Range<usize>>,
    clip_temp: Vec<Range<usize>>,
    work: Vec<Range<usize>>,
    candidates: Vec<usize>,
    start_op: Vec<usize>,
    mask_values: Vec<f32>,
    mesh_colors: Vec<Option<[f32; 3]>>,
    clip_chain: Vec<ClipId>,
    last_clip: Option<ClipId>,
    clip_valid: bool,
    /// Del espacio del nodo al del dispositivo, para los trazos de ancho cero.
    to_pixel: Matrix,
}

#[derive(Default)]
struct Canvas {
    rgba: Vec<f32>,
    own_alpha: Vec<f32>,
    track_own: bool,
    /// Fondo inicial de un grupo knockout.
    initial: Vec<f32>,
    knockout: bool,
    /// Muestras tocadas, si el grupo o quien lo contiene es knockout.
    shape: Vec<bool>,
    track_shape: bool,
}

impl Canvas {
    fn init_isolated(&mut self, len: usize) {
        self.rgba.clear();
        self.rgba.resize(len * 4, 0.0);
        self.own_alpha.clear();
        self.track_own = false;
        (self.knockout, self.track_shape) = (false, false);
    }

    /// `backdrop` es el RGBA del padre desde `offset` muestras.
    fn init_non_isolated(&mut self, len: usize, backdrop: &[f32], offset: usize) {
        self.rgba.clear();
        self.rgba
            .extend_from_slice(&backdrop[offset * 4..(offset + len) * 4]);
        self.own_alpha.clear();
        self.own_alpha.resize(len, 0.0);
        self.track_own = true;
        (self.knockout, self.track_shape) = (false, false);
    }

    fn composite(&mut self, index: usize, source: [f32; 3], alpha: f32, mode: Blend) {
        let alpha = alpha.clamp(0.0, 1.0);
        if self.track_shape {
            self.touch(index);
        }
        if alpha <= 0.0 {
            return;
        }
        let cs = [
            source[0].clamp(0.0, 1.0),
            source[1].clamp(0.0, 1.0),
            source[2].clamp(0.0, 1.0),
        ];
        let base = index * 4;
        let cb = [self.rgba[base], self.rgba[base + 1], self.rgba[base + 2]];
        let ab = self.rgba[base + 3];
        let ar = ab + alpha - ab * alpha;
        if ar <= 0.0 {
            self.rgba[base] = 0.0;
            self.rgba[base + 1] = 0.0;
            self.rgba[base + 2] = 0.0;
            self.rgba[base + 3] = 0.0;
            return;
        }
        let t = alpha / ar;
        let cr = if mode == Blend::Normal {
            [
                (1.0 - t) * cb[0] + t * cs[0],
                (1.0 - t) * cb[1] + t * cs[1],
                (1.0 - t) * cb[2] + t * cs[2],
            ]
        } else {
            let blended = blend::blend(mode, cb, cs);
            [
                (1.0 - t) * cb[0] + t * ((1.0 - ab) * cs[0] + ab * blended[0]),
                (1.0 - t) * cb[1] + t * ((1.0 - ab) * cs[1] + ab * blended[1]),
                (1.0 - t) * cb[2] + t * ((1.0 - ab) * cs[2] + ab * blended[2]),
            ]
        };
        self.rgba[base] = cr[0].clamp(0.0, 1.0);
        self.rgba[base + 1] = cr[1].clamp(0.0, 1.0);
        self.rgba[base + 2] = cr[2].clamp(0.0, 1.0);
        self.rgba[base + 3] = ar.clamp(0.0, 1.0);
        if self.track_own {
            let old = self.own_alpha[index];
            self.own_alpha[index] = old + alpha - old * alpha;
        }
    }
}

struct Renderer<'a> {
    scene: &'a Scene,
    prepared: &'a Prepared,
    worker: &'a mut Worker,
    occlusion: bool,
    tiling_choice: Option<bool>,
    page_to_pixel: Matrix,
}

#[derive(Clone, Copy)]
struct MaskSpec {
    node: NodeId,
    to_node: Matrix,
    state: StateId,
}

#[derive(Clone, Copy)]
struct PaintSpec {
    rgb: Option<[f32; 3]>,
    tiling: Option<(NodeId, Matrix, Rect, f64, f64)>,
}

fn paint_spec(scene: &Scene, paint: PaintId) -> PaintSpec {
    match &scene.paints[paint.index()] {
        Paint::Rgb(rgb) => PaintSpec {
            rgb: Some(*rgb),
            tiling: None,
        },
        // Una marca sin decidir no destapa nada.
        Paint::Mark => PaintSpec {
            rgb: Some(crate::content::marks::GRAY),
            tiling: None,
        },
        Paint::Tiling(tiling) => {
            let tiling = &scene.tilings[tiling.index()];
            PaintSpec {
                rgb: None,
                tiling: Some((
                    tiling.cell,
                    tiling.to_node,
                    tiling.bbox,
                    tiling.x_step,
                    tiling.y_step,
                )),
            }
        }
    }
}

fn glyph_matrix(run_to_node: &Matrix, x: f32) -> Matrix {
    Matrix::translate(f64::from(x), 0.0).then(*run_to_node)
}

#[derive(Clone, Copy)]
enum OpSpec {
    Fill {
        path: PathId,
        to_node: Matrix,
        rule: FillRule,
        paint: PaintSpec,
        state: StateId,
    },
    Stroke {
        path: PathId,
        to_node: Matrix,
        style: StrokeId,
        paint: PaintSpec,
        state: StateId,
    },
    Shade {
        shading: ShadingId,
        to_node: Matrix,
        state: StateId,
    },
    Image {
        image: ImageId,
        to_node: Matrix,
        state: StateId,
    },
    Glyphs {
        run: RunId,
        state: StateId,
    },
    Child {
        node: NodeId,
        to_node: Matrix,
        state: StateId,
    },
}

fn op_spec(scene: &Scene, op: &Op) -> OpSpec {
    match *op {
        Op::Fill {
            path,
            to_node,
            rule,
            paint,
            state,
        } => OpSpec::Fill {
            path,
            to_node: scene.matrices[to_node.index()],
            rule,
            paint: paint_spec(scene, paint),
            state,
        },
        Op::Stroke {
            path,
            to_node,
            style,
            paint,
            state,
        } => OpSpec::Stroke {
            path,
            to_node: scene.matrices[to_node.index()],
            style,
            paint: paint_spec(scene, paint),
            state,
        },
        Op::Shade {
            shading,
            to_node,
            state,
        } => OpSpec::Shade {
            shading,
            to_node: scene.matrices[to_node.index()],
            state,
        },
        Op::Image {
            image,
            to_node,
            state,
        } => OpSpec::Image {
            image,
            to_node: scene.matrices[to_node.index()],
            state,
        },
        Op::Glyphs { run, state } => OpSpec::Glyphs { run, state },
        Op::Child {
            node,
            to_node,
            state,
        } => OpSpec::Child {
            node,
            to_node: scene.matrices[to_node.index()],
            state,
        },
    }
}

#[derive(Clone, Copy)]
struct StateInfo {
    clip: Option<ClipId>,
    blend: Blend,
    fill_alpha: f32,
    stroke_alpha: f32,
    mask: Option<MaskSpec>,
}

impl StateInfo {
    fn alpha_for(&self, stroke: bool) -> f32 {
        if stroke {
            self.stroke_alpha
        } else {
            self.fill_alpha
        }
    }
}

struct Prepared {
    /// Distingue una preparación de otra, para vaciar las copias de cada hilo.
    id: u64,
    hairlines: HairlineCache,
    fill_shapes: Vec<Option<FillShape>>,
    stroke_shapes: HashMap<(PathId, StrokeId), StrokeShape>,
    glyphs: HashMap<GlyphId, PreparedGlyph>,
    meshes: Vec<Option<MeshShape>>,
    plans: Vec<NodePlan>,
}

struct PreparedGlyph {
    shape: FillShape,
    bbox: Option<Rect>,
}

#[derive(Default)]
struct NodePlan {
    index: Option<BoxIndex>,
    box_ops: Vec<usize>,
    unbounded: Vec<usize>,
}

static NEXT_PREPARED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn prepare(scene: &Scene) -> Result<Prepared, Error> {
    let mut needed_fill = vec![false; scene.paths.len()];
    for node in &scene.nodes {
        for op in &node.ops {
            if let Op::Fill { path, .. } = op {
                *needed_fill
                    .get_mut(path.index())
                    .ok_or_else(|| Error::Invalid("trazado inexistente".into()))? = true;
            }
        }
    }
    for clip in &scene.clips {
        *needed_fill
            .get_mut(clip.path.index())
            .ok_or_else(|| Error::Invalid("trazado de recorte inexistente".into()))? = true;
    }
    let mut fill_shapes = Vec::with_capacity(scene.paths.len());
    for (i, needed) in needed_fill.into_iter().enumerate() {
        if needed {
            let path = scene
                .paths
                .get(PathId(i as u32))
                .ok_or_else(|| Error::Invalid("trazado inexistente".into()))?;
            fill_shapes.push(Some(FillShape::new(path.segments())?));
        } else {
            fill_shapes.push(None);
        }
    }
    let mut glyphs: HashMap<GlyphId, PreparedGlyph> = HashMap::new();
    for node in &scene.nodes {
        for op in &node.ops {
            if let Op::Glyphs { run, .. } = op {
                let run = &scene.runs[run.index()];
                let start = run.glyphs.start as usize;
                let end = run.glyphs.end as usize;
                for item in &scene.glyphs[start..end] {
                    let glyph = item.glyph;
                    if glyphs.contains_key(&glyph) {
                        continue;
                    }
                    let path = font::outline(glyph)?;
                    let bbox = path.bbox();
                    let shape = FillShape::new(path.segments())?;
                    glyphs.insert(glyph, PreparedGlyph { shape, bbox });
                }
            }
        }
    }
    let mut stroke_shapes: HashMap<(PathId, StrokeId), StrokeShape> = HashMap::new();
    for node in &scene.nodes {
        for op in &node.ops {
            if let Op::Stroke { path, style, .. } = op
                && let std::collections::hash_map::Entry::Vacant(entry) =
                    stroke_shapes.entry((*path, *style))
            {
                let data = scene
                    .paths
                    .get(*path)
                    .ok_or_else(|| Error::Invalid("trazado inexistente".into()))?;
                let stroke_style = scene
                    .strokes
                    .get(style.index())
                    .ok_or_else(|| Error::Invalid("estilo de trazo inexistente".into()))?;
                if stroke_style.width == 0.0 {
                    continue;
                }
                let shape = StrokeShape::new(data.segments(), stroke_style)?;
                entry.insert(shape);
            }
        }
    }
    let mut meshes = Vec::with_capacity(scene.shadings.len());
    for shading in &scene.shadings {
        match &shading.kind {
            ShadingKind::LatticeMesh {
                columns,
                rows,
                vertices,
            } => meshes.push(Some(MeshShape::new(*columns, *rows, vertices)?)),
            ShadingKind::FunctionBased { .. }
            | ShadingKind::Axial { .. }
            | ShadingKind::Radial { .. } => meshes.push(None),
        }
    }
    let mut prepared = Prepared {
        id: NEXT_PREPARED.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        hairlines: HairlineCache::default(),
        fill_shapes,
        stroke_shapes,
        glyphs,
        meshes,
        plans: Vec::new(),
    };
    let mut plans = Vec::with_capacity(scene.nodes.len());
    for node in &scene.nodes {
        if node.ops.len() > 16 {
            let mut boxes = Vec::new();
            let mut box_ops = Vec::new();
            let mut unbounded = Vec::new();
            for (op_index, op) in node.ops.iter().enumerate() {
                match op_bbox(scene, &prepared, op)? {
                    Some(rect) => {
                        boxes.push(inflate_rect(rect));
                        box_ops.push(op_index);
                    }
                    None => unbounded.push(op_index),
                }
            }
            let index = if boxes.is_empty() {
                None
            } else {
                Some(BoxIndex::new(&boxes))
            };
            plans.push(NodePlan {
                index,
                box_ops,
                unbounded,
            });
        } else {
            plans.push(NodePlan::default());
        }
    }
    prepared.plans = plans;
    Ok(prepared)
}

fn inflate_rect(rect: Rect) -> Rect {
    let pad = 1e-9 * (1.0 + rect.x0().abs() + rect.y0().abs() + rect.x1().abs() + rect.y1().abs());
    Rect::new(
        rect.x0() - pad,
        rect.y0() - pad,
        rect.x1() + pad,
        rect.y1() + pad,
    )
}

fn op_bbox(scene: &Scene, prepared: &Prepared, op: &Op) -> Result<Option<Rect>, Error> {
    match op {
        Op::Fill { path, to_node, .. } => {
            let data = scene
                .paths
                .get(*path)
                .ok_or_else(|| Error::Invalid("trazado inexistente".into()))?;
            let to_node = &scene.matrices[to_node.index()];
            Ok(data.bbox().map(|r| r.transform_bbox(to_node)))
        }
        Op::Stroke {
            path,
            to_node,
            style,
            ..
        } => {
            let data = scene
                .paths
                .get(*path)
                .ok_or_else(|| Error::Invalid("trazado inexistente".into()))?;
            let Some(rect) = data.bbox() else {
                return Ok(None);
            };
            let to_node = &scene.matrices[to_node.index()];
            let stroke = scene
                .strokes
                .get(style.index())
                .ok_or_else(|| Error::Invalid("estilo de trazo inexistente".into()))?;
            if stroke.width == 0.0 {
                return Ok(None);
            }
            let margin = stroke.width.abs() * (stroke.miter_limit.abs().max(2.0) + 1.0);
            let expanded = Rect::new(
                rect.x0() - margin,
                rect.y0() - margin,
                rect.x1() + margin,
                rect.y1() + margin,
            );
            Ok(Some(expanded.transform_bbox(to_node)))
        }
        Op::Shade {
            shading, to_node, ..
        } => {
            let to_node = &scene.matrices[to_node.index()];
            let shade = scene
                .shadings
                .get(shading.index())
                .ok_or_else(|| Error::Invalid("sombreado inexistente".into()))?;
            let local = if let Some(bbox) = shade.bbox {
                Some(bbox)
            } else if let ShadingKind::LatticeMesh { vertices, .. } = &shade.kind {
                vertices.bounds()
            } else {
                None
            };
            Ok(local.map(|r| r.transform_bbox(to_node)))
        }
        Op::Image { to_node, .. } => {
            let unit = Rect::new(0.0, 0.0, 1.0, 1.0);
            let to_node = &scene.matrices[to_node.index()];
            Ok(Some(unit.transform_bbox(to_node)))
        }
        Op::Glyphs { run, .. } => {
            let run = &scene.runs[run.index()];
            let start = run.glyphs.start as usize;
            let end = run.glyphs.end as usize;
            let mut bbox: Option<Rect> = None;
            for item in &scene.glyphs[start..end] {
                let info = prepared
                    .glyphs
                    .get(&item.glyph)
                    .ok_or_else(|| Error::Invalid("glifo no preparado".into()))?;
                if let Some(rect) = info.bbox {
                    let matrix = glyph_matrix(&run.to_node, item.x);
                    let transformed = rect.transform_bbox(&matrix);
                    bbox = Some(match bbox {
                        Some(current) => current.union(&transformed),
                        None => transformed,
                    });
                }
            }
            Ok(bbox)
        }
        Op::Child { node, to_node, .. } => {
            let child = scene
                .nodes
                .get(node.index())
                .ok_or_else(|| Error::Invalid("nodo hijo inexistente".into()))?;
            let to_node = &scene.matrices[to_node.index()];
            Ok(child.bbox.map(|r| r.transform_bbox(to_node)))
        }
    }
}

impl<'a> Renderer<'a> {
    fn ensure_frame(&mut self, depth: usize) {
        while self.worker.frames.len() <= depth {
            self.worker.frames.push(Frame::default());
        }
    }

    /// Anota el paso del nodo del nivel `depth` a un hijo con matriz `to_node`.
    fn enter(&mut self, depth: usize, to_node: &Matrix) {
        self.ensure_frame(depth + 1);
        let parent = self.worker.frames[depth].to_pixel;
        self.worker.frames[depth + 1].to_pixel = to_node.then(parent);
    }

    fn ensure_canvases(&mut self, depth: usize) {
        while self.worker.canvases.len() <= depth {
            self.worker.canvases.push(Canvas::default());
        }
    }

    fn state_info(&self, id: StateId) -> Result<StateInfo, Error> {
        let state = self
            .scene
            .states
            .get(id.index())
            .ok_or_else(|| Error::Invalid("estado inexistente".into()))?;
        Ok(StateInfo {
            clip: state.clip,
            blend: state.blend,
            fill_alpha: state.fill_alpha,
            stroke_alpha: state.stroke_alpha,
            mask: state.soft_mask.as_ref().map(|m| MaskSpec {
                node: m.node,
                to_node: m.to_node,
                state: id,
            }),
        })
    }

    fn render_root(&mut self, run: &Run<'_>, sums: &mut [f64]) -> Result<(), Error> {
        let root = self.scene.root;
        let group = self.scene.nodes[root.index()].group;
        let len = run.t.len();
        self.ensure_frame(0);
        self.ensure_canvases(0);
        self.worker.frames[0].to_pixel = self.page_to_pixel;
        self.worker.canvases[0].init_isolated(len);
        if group.is_some_and(|g| g.knockout) {
            self.worker.canvases[0].start_knockout();
        }
        self.eval_node(0, 0, 0, root, run, false)?;
        let canvas = &self.worker.canvases[0];
        for i in 0..len {
            let base = i * 4;
            let alpha = canvas.rgba[base + 3].clamp(0.0, 1.0);
            for ch in 0..3 {
                let c = canvas.rgba[base + ch].clamp(0.0, 1.0);
                let out = c * alpha + (1.0 - alpha);
                sums[i * 3 + ch] += f64::from(out.clamp(0.0, 1.0)) * DEVICE_BYTE_SCALE;
            }
        }
        Ok(())
    }

    fn eval_node(
        &mut self,
        depth: usize,
        canvas_depth: usize,
        offset: usize,
        node_id: NodeId,
        run: &Run<'_>,
        in_cell: bool,
    ) -> Result<(), Error> {
        if depth > MAX_DEPTH {
            return Err(Error::Invalid(format!(
                "la escena supera los {MAX_DEPTH} niveles de anidamiento"
            )));
        }
        let len = run.t.len();
        if len == 0 {
            return Ok(());
        }
        self.ensure_frame(depth);
        let node: &Node = self
            .scene
            .nodes
            .get(node_id.index())
            .ok_or_else(|| Error::Invalid("nodo inexistente".into()))?;
        let mut offset = offset;
        let mut start = 0usize;
        let mut end = len;
        if let Some(bbox) = node.bbox
            && let Some(range) = sample_range_in_rect(run, &bbox)
        {
            start = range.start;
            end = range.end;
            offset += start;
        } else if node.bbox.is_some() {
            return Ok(());
        }
        if start == 0 && end == len {
            self.eval_node_ops(depth, canvas_depth, offset, node_id, run, in_cell)
        } else {
            let sliced = Run {
                origin: run.origin,
                dir: run.dir,
                t: &run.t[start..end],
            };
            self.eval_node_ops(depth, canvas_depth, offset, node_id, &sliced, in_cell)
        }
    }

    fn eval_node_ops(
        &mut self,
        depth: usize,
        canvas_depth: usize,
        offset: usize,
        node_id: NodeId,
        run: &Run<'_>,
        in_cell: bool,
    ) -> Result<(), Error> {
        let node_index = node_id.index();
        let ops_len = self.scene.nodes[node_index].ops.len();
        if ops_len == 0 {
            return Ok(());
        }
        let len = run.t.len();
        {
            let frame = &mut self.worker.frames[depth];
            frame.clip_valid = false;
            frame.last_clip = None;
            frame.cover.clear();
            frame.work.clear();
            frame.candidates.clear();
            frame.start_op.clear();
            frame.start_op.resize(len, usize::MAX);
        }
        let use_index = self.prepared.plans[node_index].index.is_some();
        if use_index {
            {
                let Renderer {
                    prepared, worker, ..
                } = self;
                let plan = &prepared.plans[node_index];
                let index = plan.index.as_ref().expect("índice presente");
                let frame = &mut worker.frames[depth];
                frame.candidates.clear();
                let candidates = &mut frame.candidates;
                let t_min = run.t[0];
                let t_max = run.t[run.t.len() - 1];
                index.query(run.origin, run.dir, t_min, t_max, |box_index| {
                    candidates.push(plan.box_ops[box_index]);
                });
                candidates.extend_from_slice(&plan.unbounded);
                candidates.sort_unstable();
                candidates.dedup();
            }
            if self.occlusion && ops_len > 1 {
                self.occlusion_mark_indexed(depth, node_id, run)?;
            }
            let count = self.worker.frames[depth].candidates.len();
            for k in 0..count {
                let op_index = self.worker.frames[depth].candidates[k];
                let ctx = OpCtx {
                    depth,
                    canvas_depth,
                    offset,
                    op_index,
                    run,
                    in_cell,
                };
                self.eval_op(ctx, node_id)?;
            }
        } else {
            if self.occlusion && ops_len > 1 {
                self.occlusion_mark_linear(depth, node_id, run)?;
            }
            for op_index in 0..ops_len {
                let ctx = OpCtx {
                    depth,
                    canvas_depth,
                    offset,
                    op_index,
                    run,
                    in_cell,
                };
                self.eval_op(ctx, node_id)?;
            }
        }
        Ok(())
    }

    fn occlusion_mark_indexed(
        &mut self,
        depth: usize,
        node_id: NodeId,
        run: &Run<'_>,
    ) -> Result<(), Error> {
        let count = self.worker.frames[depth].candidates.len();
        let mut remaining = run.t.len();
        for k in (0..count).rev() {
            let op_index = self.worker.frames[depth].candidates[k];
            if !self.op_is_opaque(node_id, op_index) {
                continue;
            }
            let result = self.mark_opaque(depth, node_id, op_index, run, &mut remaining)?;
            if result || remaining == 0 {
                break;
            }
        }
        Ok(())
    }

    fn occlusion_mark_linear(
        &mut self,
        depth: usize,
        node_id: NodeId,
        run: &Run<'_>,
    ) -> Result<(), Error> {
        let ops_len = self.scene.nodes[node_id.index()].ops.len();
        let mut remaining = run.t.len();
        for op_index in (0..ops_len).rev() {
            if !self.op_is_opaque(node_id, op_index) {
                continue;
            }
            let result = self.mark_opaque(depth, node_id, op_index, run, &mut remaining)?;
            if result || remaining == 0 {
                break;
            }
        }
        Ok(())
    }

    fn mark_opaque(
        &mut self,
        depth: usize,
        node_id: NodeId,
        op_index: usize,
        run: &Run<'_>,
        remaining: &mut usize,
    ) -> Result<bool, Error> {
        let spec = op_spec(self.scene, &self.scene.nodes[node_id.index()].ops[op_index]);
        match spec {
            OpSpec::Fill { state, .. } | OpSpec::Stroke { state, .. } => {
                let covered = self.fill_shape_cover(depth, spec, run)?;
                if !covered {
                    return Ok(false);
                }
                let clip = self.state_info(state)?.clip;
                self.ensure_clip(depth, clip, run)?;
                Ok(self.mark_covered(depth, op_index, remaining))
            }
            OpSpec::Glyphs { run: run_id, state } => {
                let (run_to_node, start, end) = {
                    let glyph_run = &self.scene.runs[run_id.index()];
                    (
                        glyph_run.to_node,
                        glyph_run.glyphs.start as usize,
                        glyph_run.glyphs.end as usize,
                    )
                };
                let clip = self.state_info(state)?.clip;
                for gi in start..end {
                    let item = self.scene.glyphs[gi];
                    let matrix = glyph_matrix(&run_to_node, item.x);
                    if !self.glyph_cover(depth, item.glyph, &matrix, run)? {
                        continue;
                    }
                    self.ensure_clip(depth, clip, run)?;
                    if self.mark_covered(depth, op_index, remaining) {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn mark_covered(&mut self, depth: usize, op_index: usize, remaining: &mut usize) -> bool {
        let frame = &mut self.worker.frames[depth];
        let Frame {
            cover,
            clip,
            work,
            start_op,
            ..
        } = frame;
        work.clear();
        intersect_ranges(cover, clip, work);
        for r in work.iter() {
            for idx in r.clone() {
                if start_op[idx] == usize::MAX {
                    start_op[idx] = op_index;
                    *remaining = remaining.saturating_sub(1);
                }
            }
        }
        *remaining == 0
    }

    fn op_is_opaque(&self, node_id: NodeId, op_index: usize) -> bool {
        let op = &self.scene.nodes[node_id.index()].ops[op_index];
        match op {
            Op::Fill { paint, state, .. } => {
                if !matches!(self.scene.paints.get(paint.index()), Some(Paint::Rgb(_))) {
                    return false;
                }
                let Some(st) = self.scene.states.get(state.index()) else {
                    return false;
                };
                st.blend == Blend::Normal && st.fill_alpha == 1.0 && st.soft_mask.is_none()
            }
            Op::Glyphs { run, state } => {
                let Some(run) = self.scene.runs.get(run.index()) else {
                    return false;
                };
                if !matches!(
                    self.scene.paints.get(run.paint.index()),
                    Some(Paint::Rgb(_))
                ) {
                    return false;
                }
                let Some(st) = self.scene.states.get(state.index()) else {
                    return false;
                };
                st.blend == Blend::Normal && st.fill_alpha == 1.0 && st.soft_mask.is_none()
            }
            Op::Stroke { paint, state, .. } => {
                if !matches!(self.scene.paints.get(paint.index()), Some(Paint::Rgb(_))) {
                    return false;
                }
                let Some(st) = self.scene.states.get(state.index()) else {
                    return false;
                };
                st.blend == Blend::Normal && st.stroke_alpha == 1.0 && st.soft_mask.is_none()
            }
            _ => false,
        }
    }

    fn fill_shape_cover(
        &mut self,
        depth: usize,
        spec: OpSpec,
        run: &Run<'_>,
    ) -> Result<bool, Error> {
        match spec {
            OpSpec::Fill {
                path,
                to_node,
                rule,
                ..
            } => self.fill_cover(depth, path, rule, &to_node, run),
            OpSpec::Stroke {
                path,
                to_node,
                style,
                ..
            } => self.stroke_cover(depth, path, style, &to_node, run),
            _ => Ok(false),
        }
    }

    fn fill_cover(
        &mut self,
        depth: usize,
        path: PathId,
        rule: FillRule,
        to_node: &Matrix,
        run: &Run<'_>,
    ) -> Result<bool, Error> {
        let Some(inv) = to_node.invert() else {
            return Ok(false);
        };
        let run_obj = run.transform(&inv);
        let shape = self
            .prepared
            .fill_shapes
            .get(path.index())
            .and_then(|s| s.as_ref())
            .ok_or_else(|| Error::Invalid("trazado no preparado".into()))?;
        let frame = &mut self.worker.frames[depth];
        let scratch = &mut self.worker.scratch;
        shape.cover(&run_obj, rule, scratch, &mut frame.cover);
        Ok(!frame.cover.is_empty())
    }

    fn stroke_cover(
        &mut self,
        depth: usize,
        path: PathId,
        style: StrokeId,
        to_node: &Matrix,
        run: &Run<'_>,
    ) -> Result<bool, Error> {
        let Some(inv) = to_node.invert() else {
            return Ok(false);
        };
        let run_obj = run.transform(&inv);
        if let Some(shape) = self.prepared.stroke_shapes.get(&(path, style)) {
            let frame = &mut self.worker.frames[depth];
            shape.cover(&run_obj, &mut self.worker.scratch, &mut frame.cover);
            return Ok(!frame.cover.is_empty());
        }
        self.hairline_cover(depth, path, style, to_node, &run_obj)
    }

    /// Trazo de ancho cero: se construye en el espacio lineal del dispositivo,
    /// una vez por página y por matriz.
    fn hairline_cover(
        &mut self,
        depth: usize,
        path: PathId,
        style: StrokeId,
        to_node: &Matrix,
        run_obj: &Run<'_>,
    ) -> Result<bool, Error> {
        let to_pixel = to_node.then(self.worker.frames[depth].to_pixel);
        let linear = Matrix::new(to_pixel.a, to_pixel.b, to_pixel.c, to_pixel.d, 0.0, 0.0);
        let key = (
            path,
            style,
            [
                linear.a.to_bits(),
                linear.b.to_bits(),
                linear.c.to_bits(),
                linear.d.to_bits(),
            ],
        );
        let Worker {
            hairlines,
            frames,
            scratch,
            ..
        } = &mut *self.worker;
        let shape = match hairlines.entry(key) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(free) => {
                let data = self
                    .scene
                    .paths
                    .get(path)
                    .ok_or_else(|| Error::Invalid("trazado inexistente".into()))?;
                let stroke = self
                    .scene
                    .strokes
                    .get(style.index())
                    .ok_or_else(|| Error::Invalid("estilo de trazo inexistente".into()))?;
                free.insert(self.prepared.hairlines.get(key, |limit| {
                    StrokeShape::new_hairline(data.segments(), stroke, &linear, limit)
                })?)
            }
        };
        let run_space = run_obj.transform(&linear);
        let frame = &mut frames[depth];
        shape.cover(&run_space, scratch, &mut frame.cover);
        Ok(!frame.cover.is_empty())
    }

    fn glyph_cover(
        &mut self,
        depth: usize,
        glyph: GlyphId,
        to_node: &Matrix,
        run: &Run<'_>,
    ) -> Result<bool, Error> {
        let Some(inv) = to_node.invert() else {
            return Ok(false);
        };
        let run_obj = run.transform(&inv);
        let info = self
            .prepared
            .glyphs
            .get(&glyph)
            .ok_or_else(|| Error::Invalid("glifo no preparado".into()))?;
        let frame = &mut self.worker.frames[depth];
        let scratch = &mut self.worker.scratch;
        info.shape
            .cover(&run_obj, FillRule::NonZero, scratch, &mut frame.cover);
        Ok(!frame.cover.is_empty())
    }

    fn ensure_clip(
        &mut self,
        depth: usize,
        clip_opt: Option<ClipId>,
        run: &Run<'_>,
    ) -> Result<(), Error> {
        let len = run.t.len();
        {
            let frame = &self.worker.frames[depth];
            if frame.clip_valid && frame.last_clip == clip_opt {
                return Ok(());
            }
        }
        {
            let Renderer {
                scene,
                prepared,
                worker,
                ..
            } = self;
            let frame = &mut worker.frames[depth];
            frame.clip_chain.clear();
            let mut current = clip_opt;
            while let Some(cid) = current {
                frame.clip_chain.push(cid);
                current = scene
                    .clips
                    .get(cid.index())
                    .ok_or_else(|| Error::Invalid("recorte inexistente".into()))?
                    .parent;
            }
            frame.clip_chain.reverse();
            frame.clip.clear();
            frame.clip.push(0..len);
            let chain_len = frame.clip_chain.len();
            for chain_index in 0..chain_len {
                let cid = frame.clip_chain[chain_index];
                let clip = &scene.clips[cid.index()];
                let Some(inv) = clip.to_node.invert() else {
                    frame.clip.clear();
                    break;
                };
                let run_c = run.transform(&inv);
                let shape = prepared
                    .fill_shapes
                    .get(clip.path.index())
                    .and_then(|s| s.as_ref())
                    .ok_or_else(|| Error::Invalid("trazado de recorte no preparado".into()))?;
                shape.cover(
                    &run_c,
                    clip.rule,
                    &mut worker.scratch,
                    &mut frame.clip_shape,
                );
                intersect_ranges(&frame.clip, &frame.clip_shape, &mut frame.clip_temp);
                std::mem::swap(&mut frame.clip, &mut frame.clip_temp);
                if frame.clip.is_empty() {
                    break;
                }
            }
            frame.last_clip = clip_opt;
            frame.clip_valid = true;
        }
        Ok(())
    }

    fn compute_mask_values(
        &mut self,
        depth: usize,
        canvas_depth: usize,
        mask: MaskSpec,
        run: &Run<'_>,
        in_cell: bool,
    ) -> Result<(), Error> {
        let len = run.t.len();
        let scene = self.scene;
        let params = scene.states[mask.state.index()]
            .soft_mask
            .as_ref()
            .and_then(|m| m.params.as_deref());
        let Some(inv) = mask.to_node.invert() else {
            let frame = &mut self.worker.frames[depth];
            frame.mask_values.clear();
            frame
                .mask_values
                .resize(len, params.map_or(0.0, |p| p.outside()));
            return Ok(());
        };
        let run_mask = run.transform(&inv);
        let group = self.scene.nodes[mask.node.index()].group;
        self.ensure_canvases(canvas_depth + 1);
        let canvas = &mut self.worker.canvases[canvas_depth + 1];
        canvas.init_isolated(len);
        let isolated = group.is_some_and(|g| g.isolated);
        if let Some([r, g, b]) = params.and_then(|p| p.seed(isolated)) {
            for pixel in canvas.rgba.as_chunks_mut::<4>().0 {
                *pixel = [r, g, b, 1.0];
            }
        }
        // Después del fondo: es el inicial que ven los elementos.
        if group.is_some_and(|g| g.knockout) {
            canvas.start_knockout();
        }
        self.enter(depth, &mask.to_node);
        self.eval_node(
            depth + 1,
            canvas_depth + 1,
            0,
            mask.node,
            &run_mask,
            in_cell,
        )?;
        {
            let Renderer { worker, .. } = self;
            let Worker {
                frames, canvases, ..
            } = worker;
            let frame = &mut frames[depth];
            frame.mask_values.clear();
            frame.mask_values.resize(len, 0.0);
            let canvas = &canvases[canvas_depth + 1];
            for (i, slot) in frame.mask_values.iter_mut().enumerate() {
                let base = i * 4;
                let r = canvas.rgba[base];
                let g = canvas.rgba[base + 1];
                let b = canvas.rgba[base + 2];
                let a = canvas.rgba[base + 3];
                *slot = match params {
                    Some(p) => p.value([r * a, g * a, b * a], a),
                    None => (0.30 * r * a + 0.59 * g * a + 0.11 * b * a).clamp(0.0, 1.0),
                };
            }
        }
        Ok(())
    }

    fn eval_op(&mut self, ctx: OpCtx<'_, '_>, node_id: NodeId) -> Result<(), Error> {
        let spec = op_spec(
            self.scene,
            &self.scene.nodes[node_id.index()].ops[ctx.op_index],
        );
        self.eval_op_in_node(ctx, spec)
    }

    fn eval_op_in_node(&mut self, ctx: OpCtx<'_, '_>, op: OpSpec) -> Result<(), Error> {
        match op {
            OpSpec::Fill {
                path,
                to_node,
                rule,
                paint,
                state,
            } => self.eval_shape(ctx, ShapeKind::Fill { path, rule }, to_node, paint, state),
            OpSpec::Stroke {
                path,
                to_node,
                style,
                paint,
                state,
            } => self.eval_shape(
                ctx,
                ShapeKind::Stroke { path, style },
                to_node,
                paint,
                state,
            ),
            OpSpec::Glyphs { run, state } => self.eval_glyphs(ctx, run, state),
            OpSpec::Shade {
                shading,
                to_node,
                state,
            } => self.eval_shade(ctx, shading, to_node, state),
            OpSpec::Image {
                image,
                to_node,
                state,
            } => self.eval_image(ctx, image, to_node, state),
            OpSpec::Child {
                node,
                to_node,
                state,
            } => self.eval_child(ctx, node, to_node, state),
        }
    }

    fn eval_glyphs(
        &mut self,
        ctx: OpCtx<'_, '_>,
        run_id: RunId,
        state_id: StateId,
    ) -> Result<(), Error> {
        let state = self.state_info(state_id)?;
        if ctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        let (run_to_node, paint_id, start, end) = {
            let glyph_run = &self.scene.runs[run_id.index()];
            (
                glyph_run.to_node,
                glyph_run.paint,
                glyph_run.glyphs.start as usize,
                glyph_run.glyphs.end as usize,
            )
        };
        if start >= end {
            return Ok(());
        }
        let paint = paint_spec(self.scene, paint_id);
        let base_alpha = state.alpha_for(false);
        if let Some((_, paint_to_node, _, _, _)) = paint.tiling
            && paint_to_node.invert().is_none()
        {
            return Ok(());
        }
        let has_mask = state.mask.is_some();
        let mut mask_ready = false;
        for gi in start..end {
            let item = self.scene.glyphs[gi];
            let matrix = glyph_matrix(&run_to_node, item.x);
            if !self.glyph_cover(ctx.depth, item.glyph, &matrix, ctx.run)? {
                continue;
            }
            self.ensure_clip(ctx.depth, state.clip, ctx.run)?;
            if self.worker.frames[ctx.depth].clip.is_empty() {
                continue;
            }
            if base_alpha <= 0.0 && !self.shaped(ctx.canvas_depth) {
                return Ok(());
            }
            if has_mask
                && !mask_ready
                && let Some(mask) = state.mask
            {
                self.compute_mask_values(ctx.depth, ctx.canvas_depth, mask, ctx.run, ctx.in_cell)?;
                mask_ready = true;
            }
            if let Some(rgb) = paint.rgb {
                self.paint_solid(
                    ctx.depth,
                    ctx.canvas_depth,
                    ctx.offset,
                    ctx.op_index,
                    SolidPaint {
                        color: rgb,
                        alpha: base_alpha,
                        blend: state.blend,
                        has_mask,
                    },
                );
            } else if let Some((cell, paint_to_node, bbox, x_step, y_step)) = paint.tiling {
                let tiling = TilingPaint {
                    cell,
                    to_node: paint_to_node,
                    bbox,
                    x_step,
                    y_step,
                    alpha: base_alpha,
                    blend: state.blend,
                    has_mask,
                };
                self.paint_tiling(ctx, &tiling)?;
            }
        }
        Ok(())
    }

    fn eval_shape(
        &mut self,
        ctx: OpCtx<'_, '_>,
        shape: ShapeKind,
        to_node: Matrix,
        paint: PaintSpec,
        state_id: StateId,
    ) -> Result<(), Error> {
        let state = self.state_info(state_id)?;
        if ctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        let stroke = matches!(shape, ShapeKind::Stroke { .. });
        let base_alpha = state.alpha_for(stroke);
        let covered = match shape {
            ShapeKind::Fill { path, rule } => {
                self.fill_cover(ctx.depth, path, rule, &to_node, ctx.run)?
            }
            ShapeKind::Stroke { path, style } => {
                self.stroke_cover(ctx.depth, path, style, &to_node, ctx.run)?
            }
        };
        if !covered {
            return Ok(());
        }
        self.ensure_clip(ctx.depth, state.clip, ctx.run)?;
        if self.worker.frames[ctx.depth].clip.is_empty() {
            return Ok(());
        }
        if base_alpha <= 0.0 && !self.shaped(ctx.canvas_depth) {
            return Ok(());
        }
        if let Some((_, paint_to_node, _, _, _)) = paint.tiling
            && paint_to_node.invert().is_none()
        {
            return Ok(());
        }
        let has_mask = state.mask.is_some();
        if let Some(mask) = state.mask {
            self.compute_mask_values(ctx.depth, ctx.canvas_depth, mask, ctx.run, ctx.in_cell)?;
        }
        if let Some(rgb) = paint.rgb {
            self.paint_solid(
                ctx.depth,
                ctx.canvas_depth,
                ctx.offset,
                ctx.op_index,
                SolidPaint {
                    color: rgb,
                    alpha: base_alpha,
                    blend: state.blend,
                    has_mask,
                },
            );
        } else if let Some((cell, paint_to_node, bbox, x_step, y_step)) = paint.tiling {
            let tiling = TilingPaint {
                cell,
                to_node: paint_to_node,
                bbox,
                x_step,
                y_step,
                alpha: base_alpha,
                blend: state.blend,
                has_mask,
            };
            self.paint_tiling(ctx, &tiling)?;
        }
        Ok(())
    }

    fn paint_solid(
        &mut self,
        depth: usize,
        canvas_depth: usize,
        offset: usize,
        op_index: usize,
        paint: SolidPaint,
    ) {
        let Renderer { worker, .. } = self;
        let Worker {
            frames, canvases, ..
        } = worker;
        let frame = &frames[depth];
        let Frame {
            cover,
            clip,
            start_op,
            mask_values,
            ..
        } = frame;
        let canvas = &mut canvases[canvas_depth];
        let mut i = 0usize;
        let mut j = 0usize;
        while i < cover.len() && j < clip.len() {
            let ra = &cover[i];
            let rb = &clip[j];
            let start = ra.start.max(rb.start);
            let end = ra.end.min(rb.end);
            if start < end {
                for idx in start..end {
                    let active = start_op[idx] == usize::MAX || start_op[idx] <= op_index;
                    if active {
                        let mask = if paint.has_mask {
                            mask_values[idx]
                        } else {
                            1.0
                        };
                        let alpha = paint.alpha * mask;
                        if canvas.takes(alpha) {
                            canvas.composite(offset + idx, paint.color, alpha, paint.blend);
                        }
                    }
                }
            }
            if ra.end < rb.end {
                i += 1;
            } else {
                j += 1;
            }
        }
    }

    fn paint_tiling(&mut self, ctx: OpCtx<'_, '_>, paint: &TilingPaint) -> Result<(), Error> {
        let Some(inv) = paint.to_node.invert() else {
            return Ok(());
        };
        if paint.x_step == 0.0 || paint.y_step == 0.0 {
            return Err(Error::Invalid("el paso del patrón es cero".into()));
        }
        let run_pat = ctx.run.transform(&inv);
        self.reject_shaped_tiling(ctx.canvas_depth)?;
        {
            let frame = &mut self.worker.frames[ctx.depth];
            let Frame {
                cover,
                clip,
                work,
                start_op,
                clip_temp,
                ..
            } = frame;
            intersect_ranges(cover, clip, work);
            filter_active(start_op, ctx.op_index, work, clip_temp);
        }
        let range_count = self.worker.frames[ctx.depth].clip_temp.len();
        if range_count == 0 {
            return Ok(());
        }
        let bbox = paint.bbox;
        let x_step = paint.x_step;
        let y_step = paint.y_step;
        for k in 0..range_count {
            let range = self.worker.frames[ctx.depth].clip_temp[k].clone();
            let a = range.start;
            let b = range.end;
            if a >= b {
                continue;
            }
            let p0 = run_pat.point(a);
            let p1 = run_pat.point(b - 1);
            let (px_min, px_max) = if p0.x <= p1.x {
                (p0.x, p1.x)
            } else {
                (p1.x, p0.x)
            };
            let (py_min, py_max) = if p0.y <= p1.y {
                (p0.y, p1.y)
            } else {
                (p1.y, p0.y)
            };
            let (min_cx, max_cx) =
                cells_over_interval(px_min, px_max, bbox.x0(), bbox.x1(), x_step)?;
            let (min_cy, max_cy) =
                cells_over_interval(py_min, py_max, bbox.y0(), bbox.y1(), y_step)?;
            if min_cx > max_cx || min_cy > max_cy {
                continue;
            }
            let cells_x = (max_cx - min_cx + 1) as u128;
            let cells_y = (max_cy - min_cy + 1) as u128;
            let cells = cells_x.saturating_mul(cells_y);
            let sparse = self
                .tiling_choice
                .unwrap_or(cells > 4 * (run_pat.t.len() as u128));
            if sparse {
                for idx in a..b {
                    let point = run_pat.point(idx);
                    let t_sample = run_pat.t[idx];
                    let (cx0, cx1) =
                        cells_over_interval(point.x, point.x, bbox.x0(), bbox.x1(), x_step)?;
                    let (cy0, cy1) =
                        cells_over_interval(point.y, point.y, bbox.y0(), bbox.y1(), y_step)?;
                    if cx0 > cx1 || cy0 > cy1 {
                        continue;
                    }
                    for cy in cy0..=cy1 {
                        for cx in cx0..=cx1 {
                            let dx = if cx != 0 { cx as f64 * x_step } else { 0.0 };
                            let dy = if cy != 0 { cy as f64 * y_step } else { 0.0 };
                            let shifted = Rect::new(
                                bbox.x0() + dx,
                                bbox.y0() + dy,
                                bbox.x1() + dx,
                                bbox.y1() + dy,
                            );
                            let Some((t0, t1)) =
                                line_rect_t_interval(run_pat.origin, run_pat.dir, &shifted, 0.0)
                            else {
                                continue;
                            };
                            if t_sample < t0 || t_sample > t1 {
                                continue;
                            }
                            let origin = Point::new(
                                if cx != 0 {
                                    run_pat.origin.x - dx
                                } else {
                                    run_pat.origin.x
                                },
                                if cy != 0 {
                                    run_pat.origin.y - dy
                                } else {
                                    run_pat.origin.y
                                },
                            );
                            let cell_run = Run {
                                origin,
                                dir: run_pat.dir,
                                t: &run_pat.t[idx..idx + 1],
                            };
                            if let Some(group) = self.scene.nodes[paint.cell.index()].group
                                && group.knockout
                            {
                                return Err(Error::Unsupported("grupo knockout".into()));
                            }
                            self.ensure_canvases(ctx.canvas_depth + 1);
                            self.worker.canvases[ctx.canvas_depth + 1].init_isolated(1);
                            self.enter(ctx.depth, &paint.to_node);
                            self.eval_node(
                                ctx.depth + 1,
                                ctx.canvas_depth + 1,
                                0,
                                paint.cell,
                                &cell_run,
                                true,
                            )?;
                            let mask = if paint.has_mask {
                                self.worker.frames[ctx.depth].mask_values[idx]
                            } else {
                                1.0
                            };
                            let Renderer { worker, .. } = self;
                            let Worker { canvases, .. } = worker;
                            let (left, right) = canvases.split_at_mut(ctx.canvas_depth + 1);
                            let parent = &mut left[ctx.canvas_depth];
                            let cell_canvas = &right[0];
                            let cs = [
                                cell_canvas.rgba[0],
                                cell_canvas.rgba[1],
                                cell_canvas.rgba[2],
                            ];
                            let ca = cell_canvas.rgba[3];
                            let alpha = ca * paint.alpha * mask;
                            if alpha > 0.0 {
                                parent.composite(ctx.offset + idx, cs, alpha, paint.blend);
                            }
                        }
                    }
                }
                continue;
            }
            for cy in min_cy..=max_cy {
                for cx in min_cx..=max_cx {
                    let dx = if cx != 0 { cx as f64 * x_step } else { 0.0 };
                    let dy = if cy != 0 { cy as f64 * y_step } else { 0.0 };
                    let shifted = Rect::new(
                        bbox.x0() + dx,
                        bbox.y0() + dy,
                        bbox.x1() + dx,
                        bbox.y1() + dy,
                    );
                    let Some((t0, t1)) =
                        line_rect_t_interval(run_pat.origin, run_pat.dir, &shifted, 0.0)
                    else {
                        continue;
                    };
                    let slice = &run_pat.t[a..b];
                    let s_rel = slice.partition_point(|&t| t < t0);
                    let e_rel = slice.partition_point(|&t| t <= t1);
                    let si = a + s_rel;
                    let ei = a + e_rel;
                    if si >= ei {
                        continue;
                    }
                    let origin = Point::new(
                        if cx != 0 {
                            run_pat.origin.x - dx
                        } else {
                            run_pat.origin.x
                        },
                        if cy != 0 {
                            run_pat.origin.y - dy
                        } else {
                            run_pat.origin.y
                        },
                    );
                    let cell_run = Run {
                        origin,
                        dir: run_pat.dir,
                        t: &run_pat.t[si..ei],
                    };
                    if let Some(group) = self.scene.nodes[paint.cell.index()].group
                        && group.knockout
                    {
                        return Err(Error::Unsupported("grupo knockout".into()));
                    }
                    let cell_len = ei - si;
                    self.ensure_canvases(ctx.canvas_depth + 1);
                    self.worker.canvases[ctx.canvas_depth + 1].init_isolated(cell_len);
                    self.enter(ctx.depth, &paint.to_node);
                    self.eval_node(
                        ctx.depth + 1,
                        ctx.canvas_depth + 1,
                        0,
                        paint.cell,
                        &cell_run,
                        true,
                    )?;
                    let Renderer { worker, .. } = self;
                    let Worker {
                        frames, canvases, ..
                    } = worker;
                    let mask_slice = if paint.has_mask {
                        Some(&frames[ctx.depth].mask_values)
                    } else {
                        None
                    };
                    let (left, right) = canvases.split_at_mut(ctx.canvas_depth + 1);
                    let parent = &mut left[ctx.canvas_depth];
                    let cell_canvas = &right[0];
                    for j in 0..cell_len {
                        let base = j * 4;
                        let cs = [
                            cell_canvas.rgba[base],
                            cell_canvas.rgba[base + 1],
                            cell_canvas.rgba[base + 2],
                        ];
                        let ca = cell_canvas.rgba[base + 3];
                        let idx = si + j;
                        let m = mask_slice.map_or(1.0, |values| values[idx]);
                        let alpha = ca * paint.alpha * m;
                        if alpha > 0.0 {
                            parent.composite(ctx.offset + idx, cs, alpha, paint.blend);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn eval_shade(
        &mut self,
        ctx: OpCtx<'_, '_>,
        shading_id: ShadingId,
        to_node: Matrix,
        state_id: StateId,
    ) -> Result<(), Error> {
        let state = self.state_info(state_id)?;
        if ctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        let Some(inv) = to_node.invert() else {
            return Ok(());
        };
        self.ensure_clip(ctx.depth, state.clip, ctx.run)?;
        if self.worker.frames[ctx.depth].clip.is_empty() {
            return Ok(());
        }
        if state.fill_alpha <= 0.0 && !self.shaped(ctx.canvas_depth) {
            return Ok(());
        }
        let run_sh = ctx.run.transform(&inv);
        let has_mask = state.mask.is_some();
        if let Some(mask) = state.mask {
            self.compute_mask_values(ctx.depth, ctx.canvas_depth, mask, ctx.run, ctx.in_cell)?;
        }
        let cut = self.shaped_shade(ctx.canvas_depth, shading_id, &state)?;
        let len = ctx.run.t.len();
        let is_mesh = matches!(
            self.scene.shadings[shading_id.index()].kind,
            ShadingKind::LatticeMesh { .. }
        );
        let shading_bbox = self.scene.shadings[shading_id.index()].bbox;
        if is_mesh {
            {
                let Renderer {
                    scene,
                    prepared,
                    worker,
                    ..
                } = self;
                let shading = &scene.shadings[shading_id.index()];
                let vertices = match &shading.kind {
                    ShadingKind::LatticeMesh { vertices, .. } => vertices,
                    _ => unreachable!(),
                };
                let mesh = prepared.meshes[shading_id.index()]
                    .as_ref()
                    .ok_or_else(|| Error::Invalid("malla no preparada".into()))?;
                let frame = &mut worker.frames[ctx.depth];
                frame.mesh_colors.clear();
                frame.mesh_colors.resize(len, None);
                mesh.color(
                    vertices,
                    &run_sh,
                    &mut worker.scratch,
                    &mut frame.mesh_colors,
                );
            }
            let Renderer { worker, .. } = self;
            let Worker {
                frames, canvases, ..
            } = worker;
            let frame = &frames[ctx.depth];
            let canvas = &mut canvases[ctx.canvas_depth];
            let mask_slice = if has_mask {
                Some(&frame.mask_values)
            } else {
                None
            };
            for r in &frame.clip {
                for idx in r.clone() {
                    let active =
                        frame.start_op[idx] == usize::MAX || frame.start_op[idx] <= ctx.op_index;
                    if !active {
                        continue;
                    }
                    let point = run_sh.point(idx);
                    if let Some(bbox) = shading_bbox
                        && !bbox.contains(point)
                    {
                        continue;
                    }
                    let Some(color) = frame.mesh_colors[idx] else {
                        continue;
                    };
                    let m = mask_slice.map_or(1.0, |values| values[idx]);
                    let alpha = state.fill_alpha * m;
                    if canvas.takes(alpha) && !(cut && m <= 0.0) {
                        canvas.composite(ctx.offset + idx, color, alpha, state.blend);
                    }
                }
            }
        } else {
            let run_shade = match &self.scene.shadings[shading_id.index()].kind {
                ShadingKind::FunctionBased { matrix, .. } => {
                    let Some(inv_matrix) = matrix.invert() else {
                        return Ok(());
                    };
                    run_sh.transform(&inv_matrix)
                }
                ShadingKind::Axial { .. } | ShadingKind::Radial { .. } => run_sh,
                ShadingKind::LatticeMesh { .. } => unreachable!(),
            };
            let Renderer { scene, worker, .. } = self;
            let shading = &scene.shadings[shading_id.index()];
            let Worker {
                frames, canvases, ..
            } = worker;
            let frame = &frames[ctx.depth];
            let canvas = &mut canvases[ctx.canvas_depth];
            let mask_slice = if has_mask {
                Some(&frame.mask_values)
            } else {
                None
            };
            for r in &frame.clip {
                for idx in r.clone() {
                    let active =
                        frame.start_op[idx] == usize::MAX || frame.start_op[idx] <= ctx.op_index;
                    if !active {
                        continue;
                    }
                    let point = run_sh.point(idx);
                    if let Some(bbox) = shading_bbox
                        && !bbox.contains(point)
                    {
                        continue;
                    }
                    if let Some(color) = shading.color_at(run_shade.point(idx)) {
                        let m = mask_slice.map_or(1.0, |values| values[idx]);
                        let alpha = state.fill_alpha * m;
                        if canvas.takes(alpha) && !(cut && m <= 0.0) {
                            canvas.composite(ctx.offset + idx, color, alpha, state.blend);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn eval_image(
        &mut self,
        ctx: OpCtx<'_, '_>,
        image_id: ImageId,
        to_node: Matrix,
        state_id: StateId,
    ) -> Result<(), Error> {
        let state = self.state_info(state_id)?;
        if ctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        let Some(inv) = to_node.invert() else {
            return Ok(());
        };
        self.ensure_clip(ctx.depth, state.clip, ctx.run)?;
        if self.worker.frames[ctx.depth].clip.is_empty() {
            return Ok(());
        }
        if state.fill_alpha <= 0.0 && !self.shaped(ctx.canvas_depth) {
            return Ok(());
        }
        let run_img = ctx.run.transform(&inv);
        let image = &self.scene.images[image_id.index()];
        if image.width == 0 || image.height == 0 {
            return Ok(());
        }
        let width = image.width as usize;
        let height = image.height as usize;
        let (bytes, own) = image.decoded()?;
        let has_mask = state.mask.is_some();
        if let Some(mask) = state.mask {
            self.compute_mask_values(ctx.depth, ctx.canvas_depth, mask, ctx.run, ctx.in_cell)?;
        }
        let Renderer { worker, .. } = self;
        let Worker {
            frames, canvases, ..
        } = worker;
        let frame = &frames[ctx.depth];
        let canvas = &mut canvases[ctx.canvas_depth];
        let mask_slice = if has_mask {
            Some(&frame.mask_values)
        } else {
            None
        };
        for r in &frame.clip {
            for idx in r.clone() {
                let active =
                    frame.start_op[idx] == usize::MAX || frame.start_op[idx] <= ctx.op_index;
                if !active {
                    continue;
                }
                let p = run_img.point(idx);
                if p.x < 0.0 || p.y < 0.0 || p.x >= 1.0 || p.y >= 1.0 {
                    continue;
                }
                let col = (p.x * width as f64).floor() as usize;
                let row = ((1.0 - p.y) * height as f64).floor() as usize;
                if col >= width || row >= height {
                    continue;
                }
                let offset_bytes = (row * width + col) * 3;
                let color = [
                    f32::from(bytes[offset_bytes]) / 255.0,
                    f32::from(bytes[offset_bytes + 1]) / 255.0,
                    f32::from(bytes[offset_bytes + 2]) / 255.0,
                ];
                let m = mask_slice.map_or(1.0, |values| values[idx]);
                let own_alpha = own.map_or(1.0, |a| a.at(p.x, p.y));
                // `/Mask` recorta la forma de la imagen; `/SMask`, su opacidad.
                let shaped = own_alpha > 0.0 || own.is_some_and(|a| a.replaces_soft_mask);
                let alpha = state.fill_alpha * m * own_alpha;
                if shaped && canvas.takes(alpha) {
                    canvas.composite(ctx.offset + idx, color, alpha, state.blend);
                }
            }
        }
        Ok(())
    }

    fn eval_child(
        &mut self,
        ctx: OpCtx<'_, '_>,
        node: NodeId,
        to_node: Matrix,
        state_id: StateId,
    ) -> Result<(), Error> {
        let state = self.state_info(state_id)?;
        if ctx.in_cell && state.blend != Blend::Normal {
            return Err(Error::Unsupported(
                "mezcla dentro de celda de patrón".into(),
            ));
        }
        let Some(inv) = to_node.invert() else {
            return Ok(());
        };
        let group = self
            .scene
            .nodes
            .get(node.index())
            .ok_or_else(|| Error::Invalid("nodo hijo inexistente".into()))?
            .group;
        let Some(group) = group else {
            if state.blend != Blend::Normal
                || state.fill_alpha != 1.0
                || state.stroke_alpha != 1.0
                || state.mask.is_some()
            {
                return Err(Error::Unsupported(
                    "hijo sin grupo con mezcla, alfa o máscara".into(),
                ));
            }
            self.ensure_clip(ctx.depth, state.clip, ctx.run)?;
            {
                let frame = &mut self.worker.frames[ctx.depth];
                let Frame {
                    clip,
                    start_op,
                    clip_temp,
                    ..
                } = frame;
                filter_active(start_op, ctx.op_index, clip, clip_temp);
            }
            let count = self.worker.frames[ctx.depth].clip_temp.len();
            for k in 0..count {
                let range = self.worker.frames[ctx.depth].clip_temp[k].clone();
                let sub_parent = ctx.run.slice(range.clone());
                let sub_child = sub_parent.transform(&inv);
                self.enter(ctx.depth, &to_node);
                self.eval_node(
                    ctx.depth + 1,
                    ctx.canvas_depth,
                    ctx.offset + range.start,
                    node,
                    &sub_child,
                    ctx.in_cell,
                )?;
            }
            return Ok(());
        };
        if group.knockout || self.shaped(ctx.canvas_depth) {
            return self.eval_shaped_group(ctx, node, &to_node, group, &state);
        }
        let base_alpha = state.fill_alpha;
        if base_alpha <= 0.0 {
            return Ok(());
        }
        self.ensure_clip(ctx.depth, state.clip, ctx.run)?;
        if self.worker.frames[ctx.depth].clip.is_empty() {
            return Ok(());
        }
        let has_mask = state.mask.is_some();
        if let Some(mask) = state.mask {
            self.compute_mask_values(ctx.depth, ctx.canvas_depth, mask, ctx.run, ctx.in_cell)?;
        }
        {
            let frame = &mut self.worker.frames[ctx.depth];
            let Frame {
                clip,
                start_op,
                clip_temp,
                ..
            } = frame;
            filter_active(start_op, ctx.op_index, clip, clip_temp);
        }
        let count = self.worker.frames[ctx.depth].clip_temp.len();
        for k in 0..count {
            let range = self.worker.frames[ctx.depth].clip_temp[k].clone();
            let sub_parent = ctx.run.slice(range.clone());
            let sub_child = sub_parent.transform(&inv);
            let lr = range.len();
            if lr == 0 {
                continue;
            }
            self.ensure_canvases(ctx.canvas_depth + 1);
            if group.isolated {
                self.worker.canvases[ctx.canvas_depth + 1].init_isolated(lr);
                self.enter(ctx.depth, &to_node);
                self.eval_node(
                    ctx.depth + 1,
                    ctx.canvas_depth + 1,
                    0,
                    node,
                    &sub_child,
                    ctx.in_cell,
                )?;
                let Renderer { worker, .. } = self;
                let Worker {
                    frames, canvases, ..
                } = worker;
                let mask_slice = if has_mask {
                    Some(&frames[ctx.depth].mask_values)
                } else {
                    None
                };
                let (left, right) = canvases.split_at_mut(ctx.canvas_depth + 1);
                let parent = &mut left[ctx.canvas_depth];
                let group_canvas = &right[0];
                for i in 0..lr {
                    let idx = range.start + i;
                    let base = i * 4;
                    let cs = [
                        group_canvas.rgba[base],
                        group_canvas.rgba[base + 1],
                        group_canvas.rgba[base + 2],
                    ];
                    let ca = group_canvas.rgba[base + 3];
                    let m = mask_slice.map_or(1.0, |values| values[idx]);
                    let alpha = ca * base_alpha * m;
                    if alpha > 0.0 {
                        parent.composite(ctx.offset + idx, cs, alpha, state.blend);
                    }
                }
            } else {
                {
                    let Worker { canvases, .. } = &mut *self.worker;
                    let (left, right) = canvases.split_at_mut(ctx.canvas_depth + 1);
                    let parent = &left[ctx.canvas_depth];
                    let group_canvas = &mut right[0];
                    group_canvas.init_non_isolated(lr, &parent.rgba, ctx.offset + range.start);
                }
                self.enter(ctx.depth, &to_node);
                self.eval_node(
                    ctx.depth + 1,
                    ctx.canvas_depth + 1,
                    0,
                    node,
                    &sub_child,
                    ctx.in_cell,
                )?;
                let fast_normal = state.blend == Blend::Normal && base_alpha == 1.0 && !has_mask;
                let Renderer { worker, .. } = self;
                let Worker {
                    frames, canvases, ..
                } = worker;
                let mask_slice = if has_mask {
                    Some(&frames[ctx.depth].mask_values)
                } else {
                    None
                };
                let (left, right) = canvases.split_at_mut(ctx.canvas_depth + 1);
                let parent = &mut left[ctx.canvas_depth];
                let group_canvas = &mut right[0];
                if fast_normal {
                    for i in 0..lr {
                        let idx = range.start + i;
                        let base = i * 4;
                        let parent_index = ctx.offset + idx;
                        let pb = parent_index * 4;
                        parent.rgba[pb..pb + 4].copy_from_slice(&group_canvas.rgba[base..base + 4]);
                        if parent.track_own {
                            let source_alpha = group_canvas.own_alpha[i].clamp(0.0, 1.0);
                            let old = parent.own_alpha[parent_index];
                            parent.own_alpha[parent_index] =
                                old + source_alpha - old * source_alpha;
                        }
                    }
                } else {
                    for i in 0..lr {
                        let idx = range.start + i;
                        let base = i * 4;
                        let parent_index = ctx.offset + idx;
                        let pb = parent_index * 4;
                        let c0 = [parent.rgba[pb], parent.rgba[pb + 1], parent.rgba[pb + 2]];
                        let a0 = parent.rgba[pb + 3];
                        let cn = [
                            group_canvas.rgba[base],
                            group_canvas.rgba[base + 1],
                            group_canvas.rgba[base + 2],
                        ];
                        let ag = group_canvas.own_alpha[i].clamp(0.0, 1.0);
                        if ag > 0.0 {
                            let coeff = a0 / ag - a0;
                            let c = [
                                cn[0] + (cn[0] - c0[0]) * coeff,
                                cn[1] + (cn[1] - c0[1]) * coeff,
                                cn[2] + (cn[2] - c0[2]) * coeff,
                            ];
                            let m = mask_slice.map_or(1.0, |values| values[idx]);
                            let alpha = ag * base_alpha * m;
                            if alpha > 0.0 {
                                parent.composite(parent_index, c, alpha, state.blend);
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct OpCtx<'r, 't> {
    depth: usize,
    canvas_depth: usize,
    offset: usize,
    op_index: usize,
    run: &'r Run<'t>,
    in_cell: bool,
}

#[derive(Clone, Copy)]
enum ShapeKind {
    Fill { path: PathId, rule: FillRule },
    Stroke { path: PathId, style: StrokeId },
}

struct SolidPaint {
    color: [f32; 3],
    alpha: f32,
    blend: Blend,
    has_mask: bool,
}

struct TilingPaint {
    cell: NodeId,
    to_node: Matrix,
    bbox: Rect,
    x_step: f64,
    y_step: f64,
    alpha: f32,
    blend: Blend,
    has_mask: bool,
}

/// Índices de las celdas de la caja desplazada que tocan `[p_min, p_max]`.
///
/// Si algún índice no es finito o supera `2^53`, devuelve `Error::Unsupported`
/// en lugar de saturar el cast a `i64`.
fn cells_over_interval(
    p_min: f64,
    p_max: f64,
    b0: f64,
    b1: f64,
    step: f64,
) -> Result<(i64, i64), Error> {
    const MAX_INDEX: f64 = 9_007_199_254_740_992.0;
    let a = (p_min - b1) / step;
    let b = (p_max - b0) / step;
    if !a.is_finite() || !b.is_finite() {
        return Err(Error::Unsupported(
            "índice de celda de patrón no finito".into(),
        ));
    }
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    if lo.abs() > MAX_INDEX || hi.abs() > MAX_INDEX {
        return Err(Error::Unsupported(
            "índice de celda de patrón mayor que 2^53".into(),
        ));
    }
    let eps = 1e-12 * (1.0 + lo.abs().max(hi.abs()));
    let low = (lo - eps).max(-MAX_INDEX);
    let high = (hi + eps).min(MAX_INDEX);
    let i_min = low.ceil();
    let i_max = high.floor();
    if !i_min.is_finite() || !i_max.is_finite() || i_min > MAX_INDEX || i_max < -MAX_INDEX {
        return Err(Error::Unsupported(
            "índice de celda de patrón fuera de rango".into(),
        ));
    }
    Ok((i_min as i64, i_max as i64))
}

fn intersect_ranges(a: &[Range<usize>], b: &[Range<usize>], out: &mut Vec<Range<usize>>) {
    out.clear();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < a.len() && j < b.len() {
        let ra = &a[i];
        let rb = &b[j];
        let start = ra.start.max(rb.start);
        let end = ra.end.min(rb.end);
        if start < end {
            out.push(start..end);
        }
        if ra.end < rb.end {
            i += 1;
        } else {
            j += 1;
        }
    }
}

fn filter_active(
    start_op: &[usize],
    op_index: usize,
    ranges: &[Range<usize>],
    out: &mut Vec<Range<usize>>,
) {
    out.clear();
    let active = |start: usize| start == usize::MAX || start <= op_index;
    for r in ranges {
        // Sin nada tapado, el caso normal, el tramo pasa entero. Sin salida
        // temprana, para que se compare de varias en varias.
        if start_op[r.clone()]
            .iter()
            .fold(true, |all, &start| all & active(start))
        {
            out.push(r.clone());
            continue;
        }
        let mut active_start: Option<usize> = None;
        for idx in r.clone() {
            match (active(start_op[idx]), active_start) {
                (true, None) => active_start = Some(idx),
                (false, Some(s)) => {
                    out.push(s..idx);
                    active_start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = active_start {
            out.push(s..r.end);
        }
    }
}

fn line_rect_t_interval(origin: Point, dir: Point, rect: &Rect, pad: f64) -> Option<(f64, f64)> {
    let (x0, x1) = (rect.x0() - pad, rect.x1() + pad);
    let (y0, y1) = (rect.y0() - pad, rect.y1() + pad);
    let mut t0 = f64::NEG_INFINITY;
    let mut t1 = f64::INFINITY;
    if dir.x == 0.0 {
        if origin.x < x0 || origin.x > x1 {
            return None;
        }
    } else {
        let a = (x0 - origin.x) / dir.x;
        let b = (x1 - origin.x) / dir.x;
        let (mn, mx) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(mn);
        t1 = t1.min(mx);
    }
    if dir.y == 0.0 {
        if origin.y < y0 || origin.y > y1 {
            return None;
        }
    } else {
        let a = (y0 - origin.y) / dir.y;
        let b = (y1 - origin.y) / dir.y;
        let (mn, mx) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(mn);
        t1 = t1.min(mx);
    }
    if t0 > t1 { None } else { Some((t0, t1)) }
}

fn sample_range_in_rect(run: &Run<'_>, rect: &Rect) -> Option<Range<usize>> {
    let pad = 1e-12 * (1.0 + rect.x0().abs() + rect.y0().abs() + rect.x1().abs() + rect.y1().abs());
    let (t0, t1) = line_rect_t_interval(run.origin, run.dir, rect, pad)?;
    let start = run.t.partition_point(|&t| t < t0);
    let end = run.t.partition_point(|&t| t <= t1);
    if start < end { Some(start..end) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El atajo del tramo entero no se salta las muestras tapadas.
    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn filter_active_splits_around_occluded_samples() {
        let free = usize::MAX;
        let start_op = [free, 3, 9, 2, free, free];
        let mut out = Vec::new();
        filter_active(&start_op, 3, &[0..6], &mut out);
        assert_eq!(out, vec![0..2, 3..6]);
        filter_active(&start_op, 9, &[1..4, 4..6], &mut out);
        assert_eq!(out, vec![1..4, 4..6]);
    }
    use crate::geom::{Matrix, Point, Rect};
    use crate::image::Image;
    use crate::render::Mode;
    use crate::scene::ImageData;
    use crate::scene::{
        Clip, FillRule, GlyphRun, Group, MatrixId, Node, Op, Paint, PathBuilder, PathId, RunGlyph,
        SoftMask, State, StrokeStyle, Tiling,
    };
    use crate::shading::{MeshVertex, Shading, ShadingKind};
    use crate::view::View;

    fn identity_view(width: u32, height: u32) -> View {
        View {
            width,
            height,
            page_to_pixel: Matrix::identity(),
        }
    }

    fn exact_options(samples: u32, seed: u32) -> Options {
        Options {
            mode: Mode::Exact { samples, seed },
        }
    }

    fn render_identity(scene: &Scene, width: u32, height: u32, samples: u32, seed: u32) -> Image {
        render(
            scene,
            &identity_view(width, height),
            &exact_options(samples, seed),
        )
        .expect("el dibujo debe funcionar")
    }

    fn rect_path(scene: &mut Scene, rect: Rect) -> PathId {
        let mut builder = PathBuilder::new();
        builder.rect(rect);
        scene.add_path(builder.finish())
    }

    fn push_fill(
        scene: &mut Scene,
        node: NodeId,
        path: PathId,
        to_node: Matrix,
        rule: FillRule,
        paint: Paint,
        state: StateId,
    ) {
        let index = node.index();
        let to_node = scene.add_matrix(to_node);
        let paint = scene.add_paint(paint);
        scene.nodes[index].ops.push(Op::Fill {
            path,
            to_node,
            rule,
            paint,
            state,
        });
    }

    fn pixel(image: &Image, x: u32, y: u32) -> [u8; 3] {
        let index = ((y * image.width + x) * 3) as usize;
        [image.rgb[index], image.rgb[index + 1], image.rgb[index + 2]]
    }

    fn dist(a: [u8; 3], b: [u8; 3]) -> u32 {
        (i32::from(a[0]) - i32::from(b[0])).unsigned_abs()
            + (i32::from(a[1]) - i32::from(b[1])).unsigned_abs()
            + (i32::from(a[2]) - i32::from(b[2])).unsigned_abs()
    }

    #[test]
    fn rect_fractional_coverage_matches_area() {
        let mut scene = Scene::new();
        let rect = Rect::new(1.3, 2.7, 10.6, 9.2);
        let path = rect_path(&mut scene, rect);
        let state = scene.add_state(State::default());
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            path,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.0, 0.0, 0.0]),
            state,
        );
        let image = render_identity(&scene, 12, 10, 256, 0);
        let mut total = 0.0f64;
        let mut count = 0usize;
        for y in 0..10u32 {
            for x in 0..12u32 {
                let px0 = f64::from(x).max(rect.x0());
                let px1 = f64::from(x + 1).min(rect.x1());
                let py0 = f64::from(y).max(rect.y0());
                let py1 = f64::from(y + 1).min(rect.y1());
                let cov = if px1 > px0 && py1 > py0 {
                    (px1 - px0) * (py1 - py0)
                } else {
                    0.0
                };
                let expected = 255.0 * (1.0 - cov);
                let got = f64::from(pixel(&image, x, y)[0]);
                total += (got - expected).abs();
                count += 1;
            }
        }
        let mean = total / count as f64;
        assert!(mean <= 1.0, "error medio {mean} sobre 255");
    }

    fn circle_path(scene: &mut Scene, cx: f64, cy: f64, r: f64) -> PathId {
        let k = 0.552_284_749_830_793_6 * r;
        let mut b = PathBuilder::new();
        b.move_to(Point::new(cx + r, cy));
        b.cubic_to(
            Point::new(cx + r, cy + k),
            Point::new(cx + k, cy + r),
            Point::new(cx, cy + r),
        );
        b.cubic_to(
            Point::new(cx - k, cy + r),
            Point::new(cx - r, cy + k),
            Point::new(cx - r, cy),
        );
        b.cubic_to(
            Point::new(cx - r, cy - k),
            Point::new(cx - k, cy - r),
            Point::new(cx, cy - r),
        );
        b.cubic_to(
            Point::new(cx + k, cy - r),
            Point::new(cx + r, cy - k),
            Point::new(cx + r, cy),
        );
        b.close();
        scene.add_path(b.finish())
    }

    fn triangle_path(scene: &mut Scene, a: Point, b: Point, c: Point) -> PathId {
        let mut pb = PathBuilder::new();
        pb.move_to(a);
        pb.line_to(b);
        pb.line_to(c);
        pb.close();
        scene.add_path(pb.finish())
    }

    fn coverage_error(image: &Image, inside: impl Fn(f64, f64) -> bool) -> f64 {
        const N: usize = 48;
        let mut total = 0.0f64;
        let mut count = 0usize;
        for y in 0..image.height {
            for x in 0..image.width {
                let mut hits = 0usize;
                for iy in 0..N {
                    for ix in 0..N {
                        let sx = f64::from(x) + (ix as f64 + 0.5) / N as f64;
                        let sy = f64::from(y) + (iy as f64 + 0.5) / N as f64;
                        if inside(sx, sy) {
                            hits += 1;
                        }
                    }
                }
                let cov = hits as f64 / (N * N) as f64;
                let expected = 255.0 * (1.0 - cov);
                let got = f64::from(pixel(image, x, y)[0]);
                total += (got - expected).abs();
                count += 1;
            }
        }
        total / count as f64
    }

    #[test]
    fn circle_and_triangle_mean_error() {
        let mut circle_scene = Scene::new();
        let path = circle_path(&mut circle_scene, 8.0, 8.0, 5.5);
        let state = circle_scene.add_state(State::default());
        let root = circle_scene.root;
        push_fill(
            &mut circle_scene,
            root,
            path,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.0, 0.0, 0.0]),
            state,
        );
        let circle_image = render_identity(&circle_scene, 16, 16, 256, 0);
        let circle_err = coverage_error(&circle_image, |x, y| {
            (x - 8.0) * (x - 8.0) + (y - 8.0) * (y - 8.0) <= 5.5 * 5.5
        });
        assert!(circle_err <= 1.0, "círculo: error medio {circle_err}");

        let mut tri_scene = Scene::new();
        let a = Point::new(2.2, 3.1);
        let b = Point::new(13.4, 4.7);
        let c = Point::new(6.5, 14.2);
        let path = triangle_path(&mut tri_scene, a, b, c);
        let state = tri_scene.add_state(State::default());
        let root = tri_scene.root;
        push_fill(
            &mut tri_scene,
            root,
            path,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.0, 0.0, 0.0]),
            state,
        );
        let tri_image = render_identity(&tri_scene, 16, 16, 256, 0);
        let tri_err = coverage_error(&tri_image, |x, y| {
            let p = Point::new(x, y);
            let cross = |u: Point, v: Point| (v.x - u.x) * (p.y - u.y) - (v.y - u.y) * (p.x - u.x);
            let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
            let e0 = cross(a, b);
            let e1 = cross(b, c);
            let e2 = cross(c, a);
            if area > 0.0 {
                e0 >= 0.0 && e1 >= 0.0 && e2 >= 0.0
            } else {
                e0 <= 0.0 && e1 <= 0.0 && e2 <= 0.0
            }
        });
        assert!(tri_err <= 1.0, "triángulo: error medio {tri_err}");
    }

    #[test]
    fn shared_edge_hides_background() {
        let mut scene = Scene::new();
        let left = rect_path(&mut scene, Rect::new(0.0, 0.0, 4.5, 4.0));
        let right = rect_path(&mut scene, Rect::new(4.5, 0.0, 9.0, 4.0));
        let state = scene.add_state(State::default());
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            left,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([1.0, 0.0, 0.0]),
            state,
        );
        push_fill(
            &mut scene,
            root,
            right,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([1.0, 0.0, 0.0]),
            state,
        );
        let image = render_identity(&scene, 10, 4, 256, 0);
        for y in 0..4 {
            for x in 0..9 {
                let p = pixel(&image, x, y);
                assert_eq!(p, [255, 0, 0], "píxel ({x},{y}) = {p:?}");
            }
        }
    }

    fn blend_scene(backdrop: [f32; 3], source: [f32; 3], mode: Blend, alpha: f32) -> Scene {
        let mut scene = Scene::new();
        let path = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let bg = scene.add_state(State::default());
        let fg = scene.add_state(State {
            blend: mode,
            fill_alpha: alpha,
            ..State::default()
        });
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            path,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb(backdrop),
            bg,
        );
        push_fill(
            &mut scene,
            root,
            path,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb(source),
            fg,
        );
        scene
    }

    #[test]
    fn blend_modes_match_hand_values() {
        let backdrop = [0.5, 0.25, 0.75];
        let source = [0.2, 0.8, 0.4];
        let cases: [(Blend, [u8; 3], [u8; 3]); 16] = [
            (Blend::Normal, [51, 204, 102], [89, 134, 147]),
            (Blend::Multiply, [26, 51, 77], [76, 57, 134]),
            (Blend::Screen, [153, 217, 217], [140, 140, 204]),
            (Blend::Overlay, [51, 102, 178], [89, 83, 185]),
            (Blend::Darken, [51, 64, 102], [89, 64, 147]),
            (Blend::Lighten, [128, 204, 191], [128, 134, 191]),
            (Blend::ColorDodge, [159, 255, 255], [143, 159, 223]),
            (Blend::ColorBurn, [0, 16, 96], [64, 40, 143]),
            (Blend::HardLight, [51, 179, 153], [89, 121, 172]),
            (Blend::SoftLight, [89, 102, 182], [108, 83, 186]),
            (Blend::Difference, [76, 140, 89], [102, 102, 140]),
            (Blend::Exclusion, [127, 166, 140], [128, 115, 166]),
            (Blend::Hue, [17, 144, 60], [72, 104, 125]),
            (Blend::Saturation, [134, 57, 210], [131, 60, 201]),
            (Blend::Color, [1, 154, 52], [64, 109, 122]),
            (Blend::Luminosity, [177, 114, 241], [152, 89, 216]),
        ];
        for (mode, expected_opaque, expected_half) in cases {
            for (alpha, expected) in [(1.0f32, expected_opaque), (0.5, expected_half)] {
                let scene = blend_scene(backdrop, source, mode, alpha);
                let image = render_identity(&scene, 1, 1, 1, 0);
                let got = pixel(&image, 0, 0);
                assert!(
                    dist(got, expected) <= 3,
                    "{mode:?} alfa {alpha}: {got:?} frente a {expected:?}"
                );
            }
        }
    }

    #[test]
    fn non_isolated_group_with_normal_equals_direct_painting() {
        let bg_color = [0.5, 0.25, 0.75];
        let red = [0.8, 0.1, 0.2];
        let green = [0.1, 0.7, 0.3];
        let view = identity_view(8, 8);
        let options = exact_options(4, 0);

        let build = |with_group: bool| -> Scene {
            let mut scene = Scene::new();
            let full = rect_path(&mut scene, Rect::new(0.0, 0.0, 8.0, 8.0));
            let p1 = rect_path(&mut scene, Rect::new(0.0, 0.0, 5.3, 6.7));
            let p2 = rect_path(&mut scene, Rect::new(2.2, 1.1, 8.0, 4.5));
            let bg = scene.add_state(State::default());
            let normal = scene.add_state(State {
                fill_alpha: 0.6,
                ..State::default()
            });
            let multiply = scene.add_state(State {
                blend: Blend::Multiply,
                fill_alpha: 0.5,
                ..State::default()
            });
            let root = scene.root;
            push_fill(
                &mut scene,
                root,
                full,
                Matrix::identity(),
                FillRule::NonZero,
                Paint::Rgb(bg_color),
                bg,
            );
            if with_group {
                let red_paint = scene.add_paint(Paint::Rgb(red));
                let green_paint = scene.add_paint(Paint::Rgb(green));
                let child = scene.add_node(Node {
                    group: Some(Group {
                        isolated: false,
                        knockout: false,
                    }),
                    bbox: None,
                    ops: vec![
                        Op::Fill {
                            path: p1,
                            to_node: MatrixId(0),
                            rule: FillRule::NonZero,
                            paint: red_paint,
                            state: normal,
                        },
                        Op::Fill {
                            path: p2,
                            to_node: MatrixId(0),
                            rule: FillRule::NonZero,
                            paint: green_paint,
                            state: multiply,
                        },
                    ],
                });
                let state = scene.add_state(State::default());
                scene.nodes[root.index()].ops.push(Op::Child {
                    node: child,
                    to_node: MatrixId(0),
                    state,
                });
            } else {
                push_fill(
                    &mut scene,
                    root,
                    p1,
                    Matrix::identity(),
                    FillRule::NonZero,
                    Paint::Rgb(red),
                    normal,
                );
                push_fill(
                    &mut scene,
                    root,
                    p2,
                    Matrix::identity(),
                    FillRule::NonZero,
                    Paint::Rgb(green),
                    multiply,
                );
            }
            scene
        };
        let direct = render(&build(false), &view, &options).unwrap();
        let grouped = render(&build(true), &view, &options).unwrap();
        assert_eq!(direct, grouped);
    }

    #[test]
    fn isolated_and_non_isolated_multiply_differ() {
        let backdrop = [0.5, 0.25, 0.75];
        let source = [0.2, 0.8, 0.4];
        let make = |isolated: bool| -> Image {
            let mut scene = Scene::new();
            let full = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
            let bg = scene.add_state(State::default());
            let multiply = scene.add_state(State {
                blend: Blend::Multiply,
                ..State::default()
            });
            let source_paint = scene.add_paint(Paint::Rgb(source));
            let child = scene.add_node(Node {
                group: Some(Group {
                    isolated,
                    knockout: false,
                }),
                bbox: None,
                ops: vec![Op::Fill {
                    path: full,
                    to_node: MatrixId(0),
                    rule: FillRule::NonZero,
                    paint: source_paint,
                    state: multiply,
                }],
            });
            let state = scene.add_state(State::default());
            let root = scene.root;
            push_fill(
                &mut scene,
                root,
                full,
                Matrix::identity(),
                FillRule::NonZero,
                Paint::Rgb(backdrop),
                bg,
            );
            scene.nodes[root.index()].ops.push(Op::Child {
                node: child,
                to_node: MatrixId(0),
                state,
            });
            render_identity(&scene, 1, 1, 1, 0)
        };
        let isolated = pixel(&make(true), 0, 0);
        let non_isolated = pixel(&make(false), 0, 0);
        assert!(dist(isolated, [51, 204, 102]) <= 2, "aislado: {isolated:?}");
        assert!(
            dist(non_isolated, [26, 51, 77]) <= 2,
            "no aislado: {non_isolated:?}"
        );
        assert_ne!(isolated, non_isolated);
    }

    #[test]
    fn luminosity_soft_mask() {
        let make = |mask_color: [f32; 3]| -> [u8; 3] {
            let mut scene = Scene::new();
            let full = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
            let mask_state = scene.add_state(State::default());
            let mask_paint = scene.add_paint(Paint::Rgb(mask_color));
            let mask_node = scene.add_node(Node {
                group: None,
                bbox: None,
                ops: vec![Op::Fill {
                    path: full,
                    to_node: MatrixId(0),
                    rule: FillRule::NonZero,
                    paint: mask_paint,
                    state: mask_state,
                }],
            });
            let masked_state = scene.add_state(State {
                soft_mask: Some(SoftMask {
                    params: None,
                    node: mask_node,
                    to_node: Matrix::identity(),
                }),
                ..State::default()
            });
            let root = scene.root;
            push_fill(
                &mut scene,
                root,
                full,
                Matrix::identity(),
                FillRule::NonZero,
                Paint::Rgb([1.0, 0.0, 0.0]),
                masked_state,
            );
            pixel(&render_identity(&scene, 1, 1, 1, 0), 0, 0)
        };
        let gray = make([0.5, 0.5, 0.5]);
        assert!(dist(gray, [255, 128, 128]) <= 2, "gris: {gray:?}");
        let red_mask = make([1.0, 0.0, 0.0]);
        assert!(dist(red_mask, [255, 179, 179]) <= 2, "roja: {red_mask:?}");
        let white = make([1.0, 1.0, 1.0]);
        assert!(dist(white, [255, 0, 0]) <= 1, "blanca: {white:?}");
    }

    #[test]
    fn clip_stack_intersects_all_clips() {
        let mut scene = Scene::new();
        let full = rect_path(&mut scene, Rect::new(0.0, 0.0, 8.0, 8.0));
        let left = rect_path(&mut scene, Rect::new(0.0, 0.0, 4.0, 8.0));
        let bottom_left = rect_path(&mut scene, Rect::new(0.0, 4.0, 4.0, 8.0));
        let clip0 = scene.add_clip(Clip {
            parent: None,
            path: left,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        });
        let clip1 = scene.add_clip(Clip {
            parent: Some(clip0),
            path: bottom_left,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        });
        let state = scene.add_state(State {
            clip: Some(clip1),
            ..State::default()
        });
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            full,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.0, 0.0, 1.0]),
            state,
        );
        let image = render_identity(&scene, 8, 8, 1, 0);
        for y in 0..8 {
            for x in 0..8 {
                let got = pixel(&image, x, y);
                let expected = if x < 4 && y >= 4 {
                    [0, 0, 255]
                } else {
                    [255, 255, 255]
                };
                assert_eq!(got, expected, "píxel ({x},{y})");
            }
        }
    }

    fn nested_rect_path(scene: &mut Scene) -> PathId {
        let mut builder = PathBuilder::new();
        builder.rect(Rect::new(1.0, 1.0, 9.0, 9.0));
        builder.move_to(Point::new(3.0, 3.0));
        builder.line_to(Point::new(7.0, 3.0));
        builder.line_to(Point::new(7.0, 7.0));
        builder.line_to(Point::new(3.0, 7.0));
        builder.close();
        scene.add_path(builder.finish())
    }

    #[test]
    fn even_odd_leaves_hole() {
        let dark = |rule: FillRule| -> Image {
            let mut scene = Scene::new();
            let path = nested_rect_path(&mut scene);
            let state = scene.add_state(State::default());
            let root = scene.root;
            push_fill(
                &mut scene,
                root,
                path,
                Matrix::identity(),
                rule,
                Paint::Rgb([0.0, 0.0, 0.0]),
                state,
            );
            render_identity(&scene, 10, 10, 1, 0)
        };
        let nonzero = dark(FillRule::NonZero);
        let evenodd = dark(FillRule::EvenOdd);
        assert_eq!(pixel(&nonzero, 7, 7), [0, 0, 0]);
        assert_eq!(pixel(&nonzero, 2, 2), [0, 0, 0]);
        assert_eq!(pixel(&evenodd, 5, 5), [255, 255, 255]);
        assert_eq!(pixel(&evenodd, 2, 2), [0, 0, 0]);
    }

    #[derive(Clone, Copy)]
    struct TilingCase {
        bbox: Rect,
        x_step: f64,
        y_step: f64,
        to_node: Matrix,
        cell_rect: Rect,
        cell_alpha: f32,
    }

    fn tiling_scene(width: u32, height: u32, case: TilingCase) -> Scene {
        let TilingCase {
            bbox,
            x_step,
            y_step,
            to_node,
            cell_rect,
            cell_alpha,
        } = case;
        let mut scene = Scene::new();
        let page_path = rect_path(
            &mut scene,
            Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
        );
        let cell_path = rect_path(&mut scene, cell_rect);
        let cell_state = scene.add_state(State {
            fill_alpha: cell_alpha,
            ..State::default()
        });
        let cell_paint = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        let cell = scene.add_node(Node {
            group: None,
            bbox: None,
            ops: vec![Op::Fill {
                path: cell_path,
                to_node: MatrixId(0),
                rule: FillRule::NonZero,
                paint: cell_paint,
                state: cell_state,
            }],
        });
        let state = scene.add_state(State::default());
        let root = scene.root;
        let tiling = scene.add_tiling(Tiling {
            cell,
            to_node,
            bbox,
            x_step,
            y_step,
        });
        push_fill(
            &mut scene,
            root,
            page_path,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Tiling(tiling),
            state,
        );
        scene
    }

    #[test]
    fn pattern_steps_greater_equal_smaller_negative_and_rotated() {
        // Paso mayor que la caja: huecos.
        let bbox = Rect::new(0.0, 0.0, 2.0, 2.0);
        let scene = tiling_scene(
            12,
            4,
            TilingCase {
                bbox,
                x_step: 4.0,
                y_step: 10.0,
                to_node: Matrix::identity(),
                cell_rect: bbox,
                cell_alpha: 1.0,
            },
        );
        let image = render_identity(&scene, 12, 4, 1, 0);
        for y in 0..4u32 {
            for x in 0..12u32 {
                let red = y < 2 && (x == 0 || x == 1 || x == 4 || x == 5 || x == 8 || x == 9);
                let expected = if red { [255, 0, 0] } else { [255, 255, 255] };
                assert_eq!(pixel(&image, x, y), expected, "paso mayor ({x},{y})");
            }
        }

        // Paso igual que la caja: todo cubierto.
        let bbox = Rect::new(0.0, 0.0, 2.0, 2.0);
        let scene = tiling_scene(
            8,
            8,
            TilingCase {
                bbox,
                x_step: 2.0,
                y_step: 2.0,
                to_node: Matrix::identity(),
                cell_rect: bbox,
                cell_alpha: 1.0,
            },
        );
        let image = render_identity(&scene, 8, 8, 1, 0);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(pixel(&image, x, y), [255, 0, 0], "paso igual ({x},{y})");
            }
        }

        // Paso menor que la caja: dos celdas por muestra.
        let bbox = Rect::new(0.0, 0.0, 4.0, 2.0);
        let scene = tiling_scene(
            8,
            2,
            TilingCase {
                bbox,
                x_step: 2.0,
                y_step: 10.0,
                to_node: Matrix::identity(),
                cell_rect: bbox,
                cell_alpha: 0.5,
            },
        );
        let image = render_identity(&scene, 8, 2, 1, 0);
        for y in 0..2 {
            for x in 0..8 {
                let got = pixel(&image, x, y);
                assert!(
                    dist(got, [255, 64, 64]) <= 2,
                    "paso menor ({x},{y}) = {got:?}"
                );
            }
        }

        // Paso negativo.
        let bbox = Rect::new(0.0, 0.0, 2.0, 2.0);
        let scene = tiling_scene(
            10,
            8,
            TilingCase {
                bbox,
                x_step: -3.0,
                y_step: -4.0,
                to_node: Matrix::identity(),
                cell_rect: bbox,
                cell_alpha: 1.0,
            },
        );
        let image = render_identity(&scene, 10, 8, 1, 0);
        for y in 0..8u32 {
            for x in 0..10u32 {
                let in_x = [0, 1, 3, 4, 6, 7, 9].contains(&x);
                let in_y = [0, 1, 4, 5].contains(&y);
                let expected = if in_x && in_y {
                    [255, 0, 0]
                } else {
                    [255, 255, 255]
                };
                assert_eq!(pixel(&image, x, y), expected, "paso negativo ({x},{y})");
            }
        }

        // Patrón girado 90 grados.
        let bbox = Rect::new(0.0, 0.0, 1.0, 1.0);
        let scene = tiling_scene(
            12,
            12,
            TilingCase {
                bbox,
                x_step: 2.0,
                y_step: 1.0,
                to_node: Matrix::new(0.0, 1.0, -1.0, 0.0, 8.0, 0.0),
                cell_rect: bbox,
                cell_alpha: 1.0,
            },
        );
        let image = render_identity(&scene, 12, 12, 1, 0);
        for y in 0..12u32 {
            for x in 0..12u32 {
                let expected = if y % 2 == 0 {
                    [255, 0, 0]
                } else {
                    [255, 255, 255]
                };
                assert_eq!(pixel(&image, x, y), expected, "girado ({x},{y})");
            }
        }
    }

    #[test]
    fn floating_origin_in_nested_patterns() {
        let mut zoomed = Scene::new();
        let cell_path = rect_path(&mut zoomed, Rect::new(0.25, 0.25, 0.75, 0.75));
        let cover_path = rect_path(&mut zoomed, Rect::new(0.0, 0.0, 1.0, 1.0));
        let state = zoomed.add_state(State::default());
        let bbox = Rect::new(0.0, 0.0, 1.0, 1.0);
        let red = zoomed.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        let mut cells = Vec::new();
        for _ in 0..20 {
            cells.push(zoomed.add_node(Node::default()));
        }
        for i in 0..20usize {
            let node = cells[i].index();
            if i == 19 {
                zoomed.nodes[node].ops.push(Op::Fill {
                    path: cell_path,
                    to_node: MatrixId(0),
                    rule: FillRule::NonZero,
                    paint: red,
                    state,
                });
            } else {
                let next = cells[i + 1];
                let tiling = zoomed.add_tiling(Tiling {
                    cell: next,
                    to_node: Matrix::scale(0.1, 0.1),
                    bbox,
                    x_step: 2.0,
                    y_step: 2.0,
                });
                let paint = zoomed.add_paint(Paint::Tiling(tiling));
                zoomed.nodes[node].ops.push(Op::Fill {
                    path: cover_path,
                    to_node: MatrixId(0),
                    rule: FillRule::NonZero,
                    paint,
                    state,
                });
            }
        }
        let root = zoomed.root.index();
        let tiling = zoomed.add_tiling(Tiling {
            cell: cells[0],
            to_node: Matrix::scale(0.1, 0.1),
            bbox,
            x_step: 2.0,
            y_step: 2.0,
        });
        let paint = zoomed.add_paint(Paint::Tiling(tiling));
        zoomed.nodes[root].ops.push(Op::Fill {
            path: cover_path,
            to_node: MatrixId(0),
            rule: FillRule::NonZero,
            paint,
            state,
        });
        let zoom_view = View {
            width: 4,
            height: 4,
            page_to_pixel: Matrix::scale(1e20, 1e20),
        };
        let zoomed_image = render(&zoomed, &zoom_view, &exact_options(1, 0)).unwrap();

        let plain = tiling_scene(
            4,
            4,
            TilingCase {
                bbox,
                x_step: 2.0,
                y_step: 2.0,
                to_node: Matrix::identity(),
                cell_rect: Rect::new(0.25, 0.25, 0.75, 0.75),
                cell_alpha: 1.0,
            },
        );
        let plain_image = render_identity(&plain, 4, 4, 1, 0);
        assert_eq!(zoomed_image, plain_image);
    }

    #[test]
    fn prepare_skips_fill_shapes_for_stroke_only_and_unused_paths() {
        let mut scene = Scene::new();
        let stroke_path = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let unused_path = rect_path(&mut scene, Rect::new(2.0, 0.0, 3.0, 1.0));
        let fill_path = rect_path(&mut scene, Rect::new(4.0, 0.0, 5.0, 1.0));
        let clip_path = rect_path(&mut scene, Rect::new(4.5, 0.0, 5.0, 1.0));
        let style = scene.add_stroke(StrokeStyle {
            width: 0.2,
            cap: crate::scene::LineCap::Butt,
            join: crate::scene::LineJoin::Miter,
            miter_limit: 10.0,
            dash: Vec::new(),
            dash_phase: 0.0,
        });
        let plain = scene.add_state(State::default());
        let clip = scene.add_clip(Clip {
            parent: None,
            path: clip_path,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        });
        let clipped = scene.add_state(State {
            clip: Some(clip),
            ..State::default()
        });
        let root = scene.root;
        let red = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        scene.nodes[root.index()].ops.push(Op::Stroke {
            path: stroke_path,
            to_node: MatrixId(0),
            style,
            paint: red,
            state: plain,
        });
        push_fill(
            &mut scene,
            root,
            fill_path,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.0, 0.0, 0.0]),
            clipped,
        );
        let prepared = prepare(&scene).unwrap();
        assert!(prepared.fill_shapes[stroke_path.index()].is_none());
        assert!(prepared.fill_shapes[unused_path.index()].is_none());
        assert!(prepared.fill_shapes[fill_path.index()].is_some());
        assert!(prepared.fill_shapes[clip_path.index()].is_some());
    }

    #[test]
    fn samples_one_is_center_and_seed_independent() {
        let mut scene = Scene::new();
        let inside = rect_path(&mut scene, Rect::new(0.25, 0.25, 0.75, 0.75));
        let outside = rect_path(&mut scene, Rect::new(0.0, 0.0, 0.4, 1.0));
        let state = scene.add_state(State::default());
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            inside,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([1.0, 0.0, 0.0]),
            state,
        );
        push_fill(
            &mut scene,
            root,
            outside,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.0, 0.0, 1.0]),
            state,
        );
        let a = render_identity(&scene, 1, 1, 1, 0);
        let b = render_identity(&scene, 1, 1, 1, 12345);
        assert_eq!(pixel(&a, 0, 0), [255, 0, 0]);
        assert_eq!(a, b);
    }

    fn deterministic_probe_scene() -> Scene {
        let mut scene = Scene::new();
        let full = rect_path(&mut scene, Rect::new(0.0, 0.0, 24.0, 16.0));
        let shape = circle_path(&mut scene, 12.0, 8.0, 6.3);
        let rect = rect_path(&mut scene, Rect::new(3.2, 2.1, 19.7, 13.4));
        let bg = scene.add_state(State::default());
        let half = scene.add_state(State {
            fill_alpha: 0.55,
            ..State::default()
        });
        let multiply = scene.add_state(State {
            blend: Blend::Multiply,
            fill_alpha: 0.8,
            ..State::default()
        });
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            full,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.9, 0.8, 0.7]),
            bg,
        );
        push_fill(
            &mut scene,
            root,
            shape,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.2, 0.6, 0.8]),
            half,
        );
        push_fill(
            &mut scene,
            root,
            rect,
            Matrix::identity(),
            FillRule::EvenOdd,
            Paint::Rgb([0.8, 0.2, 0.3]),
            multiply,
        );
        scene
    }

    #[test]
    fn seeds_produce_similar_images() {
        let scene = deterministic_probe_scene();
        let a = render_identity(&scene, 24, 16, 64, 0);
        let b = render_identity(&scene, 24, 16, 64, 1);
        let mut total = 0u64;
        for (x, y) in a.rgb.iter().zip(&b.rgb) {
            total += u64::from(x.abs_diff(*y));
        }
        let mean = total as f64 / a.rgb.len() as f64;
        assert!(mean <= 2.0, "dos semillas se separan {mean} de media");
    }

    #[test]
    #[ignore]
    fn thread_probe() {
        let scene = deterministic_probe_scene();
        let image = render_identity(&scene, 24, 16, 8, 0);
        let hex: String = image.rgb.iter().map(|b| format!("{b:02x}")).collect();
        println!("PROBE:{hex}");
    }

    #[test]
    fn thread_count_does_not_change_image() {
        let exe = std::env::current_exe().expect("ruta del test");
        let run_probe = |threads: &str| -> String {
            let output = std::process::Command::new(&exe)
                .arg("--exact")
                .arg("render::exact::tests::thread_probe")
                .arg("--ignored")
                .arg("--nocapture")
                .env("TESEO_THREADS", threads)
                .output()
                .expect("lanzar sonda");
            assert!(
                output.status.success(),
                "la sonda con {threads} hilos falló: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            stdout
                .lines()
                .find_map(|line| line.strip_prefix("PROBE:"))
                .expect("salida de la sonda")
                .to_string()
        };
        let one = run_probe("1");
        let ten = run_probe("10");
        assert_eq!(one, ten);
        let scene = deterministic_probe_scene();
        let local = render_identity(&scene, 24, 16, 8, 0);
        let local_hex: String = local.rgb.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(one, local_hex);
    }

    #[test]
    fn occlusion_is_bit_identical() {
        let mut scene = Scene::new();
        let full = rect_path(&mut scene, Rect::new(0.0, 0.0, 12.0, 12.0));
        let state_bg = scene.add_state(State {
            fill_alpha: 0.4,
            ..State::default()
        });
        let state_mult = scene.add_state(State {
            blend: Blend::Multiply,
            fill_alpha: 0.7,
            ..State::default()
        });
        let state_opaque = scene.add_state(State::default());
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            full,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.3, 0.6, 0.9]),
            state_bg,
        );
        for i in 0..20u32 {
            let x0 = f64::from((i * 7) % 11);
            let y0 = f64::from((i * 5) % 11);
            let path = rect_path(&mut scene, Rect::new(x0, y0, x0 + 3.5, y0 + 4.25));
            let state = if i % 3 == 0 {
                state_mult
            } else if i % 5 == 0 {
                state_opaque
            } else {
                state_bg
            };
            let paint = if i % 5 == 0 {
                Paint::Rgb([0.9, 0.1, 0.2])
            } else {
                Paint::Rgb([0.2, 0.8, 0.3])
            };
            push_fill(
                &mut scene,
                root,
                path,
                Matrix::identity(),
                FillRule::EvenOdd,
                paint,
                state,
            );
        }
        let view = identity_view(12, 12);
        let options = exact_options(4, 0);
        let with = render_with_occlusion(&scene, &view, &options, true).unwrap();
        let without = render_with_occlusion(&scene, &view, &options, false).unwrap();
        assert_eq!(with, without);
    }

    #[test]
    fn depth_limit_gives_clear_error() {
        let mut scene = Scene::new();
        let state = scene.add_state(State::default());
        let mut nodes = Vec::new();
        for _ in 0..301 {
            nodes.push(scene.add_node(Node::default()));
        }
        for i in 0..301usize {
            if i + 1 < nodes.len() {
                let node = nodes[i].index();
                scene.nodes[node].ops.push(Op::Child {
                    node: nodes[i + 1],
                    to_node: MatrixId(0),
                    state,
                });
            }
        }
        let root = scene.root.index();
        scene.nodes[root].ops.push(Op::Child {
            node: nodes[0],
            to_node: MatrixId(0),
            state,
        });
        let err = render(&scene, &identity_view(1, 1), &exact_options(1, 0)).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("300"), "{text}");
    }

    #[test]
    fn three_hundred_nested_groups_do_not_overflow_the_stack() {
        let mut scene = Scene::new();
        let rect = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let state = scene.add_state(State::default());
        let group = Group {
            isolated: false,
            knockout: false,
        };
        let red = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        let mut previous = scene.add_node(Node {
            group: Some(group),
            bbox: None,
            ops: vec![Op::Fill {
                path: rect,
                to_node: MatrixId(0),
                rule: FillRule::NonZero,
                paint: red,
                state,
            }],
        });
        for _ in 1..300 {
            previous = scene.add_node(Node {
                group: Some(group),
                bbox: None,
                ops: vec![Op::Child {
                    node: previous,
                    to_node: MatrixId(0),
                    state,
                }],
            });
        }
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Child {
            node: previous,
            to_node: MatrixId(0),
            state,
        });
        let image = render_identity(&scene, 4, 4, 1, 0);
        assert_eq!(pixel(&image, 0, 0), [255, 0, 0]);
        assert_eq!(pixel(&image, 3, 3), [255, 255, 255]);
    }

    #[test]
    fn three_hundred_nested_pattern_cells_do_not_overflow_the_stack() {
        let mut scene = Scene::new();
        let page = rect_path(&mut scene, Rect::new(0.0, 0.0, 4.0, 4.0));
        let cell_cover = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let state = scene.add_state(State::default());
        let bbox = Rect::new(0.0, 0.0, 1.0, 1.0);
        let red = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        let mut cell = scene.add_node(Node {
            group: None,
            bbox: None,
            ops: vec![Op::Fill {
                path: cell_cover,
                to_node: MatrixId(0),
                rule: FillRule::NonZero,
                paint: red,
                state,
            }],
        });
        for _ in 1..300 {
            let next = cell;
            let tiling = scene.add_tiling(Tiling {
                cell: next,
                to_node: Matrix::identity(),
                bbox,
                x_step: 1.0,
                y_step: 1.0,
            });
            let paint = scene.add_paint(Paint::Tiling(tiling));
            cell = scene.add_node(Node {
                group: None,
                bbox: None,
                ops: vec![Op::Fill {
                    path: cell_cover,
                    to_node: MatrixId(0),
                    rule: FillRule::NonZero,
                    paint,
                    state,
                }],
            });
        }
        let first = cell;
        let root = scene.root;
        let tiling = scene.add_tiling(Tiling {
            cell: first,
            to_node: Matrix::identity(),
            bbox,
            x_step: 1.0,
            y_step: 1.0,
        });
        push_fill(
            &mut scene,
            root,
            page,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Tiling(tiling),
            state,
        );
        let image = render_identity(&scene, 4, 4, 1, 0);
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(pixel(&image, x, y), [255, 0, 0], "píxel ({x},{y})");
            }
        }
    }

    #[test]
    fn non_invertible_matrix_paints_nothing() {
        let mut scene = Scene::new();
        let path = rect_path(&mut scene, Rect::new(0.0, 0.0, 4.0, 4.0));
        let state = scene.add_state(State::default());
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            path,
            Matrix::scale(0.0, 1.0),
            FillRule::NonZero,
            Paint::Rgb([1.0, 0.0, 0.0]),
            state,
        );
        let image = render_identity(&scene, 4, 4, 1, 0);
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(pixel(&image, x, y), [255, 255, 255]);
            }
        }
    }

    #[test]
    fn stroke_uses_stroke_alpha() {
        let mut scene = Scene::new();
        let mut builder = PathBuilder::new();
        builder.move_to(Point::new(0.0, 0.5));
        builder.line_to(Point::new(1.0, 0.5));
        let path = scene.add_path(builder.finish());
        let style = scene.add_stroke(StrokeStyle {
            width: 0.5,
            cap: crate::scene::LineCap::Butt,
            join: crate::scene::LineJoin::Miter,
            miter_limit: 10.0,
            dash: Vec::new(),
            dash_phase: 0.0,
        });
        let state = scene.add_state(State {
            stroke_alpha: 0.5,
            fill_alpha: 1.0,
            ..State::default()
        });
        let root = scene.root;
        let paint = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        scene.nodes[root.index()].ops.push(Op::Stroke {
            path,
            to_node: MatrixId(0),
            style,
            paint,
            state,
        });
        let image = render_identity(&scene, 1, 1, 1, 0);
        let got = pixel(&image, 0, 0);
        assert!(dist(got, [255, 128, 128]) <= 2, "{got:?}");
    }

    #[test]
    fn mesh_shading_interpolates_colors() {
        let mut scene = Scene::new();
        let path = rect_path(&mut scene, Rect::new(0.0, 0.0, 2.0, 2.0));
        let vertices = vec![
            MeshVertex {
                x: 0.0,
                y: 0.0,
                color: [255, 0, 0],
            },
            MeshVertex {
                x: 2.0,
                y: 0.0,
                color: [255, 0, 0],
            },
            MeshVertex {
                x: 0.0,
                y: 2.0,
                color: [255, 0, 0],
            },
            MeshVertex {
                x: 2.0,
                y: 2.0,
                color: [255, 0, 0],
            },
        ];
        let shading = scene.add_shading(Shading {
            kind: ShadingKind::LatticeMesh {
                columns: 2,
                rows: 2,
                vertices: vertices.into(),
            },
            background: None,
            bbox: None,
        });
        let state = scene.add_state(State::default());
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Shade {
            shading,
            to_node: MatrixId(0),
            state,
        });
        let _ = path;
        let image = render_identity(&scene, 2, 2, 1, 0);
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(pixel(&image, x, y), [255, 0, 0]);
            }
        }
    }

    #[test]
    fn function_shading_uses_inverse_of_matrix() {
        use crate::function::Function;
        use std::sync::Arc;

        let matrix = Matrix::new(0.0, 2.0, -2.0, 0.0, 4.0, 1.0);
        let f = Function::from_type4(
            b"{ 0.5 }",
            &[[0.0, 1.0], [0.0, 1.0]],
            &[[0.0, 1.0], [0.0, 1.0], [0.0, 1.0]],
        )
        .unwrap();
        let mut scene = Scene::new();
        let shading = scene.add_shading(Shading {
            kind: ShadingKind::FunctionBased {
                domain: [0.0, 1.0, 0.0, 1.0],
                matrix,
                function: Arc::new(f),
            },
            background: None,
            bbox: None,
        });
        let state = scene.add_state(State::default());
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Shade {
            shading,
            to_node: MatrixId(0),
            state,
        });
        let image = render_identity(&scene, 4, 4, 1, 0);
        let inv = matrix.invert().unwrap();
        let mut painted = 0usize;
        for y in 0..4u32 {
            for x in 0..4u32 {
                let p = Point::new(f64::from(x) + 0.5, f64::from(y) + 0.5);
                let q = inv.apply(p);
                let got = pixel(&image, x, y);
                if (0.0..=1.0).contains(&q.x) && (0.0..=1.0).contains(&q.y) {
                    let expected = [
                        (255.0 * q.x).round() as u8,
                        (255.0 * q.y).round() as u8,
                        128,
                    ];
                    assert!(
                        dist(got, expected) <= 1,
                        "({x},{y}): {got:?} != {expected:?}"
                    );
                    painted += 1;
                } else {
                    assert_eq!(got, [255, 255, 255], "fuera en ({x},{y})");
                }
            }
        }
        assert!(painted >= 4, "píxeles pintados: {painted}");

        // Una matriz sin inversa no pinta.
        let mut singular = Scene::new();
        let f = Function::from_type4(
            b"{ 0.5 }",
            &[[0.0, 1.0], [0.0, 1.0]],
            &[[0.0, 1.0], [0.0, 1.0], [0.0, 1.0]],
        )
        .unwrap();
        let shading = singular.add_shading(Shading {
            kind: ShadingKind::FunctionBased {
                domain: [0.0, 1.0, 0.0, 1.0],
                matrix: Matrix::scale(0.0, 1.0),
                function: Arc::new(f),
            },
            background: None,
            bbox: None,
        });
        let state = singular.add_state(State::default());
        let root = singular.root;
        singular.nodes[root.index()].ops.push(Op::Shade {
            shading,
            to_node: MatrixId(0),
            state,
        });
        let image = render_identity(&singular, 4, 4, 1, 0);
        for y in 0..4u32 {
            for x in 0..4u32 {
                assert_eq!(pixel(&image, x, y), [255, 255, 255]);
            }
        }
    }

    #[test]
    fn radial_shading_type3_paints() {
        use crate::function::Function;
        use std::sync::Arc;

        let f = Function::from_type2([0.0, 1.0], &[0.0, 0.0, 0.0], &[1.0, 1.0, 1.0], 1.0, None)
            .unwrap();
        let mut scene = Scene::new();
        let shading = scene.add_shading(Shading {
            kind: ShadingKind::Radial {
                coords: [0.0, 0.0, 0.0, 0.0, 0.0, 2.0],
                domain: [0.0, 1.0],
                function: Arc::new(f),
                extend: [false, true],
            },
            background: None,
            bbox: None,
        });
        let state = scene.add_state(State::default());
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Shade {
            shading,
            to_node: MatrixId(0),
            state,
        });
        let image = render_identity(&scene, 2, 2, 1, 0);
        let center = pixel(&image, 0, 0);
        assert!(dist(center, [90, 90, 90]) <= 2, "centro: {center:?}");
        let side = pixel(&image, 1, 0);
        assert!(dist(side, [202, 202, 202]) <= 2, "lado: {side:?}");
        assert_eq!(pixel(&image, 1, 1), [255, 255, 255]);
    }

    #[test]
    fn image_nearest_and_unsupported_flate() {
        let mut scene = Scene::new();
        let pixels: Vec<u8> = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];
        let image_id = scene.add_image(crate::scene::ImageSource {
            width: 2,
            height: 2,
            interpolate: false,
            data: ImageData::Rgb(pixels.into()),
        });
        let state = scene.add_state(State::default());
        let root = scene.root;
        let to_node = scene.add_matrix(Matrix::scale(2.0, 2.0));
        scene.nodes[root.index()].ops.push(Op::Image {
            image: image_id,
            to_node,
            state,
        });
        let image = render_identity(&scene, 2, 2, 1, 0);
        assert_eq!(pixel(&image, 0, 0), [0, 0, 255]);
        assert_eq!(pixel(&image, 1, 0), [255, 255, 0]);
        assert_eq!(pixel(&image, 0, 1), [255, 0, 0]);
        assert_eq!(pixel(&image, 1, 1), [0, 255, 0]);

        let mut flate = Scene::new();
        let source = crate::source::Source::from(vec![1, 2, 3]);
        let image_id = flate.add_image(crate::scene::ImageSource {
            width: 1,
            height: 1,
            interpolate: false,
            data: ImageData::Flate {
                source,
                range: 0..3,
                predictor: None,
            },
        });
        let state = flate.add_state(State::default());
        let root = flate.root;
        flate.nodes[root.index()].ops.push(Op::Image {
            image: image_id,
            to_node: MatrixId(0),
            state,
        });
        let err = render(&flate, &identity_view(1, 1), &exact_options(1, 0)).unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{err}");
    }

    #[test]
    fn image_first_row_is_at_y_one_with_inverted_view() {
        use crate::pages::{PageInfo, Rotate};
        use crate::syntax::Dict;
        use std::sync::Arc;

        let mut scene = Scene::new();
        let pixels: Vec<u8> = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];
        let image_id = scene.add_image(crate::scene::ImageSource {
            width: 2,
            height: 2,
            interpolate: false,
            data: ImageData::Rgb(pixels.into()),
        });
        let state = scene.add_state(State::default());
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Image {
            image: image_id,
            to_node: MatrixId(0),
            state,
        });
        let page = PageInfo {
            media_box: Rect::new(0.0, 0.0, 1.0, 1.0),
            crop_box: Rect::new(0.0, 0.0, 1.0, 1.0),
            rotate: Rotate::Deg0,
            user_unit: 1.0,
            resources: Arc::new(Dict::new()),
            contents: Vec::new(),
            group: None,
            annots: None,
        };
        let view = View::new(&page, 2);
        assert_eq!((view.width, view.height), (2, 2));
        let image = render(&scene, &view, &exact_options(1, 0)).unwrap();
        assert_eq!(pixel(&image, 0, 0), [255, 0, 0]);
        assert_eq!(pixel(&image, 1, 0), [0, 255, 0]);
        assert_eq!(pixel(&image, 0, 1), [0, 0, 255]);
        assert_eq!(pixel(&image, 1, 1), [255, 255, 0]);
    }

    #[test]
    fn non_isolated_group_general_composition() {
        let mut scene = Scene::new();
        let full = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let bg = scene.add_state(State::default());
        let inner = scene.add_state(State {
            fill_alpha: 0.5,
            ..State::default()
        });
        let inner_paint = scene.add_paint(Paint::Rgb([0.2, 0.8, 0.4]));
        let child = scene.add_node(Node {
            group: Some(Group {
                isolated: false,
                knockout: false,
            }),
            bbox: None,
            ops: vec![Op::Fill {
                path: full,
                to_node: MatrixId(0),
                rule: FillRule::NonZero,
                paint: inner_paint,
                state: inner,
            }],
        });
        let outer = scene.add_state(State {
            fill_alpha: 0.7,
            ..State::default()
        });
        let root = scene.root;
        push_fill(
            &mut scene,
            root,
            full,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Rgb([0.5, 0.25, 0.75]),
            bg,
        );
        scene.nodes[root.index()].ops.push(Op::Child {
            node: child,
            to_node: MatrixId(0),
            state: outer,
        });
        let got = pixel(&render_identity(&scene, 1, 1, 1, 0), 0, 0);
        assert!(dist(got, [101, 113, 160]) <= 2, "{got:?}");
    }

    #[test]
    fn child_without_group_rejects_state() {
        let mut scene = Scene::new();
        let full = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let normal = scene.add_state(State::default());
        let state = scene.add_state(State {
            blend: Blend::Multiply,
            ..State::default()
        });
        let red = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        let child = scene.add_node(Node {
            group: None,
            bbox: None,
            ops: vec![Op::Fill {
                path: full,
                to_node: MatrixId(0),
                rule: FillRule::NonZero,
                paint: red,
                state: normal,
            }],
        });
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Child {
            node: child,
            to_node: MatrixId(0),
            state,
        });
        let err = render(&scene, &identity_view(1, 1), &exact_options(1, 0)).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
    }

    #[test]
    fn glyph_outline_is_painted() {
        let mut scene = Scene::new();
        let glyph = crate::font::glyph_for_code(b'o');
        let to_node = Matrix::scale(80.0, -80.0).then(Matrix::translate(10.0, 50.0));
        let state = scene.add_state(State::default());
        let paint = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        let start = scene.glyphs.len() as u32;
        scene.glyphs.push(RunGlyph { glyph, x: 0.0 });
        let run = scene.add_run(GlyphRun {
            to_node,
            paint,
            glyphs: start..start + 1,
        });
        let root = scene.root;
        scene.nodes[root.index()]
            .ops
            .push(Op::Glyphs { run, state });
        let image = render_identity(&scene, 80, 80, 1, 0);
        let red = image
            .rgb
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|p| p.as_slice() == [255, 0, 0])
            .count();
        let white = image
            .rgb
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|p| p.as_slice() == [255, 255, 255])
            .count();
        assert!(red > 200, "píxeles rojos: {red}");
        assert!(white > 1000, "píxeles blancos: {white}");
    }

    /// `/Interpolate` es una sugerencia (ISO 32000-1, 8.9.5.3): no cambia nada.
    #[test]
    fn enlarged_interpolated_image_paints_like_a_plain_one() {
        let paint = |interpolate: bool| {
            let mut scene = Scene::new();
            let pixels = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 99, 199];
            let image = scene.add_image(crate::scene::ImageSource {
                width: 2,
                height: 2,
                interpolate,
                data: ImageData::Rgb(pixels.into()),
            });
            let state = scene.add_state(State::default());
            let root = scene.root;
            let to_node = scene.add_matrix(Matrix::scale(4.0, 4.0));
            scene.nodes[root.index()].ops.push(Op::Image {
                image,
                to_node,
                state,
            });
            render(&scene, &identity_view(4, 4), &exact_options(1, 0)).unwrap()
        };
        assert_eq!(paint(true).rgb, paint(false).rgb);
    }

    #[test]
    fn pattern_near_origin_does_not_paint_previous_cell() {
        let mut scene = Scene::new();
        let cover = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let cell_shape = rect_path(&mut scene, Rect::new(0.5, 0.0, 2.0, 1.0));
        let state = scene.add_state(State::default());
        let red = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
        let cell = scene.add_node(Node {
            group: None,
            bbox: None,
            ops: vec![Op::Fill {
                path: cell_shape,
                to_node: MatrixId(0),
                rule: FillRule::NonZero,
                paint: red,
                state,
            }],
        });
        let root = scene.root;
        let tiling = scene.add_tiling(Tiling {
            cell,
            to_node: Matrix::identity(),
            bbox: Rect::new(0.0, 0.0, 1.0, 1.0),
            x_step: 1.0,
            y_step: 1.0,
        });
        push_fill(
            &mut scene,
            root,
            cover,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Tiling(tiling),
            state,
        );
        let view = View {
            width: 1,
            height: 1,
            page_to_pixel: Matrix::scale(1e20, 1e20),
        };
        let image = render(&scene, &view, &exact_options(1, 0)).unwrap();
        assert_eq!(pixel(&image, 0, 0), [255, 255, 255]);
    }

    #[test]
    fn cells_over_interval_rejects_indexes_over_limit() {
        assert_eq!(
            cells_over_interval(0.0, 10.0, 0.0, 1.0, 1.0).unwrap(),
            (-1, 10)
        );
        for result in [
            cells_over_interval(1e16, 1e16, 0.0, 1.0, 1.0),
            cells_over_interval(0.0, 1.0, 0.0, 1.0, 0.0),
            cells_over_interval(f64::INFINITY, 1.0, 0.0, 1.0, 1.0),
            cells_over_interval(-1e20, -1e20, 0.0, 1.0, 1.0),
        ] {
            assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
        }
    }

    #[test]
    fn tiling_dense_and_sparse_paths_are_bit_identical() {
        let scene = tiling_scene(
            12,
            12,
            TilingCase {
                bbox: Rect::new(0.0, 0.0, 3.0, 2.0),
                x_step: 1.25,
                y_step: 1.75,
                to_node: Matrix::new(0.8, 0.6, -0.6, 0.8, 3.0, 1.0),
                cell_rect: Rect::new(0.25, 0.25, 2.5, 1.75),
                cell_alpha: 0.4,
            },
        );
        let view = identity_view(12, 12);
        let options = exact_options(8, 3);
        let dense = render_with_tiling_choice(&scene, &view, &options, Some(false)).unwrap();
        let sparse = render_with_tiling_choice(&scene, &view, &options, Some(true)).unwrap();
        let auto = render(&scene, &view, &options).unwrap();
        assert_eq!(dense, sparse);
        assert_eq!(dense, auto);
        assert!(
            dense
                .rgb
                .as_chunks::<3>()
                .0
                .iter()
                .any(|p| p.as_slice() != [255, 255, 255])
        );
    }

    #[test]
    fn rotated_tiny_step_pattern_keeps_the_cell_mean_tone() {
        let mut scene = Scene::new();
        let page_path = rect_path(&mut scene, Rect::new(0.0, 0.0, 64.0, 64.0));
        let cell_path = rect_path(&mut scene, Rect::new(0.0, 0.0, 5e-7, 1e-6));
        let state = scene.add_state(State::default());
        let black = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
        let cell = scene.add_node(Node {
            group: None,
            bbox: None,
            ops: vec![Op::Fill {
                path: cell_path,
                to_node: MatrixId(0),
                rule: FillRule::NonZero,
                paint: black,
                state,
            }],
        });
        let angle = 0.375f64;
        let c = angle.cos();
        let s = angle.sin();
        let to_node = Matrix::new(c, s, -s, c, 0.0, 0.0);
        let root = scene.root;
        let tiling = scene.add_tiling(Tiling {
            cell,
            to_node,
            bbox: Rect::new(0.0, 0.0, 1e-6, 1e-6),
            x_step: 1e-6,
            y_step: 1e-6,
        });
        push_fill(
            &mut scene,
            root,
            page_path,
            Matrix::identity(),
            FillRule::NonZero,
            Paint::Tiling(tiling),
            state,
        );
        let view = identity_view(64, 64);
        let options = exact_options(256, 0);
        let start = std::time::Instant::now();
        let image = render(&scene, &view, &options).unwrap();
        let elapsed = start.elapsed();
        eprintln!("patrón girado de paso 1e-6 en 64x64 con 256 muestras: {elapsed:?}");
        if !cfg!(debug_assertions) {
            assert!(
                elapsed < std::time::Duration::from_secs(1),
                "tardó {elapsed:?}"
            );
        }
        let mean = image.rgb.iter().map(|&b| f64::from(b)).sum::<f64>() / image.rgb.len() as f64;
        assert!(
            (mean - 127.5).abs() <= 2.0,
            "tono medio {mean} frente a 127.5"
        );
    }

    #[test]
    fn fractal_toy_timing() {
        let start = std::time::Instant::now();
        let mut scene = Scene::new();
        let base_path = rect_path(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let normal_state = scene.add_state(State::default());
        let multiply_state = scene.add_state(State {
            blend: Blend::Multiply,
            ..State::default()
        });
        let tint_state = scene.add_state(State {
            fill_alpha: 0.8,
            ..State::default()
        });
        let tint_paint = scene.add_paint(Paint::Rgb([0.8, 0.1, 0.1]));
        let mut previous = scene.add_node(Node {
            group: Some(Group {
                isolated: true,
                knockout: false,
            }),
            bbox: Some(Rect::new(0.0, 0.0, 1.0, 1.0)),
            ops: vec![Op::Fill {
                path: base_path,
                to_node: MatrixId(0),
                rule: FillRule::NonZero,
                paint: tint_paint,
                state: tint_state,
            }],
        });
        let positions = [(0.0, 0.0), (0.5, 0.0), (0.0, 0.5), (0.5, 0.5), (0.25, 0.25)];
        for level in 1..=11usize {
            let mut ops = Vec::new();
            for (i, &(tx, ty)) in positions.iter().enumerate() {
                let to_node =
                    scene.add_matrix(Matrix::scale(0.5, 0.5).then(Matrix::translate(tx, ty)));
                let state = if i % 3 == 0 {
                    multiply_state
                } else {
                    normal_state
                };
                ops.push(Op::Child {
                    node: previous,
                    to_node,
                    state,
                });
            }
            previous = scene.add_node(Node {
                group: Some(Group {
                    isolated: level % 2 == 0,
                    knockout: false,
                }),
                bbox: Some(Rect::new(0.0, 0.0, 1.0, 1.0)),
                ops,
            });
        }
        let root = scene.root.index();
        scene.nodes[root].ops.push(Op::Child {
            node: previous,
            to_node: MatrixId(0),
            state: normal_state,
        });
        let view = View {
            width: 200,
            height: 200,
            page_to_pixel: Matrix::scale(200.0, 200.0),
        };
        let image = render(&scene, &view, &exact_options(16, 0)).unwrap();
        let elapsed = start.elapsed();
        assert_eq!((image.width, image.height), (200, 200));
        eprintln!("fractal_toy: {elapsed:?}");
    }
}
