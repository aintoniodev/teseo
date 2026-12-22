//! Compilación de la escena reconocida a operaciones en sistemas de nodo.

use super::analysis::{Layout, analyze};
use super::types::{
    ClipData, CompiledOp, CompiledState, MaskNode, MaskUse, MemoPlan, NodePlan, ShadeEval,
    SimpleMask,
};
use crate::geom::{Matrix, Rect};
use crate::render::exact::geometry::{FillShape, StrokeShape};
use crate::scene::{
    Blend, ClipId, FillRule, Node, NodeId, Op, Paint, PathBuilder, PathId, Scene, Segment,
    ShadingId, StateId, StrokeId, StrokeStyle,
};
use crate::shading::ShadingKind;
use crate::view::View;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const MAX_DEPTH: usize = 300;

type FillGeomCache = HashMap<u64, Vec<(Vec<Segment>, Arc<FillShape>)>>;
type StrokeGeomCache = HashMap<u64, Vec<(Vec<Segment>, StrokeStyle, Arc<StrokeShape>)>>;

struct Compiler<'a> {
    scene: &'a Scene,
    layout: &'a Layout,
    fill_shapes: HashMap<usize, Arc<FillShape>>,
    fill_geom: FillGeomCache,
    stroke_shapes: HashMap<(usize, usize), Arc<StrokeShape>>,
    stroke_geom: StrokeGeomCache,
    rect_shapes: HashMap<[u64; 4], Arc<FillShape>>,
    masks: Vec<MaskNode>,
    mask_index: HashMap<usize, usize>,
    mask_compiling: HashSet<usize>,
}

fn hash_bytes(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x100_0000_01B3);
    }
}

fn hash_f64(h: &mut u64, value: f64) {
    hash_bytes(h, &value.to_bits().to_le_bytes());
}

fn segments_hash(segments: &[Segment]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for seg in segments {
        match *seg {
            Segment::Move(p) => {
                hash_bytes(&mut h, &[0]);
                hash_f64(&mut h, p.x);
                hash_f64(&mut h, p.y);
            }
            Segment::Line(p) => {
                hash_bytes(&mut h, &[1]);
                hash_f64(&mut h, p.x);
                hash_f64(&mut h, p.y);
            }
            Segment::Cubic(a, b, c) => {
                hash_bytes(&mut h, &[2]);
                for p in [a, b, c] {
                    hash_f64(&mut h, p.x);
                    hash_f64(&mut h, p.y);
                }
            }
            Segment::Close => hash_bytes(&mut h, &[3]),
        }
    }
    h
}

fn style_hash(style: &StrokeStyle, base: u64) -> u64 {
    let mut h = base.wrapping_add(0x9E37_79B9_7F4A_7C15);
    hash_f64(&mut h, style.width);
    hash_f64(&mut h, style.miter_limit);
    hash_f64(&mut h, style.dash_phase);
    hash_bytes(
        &mut h,
        &[
            match style.cap {
                crate::scene::LineCap::Butt => 0,
                crate::scene::LineCap::Round => 1,
                crate::scene::LineCap::Square => 2,
            },
            match style.join {
                crate::scene::LineJoin::Miter => 0,
                crate::scene::LineJoin::Round => 1,
                crate::scene::LineJoin::Bevel => 2,
            },
        ],
    );
    for &v in &style.dash {
        hash_f64(&mut h, v);
    }
    h
}

