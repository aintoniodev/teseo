//! Interpretación paralela de contenidos de página grandes.
//!
//! El contenido se corta en trozos por fronteras deterministas `sync_point`.
//! Cada trozo se interpreta especulativamente con su propia escena local y un
//! estado inicial desconocido; al unir en orden, un trozo vale solo si encaja
//! bit a bit con el estado real del anterior. Si no, se rehace solo ese trozo
//! con el estado real ya conocido. Las tablas se unen después en paralelo.

mod merge;
mod sync;
#[cfg(test)]
mod tests;

use crate::content::builder::{Builder, PatternInfo};
use crate::content::interp::{
    ClipMeta, ClipParent, DEFAULT_CHECK_MASK, ExecStart, INH_ALL, INH_BLEND, INH_CHAR_SPACING,
    INH_CLIP, INH_FILL_ALPHA, INH_FILL_COLOR, INH_FILL_SPACE, INH_FONT, INH_FONT_SIZE,
    INH_HORIZONTAL_SCALE, INH_LEADING, INH_RENDER_MODE, INH_RISE, INH_SOFT_MASK, INH_STROKE_ALPHA,
    INH_STROKE_COLOR, INH_STROKE_SPACE, INH_TEXT_LINE_MATRIX, INH_TEXT_MATRIX, INH_WORD_SPACING,
    PathState, PriorPoint, SpecControl,
};
use crate::content::lexer::{Lexer, TokenKind};
use crate::content::operands::{parse_array, skip_dict};
use crate::content::resources::{FontDef, ResourceScopeId};
use crate::content::state::{ColorSpace, ColorValue, FontDefId, GraphicsState, matrix_bits};
use crate::document::Document;
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::pages::PageInfo;
use crate::scene::{
    Clip, ClipId, FillRule, GlyphId, GlyphRun, ImageData, ImageSource, LineCap, LineJoin, MatrixId,
    Node, NodeId, Op, Paint, PaintId, PathBuilder, PathData, PathId, PathSpan, PathStore, RunGlyph,
    Scene, State, StateId, StrokeId, StrokeStyle, Tiling,
};
use crate::shading::Shading;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

pub(crate) const DEFAULT_THRESHOLD: usize = 2 * 1024 * 1024;
pub(crate) const DEFAULT_CHUNK_BYTES: usize = 6 * 1024 * 1024;
const PREDICT_BYTES: u64 = 64 * 1024;
const WORKER_STACK_SIZE: usize = 64 * 1024 * 1024;

pub(crate) fn default_threads() -> usize {
    if let Ok(text) = std::env::var("TESEO_THREADS")
        && let Ok(n) = text.trim().parse::<usize>()
        && n > 0
    {
        return n;
    }
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ParallelStats {
    pub chunks: usize,
    pub accepted_first: usize,
    pub redone: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ParallelOptions {
    pub chunk_bytes: usize,
    pub threads: usize,
}

fn env_usize(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
}

pub(crate) fn options_for_total(total: usize) -> Option<ParallelOptions> {
    let env_threshold = env_usize("TESEO_CONTENT_THRESHOLD");
    let threshold = env_threshold.unwrap_or(DEFAULT_THRESHOLD);
    if total < threshold {
        return None;
    }
    let threads = env_usize("TESEO_THREADS")
        .filter(|&n| n > 0)
        .unwrap_or_else(default_threads);
    let forced =
        env_threshold.is_some() || env_usize("TESEO_CONTENT_FORCE").is_some_and(|v| v != 0);
    if threads <= 1 && !forced {
        return None;
    }
    let chunk_bytes = env_usize("TESEO_CONTENT_CHUNK")
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_CHUNK_BYTES);
    Some(ParallelOptions {
        chunk_bytes,
        threads: threads.max(1),
    })
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct TableCounts {
    pub node: usize,
    pub path: usize,
    pub state: usize,
    pub clip: usize,
    pub shading: usize,
    pub image: usize,
    pub stroke: usize,
    pub matrix: usize,
    pub paint: usize,
    pub tiling: usize,
    pub run: usize,
    pub glyph: usize,
}

impl TableCounts {
    pub fn initial() -> Self {
        Self {
            node: 1,
            matrix: 1,
            ..Self::default()
        }
    }
}

pub(crate) type TableBases = TableCounts;

struct ExecRange {
    start: u64,
    end: u64,
}

enum SpecTry {
    Ready(Box<SpecChunk>),
    NotReady,
}

struct SpecChunk {
    scene: Scene,
    ops: Vec<Op>,
    fonts: Vec<FontDef>,
    state: GraphicsState,
    saved: Vec<GraphicsState>,
    path: PathState,
    spec: Box<SpecControl>,
    path_override: Option<(PathId, PathData)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChunkKind {
    Spec,
    Redo,
}

pub(crate) struct OutputChunk {
    pub kind: ChunkKind,
    pub scene: Scene,
    pub ops: Vec<Op>,
    pub path_override: Option<(PathId, PathData)>,
    pub bases: TableBases,
}

fn run_tasks<T: Send>(threads: usize, len: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    if len == 0 {
        return Vec::new();
    }
    let workers = threads.max(1).min(len);
    if workers == 1 {
        return (0..len).map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, T)>> = Mutex::new(Vec::with_capacity(len));
    let work = |_worker: usize| {
        let mut local = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= len {
                break;
            }
            local.push((i, f(i)));
        }
        results.lock().unwrap().extend(local);
    };
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for worker in 0..workers {
            let work = &work;
            let handle = thread::Builder::new()
                .stack_size(WORKER_STACK_SIZE)
                .spawn_scoped(scope, move || work(worker))
                .expect("no se pudo crear un hilo de contenido");
            handles.push(handle);
        }
        let mut first_panic = None;
        for handle in handles {
            if let Err(payload) = handle.join()
                && first_panic.is_none()
            {
                first_panic = Some(payload);
            }
        }
        if let Some(payload) = first_panic {
            std::panic::resume_unwind(payload);
        }
    });
    let mut collected = results.into_inner().unwrap();
    collected.sort_unstable_by_key(|(i, _)| *i);
    collected.into_iter().map(|(_, v)| v).collect()
}

