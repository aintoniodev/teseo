//! Aceleración de páginas formadas solo por mallas de sombreado.
//!
//! La página se evalúa por muestra: primero se obtiene el triángulo visible de
//! cada malla con un búfer de visibilidad y después se compone el color en el
//! punto. Los píxeles junto a pliegues se refinan con varias muestras.

use super::geometry::{
    AxisPoints, CompactAxisPoints, GeomSpec, MeshBlocks, RefineScratch, rasterize_corner_tile,
    refine_tile, transform_into,
};
use super::program::{
    CGroup, CMask, CNode, COp, CShade, CompiledProgram, GeometrySource, RectClip, SampleScratch,
};
use super::tiles::TilePage;
use super::validate_scene;
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::scene::{Blend, ClipId, NodeId, Op, Scene, Segment, ShadingId, SoftMask};
use crate::shading::{
    CompactVertices, MeshVertex, MeshVertices, PACKED_VERTEX_BYTES, ShadingKind, VertexTables,
};
use crate::view::View;
use std::collections::HashMap;

/// Muestras usadas en píxeles marcados como pliegue o borde.
const REFINE_SAMPLES: usize = 16;

/// Página reconocida como solo de mallas, con su programa compilado.
pub(super) struct MeshAccel {
    program: CompiledProgram,
    geoms: Vec<GeomSpec>,
}

/// Reconoce una escena de solo mallas. Devuelve `None` si debe seguir por el
/// camino general.
pub(super) fn recognize(scene: &Scene, view: &View) -> Result<Option<MeshAccel>, Error> {
    recognize_in(scene, None, view)
}

/// Como `recognize`, sobre un tramo de las operaciones de la raíz.
pub(super) fn recognize_ops(
    scene: &Scene,
    ops: &[Op],
    view: &View,
) -> Result<Option<MeshAccel>, Error> {
    recognize_in(scene, Some(ops), view)
}

fn recognize_in(
    scene: &Scene,
    root_ops: Option<&[Op]>,
    view: &View,
) -> Result<Option<MeshAccel>, Error> {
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
        root_ops,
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
        backdrop: None,
    };
    Ok(Some(MeshAccel {
        program,
        geoms: compiler.geoms,
    }))
}

impl MeshAccel {
    /// Toda la mezcla del programa es normal.
    pub(super) fn is_normal(&self) -> bool {
        self.program.is_normal()
    }

    pub(super) fn single_shade(&self) -> bool {
        self.program.single_shade()
    }

