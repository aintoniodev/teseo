//! Aceleración de páginas formadas solo por mallas de sombreado.
//!
//! La página se evalúa por muestra: primero se obtiene el triángulo visible de
//! cada malla con un búfer de visibilidad y después se compone el color en el
//! punto. Los píxeles junto a pliegues se refinan con varias muestras.

use super::geometry::{
    GeomSpec, MeshBlocks, rasterize_refined_tiles, rasterize_tiles, transform_into,
};
use super::program::{
    CGroup, CMask, CNode, COp, CShade, CompiledProgram, GeometrySource, RectClip, SampleScratch,
};
use super::validate_scene;
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, ClipId, NodeId, Op, Scene, Segment, ShadingId, SoftMask};
use crate::shading::ShadingKind;
use crate::view::View;
use std::collections::HashMap;
use std::sync::Mutex;

/// Muestras usadas en píxeles marcados como pliegue o borde.
const REFINE_SAMPLES: usize = 16;
/// Salto máximo de celdas de la rejilla entre muestras vecinas de una zona lisa.
const FOLD_CELL_JUMP: u64 = 64;
/// Diferencia máxima, sobre 255, entre las cuatro esquinas de un píxel liso.
const CORNER_COLOR_JUMP: f32 = 24.0;

/// Página reconocida como solo de mallas, con su programa compilado.
pub(super) struct MeshAccel {
    program: CompiledProgram,
    geoms: Vec<GeomSpec>,
}

/// Reconoce una escena de solo mallas. Devuelve `None` si debe seguir por el
/// camino general.
pub(super) fn recognize(scene: &Scene, view: &View) -> Result<Option<MeshAccel>, Error> {
    validate_scene(scene)?;
    let Some(root_node) = scene.nodes.get(scene.root.index()) else {
        return Ok(None);
    };
    if let Some(group) = root_node.group
        && group.knockout
    {
        return Ok(None);
    }
    let mut compiler = Compiler {
        scene,
        geoms: Vec::new(),
        geom_map: HashMap::new(),
        budget: 20_000,
        has_shade: false,
    };
    let Some(root) = compiler.compile_node(scene.root, view.page_to_pixel, 0) else {
        return Ok(None);
    };
    if !compiler.has_shade {
        return Ok(None);
    }
    let flat: Option<Vec<CShade>> = if root.bbox.is_none()
        && root.ops.iter().all(|op| match op {
            COp::Shade(shade) => {
                shade.clips.is_empty()
                    && shade.mask.as_ref().is_none_or(|mask| mask.single.is_some())
            }
            COp::Group(_) => false,
        }) {
        Some(
            root.ops
                .iter()
                .filter_map(|op| match op {
                    COp::Shade(shade) => Some(shade.clone()),
                    COp::Group(_) => None,
                })
                .collect(),
        )
    } else {
        None
    };
    let program = CompiledProgram {
        root,
        geom_count: compiler.geoms.len(),
        flat,
    };
    Ok(Some(MeshAccel {
        program,
        geoms: compiler.geoms,
    }))
}

enum Clips {
    Empty,
    Some(Vec<RectClip>),
}

enum MaskOutcome {
    Zero,
    Mask(Box<CMask>),
}

struct Compiler<'a> {
    scene: &'a Scene,
    geoms: Vec<GeomSpec>,
    geom_map: HashMap<(ShadingId, [u64; 6]), usize>,
    budget: usize,
    has_shade: bool,
}

impl<'a> Compiler<'a> {
    fn compile_node(
        &mut self,
        node_id: NodeId,
        node_to_device: Matrix,
        depth: usize,
    ) -> Option<CNode> {
        if depth > 300 || self.budget == 0 {
            return None;
        }
        self.budget -= 1;
        let node = self.scene.nodes.get(node_id.index())?;
        let inv_device = node_to_device.invert()?;
        let mut ops = Vec::with_capacity(node.ops.len());
        for op in &node.ops {
            match *op {
                Op::Shade {
                    shading,
                    to_node,
                    state,
                } => {
                    if let Some(compiled) =
                        self.compile_shade(shading, to_node, state, &node_to_device, depth)?
                    {
                        ops.push(COp::Shade(compiled));
                    }
                }
                Op::Child {
                    node: child,
                    to_node,
                    state,
                } => {
                    if let Some(compiled) =
                        self.compile_child(child, to_node, state, &node_to_device, depth)?
                    {
                        ops.push(COp::Group(compiled));
                    }
                }
                _ => return None,
            }
        }
        Some(CNode {
            bbox: node.bbox,
            inv_device,
            ops,
        })
    }