#[derive(Clone, Copy)]
struct Predicted {
    ctm: Matrix,
    fill_space: ColorSpace,
    stroke_space: ColorSpace,
}

fn predict_state(doc: &Document, page: &PageInfo, chunks: &[Vec<u8>], total: u64) -> Predicted {
    let fallback = Predicted {
        ctm: Matrix::identity(),
        fill_space: GraphicsState::default().fill_space,
        stroke_space: GraphicsState::default().stroke_space,
    };
    let prefix = PREDICT_BYTES.min(total);
    if prefix == 0 {
        return fallback;
    }
    let mut builder = Builder::new(doc);
    builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
    let init = ExecStart::serial(GraphicsState::default());
    match builder.execute_range::<false>(chunks, 0, prefix, ResourceScopeId::Page, 0, init) {
        Ok(outcome) => {
            let state = if outcome.saved.is_empty() {
                &outcome.state
            } else {
                &outcome.saved[0]
            };
            Predicted {
                ctm: state.ctm,
                fill_space: state.fill_space,
                stroke_space: state.stroke_space,
            }
        }
        Err(_) => fallback,
    }
}

fn shrink_scene(scene: &mut Scene, ops: &mut Vec<Op>, path: &mut PathState) {
    scene.nodes.shrink_to_fit();
    scene.paths.verbs.shrink_to_fit();
    scene.paths.points.shrink_to_fit();
    scene.paths.spans.shrink_to_fit();
    scene.states.shrink_to_fit();
    scene.clips.shrink_to_fit();
    scene.shadings.shrink_to_fit();
    scene.images.shrink_to_fit();
    scene.strokes.shrink_to_fit();
    scene.matrices.shrink_to_fit();
    scene.paints.shrink_to_fit();
    scene.tilings.shrink_to_fit();
    scene.runs.shrink_to_fit();
    scene.glyphs.shrink_to_fit();
    ops.shrink_to_fit();
    path.builder.verbs.shrink_to_fit();
    path.builder.points.shrink_to_fit();
}

fn run_spec_chunk(
    doc: &Document,
    page: &PageInfo,
    chunks: &[Vec<u8>],
    range: &ExecRange,
    predicted: &Predicted,
) -> SpecTry {
    let mut builder = Builder::new(doc);
    builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
    let init = ExecStart::speculative(predicted.ctm, predicted.fill_space, predicted.stroke_space);
    let outcome = match builder.execute_range::<true>(
        chunks,
        range.start,
        range.end,
        ResourceScopeId::Page,
        0,
        init,
    ) {
        Ok(outcome) => outcome,
        Err(_) => return SpecTry::NotReady,
    };
    let Some(spec) = outcome.spec else {
        return SpecTry::NotReady;
    };
    let clean = !outcome.boundary_bad
        && !spec.renounced
        && spec.bt_depth == 0
        && outcome.operands_len == 0
        && outcome.bx_depth == 0;
    if !clean {
        return SpecTry::NotReady;
    }
    let (mut scene, fonts, patterns) = builder.into_parts();
    if !patterns.is_empty()
        || scene.nodes.len() != 1
        || !scene.shadings.is_empty()
        || !scene.images.is_empty()
        || !scene.tilings.is_empty()
    {
        return SpecTry::NotReady;
    }
    let mut ops = outcome.ops;
    let mut path = outcome.path;
    shrink_scene(&mut scene, &mut ops, &mut path);
    SpecTry::Ready(Box::new(SpecChunk {
        scene,
        ops,
        fonts,
        state: outcome.state,
        saved: outcome.saved,
        path,
        spec,
        path_override: None,
    }))
}

