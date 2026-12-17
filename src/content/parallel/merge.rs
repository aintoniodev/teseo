//! Unión de los trozos ya validados en la escena final.
//!
//! Los identificadores de los trozos especulativos se recalculan en paralelo
//! dentro de cada escena local. Después las tablas se concatenan de una en
//! una reutilizando el primer vector local como acumulador, de modo que cada
//! escena local se libera en cuanto se copia y no hay dos copias completas de
//! las tablas grandes vivas a la vez.

use crate::content::parallel::{ChunkKind, OutputChunk, TableBases, TableCounts};
use crate::geom::Matrix;
use crate::scene::{
    Group, MatrixId, Node, NodeId, Op, Paint, PaintId, PathSpan, PathStore, RunGlyph, Scene,
};
use std::sync::Mutex;

impl ChunkKind {
    fn is_spec(self) -> bool {
        matches!(self, ChunkKind::Spec)
    }
}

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

fn remap_ids_in_parallel(store: &Mutex<Vec<Option<OutputChunk>>>, len: usize, threads: usize) {
    if threads <= 1 {
        let mut guard = store.lock().unwrap();
        for chunk in guard.iter_mut().flatten() {
            if chunk.kind.is_spec() {
                for op in &mut chunk.ops {
                    remap_op(op, chunk.bases);
                }
                for run in &mut chunk.scene.runs {
                    let start = run.glyphs.start as usize + chunk.bases.glyph;
                    let end = run.glyphs.end as usize + chunk.bases.glyph;
                    run.glyphs = start as u32..end as u32;
                    run.paint = PaintId(chunk.bases.paint as u32 + run.paint.0);
                }
            }
        }
        return;
    }
    super::run_tasks(threads, len, |i| {
        let mut guard = store.lock().unwrap();
        let chunk = guard[i].as_mut().expect("trozo ya retirado");
        if chunk.kind.is_spec() {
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
    });
}

fn take_chunk<T>(
    store: &Mutex<Vec<Option<OutputChunk>>>,
    i: usize,
    f: impl FnOnce(&mut OutputChunk) -> T,
) -> (ChunkKind, TableBases, T) {
    let mut guard = store.lock().unwrap();
    let chunk = guard[i].as_mut().expect("trozo ya retirado");
    (chunk.kind, chunk.bases, f(chunk))
}

fn build_ops(store: &Mutex<Vec<Option<OutputChunk>>>, len: usize, total_ops: usize) -> Vec<Op> {
    if len == 0 {
        return Vec::new();
    }
    let (_, _, mut out) = take_chunk(store, 0, |chunk| std::mem::take(&mut chunk.ops));
    out.reserve(total_ops.saturating_sub(out.len()));
    for i in 1..len {
        let (_, _, ops) = take_chunk(store, i, |chunk| std::mem::take(&mut chunk.ops));
        out.extend(ops);
    }
    out
}

fn build_paths(
    store: &Mutex<Vec<Option<OutputChunk>>>,
    len: usize,
    counts: TableCounts,
    total_verbs: usize,
    total_points: usize,
) -> PathStore {
    if len == 0 {
        return PathStore::new();
    }
    let (_, _, (mut out, first_override)) = take_chunk(store, 0, |chunk| {
        let paths = std::mem::take(&mut chunk.scene.paths);
        let ov = chunk.path_override.take();
        (paths, ov)
    });
    if first_override.is_some() {
        // El primer trozo no puede continuar un trazado anterior; si por
        // alguna razón lo hiciera, se reconstruye como cualquier otro.
        let mut fresh = PathStore::new();
        fresh.spans.reserve(counts.path);
        append_paths(&mut fresh, out, first_override);
        out = fresh;
    }
    out.verbs
        .reserve(total_verbs.saturating_sub(out.verbs.len()));
    out.points
        .reserve(total_points.saturating_sub(out.points.len()));
    out.spans
        .reserve(counts.path.saturating_sub(out.spans.len()));
    for i in 1..len {
        let (kind, bases, (paths, override_data)) = take_chunk(store, i, |chunk| {
            let paths = std::mem::take(&mut chunk.scene.paths);
            let ov = chunk.path_override.take();
            (paths, ov)
        });
        let _ = kind;
        let _ = bases;
        append_paths_redo_or_spec(&mut out, paths, override_data, kind, bases);
    }
    out
}

fn append_paths(
    out: &mut PathStore,
    paths: PathStore,
    override_data: Option<(crate::scene::PathId, crate::scene::PathData)>,
) {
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

fn append_paths_redo_or_spec(
    out: &mut PathStore,
    paths: PathStore,
    override_data: Option<(crate::scene::PathId, crate::scene::PathData)>,
    kind: ChunkKind,
    bases: TableBases,
) {
    if kind.is_spec() {
        if override_data.is_none() {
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
        } else {
            append_paths(out, paths, override_data);
        }
    } else {
        let vbase = out.verbs.len();
        let pbase = out.points.len();
        out.verbs.extend_from_slice(&paths.verbs);
        out.points.extend_from_slice(&paths.points);
        for span in paths.spans.iter().skip(bases.path) {
            out.spans.push(PathSpan {
                verbs: vbase + span.verbs.start..vbase + span.verbs.end,
                points: pbase + span.points.start..pbase + span.points.end,
            });
        }
    }
}

fn build_glyphs(
    store: &Mutex<Vec<Option<OutputChunk>>>,
    len: usize,
    counts: TableCounts,
) -> (Vec<crate::scene::GlyphRun>, Vec<RunGlyph>) {
    if len == 0 {
        return (Vec::new(), Vec::new());
    }
    let (first_kind, first_bases, (mut runs, mut glyphs)) = take_chunk(store, 0, |chunk| {
        let r = std::mem::take(&mut chunk.scene.runs);
        let g = std::mem::take(&mut chunk.scene.glyphs);
        (r, g)
    });
    if !first_kind.is_spec() {
        // Un primer trozo rehecho ya trae sus prefijos; el primero es vacío.
        let _ = first_bases;
    }
    runs.reserve(counts.run.saturating_sub(runs.len()));
    glyphs.reserve(counts.glyph.saturating_sub(glyphs.len()));
    for i in 1..len {
        let (kind, bases, (chunk_runs, chunk_glyphs)) = take_chunk(store, i, |chunk| {
            let r = std::mem::take(&mut chunk.scene.runs);
            let g = std::mem::take(&mut chunk.scene.glyphs);
            (r, g)
        });
        if kind.is_spec() {
            runs.extend(chunk_runs);
            glyphs.extend(chunk_glyphs);
        } else {
            runs.extend(chunk_runs.into_iter().skip(bases.run));
            glyphs.extend(chunk_glyphs.into_iter().skip(bases.glyph));
        }
    }
    (runs, glyphs)
}

fn build_paints(
    store: &Mutex<Vec<Option<OutputChunk>>>,
    len: usize,
    counts: TableCounts,
) -> Vec<Paint> {
    if len == 0 {
        return Vec::new();
    }
    let (first_kind, first_bases, mut out) =
        take_chunk(store, 0, |chunk| std::mem::take(&mut chunk.scene.paints));
    if !first_kind.is_spec() {
        let skip = first_bases.paint;
        if skip > 0 {
            out = out.into_iter().skip(skip).collect();
        }
    }
    out.reserve(counts.paint.saturating_sub(out.len()));
    for i in 1..len {
        let (kind, bases, paints) =
            take_chunk(store, i, |chunk| std::mem::take(&mut chunk.scene.paints));
        if kind.is_spec() {
            out.extend(paints);
        } else {
            out.extend(paints.into_iter().skip(bases.paint));
        }
    }
    out
}

struct SmallTables {
    states: Vec<crate::scene::State>,
    clips: Vec<crate::scene::Clip>,
    strokes: Vec<crate::scene::StrokeStyle>,
    matrices: Vec<Matrix>,
}

fn build_small_tables(
    store: &Mutex<Vec<Option<OutputChunk>>>,
    len: usize,
    counts: TableCounts,
) -> SmallTables {
    let mut out = SmallTables {
        states: Vec::with_capacity(counts.state),
        clips: Vec::with_capacity(counts.clip),
        strokes: Vec::with_capacity(counts.stroke),
        matrices: Vec::with_capacity(counts.matrix),
    };
    out.matrices.push(Matrix::identity());
    for i in 0..len {
        let (kind, bases, (states, clips, strokes, matrices)) = take_chunk(store, i, |chunk| {
            let s = std::mem::take(&mut chunk.scene.states);
            let c = std::mem::take(&mut chunk.scene.clips);
            let st = std::mem::take(&mut chunk.scene.strokes);
            let m = std::mem::take(&mut chunk.scene.matrices);
            (s, c, st, m)
        });
        if kind.is_spec() {
            out.states.extend(states);
            out.clips.extend(clips);
            out.strokes.extend(strokes);
            out.matrices.extend(matrices.into_iter().skip(1));
        } else {
            out.states.extend(states.into_iter().skip(bases.state));
            out.clips.extend(clips.into_iter().skip(bases.clip));
            out.strokes.extend(strokes.into_iter().skip(bases.stroke));
            out.matrices.extend(matrices.into_iter().skip(bases.matrix));
        }
    }
    out
}

struct OtherTables {
    shadings: Vec<crate::shading::Shading>,
    images: Vec<crate::scene::ImageSource>,
    tilings: Vec<crate::scene::Tiling>,
}

fn build_other_tables(
    store: &Mutex<Vec<Option<OutputChunk>>>,
    len: usize,
    counts: TableCounts,
) -> OtherTables {
    let mut out = OtherTables {
        shadings: Vec::with_capacity(counts.shading),
        images: Vec::with_capacity(counts.image),
        tilings: Vec::with_capacity(counts.tiling),
    };
    for i in 0..len {
        let (kind, bases, (shadings, images, tilings)) = take_chunk(store, i, |chunk| {
            let s = std::mem::take(&mut chunk.scene.shadings);
            let im = std::mem::take(&mut chunk.scene.images);
            let t = std::mem::take(&mut chunk.scene.tilings);
            (s, im, t)
        });
        if kind.is_spec() {
            out.shadings.extend(shadings);
            out.images.extend(images);
            out.tilings.extend(tilings);
        } else {
            out.shadings
                .extend(shadings.into_iter().skip(bases.shading));
            out.images.extend(images.into_iter().skip(bases.image));
            out.tilings.extend(tilings.into_iter().skip(bases.tiling));
        }
    }
    out
}

fn build_child_nodes(
    store: &Mutex<Vec<Option<OutputChunk>>>,
    len: usize,
    counts: TableCounts,
) -> Vec<Node> {
    let mut out = Vec::with_capacity(counts.node.saturating_sub(1));
    for i in 0..len {
        let (kind, bases, nodes) =
            take_chunk(store, i, |chunk| std::mem::take(&mut chunk.scene.nodes));
        if kind.is_spec() {
            continue;
        }
        out.extend(nodes.into_iter().skip(bases.node));
    }
    out
}

pub(crate) fn merge_outputs(
    outputs: Vec<OutputChunk>,
    counts: TableCounts,
    group: Option<Group>,
    threads: usize,
) -> Scene {
    let len = outputs.len();
    let store: Mutex<Vec<Option<OutputChunk>>> =
        Mutex::new(outputs.into_iter().map(Some).collect());
    let (total_ops, total_verbs, total_points) = {
        let guard = store.lock().unwrap();
        let mut ops = 0usize;
        let mut verbs = 0usize;
        let mut points = 0usize;
        for chunk in guard.iter().flatten() {
            ops += chunk.ops.len();
            if chunk.kind.is_spec() {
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
            } else {
                verbs += chunk.scene.paths.verbs.len();
                points += chunk.scene.paths.points.len();
            }
        }
        (ops, verbs, points)
    };
    remap_ids_in_parallel(&store, len, threads);
    let (paths, glyphs_and_runs) = if threads <= 1 {
        let paths = build_paths(&store, len, counts, total_verbs, total_points);
        let glyphs = build_glyphs(&store, len, counts);
        (paths, glyphs)
    } else {
        let store_ref = &store;
        std::thread::scope(|scope| {
            let paths_h =
                scope.spawn(move || build_paths(store_ref, len, counts, total_verbs, total_points));
            let glyphs_h = scope.spawn(move || build_glyphs(store_ref, len, counts));
            (paths_h.join().unwrap(), glyphs_h.join().unwrap())
        })
    };
    let root_ops = build_ops(&store, len, total_ops);
    let paints = build_paints(&store, len, counts);
    let small = build_small_tables(&store, len, counts);
    let other = build_other_tables(&store, len, counts);
    let child_nodes = build_child_nodes(&store, len, counts);
    let (runs, glyphs) = glyphs_and_runs;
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
        states: small.states,
        clips: small.clips,
        shadings: other.shadings,
        images: other.images,
        strokes: small.strokes,
        matrices: small.matrices,
        paints,
        tilings: other.tilings,
        runs,
        glyphs,
    }
}