    fn compile_clips(&self, clip: Option<ClipId>, node_to_device: &Matrix) -> Option<Clips> {
        let mut out = Vec::new();
        let mut current = clip;
        let mut steps = 0usize;
        while let Some(id) = current {
            steps += 1;
            if steps > self.scene.clips.len() + 1 {
                return None;
            }
            let item = self.scene.clips.get(id.index())?;
            if item.to_node.invert().is_none() {
                return Some(Clips::Empty);
            }
            let rect = rectangle_path(self.scene, item.path)?;
            if rect.width() <= 0.0 || rect.height() <= 0.0 {
                return Some(Clips::Empty);
            }
            let clip_to_device = item.to_node.then(*node_to_device);
            let Some(inv) = clip_to_device.invert() else {
                return Some(Clips::Empty);
            };
            out.push(RectClip { inv, rect });
            current = item.parent;
        }
        Some(Clips::Some(out))
    }

    fn compile_mask(
        &mut self,
        mask: &SoftMask,
        node_to_device: &Matrix,
        depth: usize,
    ) -> Option<MaskOutcome> {
        if mask.to_node.invert().is_none() {
            return Some(MaskOutcome::Zero);
        }
        let mask_node = self.scene.nodes.get(mask.node.index())?;
        if let Some(group) = mask_node.group
            && group.knockout
        {
            return None;
        }
        let mask_to_device = mask.to_node.then(*node_to_device);
        let node = self.compile_node(mask.node, mask_to_device, depth + 1)?;
        let single = if node.ops.len() == 1 {
            match &node.ops[0] {
                COp::Shade(shade)
                    if shade.mask.is_none()
                        && shade.clips.is_empty()
                        && shade.blend == Blend::Normal =>
                {
                    Some(shade.clone())
                }
                _ => None,
            }
        } else {
            None
        };
        Some(MaskOutcome::Mask(Box::new(CMask { node, single })))
    }

    fn compile_shade(
        &mut self,
        shading: ShadingId,
        to_node: crate::scene::MatrixId,
        state_id: crate::scene::StateId,
        node_to_device: &Matrix,
        depth: usize,
    ) -> Option<Option<CShade>> {
        let shade = self.scene.shadings.get(shading.index())?;
        let ShadingKind::LatticeMesh { columns, rows, .. } = &shade.kind else {
            return None;
        };
        let state = self.scene.states.get(state_id.index())?;
        let clips = match self.compile_clips(state.clip, node_to_device)? {
            Clips::Empty => return Some(None),
            Clips::Some(clips) => clips,
        };
        let to_mat = self.scene.matrices.get(to_node.index()).copied()?;
        if to_mat.invert().is_none() {
            return Some(None);
        }
        let op_to_device = to_mat.then(*node_to_device);
        let inv_device = op_to_device.invert()?;
        let mask = match &state.soft_mask {
            None => None,
            Some(mask) => match self.compile_mask(mask, node_to_device, depth)? {
                MaskOutcome::Zero => return Some(None),
                MaskOutcome::Mask(compiled) => Some(compiled),
            },
        };
        if state.fill_alpha <= 0.0 {
            return Some(None);
        }
        let key = (shading, matrix_bits(&op_to_device));
        let geom = if let Some(&index) = self.geom_map.get(&key) {
            index
        } else {
            let index = self.geoms.len();
            self.geoms.push(GeomSpec {
                shading,
                device: op_to_device,
                inv_device,
                cols: *columns as usize,
                rows: *rows as usize,
            });
            self.geom_map.insert(key, index);
            index
        };
        self.has_shade = true;
        Some(Some(CShade {
            geom,
            alpha: state.fill_alpha,
            blend: state.blend,
            clips,
            shading_bbox: shade.bbox,
            shading_inv: inv_device,
            mask,
        }))
    }