/// Compila la escena reconocida en el plan del camino memorizado.
pub(super) fn compile(scene: &Scene, view: &View) -> Option<MemoPlan> {
    let layout = analyze(scene, view);
    let pyramid = layout
        .as_ref()
        .and_then(|l| super::pyramid::compile(scene, view, l));
    // Una cadena pequeña que mezcla o enmascara no se compone sobre medias. El
    // muestreo punto a punto de abajo tardaría decenas de segundos en ella:
    // se deja al camino general, que la dibuja en uno.
    if pyramid
        .as_ref()
        .is_some_and(|plan| !plan.averaging_allowed())
    {
        return None;
    }
    let stack = match pyramid {
        Some(_) => None,
        None => super::layered::compile(scene, view),
    };
    if pyramid.is_some() || stack.is_some() {
        return Some(MemoPlan {
            nodes: Vec::new(),
            root_ops: Vec::new(),
            masks: Vec::new(),
            before: Vec::new(),
            after: Vec::new(),
            pyramid,
            stack,
        });
    }
    let layout = layout?;
    let mut compiler = Compiler {
        scene,
        layout: &layout,
        fill_shapes: HashMap::new(),
        fill_geom: HashMap::new(),
        stroke_shapes: HashMap::new(),
        stroke_geom: HashMap::new(),
        rect_shapes: HashMap::new(),
        masks: Vec::new(),
        mask_index: HashMap::new(),
        mask_compiling: HashSet::new(),
    };
    let mut nodes = Vec::with_capacity(layout.node_ids.len());
    for (idx, &id) in layout.node_ids.iter().enumerate() {
        let node = &scene.nodes[id.index()];
        let ops = compiler
            .compile_ops(id, Matrix::identity(), &[], true, 0)
            .ok()?;
        nodes.push(NodePlan {
            bbox: node.bbox?,
            ops,
            texture: layout.textures[idx],
        });
    }
    let root_ops = compiler.compile_span(&layout.span).ok()?;
    Some(MemoPlan {
        nodes,
        root_ops,
        masks: compiler.masks,
        before: layout.before,
        after: layout.after,
        pyramid: None,
        stack: None,
    })
}