type AcceptedChunk = (Scene, Vec<Op>, Option<(PathId, PathData)>, TableBases);

struct Session {
    fonts: Vec<FontDef>,
    patterns: Vec<PatternInfo>,
    shadings: Vec<Shading>,
    state: GraphicsState,
    saved: Vec<GraphicsState>,
    path: PathState,
    bx_depth: u32,
    counts: TableCounts,
    outputs: Vec<OutputChunk>,
    stats: ParallelStats,
}

fn eq_bits(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits()
}

fn default_field_matches(bit: u32, state: &GraphicsState) -> bool {
    let def = GraphicsState::default();
    match bit {
        INH_FILL_SPACE => state.fill_space == def.fill_space,
        INH_STROKE_SPACE => state.stroke_space == def.stroke_space,
        INH_CHAR_SPACING => eq_bits(state.char_spacing, def.char_spacing),
        INH_WORD_SPACING => eq_bits(state.word_spacing, def.word_spacing),
        INH_HORIZONTAL_SCALE => eq_bits(state.horizontal_scale, def.horizontal_scale),
        INH_LEADING => eq_bits(state.leading, def.leading),
        INH_FONT => state.font == def.font,
        INH_FONT_SIZE => eq_bits(state.font_size, def.font_size),
        INH_RENDER_MODE => state.render_mode == def.render_mode,
        INH_RISE => eq_bits(state.rise, def.rise),
        INH_TEXT_MATRIX => matrix_bits(state.text_matrix) == matrix_bits(def.text_matrix),
        INH_TEXT_LINE_MATRIX => {
            matrix_bits(state.text_line_matrix) == matrix_bits(def.text_line_matrix)
        }
        INH_BLEND => state.blend == def.blend,
        INH_FILL_ALPHA => state.fill_alpha.to_bits() == def.fill_alpha.to_bits(),
        INH_STROKE_ALPHA => state.stroke_alpha.to_bits() == def.stroke_alpha.to_bits(),
        INH_SOFT_MASK => state.soft_mask.is_none(),
        _ => true,
    }
}

struct MaterialCtx {
    clip_base: usize,
    font_offset: usize,
}

fn materialize_state(
    local: &GraphicsState,
    flags: u32,
    init: &GraphicsState,
    used_ctm: bool,
    ctx: &MaterialCtx,
) -> GraphicsState {
    let mut s = local.clone();
    s.ctm = if used_ctm { local.ctm } else { init.ctm };
    if flags & (1 << 0) != 0 {
        s.line_width = init.line_width;
    }
    if flags & (1 << 1) != 0 {
        s.line_cap = init.line_cap;
    }
    if flags & (1 << 2) != 0 {
        s.line_join = init.line_join;
    }
    if flags & (1 << 3) != 0 {
        s.miter_limit = init.miter_limit;
    }
    if flags & (1 << 4) != 0 {
        s.dash = init.dash.clone();
        s.dash_phase = init.dash_phase;
    }
    if flags & INH_FILL_SPACE != 0 {
        s.fill_space = init.fill_space;
    }
    if flags & INH_FILL_COLOR != 0 {
        s.fill_color = init.fill_color;
    }
    if flags & INH_STROKE_SPACE != 0 {
        s.stroke_space = init.stroke_space;
    }
    if flags & INH_STROKE_COLOR != 0 {
        s.stroke_color = init.stroke_color;
    }
    if flags & INH_CHAR_SPACING != 0 {
        s.char_spacing = init.char_spacing;
    }
    if flags & INH_WORD_SPACING != 0 {
        s.word_spacing = init.word_spacing;
    }
    if flags & INH_HORIZONTAL_SCALE != 0 {
        s.horizontal_scale = init.horizontal_scale;
    }
    if flags & INH_LEADING != 0 {
        s.leading = init.leading;
    }
    if flags & INH_FONT != 0 {
        s.font = init.font;
    } else if let Some(id) = s.font {
        s.font = Some(FontDefId(ctx.font_offset as u32 + id.0));
    }
    if flags & INH_FONT_SIZE != 0 {
        s.font_size = init.font_size;
    }
    if flags & INH_RENDER_MODE != 0 {
        s.render_mode = init.render_mode;
    }
    if flags & INH_RISE != 0 {
        s.rise = init.rise;
    }
    if flags & INH_TEXT_MATRIX != 0 {
        s.text_matrix = init.text_matrix;
    }
    if flags & INH_TEXT_LINE_MATRIX != 0 {
        s.text_line_matrix = init.text_line_matrix;
    }
    if flags & INH_BLEND != 0 {
        s.blend = init.blend;
    }
    if flags & INH_FILL_ALPHA != 0 {
        s.fill_alpha = init.fill_alpha;
    }
    if flags & INH_STROKE_ALPHA != 0 {
        s.stroke_alpha = init.stroke_alpha;
    }
    if flags & INH_SOFT_MASK != 0 {
        s.soft_mask = init.soft_mask.clone();
    }
    if flags & INH_CLIP != 0 {
        s.clip = init.clip;
    } else if let Some(id) = s.clip {
        s.clip = Some(ClipId(ctx.clip_base as u32 + id.0));
    }
    s
}