    fn compile_child(
        &mut self,
        child_id: NodeId,
        to_node: crate::scene::MatrixId,
        state_id: crate::scene::StateId,
        node_to_device: &Matrix,
        depth: usize,
    ) -> Option<Option<CGroup>> {
        let state = self.scene.states.get(state_id.index())?;
        let child_meta = self.scene.nodes.get(child_id.index())?;
        let to_mat = self.scene.matrices.get(to_node.index()).copied()?;
        if to_mat.invert().is_none() {
            return Some(None);
        }
        let Some(group) = child_meta.group else {
            if state.blend != Blend::Normal
                || state.fill_alpha != 1.0
                || state.stroke_alpha != 1.0
                || state.soft_mask.is_some()
            {
                return None;
            }
            let clips = match self.compile_clips(state.clip, node_to_device)? {
                Clips::Empty => return Some(None),
                Clips::Some(clips) => clips,
            };
            let child_to_device = to_mat.then(*node_to_device);
            let child = self.compile_node(child_id, child_to_device, depth + 1)?;
            return Some(Some(CGroup {
                child,
                alpha: 1.0,
                blend: Blend::Normal,
                clips,
                mask: None,
                has_group: false,
                isolated: false,
            }));
        };
        if group.knockout {
            return None;
        }
        if state.fill_alpha <= 0.0 {
            return Some(None);
        }
        let clips = match self.compile_clips(state.clip, node_to_device)? {
            Clips::Empty => return Some(None),
            Clips::Some(clips) => clips,
        };
        let mask = match &state.soft_mask {
            None => None,
            Some(mask) => match self.compile_mask(mask, node_to_device, depth)? {
                MaskOutcome::Zero => return Some(None),
                MaskOutcome::Mask(compiled) => Some(compiled),
            },
        };
        let child_to_device = to_mat.then(*node_to_device);
        let child = self.compile_node(child_id, child_to_device, depth + 1)?;
        Some(Some(CGroup {
            child,
            alpha: state.fill_alpha,
            blend: state.blend,
            clips,
            mask,
            has_group: true,
            isolated: group.isolated,
        }))
    }
}

fn matrix_bits(m: &Matrix) -> [u64; 6] {
    [
        m.a.to_bits(),
        m.b.to_bits(),
        m.c.to_bits(),
        m.d.to_bits(),
        m.e.to_bits(),
        m.f.to_bits(),
    ]
}

/// Rectángulo de un trazado con cuatro esquinas alineadas con los ejes.
fn rectangle_path(scene: &Scene, path: crate::scene::PathId) -> Option<Rect> {
    let data = scene.paths.get(path)?;
    let mut segments = data.segments();
    let Segment::Move(p0) = segments.next()? else {
        return None;
    };
    let mut points = [p0; 4];
    for slot in points.iter_mut().skip(1) {
        let Segment::Line(p) = segments.next()? else {
            return None;
        };
        *slot = p;
    }
    match segments.next() {
        Some(Segment::Close) => {}
        Some(_) => return None,
        None => {}
    }
    if segments.next().is_some() || !points.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
        return None;
    }
    let min_x = points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let max_x = points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let min_y = points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
    let max_y = points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
    let scale = 1.0 + max_x.abs().max(max_y.abs());
    let eps = 1e-9 * scale;
    let mut matched = [false; 4];
    for point in points {
        let x_ok = (point.x - min_x).abs() <= eps || (point.x - max_x).abs() <= eps;
        let y_ok = (point.y - min_y).abs() <= eps || (point.y - max_y).abs() <= eps;
        if !x_ok || !y_ok {
            return None;
        }
        let x_bit = usize::from((point.x - min_x).abs() > eps);
        let y_bit = usize::from((point.y - min_y).abs() > eps);
        let corner = x_bit * 2 + y_bit;
        if matched[corner] {
            return None;
        }
        matched[corner] = true;
    }
    Some(Rect::new(min_x, min_y, max_x, max_y))
}

/// Tiempos de cada fase del dibujo de mallas, en segundos.
#[derive(Debug, Clone, Copy, Default)]
pub struct MeshTimings {
    pub transform: f64,
    pub visibility: f64,
    pub refine: f64,
    pub compose: f64,
    pub refined_pixels: usize,
}

impl MeshTimings {
    pub fn total(&self) -> f64 {
        self.transform + self.visibility + self.refine + self.compose
    }
}

fn mesh_vertices<'a>(
    scene: &'a Scene,
    spec: &GeomSpec,
) -> Result<&'a [crate::shading::MeshVertex], Error> {
    let shade = scene
        .shadings
        .get(spec.shading.index())
        .ok_or_else(|| Error::Invalid("sombreado inexistente".into()))?;
    let ShadingKind::LatticeMesh { vertices, .. } = &shade.kind else {
        return Err(Error::Invalid("sombreado no es malla".into()));
    };
    Ok(vertices)
}