    /// Pone un fondo opaco bajo la página (o lo quita).
    pub(super) fn set_backdrop(&mut self, backdrop: Option<[f32; 3]>) {
        self.program.backdrop = backdrop;
    }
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
    /// Tramo de operaciones que sustituye a las de la raíz.
    root_ops: Option<&'a [Op]>,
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
        let node_ops = match self.root_ops {
            Some(ops) if depth == 0 => ops,
            _ => &node.ops[..],
        };
        let mut ops = Vec::with_capacity(node_ops.len());
        for op in node_ops {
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
        // `/BC`, `/TR` y `/Alpha` quedan para el camino general.
        if mask.params.is_some() {
            return None;
        }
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
    let mut corners = [0usize; 4];
    for (point, slot) in points.into_iter().zip(&mut corners) {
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
        *slot = corner;
    }
    // Las cuatro esquinas en cruz (una pajarita) no son un rectángulo: la
    // primera y la tercera tienen que ser opuestas.
    if corners[0] ^ corners[2] != 3 {
        return None;
    }
    Some(Rect::new(min_x, min_y, max_x, max_y))
}

/// Tiempos de cada fase del dibujo de mallas, en segundos.
///
/// La visibilidad, la composición y el refinado van juntos en un pase por
/// teselas: cada fase se lleva la parte del tiempo de pared del pase que le
/// toca según el tiempo de CPU medido en cada tesela. La visibilidad suma
/// además la construcción de la jerarquía.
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

fn mesh_vertices<'a>(scene: &'a Scene, spec: &GeomSpec) -> Result<&'a MeshVertices, Error> {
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
    /// Dibuja la página en un pase por teselas: visibilidad de las esquinas,
    /// composición, detección de pliegues y refinado de los píxeles marcados.
    /// Cada tesela deja sus datos en la caché del hilo que la trabaja y no hay
    /// búferes de visibilidad de página entera. El número de muestras del
    /// refinado depende de cuántos píxeles se marcan en toda la página; el
    /// pase usa el de muchos píxeles y, si al final no coincide, se repite el
    /// refinado con el bueno.
    pub(super) fn render(&self, scene: &Scene, view: &View) -> Result<(Image, MeshTimings), Error> {
        let width = view.width as usize;
        let height = view.height as usize;
        let mut times = MeshTimings::default();
        let prepared = self.prepare(scene, &mut times)?;
        let source = SceneGeoms::new(scene, &self.geoms)?;
        let page = TilePage::new(
            &self.program,
            &self.geoms,
            &prepared,
            &source,
            width,
            height,
        );
        let guess = refine_offsets(&self.geoms, &prepared, usize::MAX);
        let t = std::time::Instant::now();
        let (mut rgb, flagged, shares) = page.base_pass(&guess);
        let base = t.elapsed().as_secs_f64();
        times.visibility += base * shares[0];
        times.compose += base * shares[1];
        times.refine += base * shares[2];
        let refined: usize = flagged.iter().map(Vec::len).sum();
        times.refined_pixels = refined;
        let offsets = refine_offsets(&self.geoms, &prepared, refined);
        if offsets != guess {
            let t = std::time::Instant::now();
            page.refine_pass(&flagged, &offsets, &mut rgb);
            times.refine += t.elapsed().as_secs_f64();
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

    /// Posiciones de dispositivo y jerarquía de cada malla.
    fn prepare<'s>(
        &self,
        scene: &'s Scene,
        times: &mut MeshTimings,
    ) -> Result<Vec<PreparedGeom<'s>>, Error> {
        let mut prepared = Vec::with_capacity(self.geoms.len());
        for spec in &self.geoms {
            let vertices = mesh_vertices(scene, spec)?;
            let t0 = std::time::Instant::now();
            let device = DeviceStore::new(vertices, spec);
            times.transform += t0.elapsed().as_secs_f64();
            let t1 = std::time::Instant::now();
            prepared.push(PreparedGeom::new(device, spec));
            times.visibility += t1.elapsed().as_secs_f64();
        }
        Ok(prepared)
    }
}

/// Posiciones de dispositivo de una malla: tabuladas desde el almacén
/// empaquetado si la matriz lo permite, o transformadas y guardadas.
enum DeviceStore<'s> {
    Points(Vec<[f32; 2]>),
    Axis(AxisPoints<'s>),
    CompactAxis(CompactAxisPoints<'s>),
}

impl<'s> DeviceStore<'s> {
    fn new(vertices: &'s MeshVertices, spec: &GeomSpec) -> Self {
        if let MeshVertices::Packed(packed) = vertices
            && let Some(axis) = AxisPoints::new(packed, &spec.device)
        {
            return Self::Axis(axis);
        }
        if let MeshVertices::Compact(compact) = vertices
            && let Some(axis) = CompactAxisPoints::new(compact, &spec.device)
        {
            return Self::CompactAxis(axis);
        }
        let mut device = vec![[0.0f32; 2]; spec.cols * spec.rows];
        transform_into(vertices, spec.cols, spec.rows, &spec.device, &mut device);
        Self::Points(device)
    }
}

/// Posiciones en dispositivo y jerarquía ya construidas para una malla.
pub(super) struct PreparedGeom<'s> {
    device: DeviceStore<'s>,
    hierarchy: MeshBlocks,
}

impl<'s> PreparedGeom<'s> {
    fn new(device: DeviceStore<'s>, spec: &GeomSpec) -> Self {
        let hierarchy = match &device {
            DeviceStore::Points(points) => MeshBlocks::build(&points[..], spec.cols, spec.rows),
            DeviceStore::Axis(axis) => MeshBlocks::build(axis, spec.cols, spec.rows),
            DeviceStore::CompactAxis(axis) => MeshBlocks::build(axis, spec.cols, spec.rows),
        };
        Self { device, hierarchy }
    }

