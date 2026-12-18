//! Unión de los trozos ya validados en la escena final, copiando las tablas
//! grandes en paralelo. Cada tabla se toma de los trozos y se libera en
//! cuanto queda copiada.

use crate::content::parallel::{ChunkKind, OutputChunk, TableBases, TableCounts};
use crate::geom::Matrix;
use crate::scene::{
    Group, MatrixId, Node, NodeId, Op, PaintId, PathData, PathId, PathSpan, PathStore, Scene,
};

fn map_matrix(base: usize, id: MatrixId) -> MatrixId {
    if id.0 == 0 {
        MatrixId(0)
    } else {
        MatrixId(base as u32 + id.0 - 1)
    }
}

fn map_id(base: usize, id: u32) -> u32 {
    base as u32 + id
}

fn remap_op(op: &mut Op, bases: TableBases) {
    match op {
        Op::Fill {
            path,
            to_node,
            paint,
            state,
            ..
        } => {
            path.0 = map_id(bases.path, path.0);
            *to_node = map_matrix(bases.matrix, *to_node);
            paint.0 = map_id(bases.paint, paint.0);
            state.0 = map_id(bases.state, state.0);
        }
        Op::Stroke {
            path,
            to_node,
            style,
            paint,
            state,
            ..
        } => {
            path.0 = map_id(bases.path, path.0);
            *to_node = map_matrix(bases.matrix, *to_node);
            style.0 = map_id(bases.stroke, style.0);
            paint.0 = map_id(bases.paint, paint.0);
            state.0 = map_id(bases.state, state.0);
        }
        Op::Shade {
            shading,
            to_node,
            state,
        } => {
            shading.0 = map_id(bases.shading, shading.0);
            *to_node = map_matrix(bases.matrix, *to_node);
            state.0 = map_id(bases.state, state.0);
        }
        Op::Image {
            image,
            to_node,
            state,
        } => {
            image.0 = map_id(bases.image, image.0);
            *to_node = map_matrix(bases.matrix, *to_node);
            state.0 = map_id(bases.state, state.0);
        }
        Op::Glyphs { run, state } => {
            run.0 = map_id(bases.run, run.0);
            state.0 = map_id(bases.state, state.0);
        }
        Op::Child {
            node,
            to_node,
            state,
        } => {
            node.0 = map_id(bases.node, node.0);
            *to_node = map_matrix(bases.matrix, *to_node);
            state.0 = map_id(bases.state, state.0);
        }
    }
}

fn remap_chunk(chunk: &mut OutputChunk) {
    if !matches!(chunk.kind, ChunkKind::Spec) {
        return;
    }
    let bases = chunk.bases;
    for op in &mut chunk.ops {
        remap_op(op, bases);
    }
    for run in &mut chunk.scene.runs {
        let start = run.glyphs.start as usize + bases.glyph;
        let end = run.glyphs.end as usize + bases.glyph;
        run.glyphs = start as u32..end as u32;
        run.paint = PaintId(bases.paint as u32 + run.paint.0);
    }
}

fn remap_ids(chunks: &mut [OutputChunk], threads: usize) {
    if chunks.is_empty() {
        return;
    }
    if threads <= 1 || chunks.len() == 1 {
        for chunk in chunks.iter_mut() {
            remap_chunk(chunk);
        }
        return;
    }
    let workers = threads.min(chunks.len());
    let per = chunks.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        for slice in chunks.chunks_mut(per) {
            scope.spawn(move || {
                for chunk in slice {
                    remap_chunk(chunk);
                }
            });
        }
    });
}

fn parallel_concat<T: Send>(parts: Vec<Vec<T>>, total: usize) -> Vec<T> {
    let mut out = Vec::with_capacity(total);
    for mut part in parts {
        out.append(&mut part);
    }
    out
}

struct Parts {
    chunks: Vec<OutputChunk>,
}

impl Parts {
    fn take<F, T>(&mut self, f: F) -> Vec<T>
    where
        F: FnMut(&mut OutputChunk) -> T,
    {
        self.chunks.iter_mut().map(f).collect()
    }
}

fn build_paths(
    parts: &mut Parts,
    _counts: TableCounts,
    total_verbs: usize,
    total_points: usize,
) -> PathStore {
    let has_override = parts.chunks.iter().any(|c| c.path_override.is_some());
    if has_override {
        let mut out = PathStore::new();
        out.verbs.reserve(total_verbs);
        out.points.reserve(total_points);
        for chunk in &mut parts.chunks {
            let paths = std::mem::take(&mut chunk.scene.paths);
            let ov = chunk.path_override.take();
            append_local_paths(&mut out, paths, ov);
        }
        return out;
    }
    let stores = parts.take(|c| std::mem::take(&mut c.scene.paths));
    let mut verbs = Vec::with_capacity(stores.len());
    let mut points = Vec::with_capacity(stores.len());
    let mut spans = Vec::with_capacity(stores.len());
    for store in stores {
        verbs.push(store.verbs);
        points.push(store.points);
        spans.push(store.spans);
    }
    let mut out_verbs = parallel_concat(verbs, total_verbs);
    let mut out_points = parallel_concat(points, total_points);
    let total_spans: usize = spans.iter().map(Vec::len).sum();
    if total_spans == 0 {
        return PathStore {
            verbs: out_verbs,
            points: out_points,
            spans: Vec::new(),
        };
    }
    let mut out_spans: Vec<PathSpan> = Vec::with_capacity(total_spans);
    let mut vbase = 0usize;
    let mut pbase = 0usize;
    for part in &spans {
        for span in part {
            out_spans.push(PathSpan {
                verbs: vbase + span.verbs.start..vbase + span.verbs.end,
                points: pbase + span.points.start..pbase + span.points.end,
            });
        }
        vbase += part.last().map_or(0, |s| s.verbs.end);
        pbase += part.last().map_or(0, |s| s.points.end);
    }
    let _ = (&mut out_verbs, &mut out_points);
    PathStore {
        verbs: out_verbs,
        points: out_points,
        spans: out_spans,
    }
}