fn default_bits_match(used: u32, state: &GraphicsState, predicted: &Predicted) -> bool {
    let mut bits = used & DEFAULT_CHECK_MASK;
    while bits != 0 {
        let bit = bits.isolate_lowest_one();
        bits ^= bit;
        let ok = match bit {
            INH_FILL_SPACE => state.fill_space == predicted.fill_space,
            INH_STROKE_SPACE => state.stroke_space == predicted.stroke_space,
            _ => default_field_matches(bit, state),
        };
        if !ok {
            return false;
        }
    }
    true
}

fn take_path_builder_parts(builder: PathBuilder) -> (Vec<u8>, Vec<Point>) {
    (builder.verbs, builder.points)
}

impl Session {
    fn accept_spec(
        &mut self,
        mut chunk: SpecChunk,
        predicted: &Predicted,
    ) -> Option<AcceptedChunk> {
        if self.bx_depth != 0 {
            return None;
        }
        let spec = &*chunk.spec;
        if spec.used_ctm && matrix_bits(self.state.ctm) != matrix_bits(predicted.ctm) {
            return None;
        }
        if !default_bits_match(spec.used_default, &self.state, predicted) {
            return None;
        }
        if spec.used_inherited_nz && self.path.pending_nonzero {
            return None;
        }
        if spec.used_inherited_eo && self.path.pending_evenodd {
            return None;
        }
        if spec.requires_prior_open && !self.path.has_path {
            return None;
        }
        if let Some(_) = spec.inherited_paint_fill
            && !matches!(self.state.fill_color, ColorValue::Rgb(_))
        {
            return None;
        }
        if let Some(_) = spec.inherited_paint_stroke
            && !matches!(self.state.stroke_color, ColorValue::Rgb(_))
        {
            return None;
        }
        if chunk.scene.nodes.len() != 1
            || !chunk.scene.shadings.is_empty()
            || !chunk.scene.images.is_empty()
            || !chunk.scene.tilings.is_empty()
        {
            return None;
        }
        let bases = self.counts;
        let prior_open = self.path.has_path;
        let prior_ctm = self.path.path_ctm;
        let prior_current = self.path.current;
        let prior_subpath = self.path.subpath_start;
        let init_state = self.state.clone();
        let font_offset = self.fonts.len();
        let ctx = MaterialCtx {
            clip_base: bases.clip,
            font_offset,
        };

        // Comprobaciones de los trazados antes de mutar la sesión.
        let local_path_data = |pid: PathId| -> Option<PathData> {
            let span = chunk.scene.paths.spans.get(pid.index())?;
            Some(PathData {
                verbs: chunk.scene.paths.verbs[span.verbs.clone()].to_vec(),
                points: chunk.scene.paths.points[span.points.clone()].to_vec(),
            })
        };
        if let Some((pid, meta)) = chunk.spec.path_meta.as_ref()
            && meta.continues_prior
            && prior_open
        {
            let data = local_path_data(*pid)?;
            for fixup in &meta.fixups {
                if fixup.point_index >= data.points.len() {
                    return None;
                }
                match fixup.source {
                    PriorPoint::Current if prior_current.is_none() => return None,
                    PriorPoint::Subpath if prior_subpath.is_none() => return None,
                    _ => {}
                }
            }
        }
        if chunk.spec.resets == 0 {
            let local_builder = &chunk.path.builder;
            let has_local_verbs = !local_builder.verbs.is_empty();
            if prior_open {
                let local_point_count = local_builder.points.len();
                for fixup in &chunk.spec.fixups {
                    if fixup.point_index >= local_point_count {
                        return None;
                    }
                    match fixup.source {
                        PriorPoint::Current if prior_current.is_none() => return None,
                        PriorPoint::Subpath if prior_subpath.is_none() => return None,
                        _ => {}
                    }
                }
                if has_local_verbs {
                    if chunk.spec.current_sym == Some(PriorPoint::Current)
                        && prior_current.is_none()
                    {
                        return None;
                    }
                    if chunk.spec.current_sym == Some(PriorPoint::Subpath)
                        && prior_subpath.is_none()
                    {
                        return None;
                    }
                    if chunk.spec.subpath_sym.is_some() && prior_subpath.is_none() {
                        return None;
                    }
                }
            } else {
                if chunk.spec.requires_prior_open {
                    return None;
                }
                if has_local_verbs
                    && (chunk.spec.current_sym.is_some() || chunk.spec.subpath_sym.is_some())
                {
                    return None;
                }
            }
        }

        // Matrices duales del primer trazado.
        let dual_entries: Vec<(MatrixId, Matrix)> = chunk.spec.dual_matrices.drain().collect();
        for (id, local_ctm) in dual_entries {
            let actual = if prior_open { prior_ctm } else { local_ctm };
            chunk.scene.matrices[id.index()] = actual;
        }

        // Pinturas heredadas.
        if let Some(id) = chunk.spec.inherited_paint_fill {
            if let ColorValue::Rgb(rgb) = init_state.fill_color {
                chunk.scene.paints[id.index()] = Paint::Rgb(rgb);
            } else {
                return None;
            }
        }
        if let Some(id) = chunk.spec.inherited_paint_stroke {
            if let ColorValue::Rgb(rgb) = init_state.stroke_color {
                chunk.scene.paints[id.index()] = Paint::Rgb(rgb);
            } else {
                return None;
            }
        }

        // Estilos de trazo con campos heredados.
        let stroke_entries: Vec<(StrokeId, u32)> = chunk
            .spec
            .stroke_meta
            .iter()
            .map(|(id, m)| (*id, m.flags))
            .collect();
        for (id, flags) in stroke_entries {
            let mut style = chunk.scene.strokes[id.index()].clone();
            if flags & (1 << 0) != 0 {
                style.width = init_state.line_width;
            }
            if flags & (1 << 1) != 0 {
                style.cap = init_state.line_cap;
            }
            if flags & (1 << 2) != 0 {
                style.join = init_state.line_join;
            }
            if flags & (1 << 3) != 0 {
                style.miter_limit = init_state.miter_limit;
            }
            if flags & (1 << 4) != 0 {
                style.dash = init_state.dash.clone();
                style.dash_phase = init_state.dash_phase;
            }
            chunk.scene.strokes[id.index()] = style;
        }

        // Estados con campos heredados y recortes locales remapeados.
        let state_entries: Vec<(StateId, u32)> = chunk
            .spec
            .state_meta
            .iter()
            .map(|(id, flags)| (*id, *flags))
            .collect();
        for (id, flags) in state_entries {
            let mut state = chunk.scene.states[id.index()].clone();
            if flags & INH_CLIP != 0 {
                state.clip = init_state.clip;
            } else if let Some(clip) = state.clip {
                state.clip = Some(ClipId(bases.clip as u32 + clip.0));
            }
            if flags & INH_BLEND != 0 {
                state.blend = init_state.blend;
            }
            if flags & INH_FILL_ALPHA != 0 {
                state.fill_alpha = init_state.fill_alpha;
            }
            if flags & INH_STROKE_ALPHA != 0 {
                state.stroke_alpha = init_state.stroke_alpha;
            }
            if flags & INH_SOFT_MASK != 0 {
                state.soft_mask = init_state.soft_mask.clone();
            }
            chunk.scene.states[id.index()] = state;
        }

        // Recortes locales: padre heredado o local, trazado y matriz.
        let clip_entries: Vec<(ClipId, ClipMeta)> = chunk
            .spec
            .clip_meta
            .iter()
            .map(|(id, meta)| (*id, *meta))
            .collect();
        for (id, meta) in clip_entries {
            let clip = &mut chunk.scene.clips[id.index()];
            clip.parent = match meta.parent {
                ClipParent::Inherited => init_state.clip,
                ClipParent::Local(parent) => parent.map(|p| ClipId(bases.clip as u32 + p.0)),
            };
            clip.path = PathId(bases.path as u32 + clip.path.0);
            if let Some(local_ctm) = meta.path_ctm_local {
                clip.to_node = if prior_open { prior_ctm } else { local_ctm };
            }
        }

        // Primer trazado que continúa el que estaba abierto al empezar.
        let mut path_override = None;
        if let Some((pid, meta)) = chunk.spec.path_meta.take()
            && meta.continues_prior
            && prior_open
        {
            let mut local = local_path_data(pid)?;
            for fixup in &meta.fixups {
                let resolved = match fixup.source {
                    PriorPoint::Current => prior_current?,
                    PriorPoint::Subpath => prior_subpath?,
                };
                local.points[fixup.point_index] = resolved;
            }
            let old_builder = std::mem::replace(&mut self.path.builder, PathBuilder::new());
            let (mut verbs, mut points) = take_path_builder_parts(old_builder);
            if meta.leading_virtual_close && verbs.last() != Some(&3) {
                verbs.push(3);
            }
            points.extend_from_slice(&local.points);
            verbs.extend_from_slice(&local.verbs);
            path_override = Some((pid, PathData { verbs, points }));
        }
        chunk.path_override = path_override;

        // Estado del trazado al terminar el trozo.
        if chunk.spec.resets > 0 {
            self.path = chunk.path;
        } else {
            let spec = &*chunk.spec;
            let local_builder = std::mem::replace(&mut chunk.path.builder, PathBuilder::new());
            let (local_verbs, local_points) = (local_builder.verbs, local_builder.points);
            let new_pending_nz = spec
                .pending_nz_override
                .unwrap_or(self.path.pending_nonzero);
            let new_pending_eo = spec
                .pending_eo_override
                .unwrap_or(self.path.pending_evenodd);
            if local_verbs.is_empty() {
                if spec.leading_virtual_close && prior_open {
                    self.path.builder.close();
                    self.path.current = prior_subpath;
                }
            } else if prior_open {
                if spec.leading_virtual_close && self.path.builder.verbs.last() != Some(&3) {
                    self.path.builder.verbs.push(3);
                }
                let mut resolved_points = local_points;
                for fixup in &spec.fixups {
                    let resolved = match fixup.source {
                        PriorPoint::Current => prior_current.unwrap(),
                        PriorPoint::Subpath => prior_subpath.unwrap(),
                    };
                    resolved_points[fixup.point_index] = resolved;
                }
                self.path.builder.verbs.extend_from_slice(&local_verbs);
                self.path.builder.points.extend_from_slice(&resolved_points);
                self.path.has_path = true;
                self.path.current = match spec.current_sym {
                    Some(PriorPoint::Current) => prior_current,
                    Some(PriorPoint::Subpath) => prior_subpath,
                    None => chunk.path.current,
                };
                self.path.subpath_start = match spec.subpath_sym {
                    Some(PriorPoint::Current) => prior_current,
                    Some(PriorPoint::Subpath) => prior_subpath,
                    None => chunk.path.subpath_start,
                };
            } else {
                self.path = PathState {
                    builder: PathBuilder {
                        verbs: local_verbs,
                        points: local_points,
                    },
                    has_path: true,
                    path_ctm: spec.local_path_ctm,
                    current: chunk.path.current,
                    subpath_start: chunk.path.subpath_start,
                    pending_nonzero: new_pending_nz,
                    pending_evenodd: new_pending_eo,
                };
            }
            self.path.pending_nonzero = new_pending_nz;
            self.path.pending_evenodd = new_pending_eo;
        }

        // Estado gráfico y pila q/Q finales.
        let final_state = materialize_state(
            &chunk.state,
            chunk.spec.flags,
            &init_state,
            chunk.spec.used_ctm,
            &ctx,
        );
        let mut saved = Vec::with_capacity(chunk.saved.len());
        let saved_flags = chunk.spec.saved_flags.clone();
        for (i, st) in chunk.saved.iter().enumerate() {
            let flags = saved_flags.get(i).copied().unwrap_or(INH_ALL);
            saved.push(materialize_state(
                st,
                flags,
                &init_state,
                chunk.spec.used_ctm,
                &ctx,
            ));
        }
        self.state = final_state;
        self.saved.extend(saved);
        self.bx_depth = 0;

        self.fonts.extend(chunk.fonts);
        self.counts.path += chunk.scene.paths.len();
        self.counts.state += chunk.scene.states.len();
        self.counts.clip += chunk.scene.clips.len();
        self.counts.shading += chunk.scene.shadings.len();
        self.counts.image += chunk.scene.images.len();
        self.counts.stroke += chunk.scene.strokes.len();
        self.counts.matrix += chunk.scene.matrices.len() - 1;
        self.counts.paint += chunk.scene.paints.len();
        self.counts.tiling += chunk.scene.tilings.len();
        self.counts.run += chunk.scene.runs.len();
        self.counts.glyph += chunk.scene.glyphs.len();

        Some((chunk.scene, chunk.ops, chunk.path_override, bases))
    }
}