impl MeshAccel {
    pub(super) fn render(&self, scene: &Scene, view: &View) -> Result<(Image, MeshTimings), Error> {
        let width = view.width as usize;
        let height = view.height as usize;
        let mut times = MeshTimings::default();
        let frame = Frame::new(width);
        let (base_vis, prepared) = self.base_visibility(scene, width, height, &mut times)?;
        let t0 = std::time::Instant::now();
        let packed_geoms = pack_geoms(&base_vis, &self.geoms, width, height);
        times.refine += t0.elapsed().as_secs_f64();
        let source = SceneGeoms {
            scene,
            geoms: &self.geoms,
        };
        let flags = Mutex::new(vec![0u8; width * height]);
        let fold = FoldContext {
            packed: &packed_geoms,
            prepared: &prepared,
        };
        let t = std::time::Instant::now();
        let mut rgb = compose_base(
            &self.program,
            &base_vis,
            &source,
            width,
            height,
            &flags,
            &fold,
        );
        times.compose += t.elapsed().as_secs_f64();
        let flags = flags.into_inner().unwrap();
        let t0 = std::time::Instant::now();
        let refined_samples = frame.build_refined(&flags);
        times.refined_pixels = refined_samples.pixels.len();
        let offsets = refine_offsets(scene, &self.geoms, refined_samples.pixels.len());
        drop(flags);
        times.refine += t0.elapsed().as_secs_f64();
        drop(base_vis);
        if !refined_samples.pixels.is_empty() {
            let refined_vis =
                self.refined_visibility(&refined_samples, &offsets, &prepared, &mut times)?;
            let t = std::time::Instant::now();
            let locked = Mutex::new(&mut rgb[..]);
            compose_refined(
                &self.program,
                &refined_vis,
                &source,
                &refined_samples,
                &offsets,
                &locked,
            );
            times.compose += t.elapsed().as_secs_f64();
        }
        Ok((
            Image {
                width: width as u32,
                height: height as u32,
                rgb,
            },
            times,
        ))
    }

    fn base_visibility(
        &self,
        scene: &Scene,
        width: usize,
        height: usize,
        times: &mut MeshTimings,
    ) -> Result<(Vec<Vec<u32>>, Vec<PreparedGeom>), Error> {
        let mut out = Vec::with_capacity(self.geoms.len());
        let mut prepared = Vec::with_capacity(self.geoms.len());
        for spec in &self.geoms {
            let vertices = mesh_vertices(scene, spec)?;
            let count = spec.cols * spec.rows;
            let mut device = vec![[0.0f32; 2]; count];
            let t0 = std::time::Instant::now();
            transform_into(vertices, spec.cols, spec.rows, &spec.device, &mut device);
            times.transform += t0.elapsed().as_secs_f64();
            let t1 = std::time::Instant::now();
            let hierarchy = MeshBlocks::build(&device, spec.cols, spec.rows);
            let vis = rasterize_tiles(&hierarchy, &device, width, height);
            times.visibility += t1.elapsed().as_secs_f64();
            out.push(vis);
            prepared.push(PreparedGeom { device, hierarchy });
        }
        Ok((out, prepared))
    }

    fn refined_visibility(
        &self,
        samples: &RefinedSamples,
        offsets: &[[f32; 2]],
        prepared: &[PreparedGeom],
        times: &mut MeshTimings,
    ) -> Result<Vec<Vec<u32>>, Error> {
        let mut out = Vec::with_capacity(self.geoms.len());
        for (spec, geom) in self.geoms.iter().zip(prepared.iter()) {
            let count = spec.cols * spec.rows;
            let t1 = std::time::Instant::now();
            out.push(rasterize_refined_tiles(
                &geom.hierarchy,
                &geom.device[..count],
                samples.width,
                &samples.pixels,
                offsets,
            ));
            times.refine += t1.elapsed().as_secs_f64();
        }
        Ok(out)
    }
}

/// Vértices en dispositivo y jerarquía ya construidos para una malla.
struct PreparedGeom {
    device: Vec<[f32; 2]>,
    hierarchy: MeshBlocks,
}

struct Frame {
    width: usize,
}

impl Frame {
    fn new(width: usize) -> Self {
        Self { width }
    }

    fn build_refined(&self, flags: &[u8]) -> RefinedSamples {
        let mut pixels = Vec::new();
        for (index, &flag) in flags.iter().enumerate() {
            if flag != 0 {
                pixels.push(index as u32);
            }
        }
        RefinedSamples {
            width: self.width,
            pixels,
        }
    }
}

struct RefinedSamples {
    width: usize,
    pixels: Vec<u32>,
}