fn append_local_paths(
    out: &mut PathStore,
    paths: PathStore,
    override_data: Option<(PathId, PathData)>,
) {
    let Some(override_data) = override_data else {
        let vbase = out.verbs.len();
        let pbase = out.points.len();
        out.verbs.extend_from_slice(&paths.verbs);
        out.points.extend_from_slice(&paths.points);
        out.spans.reserve(paths.spans.len());
        for span in &paths.spans {
            out.spans.push(PathSpan {
                verbs: vbase + span.verbs.start..vbase + span.verbs.end,
                points: pbase + span.points.start..pbase + span.points.end,
            });
        }
        return;
    };
    append_paths(out, paths, Some(override_data));
}

fn append_paths(out: &mut PathStore, paths: PathStore, override_data: Option<(PathId, PathData)>) {
    let override_data = override_data.map(|(pid, data)| (pid.index(), data));
    for local_idx in 0..paths.spans.len() {
        let verb_start = out.verbs.len();
        let point_start = out.points.len();
        if let Some((pid, ref data)) = override_data
            && pid == local_idx
        {
            out.verbs.extend_from_slice(&data.verbs);
            out.points.extend_from_slice(&data.points);
        } else {
            let span = &paths.spans[local_idx];
            out.verbs
                .extend_from_slice(&paths.verbs[span.verbs.clone()]);
            out.points
                .extend_from_slice(&paths.points[span.points.clone()]);
        }
        out.spans.push(PathSpan {
            verbs: verb_start..out.verbs.len(),
            points: point_start..out.points.len(),
        });
    }
}

pub(crate) fn merge_outputs(
    outputs: Vec<OutputChunk>,
    counts: TableCounts,
    group: Option<Group>,
    threads: usize,
) -> Scene {
    let mut parts = Parts { chunks: outputs };
    remap_ids(&mut parts.chunks, threads);
    let (total_ops, total_verbs, total_points) = {
        let mut ops = 0usize;
        let mut verbs = 0usize;
        let mut points = 0usize;
        for chunk in &parts.chunks {
            ops += chunk.ops.len();
            verbs += chunk.scene.paths.verbs.len();
            points += chunk.scene.paths.points.len();
            if let Some((pid, data)) = &chunk.path_override
                && let Some(span) = chunk.scene.paths.spans.get(pid.index())
            {
                verbs -= span.verbs.end - span.verbs.start;
                points -= span.points.end - span.points.start;
                verbs += data.verbs.len();
                points += data.points.len();
            }
        }
        (ops, verbs, points)
    };
    let paths = build_paths(&mut parts, counts, total_verbs, total_points);
    let glyph_parts = parts.take(|c| std::mem::take(&mut c.scene.glyphs));
    let total_glyphs: usize = glyph_parts.iter().map(Vec::len).sum();
    let glyphs = parallel_concat(glyph_parts, total_glyphs);
    let run_parts = parts.take(|c| std::mem::take(&mut c.scene.runs));
    let total_runs: usize = run_parts.iter().map(Vec::len).sum();
    let runs = parallel_concat(run_parts, total_runs);
    let ops_parts = parts.take(|c| std::mem::take(&mut c.ops));
    let root_ops = parallel_concat(ops_parts, total_ops);
    let paint_parts = parts.take(|c| std::mem::take(&mut c.scene.paints));
    let total_paints: usize = paint_parts.iter().map(Vec::len).sum();
    let paints = parallel_concat(paint_parts, total_paints);
    let mut states = Vec::with_capacity(counts.state);
    let mut clips = Vec::with_capacity(counts.clip);
    let mut strokes = Vec::with_capacity(counts.stroke);
    let mut matrices = Vec::with_capacity(counts.matrix);
    matrices.push(Matrix::identity());
    let mut shadings = Vec::with_capacity(counts.shading);
    let mut images = Vec::with_capacity(counts.image);
    let mut tilings = Vec::with_capacity(counts.tiling);
    let mut child_nodes = Vec::with_capacity(counts.node.saturating_sub(1));
    for chunk in &mut parts.chunks {
        states.extend(std::mem::take(&mut chunk.scene.states));
        clips.extend(std::mem::take(&mut chunk.scene.clips));
        strokes.extend(std::mem::take(&mut chunk.scene.strokes));
        matrices.extend(
            std::mem::take(&mut chunk.scene.matrices)
                .into_iter()
                .skip(1),
        );
        shadings.extend(std::mem::take(&mut chunk.scene.shadings));
        images.extend(std::mem::take(&mut chunk.scene.images));
        tilings.extend(std::mem::take(&mut chunk.scene.tilings));
        child_nodes.extend(std::mem::take(&mut chunk.scene.nodes).into_iter().skip(1));
    }
    let mut nodes = Vec::with_capacity(child_nodes.len() + 1);
    nodes.push(Node {
        bbox: None,
        group,
        ops: root_ops,
    });
    nodes.extend(child_nodes);
    Scene {
        root: NodeId(0),
        nodes,
        paths,
        states,
        clips,
        shadings,
        images,
        strokes,
        matrices,
        paints,
        tilings,
        runs,
        glyphs,
    }
}
