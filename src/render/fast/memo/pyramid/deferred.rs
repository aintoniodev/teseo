//! Registro diferido de las muestras de una fila: primero se anotan las
//! operaciones de cada muestra y después se evalúan los sombreados por lotes.

use super::super::types::{Sample, composite};
use super::plan::{Plan, RootKind};
use super::render::{
    EvalCtx, Prefix, PruneChild, PruneNode, RunState, Worker, accumulate_sample, build_pixel_tree,
    eval_clips, exact_stroke_run, frac, hash_rx, hash_ry, hash_unit, mask_value, pixel_prefix,
    push_pixel_bytes, rect_contains, state_alpha, transform_run,
};
use crate::function::BatchFunction;
use crate::geom::Point;
use crate::scene::{Blend, FillRule, Scene};

type Ranges = Vec<std::ops::Range<usize>>;

const EV_OP: u8 = 0;
const EV_SHADE: u8 = 1;
const EV_PUSH: u8 = 2;
const EV_POP: u8 = 3;
const EV_FACTOR: u8 = 4;
const EV_CHAIN: u8 = 5;

const CHUNK_PIXELS: usize = 128;
const MAX_DEPTH: usize = super::MAX_LEVELS + 2;

#[derive(Clone, Copy)]
struct Event {
    kind: u8,
    valid: bool,
    blend: Blend,
    alpha: f32,
    aux: f32,
    color: [f32; 3],
    index: u32,
    count: u32,
}

impl Event {
    fn new(kind: u8, alpha: f32, aux: f32, blend: Blend, color: [f32; 3]) -> Self {
        Self {
            kind,
            valid: true,
            blend,
            alpha,
            aux,
            color,
            index: 0,
            count: 0,
        }
    }

    fn chain(start: u32, count: u32) -> Self {
        let mut ev = Self::new(EV_CHAIN, 0.0, 0.0, Blend::Normal, [0.0; 3]);
        ev.index = start;
        ev.count = count;
        ev
    }

    fn push() -> Self {
        Self::new(EV_PUSH, 0.0, 0.0, Blend::Normal, [0.0; 3])
    }

    fn pop(alpha: f32, blend: Blend) -> Self {
        Self::new(EV_POP, alpha, 0.0, blend, [0.0; 3])
    }

    fn factor(alpha: f32, mask: f32) -> Self {
        Self::new(EV_FACTOR, alpha, mask, Blend::Normal, [0.0; 3])
    }
}

#[derive(Clone, Copy)]
struct ShadeLocal {
    shading: usize,
    event: usize,
    point: Point,
}

#[derive(Default)]
struct Recorder {
    events: Vec<Event>,
    shades: Vec<ShadeLocal>,
    open_count: usize,
}

impl Recorder {
    fn reset(&mut self) {
        debug_assert_eq!(self.open_count, 0);
        self.open_count = 0;
        self.events.clear();
        self.shades.clear();
    }

    fn ensure(&mut self, depth: usize) {
        while self.open_count < depth {
            self.events.push(Event::push());
            self.open_count += 1;
        }
    }

    fn record_op(&mut self, depth: usize, color: [f32; 3], alpha: f32, blend: Blend) {
        self.ensure(depth);
        self.events
            .push(Event::new(EV_OP, alpha, 0.0, blend, color));
    }

    fn record_shade(
        &mut self,
        depth: usize,
        shading: usize,
        point: Point,
        alpha: f32,
        blend: Blend,
    ) {
        self.ensure(depth);
        let event = self.events.len();
        self.events
            .push(Event::new(EV_SHADE, alpha, 0.0, blend, [0.0; 3]));
        self.shades.push(ShadeLocal {
            shading,
            event,
            point,
        });
    }

    fn close_frame(&mut self, depth: usize, alpha: f32, blend: Blend) {
        if self.open_count >= depth {
            self.events.push(Event::pop(alpha, blend));
            self.open_count -= 1;
        }
    }
}

fn batch_available(ctx: &EvalCtx<'_>, shading: usize) -> bool {
    ctx.batches.get(shading).and_then(|b| b.as_ref()).is_some()
}