/// Muestras por píxel según cuántas celdas de la malla más fina caben en un
/// píxel: con píxeles que cubren mucha rejilla, la integral pide más muestras.
fn refine_sample_count(scene: &Scene, geoms: &[GeomSpec]) -> usize {
    let mut worst = 0.0f64;
    for spec in geoms {
        let Some(shade) = scene.shadings.get(spec.shading.index()) else {
            continue;
        };
        let ShadingKind::LatticeMesh { vertices, .. } = &shade.kind else {
            continue;
        };
        let Some(first) = vertices.first() else {
            continue;
        };
        let mut min_x = f64::from(first.x);
        let mut max_x = min_x;
        let mut min_y = f64::from(first.y);
        let mut max_y = min_y;
        for vertex in vertices.iter().skip(1) {
            min_x = min_x.min(f64::from(vertex.x));
            max_x = max_x.max(f64::from(vertex.x));
            min_y = min_y.min(f64::from(vertex.y));
            max_y = max_y.max(f64::from(vertex.y));
        }
        let cells = (spec.cols as f64 - 1.0) * (spec.rows as f64 - 1.0);
        if cells <= 0.0 {
            continue;
        }
        let area = (max_x - min_x).max(0.0) * (max_y - min_y).max(0.0);
        let cell_side = (area / cells).sqrt();
        let det = spec.device.determinant().abs();
        let projected = cell_side * det.sqrt();
        if projected > 1e-12 && projected.is_finite() {
            worst = worst.max(1.0 / projected);
        }
    }
    if worst <= 3.0 {
        REFINE_SAMPLES
    } else {
        (32.0 * worst / 3.0).ceil().clamp(32.0, 64.0) as usize
    }
}

/// Patrón de muestras en el cuadrado unidad, secuencia R2 (no alineado).
fn refine_offsets(scene: &Scene, geoms: &[GeomSpec], refined_pixels: usize) -> Vec<[f32; 2]> {
    let mut count = refine_sample_count(scene, geoms);
    if refined_pixels > 0 && refined_pixels < 8192 {
        count = count.max(64);
    }
    const PLASTIC: f64 = 1.324_717_957_244_746;
    let alpha1 = 1.0 / PLASTIC;
    let alpha2 = 1.0 / (PLASTIC * PLASTIC);
    (0..count)
        .map(|i| {
            let f = (i + 1) as f64;
            let x = (0.5 + f * alpha1).fract();
            let y = (0.5 + f * alpha2).fract();
            [x as f32, y as f32]
        })
        .collect()
}

enum PackedCells {
    U32(Vec<u32>),
    U64(Vec<u64>),
}

fn pack_geoms(
    base_vis: &[Vec<u32>],
    geoms: &[GeomSpec],
    width: usize,
    height: usize,
) -> Vec<PackedCells> {
    let sample_w = width + 1;
    let sample_h = height + 1;
    geoms
        .iter()
        .enumerate()
        .map(|(g, spec)| {
            pack_cells(
                &base_vis[g],
                spec.cols - 1,
                spec.rows - 1,
                sample_w,
                sample_h,
            )
        })
        .collect()
}

/// Contexto para detectar pliegues al mismo tiempo que se compone la base.
struct FoldContext<'a> {
    packed: &'a [PackedCells],
    prepared: &'a [PreparedGeom],
}

fn pack_cells(
    vis: &[u32],
    cells_x: usize,
    cells_y: usize,
    width: usize,
    height: usize,
) -> PackedCells {
    let narrow = cells_x < 0x10000 && cells_y < 0x10000;
    if narrow {
        let out = vec![0u32; width * height];
        let chunk = height.div_ceil(pool::thread_count() * 4).max(1);
        let out = Mutex::new(out);
        pool::parallel_chunks(height, chunk, |_worker, rows| {
            let mut local = Vec::with_capacity((rows.end - rows.start) * width);
            for row in rows.clone() {
                let base = row * width;
                for col in 0..width {
                    let key = vis[base + col];
                    if key == 0 {
                        local.push(u32::MAX);
                    } else {
                        let cell = ((key - 1) / 2) as usize;
                        let cx = (cell % cells_x) as u32;
                        let cy = (cell / cells_x) as u32;
                        local.push((cy << 16) | cx);
                    }
                }
            }
            let start = rows.start * width;
            out.lock().unwrap()[start..start + local.len()].copy_from_slice(&local);
        });
        return PackedCells::U32(out.into_inner().unwrap());
    }
    let out = vec![0u64; width * height];
    let chunk = height.div_ceil(pool::thread_count() * 4).max(1);
    let out = Mutex::new(out);
    pool::parallel_chunks(height, chunk, |_worker, rows| {
        let mut local = Vec::with_capacity((rows.end - rows.start) * width);
        for row in rows.clone() {
            let base = row * width;
            for col in 0..width {
                let key = vis[base + col];
                if key == 0 {
                    local.push(u64::MAX);
                } else {
                    let cell = ((key - 1) / 2) as usize;
                    let cx = (cell % cells_x) as u64;
                    let cy = (cell / cells_x) as u64;
                    local.push((cy << 32) | cx);
                }
            }
        }
        let start = rows.start * width;
        out.lock().unwrap()[start..start + local.len()].copy_from_slice(&local);
    });
    PackedCells::U64(out.into_inner().unwrap())
}