fn seed_scene(counts: TableCounts, shadings: &[Shading]) -> Scene {
    let mut scene = Scene::new();
    scene.nodes.resize_with(counts.node, Node::default);
    scene.paths = PathStore::new();
    scene.paths.spans = (0..counts.path)
        .map(|_| PathSpan {
            verbs: 0..0,
            points: 0..0,
        })
        .collect();
    scene.states.resize_with(counts.state, State::default);
    scene.clips = (0..counts.clip)
        .map(|_| Clip {
            parent: None,
            path: PathId(0),
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        })
        .collect();
    scene.shadings = shadings.to_vec();
    scene.images = (0..counts.image)
        .map(|_| ImageSource {
            width: 0,
            height: 0,
            interpolate: false,
            data: ImageData::Rgb(std::sync::Arc::from([])),
        })
        .collect();
    scene.strokes = (0..counts.stroke)
        .map(|_| StrokeStyle {
            width: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 10.0,
            dash: Vec::new(),
            dash_phase: 0.0,
        })
        .collect();
    scene.matrices = (0..counts.matrix).map(|_| Matrix::identity()).collect();
    if scene.matrices.is_empty() {
        scene.matrices.push(Matrix::identity());
    }
    scene.paints = (0..counts.paint).map(|_| Paint::Rgb([0.0; 3])).collect();
    scene.tilings = (0..counts.tiling)
        .map(|_| Tiling {
            cell: NodeId(0),
            to_node: Matrix::identity(),
            bbox: crate::geom::Rect::new(0.0, 0.0, 0.0, 0.0),
            x_step: 1.0,
            y_step: 1.0,
        })
        .collect();
    scene.runs = (0..counts.run)
        .map(|_| GlyphRun {
            to_node: Matrix::identity(),
            paint: PaintId(0),
            glyphs: 0..0,
        })
        .collect();
    scene.glyphs = vec![
        RunGlyph {
            glyph: GlyphId(0),
            x: 0.0,
        };
        counts.glyph
    ];
    scene
}