#[allow(clippy::too_many_arguments)]
fn record_leaf_ops(
    leaf: &super::leaf::LeafModelDef,
    run: RunState,
    depth: usize,
    ctx: &EvalCtx<'_>,
    worker: &mut Worker,
    ranges: &mut Ranges,
    rec: &mut Recorder,
) {
    let plan = ctx.plan;
    let run_point = run.point();
    for op in &leaf.ops {
        let state = &op.state;
        if state.alpha <= 0.0 {
            continue;
        }
        if let Some(bounds) = op.bounds
            && !bounds.contains(run_point)
        {
            continue;
        }
        if !eval_clips(state, run, worker, ranges) {
            continue;
        }
        let alpha = state_alpha(state, run, &plan.masks);
        if alpha <= 0.0 {
            continue;
        }
        match &op.kind {
            super::leaf::LeafKindDef::Fill {
                fast,
                inv,
                rule,
                color,
            } => {
                let q = transform_run(run, inv).point();
                if fast.contains(q, *rule) {
                    rec.record_op(depth, *color, alpha, state.blend);
                }
            }
            super::leaf::LeafKindDef::Stroke { shape, inv, color } => {
                let local = transform_run(run, inv);
                if exact_stroke_run(shape, local, worker, ranges) {
                    rec.record_op(depth, *color, alpha, state.blend);
                }
            }
            super::leaf::LeafKindDef::Shade { eval } => {
                let space = transform_run(run, &eval.to_shade).point();
                if let Some(bbox) = eval.bbox
                    && !bbox.contains(space)
                {
                    continue;
                }
                let domain = transform_run(run, &eval.to_domain).point();
                if batch_available(ctx, eval.shading) {
                    rec.record_shade(depth, eval.shading, domain, alpha, state.blend);
                } else if let Some(shading) = ctx.scene.shadings.get(eval.shading)
                    && let Some(color) = shading.color_at(domain)
                {
                    rec.record_op(depth, color, alpha, state.blend);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_pruned_node(
    ctx: &EvalCtx<'_>,
    root: u32,
    depth: usize,
    run: RunState,
    nodes: &[PruneNode],
    edges: &[PruneChild],
    worker: &mut Worker,
    ranges: &mut Ranges,
    rec: &mut Recorder,
) {
    let plan = ctx.plan;
    let node = nodes[root as usize];
    let start = node.start as usize;
    let end = start + node.count as usize;
    if node.level == 0 {
        let parent_point = run.point();
        for entry in &edges[start..end] {
            let op = &plan.bottom[entry.op as usize];
            if entry.flags & 1 == 0 && !rect_contains(&op.placed, parent_point) {
                continue;
            }
            let child_run = RunState {
                origin: op.inv.apply(run.origin),
                dir: entry.dir,
                t: run.t,
            };
            if entry.flags & 2 == 0 {
                let q = child_run.point();
                let leaf = &plan.leaves[op.leaf];
                if !rect_contains(&leaf.content_bounds, q) {
                    continue;
                }
            }
            let leaf = &plan.leaves[op.leaf];
            record_leaf_ops(leaf, child_run, depth, ctx, worker, ranges, rec);
        }
        return;
    }
    let parent_point = run.point();
    for entry in &edges[start..end] {
        let op = &plan.template[entry.op as usize];
        if op.state.alpha <= 0.0 {
            continue;
        }
        if entry.flags & 1 == 0 && !rect_contains(&op.placed, parent_point) {
            continue;
        }
        let child_run = RunState {
            origin: op.inv.apply(run.origin),
            dir: entry.dir,
            t: run.t,
        };
        if entry.flags & 2 == 0 && !rect_contains(&plan.base_bbox, child_run.point()) {
            continue;
        }
        record_pruned_node(
            ctx,
            entry.child,
            depth + 1,
            child_run,
            nodes,
            edges,
            worker,
            ranges,
            rec,
        );
        if rec.open_count > depth {
            let edge_alpha = state_alpha(&op.state, run, &plan.masks);
            rec.close_frame(depth + 1, edge_alpha, op.state.blend);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_prefix(
    ctx: &EvalCtx<'_>,
    page: RunState,
    root_origin: Point,
    prefix: &Prefix,
    prefix_dirs: &[Point],
    root: Option<u32>,
    nodes: &[PruneNode],
    edges: &[PruneChild],
    worker: &mut Worker,
    ranges: &mut Ranges,
    rec: &mut Recorder,
) {
    if prefix.empty {
        return;
    }
    let plan = ctx.plan;
    let mut run = RunState {
        origin: root_origin,
        dir: prefix_dirs.first().copied().unwrap_or(page.dir),
        t: page.t,
    };
    if prefix.check_top && !rect_contains(&plan.base_bbox, run.point()) {
        return;
    }
    let mut factors = [[0.0f32; 2]; super::MAX_LEVELS];
    for level in 0..prefix.depth as usize {
        let op = &plan.template[prefix.path[level] as usize];
        if op.state.alpha <= 0.0 {
            return;
        }
        let mask = match op.state.mask {
            Some(m) => mask_value(&plan.masks, m, run),
            None => 1.0,
        };
        factors[level] = [op.state.alpha, mask];
        run = RunState {
            origin: op.inv.apply(run.origin),
            dir: prefix_dirs[level + 1],
            t: page.t,
        };
    }
    let Some(root) = root else {
        return;
    };
    record_pruned_node(ctx, root, 1, run, nodes, edges, worker, ranges, rec);
    if rec.open_count > 0 {
        for level in (0..prefix.depth as usize).rev() {
            let [alpha, mask] = factors[level];
            rec.events.push(Event::factor(alpha, mask));
        }
        rec.close_frame(1, 1.0, Blend::Normal);
    }
}

#[allow(clippy::too_many_arguments)]
fn record_root_op(
    op: &super::plan::RootOp,
    page: RunState,
    ctx: &EvalCtx<'_>,
    worker: &mut Worker,
    ranges: &mut Ranges,
    rec: &mut Recorder,
) {
    let plan = ctx.plan;
    let state = &op.state;
    if state.alpha <= 0.0 {
        return;
    }
    match &op.kind {
        RootKind::Glyphs {
            shapes,
            bbox,
            color,
        } => {
            let p = page.point();
            if let Some(bbox) = bbox
                && !rect_contains(bbox, p)
            {
                return;
            }
            if !eval_clips(state, page, worker, ranges) {
                return;
            }
            let alpha = state_alpha(state, page, &plan.masks);
            if alpha <= 0.0 {
                return;
            }
            for glyph in shapes {
                let glyph_run = transform_run(page, &glyph.inv);
                let q = glyph_run.point();
                if let Some(bbox) = glyph.bbox
                    && !rect_contains(&bbox, q)
                {
                    continue;
                }
                if glyph.fast.contains(q, FillRule::NonZero) {
                    rec.record_op(0, *color, alpha, state.blend);
                }
            }
        }
        RootKind::Fill {
            fast,
            inv,
            rule,
            color,
        } => {
            if !eval_clips(state, page, worker, ranges) {
                return;
            }
            let alpha = state_alpha(state, page, &plan.masks);
            if alpha <= 0.0 {
                return;
            }
            let q = transform_run(page, inv).point();
            if fast.contains(q, *rule) {
                rec.record_op(0, *color, alpha, state.blend);
            }
        }
        RootKind::Stroke { shape, inv, color } => {
            if !eval_clips(state, page, worker, ranges) {
                return;
            }
            let alpha = state_alpha(state, page, &plan.masks);
            if alpha <= 0.0 {
                return;
            }
            let local = transform_run(page, inv);
            if exact_stroke_run(shape, local, worker, ranges) {
                rec.record_op(0, *color, alpha, state.blend);
            }
        }
        RootKind::Shade { eval } => {
            if !eval_clips(state, page, worker, ranges) {
                return;
            }
            let alpha = state_alpha(state, page, &plan.masks);
            if alpha <= 0.0 {
                return;
            }
            let p = page.point();
            let space = eval.to_shade.apply(p);
            if let Some(bbox) = eval.bbox
                && !bbox.contains(space)
            {
                return;
            }
            let domain = eval.to_domain.apply(p);
            if batch_available(ctx, eval.shading) {
                rec.record_shade(0, eval.shading, domain, alpha, state.blend);
            } else if let Some(shading) = ctx.scene.shadings.get(eval.shading)
                && let Some(color) = shading.color_at(domain)
            {
                rec.record_op(0, color, alpha, state.blend);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_sample(
    ctx: &EvalCtx<'_>,
    page: RunState,
    root_origin: Point,
    prefix: &Prefix,
    prefix_dirs: &[Point],
    root: Option<u32>,
    nodes: &[PruneNode],
    edges: &[PruneChild],
    worker: &mut Worker,
    ranges: &mut Ranges,
    rec: &mut Recorder,
) {
    let plan = ctx.plan;
    for op in &plan.root_before {
        record_root_op(op, page, ctx, worker, ranges, rec);
    }
    record_prefix(
        ctx,
        page,
        root_origin,
        prefix,
        prefix_dirs,
        root,
        nodes,
        edges,
        worker,
        ranges,
        rec,
    );
    for op in &plan.root_after {
        record_root_op(op, page, ctx, worker, ranges, rec);
    }
    ranges.clear();
}

/// Si la muestra solo tiene una operación, todos sus marcos están vacíos y
/// basta con acumular los alfas en un único evento.
fn simplify_single(events: &[Event]) -> Option<(usize, Event)> {
    let mut index = None;
    let mut count = 0usize;
    for (i, ev) in events.iter().enumerate() {
        if ev.kind == EV_OP || ev.kind == EV_SHADE {
            count += 1;
            index = Some(i);
        }
    }
    if count != 1 {
        return None;
    }
    let index = index?;
    let mut out = events[index];
    let mut alpha = out.alpha.clamp(0.0, 1.0);
    for ev in &events[index + 1..] {
        if ev.kind == EV_POP {
            let product = alpha * ev.alpha;
            alpha = if product > 0.0 {
                product.clamp(0.0, 1.0)
            } else {
                0.0
            };
        } else if ev.kind == EV_FACTOR && alpha > 0.0 {
            alpha = ((alpha * ev.alpha) * ev.aux).clamp(0.0, 1.0);
        }
    }
    out.alpha = alpha;
    out.aux = 0.0;
    out.blend = Blend::Normal;
    Some((index, out))
}

struct ChainPlan {
    start: usize,
    end: usize,
    steps: Vec<[f32; 2]>,
}

/// Si el programa es una sola cadena de marcos con hijos únicos, los marcos
/// solo escalan el alfa: los ops quedan en un marco y los pasos aparte.
fn simplify_chain(events: &[Event]) -> Option<ChainPlan> {
    let mut depth = 0usize;
    while depth < events.len() && events[depth].kind == EV_PUSH {
        depth += 1;
    }
    if depth == 0 {
        return None;
    }
    let start = depth;
    let mut end = start;
    while end < events.len() && matches!(events[end].kind, EV_OP | EV_SHADE) {
        end += 1;
    }
    if end == start {
        return None;
    }
    let mut pops = 0usize;
    let mut steps = Vec::new();
    for ev in &events[end..] {
        match ev.kind {
            EV_POP => {
                pops += 1;
                steps.push([ev.alpha, f32::NAN]);
            }
            EV_FACTOR => steps.push([ev.alpha, ev.aux]),
            _ => return None,
        }
    }
    if pops != depth {
        return None;
    }
    Some(ChainPlan { start, end, steps })
}

struct ChunkBuffers {
    events: Vec<Event>,
    ranges: Vec<(u32, u32)>,
    shades: Vec<Vec<(u32, Point)>>,
    points: Vec<Point>,
    colors: Vec<Option<[f32; 3]>>,
    steps: Vec<[f32; 2]>,
    stack: [Sample; MAX_DEPTH],
}

impl ChunkBuffers {
    fn new(shadings: usize) -> Self {
        Self {
            events: Vec::new(),
            ranges: Vec::new(),
            shades: vec![Vec::new(); shadings],
            points: Vec::new(),
            colors: Vec::new(),
            steps: Vec::new(),
            stack: [[0.0; 4]; MAX_DEPTH],
        }
    }

    fn clear(&mut self, ranges: usize) {
        self.events.clear();
        self.ranges.clear();
        self.ranges.resize(ranges, (0, 0));
        for group in &mut self.shades {
            group.clear();
        }
        self.steps.clear();
    }

    fn append(&mut self, rec: &mut Recorder, range_index: usize) {
        if rec.events.is_empty() {
            return;
        }
        let base = self.events.len();
        if let Some((index, simple)) = simplify_single(&rec.events) {
            self.ranges[range_index] = (base as u32, 1);
            self.events.push(simple);
            for shade in &rec.shades {
                if shade.event == index {
                    self.shades[shade.shading].push((base as u32, shade.point));
                }
            }
            return;
        }
        if let Some(chain) = simplify_chain(&rec.events) {
            let step_start = self.steps.len() as u32;
            self.steps.extend_from_slice(&chain.steps);
            self.events.push(Event::push());
            let ops_base = self.events.len();
            self.events
                .extend_from_slice(&rec.events[chain.start..chain.end]);
            self.events
                .push(Event::chain(step_start, chain.steps.len() as u32));
            self.ranges[range_index] = (base as u32, (self.events.len() - base) as u32);
            for shade in &rec.shades {
                if shade.event >= chain.start && shade.event < chain.end {
                    let pos = ops_base + (shade.event - chain.start);
                    self.shades[shade.shading].push((pos as u32, shade.point));
                }
            }
            return;
        }
        self.ranges[range_index] = (base as u32, rec.events.len() as u32);
        self.events.extend_from_slice(&rec.events);
        for shade in &rec.shades {
            self.shades[shade.shading].push(((base + shade.event) as u32, shade.point));
        }
    }

    fn eval_shades(&mut self, scene: &Scene, batches: &[Option<BatchFunction>]) {
        for (idx, group) in self.shades.iter_mut().enumerate() {
            if group.is_empty() {
                continue;
            }
            let Some(shading) = scene.shadings.get(idx) else {
                for &(event, _) in group.iter() {
                    self.events[event as usize].valid = false;
                }
                group.clear();
                continue;
            };
            self.points.clear();
            self.points.extend(group.iter().map(|&(_, point)| point));
            self.colors.clear();
            self.colors.resize(group.len(), None);
            match batches.get(idx).and_then(|b| b.as_ref()) {
                Some(batch) => shading.colors_at(batch, &self.points, &mut self.colors),
                None => {
                    for (slot, point) in self.colors.iter_mut().zip(&self.points) {
                        *slot = shading.color_at(*point);
                    }
                }
            }
            for (k, &(event, _)) in group.iter().enumerate() {
                let slot = &mut self.events[event as usize];
                match self.colors[k] {
                    Some(color) => {
                        slot.color = color;
                        slot.valid = true;
                    }
                    None => slot.valid = false,
                }
            }
            group.clear();
        }
    }

    fn replay(&mut self, range: (u32, u32)) -> Sample {
        let (start, len) = (range.0 as usize, range.1 as usize);
        if len == 0 {
            return [0.0; 4];
        }
        let events = &self.events[start..start + len];
        self.stack[0] = [0.0; 4];
        let mut top = 0usize;
        for ev in events {
            match ev.kind {
                EV_OP => composite(&mut self.stack[top], ev.color, ev.alpha, ev.blend),
                EV_SHADE => {
                    if ev.valid {
                        composite(&mut self.stack[top], ev.color, ev.alpha, ev.blend);
                    }
                }
                EV_PUSH => {
                    top += 1;
                    self.stack[top] = [0.0; 4];
                }
                EV_POP => {
                    let alpha = self.stack[top][3] * ev.alpha;
                    if alpha > 0.0 {
                        let child = self.stack[top];
                        let parent = &mut self.stack[top - 1];
                        composite(parent, [child[0], child[1], child[2]], alpha, ev.blend);
                    }
                    top -= 1;
                }
                EV_FACTOR => {
                    let current = &mut self.stack[top];
                    current[3] = ((current[3] * ev.alpha) * ev.aux).clamp(0.0, 1.0);
                }
                EV_CHAIN => {
                    let child = self.stack[top];
                    let mut alpha = child[3];
                    let start = ev.index as usize;
                    let end = start + ev.count as usize;
                    for step in &self.steps[start..end] {
                        if step[1].is_nan() {
                            let product = alpha * step[0];
                            alpha = if product > 0.0 {
                                product.clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                        } else if alpha > 0.0 {
                            alpha = ((alpha * step[0]) * step[1]).clamp(0.0, 1.0);
                        }
                    }
                    if alpha > 0.0 {
                        composite(
                            &mut self.stack[top - 1],
                            [child[0], child[1], child[2]],
                            alpha,
                            Blend::Normal,
                        );
                    }
                    top -= 1;
                }
                _ => {}
            }
        }
        self.stack[0]
    }
}

/// Dibuja una fila con el estimador de la pirámide agrupando sombreados por
/// lotes; devuelve `None` si el plan no cumple las condiciones de poda.
pub(super) fn render_row_batched(
    ctx: &EvalCtx<'_>,
    row: u32,
    samples: u32,
    seed: u32,
) -> Option<Vec<u8>> {
    let plan: &Plan = ctx.plan;
    if !ctx.prune || samples <= 1 {
        return None;
    }
    let width = ctx.width;
    let page = plan.device_to_root;
    let page_dir = page.apply_vector(Point::new(1.0, 0.0));
    let root_dir = plan.root_inv.apply_vector(page_dir);
    let n = f64::from(samples);
    let ry = hash_unit(hash_ry(row, seed));
    let origins: Vec<Point> = (0..samples)
        .map(|s| {
            let y = f64::from(row) + frac((f64::from(s) + 0.5) / n + ry);
            page.apply(Point::new(0.0, y))
        })
        .collect();
    let root_origins: Vec<Point> = origins
        .iter()
        .map(|&origin| plan.root_inv.apply(origin))
        .collect();
    let radicals: Vec<f64> = (0..samples)
        .map(|s| f64::from(s.reverse_bits()) / 4_294_967_296.0)
        .collect();
    let inv = 1.0 / n;
    let mut worker = Worker::default();
    let mut rec = Recorder::default();
    let mut ranges: Ranges = Vec::new();
    let mut chunk = ChunkBuffers::new(ctx.scene.shadings.len());
    let mut out = Vec::with_capacity(width * 3);
    let mut nodes = std::mem::take(&mut worker.nodes);
    let mut edges = std::mem::take(&mut worker.edges);
    let mut prefix_dirs = std::mem::take(&mut worker.prefix_dirs);
    for chunk_start in (0..width).step_by(CHUNK_PIXELS) {
        let chunk_end = (chunk_start + CHUNK_PIXELS).min(width);
        let pixels = chunk_end - chunk_start;
        chunk.clear(pixels * samples as usize);
        for (local_col, col) in (chunk_start..chunk_end).enumerate() {
            let base = hash_unit(hash_rx(row, col as u32, seed));
            let (prefix, tile) = pixel_prefix(plan, col, row as usize);
            nodes.clear();
            edges.clear();
            prefix_dirs.clear();
            let root = build_pixel_tree(
                ctx,
                &prefix,
                &tile,
                root_dir,
                &mut nodes,
                &mut edges,
                &mut prefix_dirs,
            );
            for s in 0..samples as usize {
                let x = col as f64 + frac(radicals[s] + base);
                let page_run = RunState {
                    origin: origins[s],
                    dir: page_dir,
                    t: x,
                };
                record_sample(
                    ctx,
                    page_run,
                    root_origins[s],
                    &prefix,
                    &prefix_dirs,
                    root,
                    &nodes,
                    &edges,
                    &mut worker,
                    &mut ranges,
                    &mut rec,
                );
                chunk.append(&mut rec, local_col * samples as usize + s);
                rec.reset();
            }
        }
        chunk.eval_shades(ctx.scene, ctx.batches);
        for local_col in 0..pixels {
            let mut sums = [0.0; 3];
            for s in 0..samples as usize {
                let range = chunk.ranges[local_col * samples as usize + s];
                let sample = chunk.replay(range);
                accumulate_sample(&sample, &mut sums);
            }
            push_pixel_bytes(&sums, inv, &mut out);
        }
    }
    worker.nodes = nodes;
    worker.edges = edges;
    worker.prefix_dirs = prefix_dirs;
    Some(out)
}