/// Marca de cuatro píxeles seguidos que necesitan la comprobación completa.
fn fold4_mask(packed: &[PackedCells], sample_w: usize, col: usize, row: usize, jump: u64) -> u32 {
    let mut mask = 0u32;
    for cells in packed {
        match cells {
            PackedCells::U32(data) => {
                let i00 = row * sample_w + col;
                let i10 = i00 + 1;
                let i01 = i00 + sample_w;
                let i11 = i01 + 1;
                let a = [data[i00], data[i00 + 1], data[i00 + 2], data[i00 + 3]];
                let b = [data[i10], data[i10 + 1], data[i10 + 2], data[i10 + 3]];
                let c = [data[i01], data[i01 + 1], data[i01 + 2], data[i01 + 3]];
                let d = [data[i11], data[i11 + 1], data[i11 + 2], data[i11 + 3]];
                mask |= crate::sys::fold4_u32(a, b, c, d, jump as u32);
            }
            PackedCells::U64(data) => {
                for k in 0..4 {
                    let col = col + k;
                    let i00 = row * sample_w + col;
                    let i10 = i00 + 1;
                    let i01 = i00 + sample_w;
                    let i11 = i01 + 1;
                    let corners = [data[i00], data[i10], data[i01], data[i11]];
                    if corners.contains(&u64::MAX) {
                        mask |= 1 << k;
                        continue;
                    }
                    let mut min_x = u64::MAX;
                    let mut max_x = 0u64;
                    let mut min_y = u64::MAX;
                    let mut max_y = 0u64;
                    for &corner in &corners {
                        let x = corner & 0xffff_ffff;
                        let y = corner >> 32;
                        min_x = min_x.min(x);
                        max_x = max_x.max(x);
                        min_y = min_y.min(y);
                        max_y = max_y.max(y);
                    }
                    if max_x - min_x > jump || max_y - min_y > jump {
                        mask |= 1 << k;
                    }
                }
            }
        }
    }
    mask
}