fn range_end_ok(chunks: &[Vec<u8>], start: u64, end: u64, total: u64) -> bool {
    if end >= total {
        return true;
    }
    if start >= end {
        return true;
    }
    let mut lex = Lexer::<true>::new_range(chunks, start, end);
    let mut arena = Vec::new();
    let mut has_operands = false;
    loop {
        let tok = match lex.next() {
            Ok(Some(tok)) => tok,
            Ok(None) => return !lex.boundary_bad() && !has_operands,
            Err(_) => return !lex.boundary_bad(),
        };
        match tok.kind {
            TokenKind::Number(_)
            | TokenKind::Name(_)
            | TokenKind::Literal(_)
            | TokenKind::Hex(_) => has_operands = true,
            TokenKind::ArrayStart => match parse_array(&mut lex, &mut arena, tok.offset) {
                Ok(_) => has_operands = true,
                Err(_) => return !lex.boundary_bad(),
            },
            TokenKind::DictStart => match skip_dict(&mut lex) {
                Ok(()) => has_operands = true,
                Err(_) => return !lex.boundary_bad(),
            },
            TokenKind::ArrayEnd | TokenKind::DictEnd => return true,
            TokenKind::Keyword(word) => {
                has_operands = matches!(word, b"true" | b"false" | b"null" | b"{" | b"}");
            }
        }
    }
}