    /// Visibilidad de una tesela de esquinas; ver `rasterize_corner_tile`.
    pub(super) fn rasterize_corners(
        &self,
        tile: (usize, usize, usize, usize),
        size: (usize, usize),
        stack: &mut Vec<(u8, u32)>,
        out: &mut [u32],
    ) {
        let (blocks, (width, height)) = (&self.hierarchy, size);
        match &self.device {
            DeviceStore::Points(p) => {
                rasterize_corner_tile(blocks, &p[..], tile, width, height, stack, out)
            }
            DeviceStore::Axis(a) => {
                rasterize_corner_tile(blocks, a, tile, width, height, stack, out)
            }
            DeviceStore::CompactAxis(a) => {
                rasterize_corner_tile(blocks, a, tile, width, height, stack, out)
            }
        }
    }

    /// Visibilidad de las muestras refinadas de una tesela; ver `refine_tile`.
    pub(super) fn refine(
        &self,
        tile: (usize, usize, usize, usize),
        width: usize,
        pixels: &[u32],
        offsets: &[[f32; 2]],
        scratch: &mut RefineScratch,
        out: &mut [u32],
    ) {
        let blocks = &self.hierarchy;
        match &self.device {
            DeviceStore::Points(p) => {
                refine_tile(blocks, &p[..], tile, width, pixels, offsets, scratch, out)
            }
            DeviceStore::Axis(a) => {
                refine_tile(blocks, a, tile, width, pixels, offsets, scratch, out)
            }
            DeviceStore::CompactAxis(a) => {
                refine_tile(blocks, a, tile, width, pixels, offsets, scratch, out)
            }
        }
    }

    pub(super) fn touches_pixel(&self, col: usize, row: usize, stack: &mut Vec<(u8, u32)>) -> bool {
        match &self.device {
            DeviceStore::Points(p) => self.hierarchy.touches_pixel(&p[..], col, row, stack),
            DeviceStore::Axis(a) => self.hierarchy.touches_pixel(a, col, row, stack),
            DeviceStore::CompactAxis(a) => self.hierarchy.touches_pixel(a, col, row, stack),
        }
    }
}