#[allow(clippy::too_many_arguments)]
fn pixel_is_fold(
    packed_geoms: &[PackedCells],
    sample_w: usize,
    col: usize,
    row: usize,
    jump: u64,
    prepared: &[PreparedGeom],
    stack: &mut Vec<(u8, u32)>,
) -> bool {
    let i00 = row * sample_w + col;
    let i10 = i00 + 1;
    let i01 = i00 + sample_w;
    let i11 = i01 + 1;
    let mut needs_touch = false;
    for packed in packed_geoms {
        match packed {
            PackedCells::U32(data) => {
                let corners = [data[i00], data[i10], data[i01], data[i11]];
                let bg = corners.iter().filter(|&&v| v == u32::MAX).count();
                if bg > 0 {
                    if bg < 4 {
                        return true;
                    }
                    needs_touch = true;
                    continue;
                }
                let mut min_x = u32::MAX;
                let mut max_x = 0u32;
                let mut min_y = u32::MAX;
                let mut max_y = 0u32;
                for &corner in &corners {
                    let x = corner & 0xffff;
                    let y = corner >> 16;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
                if u64::from(max_x - min_x) > jump || u64::from(max_y - min_y) > jump {
                    return true;
                }
            }
            PackedCells::U64(data) => {
                let corners = [data[i00], data[i10], data[i01], data[i11]];
                let bg = corners.iter().filter(|&&v| v == u64::MAX).count();
                if bg > 0 {
                    if bg < 4 {
                        return true;
                    }
                    needs_touch = true;
                    continue;
                }
                let mut min_x = u64::MAX;
                let mut max_x = 0u64;
                let mut min_y = u64::MAX;
                let mut max_y = 0u64;
                for &corner in &corners {
                    let x = corner & 0xffff_ffff;
                    let y = corner >> 32;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
                if max_x - min_x > jump || max_y - min_y > jump {
                    return true;
                }
            }
        }
    }
    if needs_touch {
        for geom in prepared {
            if geom.hierarchy.touches_pixel(&geom.device, col, row, stack) {
                return true;
            }
        }
    }
    false
}

struct SceneGeoms<'a> {
    scene: &'a Scene,
    geoms: &'a [GeomSpec],
}

impl GeometrySource for SceneGeoms<'_> {
    fn color(
        &self,
        geom: usize,
        tri_key: u32,
        p_dev: Point,
        scratch: &mut SampleScratch,
    ) -> Option<[f32; 3]> {
        let cache = &mut scratch.tri_cache[geom];
        if cache.key != tri_key {
            let spec = &self.geoms[geom];
            let shade = &self.scene.shadings[spec.shading.index()];
            let ShadingKind::LatticeMesh {
                columns, vertices, ..
            } = &shade.kind
            else {
                return None;
            };
            let cols = *columns as usize;
            let cells_x = cols - 1;
            let tri = (tri_key - 1) as usize;
            let cell = tri / 2;
            let second = tri & 1 != 0;
            let cy = cell / cells_x;
            let cx = cell % cells_x;
            let row0 = cy * cols;
            let row1 = row0 + cols;
            let i00 = row0 + cx;
            let i10 = i00 + 1;
            let i01 = row1 + cx;
            let i11 = i01 + 1;
            let (a, b, c) = if second {
                (vertices[i01], vertices[i10], vertices[i11])
            } else {
                (vertices[i00], vertices[i01], vertices[i10])
            };
            let (ax, ay) = (f64::from(a.x), f64::from(a.y));
            let (bx, by) = (f64::from(b.x), f64::from(b.y));
            let (cx_, cy_) = (f64::from(c.x), f64::from(c.y));
            let d = (bx - ax) * (cy_ - ay) - (by - ay) * (cx_ - ax);
            cache.key = tri_key;
            if d == 0.0 {
                return None;
            }
            let inv = &spec.inv_device;
            let kx = [by - cy_, cy_ - ay, ay - by];
            let ky = [cx_ - bx, ax - cx_, bx - ax];
            let k0 = [bx * cy_ - by * cx_, cx_ * ay - cy_ * ax, ax * by - ay * bx];
            for ch in 0..3 {
                let ca = f32::from(a.color[ch]) / 255.0;
                let cb = f32::from(b.color[ch]) / 255.0;
                let cc = f32::from(c.color[ch]) / 255.0;
                let c0 = f64::from(ca);
                let c1 = f64::from(cb);
                let c2 = f64::from(cc);
                let const_u = (k0[0] * c0 + k0[1] * c1 + k0[2] * c2) / d;
                let px = (kx[0] * c0 + kx[1] * c1 + kx[2] * c2) / d;
                let py = (ky[0] * c0 + ky[1] * c1 + ky[2] * c2) / d;
                cache.coef[ch][0] = px * inv.a + py * inv.b;
                cache.coef[ch][1] = px * inv.c + py * inv.d;
                cache.coef[ch][2] = const_u + px * inv.e + py * inv.f;
            }
        }
        let c0 = cache.coef[0];
        let c1 = cache.coef[1];
        let c2 = cache.coef[2];
        let v0 = c0[0] * p_dev.x + c0[1] * p_dev.y + c0[2];
        let v1 = c1[0] * p_dev.x + c1[1] * p_dev.y + c1[2];
        let v2 = c2[0] * p_dev.x + c2[1] * p_dev.y + c2[2];
        Some([
            (v0 as f32).clamp(0.0, 1.0),
            (v1 as f32).clamp(0.0, 1.0),
            (v2 as f32).clamp(0.0, 1.0),
        ])
    }
}

fn evaluate_corner_row<G: GeometrySource>(
    program: &CompiledProgram,
    vis: &[Vec<u32>],
    source: &G,
    sample_w: usize,
    row: usize,
    scratch: &mut SampleScratch,
    out: &mut [[f32; 3]],
) {
    for (col, slot) in out.iter_mut().enumerate().take(sample_w) {
        let p = Point::new(col as f64, row as f64);
        *slot = super::program::evaluate(program, vis, row * sample_w + col, source, p, scratch);
    }
}