fn redo_chunk(
    session: &mut Session,
    doc: &Document,
    page: &PageInfo,
    chunks: &[Vec<u8>],
    start: u64,
    end: u64,
) -> Result<(), Error> {
    let bases = session.counts;
    let scene = seed_scene(bases, &session.shadings);
    let mut builder =
        Builder::new_seeded(doc, session.fonts.clone(), session.patterns.clone(), scene);
    builder.ensure_scope(ResourceScopeId::Page, page.resources.clone());
    let init = ExecStart {
        state: std::mem::take(&mut session.state),
        saved: std::mem::take(&mut session.saved),
        path: std::mem::replace(&mut session.path, PathState::new()),
        bx_depth: session.bx_depth,
        spec: None,
    };
    let outcome =
        builder.execute_range::<false>(chunks, start, end, ResourceScopeId::Page, 0, init)?;
    if outcome.boundary_bad {
        return Err(Error::Invalid(
            "el corte de contenido no es válido al rehacer un trozo".into(),
        ));
    }
    let (scene, fonts, patterns) = builder.into_parts();
    session.fonts = fonts;
    session.patterns = patterns;
    session.shadings = scene.shadings.clone();
    session.state = outcome.state;
    session.saved = outcome.saved;
    session.path = outcome.path;
    session.bx_depth = outcome.bx_depth;
    session.counts = TableCounts {
        node: scene.nodes.len(),
        path: scene.paths.len(),
        state: scene.states.len(),
        clip: scene.clips.len(),
        shading: scene.shadings.len(),
        image: scene.images.len(),
        stroke: scene.strokes.len(),
        matrix: scene.matrices.len(),
        paint: scene.paints.len(),
        tiling: scene.tilings.len(),
        run: scene.runs.len(),
        glyph: scene.glyphs.len(),
    };
    session.outputs.push(OutputChunk {
        kind: ChunkKind::Redo,
        scene,
        ops: outcome.ops,
        path_override: None,
        bases,
    });
    Ok(())
}