impl Compiler<'_> {
    fn fill_shape(&mut self, path: PathId) -> Result<Arc<FillShape>, ()> {
        let key = path.index();
        if let Some(shape) = self.fill_shapes.get(&key) {
            return Ok(shape.clone());
        }
        let data = self.scene.paths.get(path).ok_or(())?;
        let segments: Vec<Segment> = data.segments().collect();
        let hash = segments_hash(&segments);
        if let Some(bucket) = self.fill_geom.get(&hash)
            && let Some((_, shape)) = bucket.iter().find(|(s, _)| *s == segments)
        {
            let shape = shape.clone();
            self.fill_shapes.insert(key, shape.clone());
            return Ok(shape);
        }
        let shape = Arc::new(FillShape::new(segments.iter().copied()).map_err(|_| ())?);
        self.fill_shapes.insert(key, shape.clone());
        self.fill_geom
            .entry(hash)
            .or_default()
            .push((segments, shape.clone()));
        Ok(shape)
    }

    fn stroke_shape(&mut self, path: PathId, style: StrokeId) -> Result<Arc<StrokeShape>, ()> {
        let key = (path.index(), style.index());
        if let Some(shape) = self.stroke_shapes.get(&key) {
            return Ok(shape.clone());
        }
        let data = self.scene.paths.get(path).ok_or(())?;
        let style_data = self.scene.strokes.get(style.index()).ok_or(())?.clone();
        let segments: Vec<Segment> = data.segments().collect();
        let diagonal = data
            .bbox()
            .map(|r| r.width().hypot(r.height()))
            .unwrap_or(0.0);
        let hash = style_hash(&style_data, segments_hash(&segments));
        if let Some(bucket) = self.stroke_geom.get(&hash)
            && let Some((_, _, shape)) = bucket
                .iter()
                .find(|(s, st, _)| *s == segments && *st == style_data)
        {
            let shape = shape.clone();
            self.stroke_shapes.insert(key, shape.clone());
            return Ok(shape);
        }
        let tolerance = diagonal * 5e-5;
        let shape = Arc::new(
            StrokeShape::new_with_tolerance(segments.iter().copied(), &style_data, tolerance)
                .map_err(|_| ())?,
        );
        self.stroke_shapes.insert(key, shape.clone());
        self.stroke_geom
            .entry(hash)
            .or_default()
            .push((segments, style_data, shape.clone()));
        Ok(shape)
    }

    fn rect_shape(&mut self, rect: Rect) -> Result<Arc<FillShape>, ()> {
        let key = [
            rect.x0().to_bits(),
            rect.y0().to_bits(),
            rect.x1().to_bits(),
            rect.y1().to_bits(),
        ];
        if let Some(shape) = self.rect_shapes.get(&key) {
            return Ok(shape.clone());
        }
        let mut builder = PathBuilder::new();
        builder.rect(rect);
        let data = builder.finish();
        let shape = Arc::new(FillShape::new(data.segments()).map_err(|_| ())?);
        self.rect_shapes.insert(key, shape.clone());
        Ok(shape)
    }

    fn append_clips(
        &mut self,
        clip_id: Option<ClipId>,
        lift: Matrix,
        out: &mut Vec<ClipData>,
    ) -> Result<(), ()> {
        let mut current = clip_id;
        let mut steps = 0usize;
        while let Some(id) = current {
            let clip = self.scene.clips.get(id.index()).ok_or(())?;
            let shape = self.fill_shape(clip.path)?;
            let combined = clip.to_node.then(lift);
            let inv = combined.invert().ok_or(())?;
            out.push(ClipData {
                shape: Some(shape),
                fast: None,
                rule: clip.rule,
                inv,
            });
            current = clip.parent;
            steps += 1;
            if steps > self.scene.clips.len() {
                return Err(());
            }
        }
        Ok(())
    }

    fn compile_state(
        &mut self,
        state_id: StateId,
        stroke: bool,
        lift: Matrix,
        outer: &[ClipData],
    ) -> Result<CompiledState, ()> {
        let st = self.scene.states.get(state_id.index()).ok_or(())?;
        let mut clips = outer.to_vec();
        self.append_clips(st.clip, lift, &mut clips)?;
        let alpha = if stroke {
            st.stroke_alpha
        } else {
            st.fill_alpha
        };
        let mask = if let Some(m) = &st.soft_mask {
            if m.params.is_some() {
                return Err(());
            }
            let mask_index = self.get_mask(m.node.index())?;
            let combined = m.to_node.then(lift);
            let inv = combined.invert().ok_or(())?;
            Some(MaskUse {
                mask: mask_index,
                inv,
            })
        } else {
            None
        };
        Ok(CompiledState {
            clips,
            blend: st.blend,
            alpha,
            mask,
        })
    }

    fn make_shade_eval(
        &self,
        shading: ShadingId,
        to_node: Matrix,
        lift: Matrix,
    ) -> Result<ShadeEval, ()> {
        let sh = self.scene.shadings.get(shading.index()).ok_or(())?;
        let combined = to_node.then(lift);
        let inv_to_shade = combined.invert().ok_or(())?;
        let to_domain = match &sh.kind {
            ShadingKind::FunctionBased { matrix, .. } => {
                let inv_matrix = matrix.invert().ok_or(())?;
                inv_to_shade.then(inv_matrix)
            }
            ShadingKind::Axial { .. } | ShadingKind::Radial { .. } => inv_to_shade,
            ShadingKind::LatticeMesh { .. } => return Err(()),
        };
        Ok(ShadeEval {
            shading: shading.index(),
            to_shade: inv_to_shade,
            to_domain,
            bbox: sh.bbox,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_fill(
        &mut self,
        path: PathId,
        to_node: Matrix,
        rule: FillRule,
        paint: crate::scene::PaintId,
        state: StateId,
        lift: Matrix,
        outer: &[ClipData],
    ) -> Result<CompiledOp, ()> {
        let color = match self.scene.paints.get(paint.index()) {
            Some(Paint::Rgb(rgb)) => *rgb,
            _ => return Err(()),
        };
        let combined = to_node.then(lift);
        let inv = combined.invert().ok_or(())?;
        let shape = self.fill_shape(path)?;
        let state = self.compile_state(state, false, lift, outer)?;
        Ok(CompiledOp::Fill {
            shape,
            inv,
            rule,
            color,
            state,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_stroke(
        &mut self,
        path: PathId,
        to_node: Matrix,
        style: StrokeId,
        paint: crate::scene::PaintId,
        state: StateId,
        lift: Matrix,
        outer: &[ClipData],
    ) -> Result<CompiledOp, ()> {
        let color = match self.scene.paints.get(paint.index()) {
            Some(Paint::Rgb(rgb)) => *rgb,
            _ => return Err(()),
        };
        let combined = to_node.then(lift);
        let inv = combined.invert().ok_or(())?;
        let shape = self.stroke_shape(path, style)?;
        let state = self.compile_state(state, true, lift, outer)?;
        Ok(CompiledOp::Stroke {
            shape,
            inv,
            color,
            state,
        })
    }

    fn compile_shade(
        &mut self,
        shading: ShadingId,
        to_node: Matrix,
        state: StateId,
        lift: Matrix,
        outer: &[ClipData],
    ) -> Result<CompiledOp, ()> {
        let eval = self.make_shade_eval(shading, to_node, lift)?;
        let state = self.compile_state(state, false, lift, outer)?;
        Ok(CompiledOp::Shade { eval, state })
    }

    fn compile_nested_child(
        &mut self,
        child_id: NodeId,
        to_node: Matrix,
        state: StateId,
        lift: Matrix,
        outer: &[ClipData],
        depth: usize,
    ) -> Result<Vec<CompiledOp>, ()> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        let st = self.scene.states.get(state.index()).ok_or(())?;
        if st.blend != Blend::Normal
            || st.fill_alpha != 1.0
            || st.stroke_alpha != 1.0
            || st.soft_mask.is_some()
        {
            return Err(());
        }
        let mut child_outer = outer.to_vec();
        self.append_clips(st.clip, lift, &mut child_outer)?;
        let new_lift = to_node.then(lift);
        let child = self.scene.nodes.get(child_id.index()).ok_or(())?;
        if let Some(bbox) = child.bbox {
            let shape = self.rect_shape(bbox)?;
            let inv = new_lift.invert().ok_or(())?;
            child_outer.push(ClipData {
                shape: Some(shape),
                fast: None,
                rule: FillRule::NonZero,
                inv,
            });
        }
        self.compile_ops(child_id, new_lift, &child_outer, false, depth + 1)
    }

    fn compile_child_group(
        &mut self,
        child_id: NodeId,
        to_node: Matrix,
        state: StateId,
        lift: Matrix,
        outer: &[ClipData],
    ) -> Result<CompiledOp, ()> {
        let child_idx = self.layout.node_index[child_id.index()];
        if child_idx == usize::MAX {
            return Err(());
        }
        let child = self.scene.nodes.get(child_id.index()).ok_or(())?;
        let combined = to_node.then(lift);
        let inv = combined.invert().ok_or(())?;
        let placed = child.bbox.ok_or(())?.transform_bbox(&combined);
        let state = self.compile_state(state, false, lift, outer)?;
        Ok(CompiledOp::Child {
            child: child_idx,
            inv,
            placed,
            state,
        })
    }

    fn compile_ops(
        &mut self,
        node_id: NodeId,
        lift: Matrix,
        outer: &[ClipData],
        allow_group: bool,
        depth: usize,
    ) -> Result<Vec<CompiledOp>, ()> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        let node: &Node = self.scene.nodes.get(node_id.index()).ok_or(())?;
        let ops = node.ops.clone();
        let mut out = Vec::new();
        for op in &ops {
            match *op {
                Op::Fill {
                    path,
                    to_node,
                    rule,
                    paint,
                    state,
                } => {
                    let m = self.scene.matrices[to_node.index()];
                    out.push(self.compile_fill(path, m, rule, paint, state, lift, outer)?);
                }
                Op::Stroke {
                    path,
                    to_node,
                    style,
                    paint,
                    state,
                } => {
                    let m = self.scene.matrices[to_node.index()];
                    out.push(self.compile_stroke(path, m, style, paint, state, lift, outer)?);
                }
                Op::Shade {
                    shading,
                    to_node,
                    state,
                } => {
                    let m = self.scene.matrices[to_node.index()];
                    out.push(self.compile_shade(shading, m, state, lift, outer)?);
                }
                Op::Child {
                    node: child_id,
                    to_node,
                    state,
                } => {
                    let child = self.scene.nodes.get(child_id.index()).ok_or(())?;
                    if child.group.is_some() {
                        if !allow_group || lift != Matrix::identity() {
                            return Err(());
                        }
                        let m = self.scene.matrices[to_node.index()];
                        out.push(self.compile_child_group(child_id, m, state, lift, outer)?);
                    } else {
                        let m = self
                            .scene
                            .matrices
                            .get(to_node.index())
                            .copied()
                            .ok_or(())?;
                        let nested =
                            self.compile_nested_child(child_id, m, state, lift, outer, depth)?;
                        out.extend(nested);
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(out)
    }

    fn compile_span(&mut self, span: &[Op]) -> Result<Vec<CompiledOp>, ()> {
        self.compile_op_list(span)
    }

    fn compile_op_list(&mut self, ops: &[Op]) -> Result<Vec<CompiledOp>, ()> {
        let mut out = Vec::new();
        for op in ops {
            match *op {
                Op::Fill {
                    path,
                    to_node,
                    rule,
                    paint,
                    state,
                } => {
                    let m = self.scene.matrices[to_node.index()];
                    out.push(self.compile_fill(
                        path,
                        m,
                        rule,
                        paint,
                        state,
                        Matrix::identity(),
                        &[],
                    )?);
                }
                Op::Stroke {
                    path,
                    to_node,
                    style,
                    paint,
                    state,
                } => {
                    let m = self.scene.matrices[to_node.index()];
                    out.push(self.compile_stroke(
                        path,
                        m,
                        style,
                        paint,
                        state,
                        Matrix::identity(),
                        &[],
                    )?);
                }
                Op::Shade {
                    shading,
                    to_node,
                    state,
                } => {
                    let m = self.scene.matrices[to_node.index()];
                    out.push(self.compile_shade(shading, m, state, Matrix::identity(), &[])?);
                }
                Op::Child {
                    node: child_id,
                    to_node,
                    state,
                } => {
                    let child = self.scene.nodes.get(child_id.index()).ok_or(())?;
                    let m = self.scene.matrices[to_node.index()];
                    if child.group.is_some() {
                        out.push(self.compile_child_group(
                            child_id,
                            m,
                            state,
                            Matrix::identity(),
                            &[],
                        )?);
                    } else {
                        let nested = self.compile_nested_child(
                            child_id,
                            m,
                            state,
                            Matrix::identity(),
                            &[],
                            0,
                        )?;
                        out.extend(nested);
                    }
                }
                _ => return Err(()),
            }
        }
        Ok(out)
    }

    fn simple_mask(&self, node: &Node) -> Option<SimpleMask> {
        if node.ops.len() != 1 {
            return None;
        }
        let Op::Shade {
            shading,
            to_node,
            state,
        } = node.ops[0]
        else {
            return None;
        };
        let st = self.scene.states.get(state.index())?;
        if st.clip.is_some()
            || st.blend != Blend::Normal
            || st.soft_mask.is_some()
            || st.fill_alpha <= 0.0
        {
            return None;
        }
        let to_mat = self.scene.matrices.get(to_node.index()).copied()?;
        let eval = self
            .make_shade_eval(shading, to_mat, Matrix::identity())
            .ok()?;
        Some(SimpleMask {
            eval,
            alpha: st.fill_alpha,
        })
    }

    fn get_mask(&mut self, node_idx: usize) -> Result<usize, ()> {
        if let Some(&idx) = self.mask_index.get(&node_idx) {
            return Ok(idx);
        }
        if !self.mask_compiling.insert(node_idx) {
            return Err(());
        }
        let node = self.scene.nodes.get(node_idx).ok_or(())?;
        let result = if let Some(simple) = self.simple_mask(node) {
            let idx = self.masks.len();
            self.masks.push(MaskNode {
                bbox: node.bbox,
                simple: Some(simple),
                ops: Vec::new(),
            });
            Ok(idx)
        } else {
            let ops = self.compile_ops(NodeId(node_idx as u32), Matrix::identity(), &[], false, 0);
            match ops {
                Ok(ops) => {
                    let idx = self.masks.len();
                    self.masks.push(MaskNode {
                        bbox: node.bbox,
                        simple: None,
                        ops,
                    });
                    Ok(idx)
                }
                Err(()) => Err(()),
            }
        };
        self.mask_compiling.remove(&node_idx);
        let idx = result?;
        self.mask_index.insert(node_idx, idx);
        Ok(idx)
    }
}