fn compose_base<G: GeometrySource>(
    program: &CompiledProgram,
    vis: &[Vec<u32>],
    source: &G,
    width: usize,
    height: usize,
    flags: &Mutex<Vec<u8>>,
    fold: &FoldContext,
) -> Vec<u8> {
    let sample_w = width + 1;
    let out = Mutex::new(vec![0u8; width * height * 3]);
    let chunk = height.div_ceil(pool::thread_count() * 2).max(1);
    pool::parallel_chunks(height, chunk, |_worker, rows| {
        let mut scratch = SampleScratch::new(program.geom_count);
        let mut upper = vec![[0.0f32; 3]; sample_w];
        let mut lower = vec![[0.0f32; 3]; sample_w];
        evaluate_corner_row(
            program,
            vis,
            source,
            sample_w,
            rows.start,
            &mut scratch,
            &mut upper,
        );
        let mut local = Vec::with_capacity((rows.end - rows.start) * width * 3);
        let mut local_flags = vec![0u8; (rows.end - rows.start) * width];
        let mut stack = Vec::new();
        let mut fold_row = vec![0u8; width];
        for row in rows.clone() {
            evaluate_corner_row(
                program,
                vis,
                source,
                sample_w,
                row + 1,
                &mut scratch,
                &mut lower,
            );
            let mut fold_col = 0usize;
            while fold_col < width {
                let take = 4.min(width - fold_col);
                let mask = if take == 4 {
                    fold4_mask(fold.packed, sample_w, fold_col, row, FOLD_CELL_JUMP)
                } else {
                    (1u32 << 4) - 1
                };
                for k in 0..take {
                    fold_row[fold_col + k] = if (mask >> k) & 1 != 0 {
                        u8::from(pixel_is_fold(
                            fold.packed,
                            sample_w,
                            fold_col + k,
                            row,
                            FOLD_CELL_JUMP,
                            fold.prepared,
                            &mut stack,
                        ))
                    } else {
                        0
                    };
                }
                fold_col += take;
            }
            for col in 0..width {
                let mut range = 0.0f32;
                let mut sum = [0.0f32; 3];
                for ch in 0..3 {
                    let v0 = upper[col][ch];
                    let v1 = upper[col + 1][ch];
                    let v2 = lower[col][ch];
                    let v3 = lower[col + 1][ch];
                    let hi = v0.max(v1).max(v2).max(v3);
                    let lo = v0.min(v1).min(v2).min(v3);
                    range = range.max(hi - lo);
                    sum[ch] = v0 + v1 + v2 + v3;
                }
                if range * 255.0 > CORNER_COLOR_JUMP || fold_row[col] != 0 {
                    local_flags[(row - rows.start) * width + col] = 1;
                }
                for value in sum {
                    let avg = f64::from(value * 0.25);
                    local.push((avg * 255.0).round().clamp(0.0, 255.0) as u8);
                }
            }
            std::mem::swap(&mut upper, &mut lower);
        }
        let start = rows.start * width * 3;
        out.lock().unwrap()[start..start + local.len()].copy_from_slice(&local);
        let flag_start = rows.start * width;
        let mut guard = flags.lock().unwrap();
        for (dst, &src) in guard[flag_start..flag_start + local_flags.len()]
            .iter_mut()
            .zip(local_flags.iter())
        {
            *dst |= src;
        }
    });
    out.into_inner().unwrap()
}

fn compose_refined<G: GeometrySource>(
    program: &CompiledProgram,
    vis: &[Vec<u32>],
    source: &G,
    samples: &RefinedSamples,
    offsets: &[[f32; 2]],
    out: &Mutex<&mut [u8]>,
) {
    let samples_per_pixel = offsets.len();
    let count = samples.pixels.len();
    let chunk = count.div_ceil(pool::thread_count() * 8).max(1);
    pool::parallel_chunks(count, chunk, |_worker, range| {
        let mut scratch = SampleScratch::new(program.geom_count);
        let mut local: Vec<(usize, [u8; 3])> = Vec::with_capacity(range.end - range.start);
        for ordinal in range {
            let pixel = samples.pixels[ordinal] as usize;
            let col = (pixel % samples.width) as f64;
            let row = (pixel / samples.width) as f64;
            let first = ordinal * samples_per_pixel;
            let mut sums = [0.0f64; 3];
            for (k, offset) in offsets.iter().enumerate() {
                let idx = first + k;
                let p = Point::new(col + f64::from(offset[0]), row + f64::from(offset[1]));
                let color = super::program::evaluate(program, vis, idx, source, p, &mut scratch);
                for ch in 0..3 {
                    sums[ch] += f64::from(color[ch].clamp(0.0, 1.0)) * 255.0;
                }
            }
            let inv = 1.0 / samples_per_pixel as f64;
            let mut bytes = [0u8; 3];
            for ch in 0..3 {
                bytes[ch] = (sums[ch] * inv).round().clamp(0.0, 255.0) as u8;
            }
            local.push((pixel, bytes));
        }
        let mut guard = out.lock().unwrap();
        for &(pixel, bytes) in &local {
            guard[pixel * 3] = bytes[0];
            guard[pixel * 3 + 1] = bytes[1];
            guard[pixel * 3 + 2] = bytes[2];
        }
    });
}