fn phase_two(
    doc: &Document,
    page: &PageInfo,
    chunks: &[Vec<u8>],
    ranges: &[ExecRange],
    mut tries: Vec<SpecTry>,
    total: u64,
    predicted: Predicted,
) -> Result<Session, Error> {
    let mut session = Session {
        fonts: Vec::new(),
        patterns: Vec::new(),
        shadings: Vec::new(),
        state: GraphicsState::default(),
        saved: Vec::new(),
        path: PathState::new(),
        bx_depth: 0,
        counts: TableCounts::initial(),
        outputs: Vec::new(),
        stats: ParallelStats {
            chunks: ranges.len(),
            ..ParallelStats::default()
        },
    };
    let mut idx = 0usize;
    while idx < ranges.len() {
        let start = ranges[idx].start;
        let mut end = ranges[idx].end;
        let try_i = std::mem::replace(&mut tries[idx], SpecTry::NotReady);
        let mut accepted = false;
        if let SpecTry::Ready(chunk) = try_i
            && let Some((scene, ops, path_override, bases)) =
                session.accept_spec(*chunk, &predicted)
        {
            session.outputs.push(OutputChunk {
                kind: ChunkKind::Spec,
                scene,
                ops,
                path_override,
                bases,
            });
            session.stats.accepted_first += 1;
            accepted = true;
        }
        if !accepted {
            session.stats.redone += 1;
            if end < total && !range_end_ok(chunks, start, end, total) {
                end = total;
            }
            redo_chunk(&mut session, doc, page, chunks, start, end)?;
            if end >= total {
                break;
            }
        }
        idx += 1;
    }
    Ok(session)
}

pub(crate) fn build_scene_parallel(
    doc: &Document,
    page: &PageInfo,
    chunks: Vec<Vec<u8>>,
    options: ParallelOptions,
) -> Result<Scene, Error> {
    build_scene_parallel_stats(doc, page, chunks, options).map(|(scene, _)| scene)
}

pub(crate) fn build_scene_parallel_stats(
    doc: &Document,
    page: &PageInfo,
    chunks: Vec<Vec<u8>>,
    options: ParallelOptions,
) -> Result<(Scene, ParallelStats), Error> {
    let total: u64 = chunks.iter().map(|c| c.len() as u64).sum();
    if total == 0 {
        let mut scene = Scene::new();
        scene.nodes[0].group = page.group;
        return Ok((scene, ParallelStats::default()));
    }
    let predicted = predict_state(doc, page, &chunks, total);
    let ranges = {
        let index = sync::ChunkIndex::new(&chunks);
        let step = options.chunk_bytes.max(1) as u64;
        let mut bounds = vec![0u64];
        let mut approx = step;
        while approx < total {
            if let Some(cut) = sync::sync_point(&index, approx)
                && cut > *bounds.last().unwrap()
                && cut < total
            {
                bounds.push(cut);
            }
            approx = approx.saturating_add(step);
        }
        bounds.push(total);
        bounds
            .windows(2)
            .map(|w| ExecRange {
                start: w[0],
                end: w[1],
            })
            .collect::<Vec<_>>()
    };
    let tries = run_tasks(options.threads, ranges.len(), |i| {
        run_spec_chunk(doc, page, &chunks, &ranges[i], &predicted)
    });
    let session = phase_two(doc, page, &chunks, &ranges, tries, total, predicted)?;
    let counts = session.counts;
    let outputs = session.outputs;
    let stats = session.stats;
    drop(chunks);
    let mut scene = merge::merge_outputs(outputs, counts, page.group, options.threads);
    if scene.nodes.is_empty() {
        scene.nodes.push(Node::default());
    }
    scene.nodes[0].group = page.group;
    scene.validate()?;
    Ok((scene, stats))
}