/// Muestras por píxel según cuántas celdas de la malla más fina caben en un
/// píxel: con píxeles que cubren mucha rejilla, la integral pide más muestras.
/// La caja de la raíz de la jerarquía ya está en dispositivo, así que no hace
/// falta volver a recorrer los vértices.
fn refine_sample_count(geoms: &[GeomSpec], prepared: &[PreparedGeom]) -> usize {
    let mut worst = 0.0f64;
    for (spec, geom) in geoms.iter().zip(prepared.iter()) {
        let cells = (spec.cols as f64 - 1.0) * (spec.rows as f64 - 1.0);
        if cells <= 0.0 {
            continue;
        }
        let Some((width, height)) = geom.hierarchy.root_extent() else {
            continue;
        };
        let area = width * height;
        let projected = (area / cells).sqrt();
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
fn refine_offsets(
    geoms: &[GeomSpec],
    prepared: &[PreparedGeom],
    refined_pixels: usize,
) -> Vec<[f32; 2]> {
    let mut count = refine_sample_count(geoms, prepared);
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

/// Vértices de una malla en el formato en que se guardaron.
#[derive(Clone, Copy)]
enum VertexRef<'a> {
    Decoded(&'a [MeshVertex]),
    Packed(&'a [[u8; PACKED_VERTEX_BYTES]], &'a VertexTables),
    Compact(&'a CompactVertices),
}

impl VertexRef<'_> {
    #[inline(always)]
    fn get_pair(self, index: usize) -> (MeshVertex, MeshVertex) {
        (self.get(index), self.get(index + 1))
    }

    #[inline(always)]
    fn get(self, index: usize) -> MeshVertex {
        match self {
            Self::Decoded(vertices) => vertices[index],
            Self::Packed(raw, tables) => tables.vertex(&raw[index]),
            Self::Compact(compact) => compact.get(index),
        }
    }

    #[inline(always)]
    fn get_rc(self, cols: usize, row: usize, col: usize) -> MeshVertex {
        match self {
            Self::Compact(compact) => compact.get_rc(row, col),
            _ => self.get(row * cols + col),
        }
    }

    #[inline(always)]
    fn get_pair_rc(self, cols: usize, row: usize, col: usize) -> (MeshVertex, MeshVertex) {
        match self {
            Self::Compact(compact) => compact.get_pair_rc(row, col),
            _ => self.get_pair(row * cols + col),
        }
    }
}

/// Lo que necesita `color` de cada malla, resuelto una vez.
struct GeomColor<'a> {
    cols: usize,
    inv_device: Matrix,
    vertices: VertexRef<'a>,
}

pub(super) struct SceneGeoms<'a> {
    geoms: Vec<GeomColor<'a>>,
}

impl<'a> SceneGeoms<'a> {
    fn new(scene: &'a Scene, specs: &[GeomSpec]) -> Result<Self, Error> {
        let mut geoms = Vec::with_capacity(specs.len());
        for spec in specs {
            let vertices = match mesh_vertices(scene, spec)? {
                MeshVertices::Decoded(v) => VertexRef::Decoded(v),
                MeshVertices::Packed(p) => VertexRef::Packed(p.raw(), p.tables()),
                MeshVertices::Compact(c) => VertexRef::Compact(c),
            };
            geoms.push(GeomColor {
                cols: spec.cols,
                inv_device: spec.inv_device,
                vertices,
            });
        }
        Ok(Self { geoms })
    }
}

impl GeometrySource for SceneGeoms<'_> {
    fn color(
        &self,
        geom: usize,
        tri_key: u32,
        p_dev: Point,
        scratch: &mut SampleScratch,
    ) -> Option<[f32; 3]> {
        let spec = &self.geoms[geom];
        let cols = spec.cols;
        let cells_x = cols - 1;
        let tri = (tri_key - 1) as usize;
        let cell = tri / 2;
        let second = tri & 1 != 0;
        let cy = cell / cells_x;
        let cx = cell % cells_x;
        let v = spec.vertices;
        // Fila del par de la arista compartida y vértice suelto.
        let (pair_row, single) = if second {
            (cy + 1, (cy, cx + 1))
        } else {
            (cy, (cy + 1, cx))
        };
        let cache = &mut scratch.vertices;
        let (left, right) = cache.pair(geom, (pair_row, cx, pair_row * cols + cx), || {
            v.get_pair_rc(cols, pair_row, cx)
        });
        let other = cache.one(
            geom,
            (single.0, single.1, single.0 * cols + single.1),
            || v.get_rc(cols, single.0, single.1),
        );
        let (a, b, c) = (left, other, right);
        let p = spec.inv_device.apply(p_dev);
        let (px, py) = (p.x as f32, p.y as f32);
        let (ax, ay) = (a.x, a.y);
        let (bx, by) = (b.x, b.y);
        let (cx_, cy_) = (c.x, c.y);
        let d = (bx - ax) * (cy_ - ay) - (by - ay) * (cx_ - ax);
        if d == 0.0 {
            return None;
        }
        let inv_d = 1.0 / d;
        let l0 = ((bx - px) * (cy_ - py) - (by - py) * (cx_ - px)) * inv_d;
        let l1 = ((cx_ - px) * (ay - py) - (cy_ - py) * (ax - px)) * inv_d;
        let l2 = 1.0 - l0 - l1;
        let mut out = [0.0f32; 3];
        for ch in 0..3 {
            let color = f32::from(a.color[ch]) * l0
                + f32::from(b.color[ch]) * l1
                + f32::from(c.color[ch]) * l2;
            out[ch] = (color * (1.0 / 255.0)).clamp(0.0, 1.0);
        }
        Some(out)
    }
}
