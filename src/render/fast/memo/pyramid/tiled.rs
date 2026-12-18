//! Recorrido por teselas y paquetes de carriles: el árbol podado se construye
//! una vez por tesela horizontal, las muestras del píxel bajan con máscaras de
//! carriles y los eventos enmascarados se reproducen sobre sus carriles activos.

use super::super::types::{Sample, composite};
use super::leaf::{LeafKindDef, LeafModelDef};
use super::plan::{BottomOp, MaskRef, Plan, PyState, RootKind, RootOp};
use super::render::{
    EvalCtx, Prefix, PruneChild, PruneNode, accumulate_sample, build_pixel_tree, frac, hash_rx,
    hash_ry, hash_unit, push_pixel_bytes, rect_contains, rect_prefix,
};
use crate::geom::{Matrix, Point};
use crate::scene::{Blend, FillRule};
const MAX_LANES: usize = 128;
const MAX_PIXEL_EVENTS: usize = 1024;
const NO_OFF: u32 = u32::MAX;
const TILE_COLS: usize = 8;
const BLOCK_COLS: usize = 1024;

const EV_OP: u8 = 0;
const EV_SHADE: u8 = 1;
const EV_PUSH: u8 = 2;
const EV_POP: u8 = 3;
const EV_FACTOR: u8 = 4;

type Mask = [u64; 2];

#[inline(always)]
fn mask_empty(m: Mask) -> bool {
    m[0] == 0 && m[1] == 0
}

#[inline(always)]
fn mask_full(n: usize) -> Mask {
    if n >= 128 {
        [u64::MAX, u64::MAX]
    } else if n <= 64 {
        [if n == 64 { u64::MAX } else { (1u64 << n) - 1 }, 0]
    } else {
        [u64::MAX, (1u64 << (n - 64)) - 1]
    }
}

#[inline(always)]
fn mask_set(m: &mut Mask, lane: usize) {
    m[lane >> 6] |= 1u64 << (lane & 63);
}

struct Lanes(Mask);

impl Iterator for Lanes {
    type Item = usize;

    #[inline(always)]
    fn next(&mut self) -> Option<usize> {
        if self.0[0] != 0 {
            let bit = self.0[0].trailing_zeros() as usize;
            self.0[0] &= self.0[0] - 1;
            return Some(bit);
        }
        if self.0[1] != 0 {
            let bit = self.0[1].trailing_zeros() as usize;
            self.0[1] &= self.0[1] - 1;
            return Some(64 + bit);
        }
        None
    }
}

#[inline(always)]
fn lanes(mask: Mask) -> Lanes {
    Lanes(mask)
}

#[inline(always)]
fn point_at(origin: Point, dir: Point, t: f64) -> Point {
    Point::new(origin.x + dir.x * t, origin.y + dir.y * t)
}

#[inline(always)]
fn is_identity(m: &Matrix) -> bool {
    m.a == 1.0 && m.b == 0.0 && m.c == 0.0 && m.d == 1.0 && m.e == 0.0 && m.f == 0.0
}

#[inline(always)]
fn transformed_point(m: &Matrix, origin: Point, dir: Point, t: f64) -> Point {
    if is_identity(m) {
        return point_at(origin, dir, t);
    }
    let o = m.apply(origin);
    let d = m.apply_vector(dir);
    point_at(o, d, t)
}

#[inline(always)]
fn transformed_run(m: &Matrix, origin: Point, dir: Point) -> (Point, Point) {
    if is_identity(m) {
        (origin, dir)
    } else {
        (m.apply(origin), m.apply_vector(dir))
    }
}

#[inline(always)]
fn mask_value_lane(plan: &Plan, mask: MaskRef, origin: Point, dir: Point, t: f64) -> f32 {
    let o = mask.to_mask_node.apply(origin);
    let d = mask.to_mask_node.apply_vector(dir);
    let mp = point_at(o, d, t);
    let Some(def) = plan.masks.get(mask.mask) else {
        return 0.0;
    };
    if let Some(bbox) = def.bbox
        && !bbox.contains(mp)
    {
        return 0.0;
    }
    let qo = def.to_domain.apply(o);
    let qd = def.to_domain.apply_vector(d);
    let q = point_at(qo, qd, t);
    let dx = q.x - def.cx;
    let dy = q.y - def.cy;
    let tt = ((dx * dx + dy * dy).sqrt() * def.inv_r1).clamp(0.0, 1.0);
    let power = if def.n == 1.5 {
        tt * tt.sqrt()
    } else {
        tt.powf(def.n)
    };
    let value = (1.0 - power).clamp(0.0, 1.0) * f64::from(def.alpha);
    value.clamp(0.0, 1.0) as f32
}

/// Valor de máscara con las matrices de identidad ya comprobadas.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn mask_value_fast(
    def: Option<&super::plan::MaskDef>,
    mask: MaskRef,
    mask_ident: bool,
    domain_ident: bool,
    origin: Point,
    dir: Point,
    t: f64,
) -> f32 {
    let (o, d) = if mask_ident {
        (origin, dir)
    } else {
        (
            mask.to_mask_node.apply(origin),
            mask.to_mask_node.apply_vector(dir),
        )
    };
    let mp = point_at(o, d, t);
    let Some(def) = def else {
        return 0.0;
    };
    if let Some(bbox) = def.bbox
        && !bbox.contains(mp)
    {
        return 0.0;
    }
    let q = if domain_ident {
        mp
    } else {
        let qo = def.to_domain.apply(o);
        let qd = def.to_domain.apply_vector(d);
        point_at(qo, qd, t)
    };
    let dx = q.x - def.cx;
    let dy = q.y - def.cy;
    let tt = ((dx * dx + dy * dy).sqrt() * def.inv_r1).clamp(0.0, 1.0);
    let power = if def.n == 1.5 {
        tt * tt.sqrt()
    } else {
        tt.powf(def.n)
    };
    let value = (1.0 - power).clamp(0.0, 1.0) * f64::from(def.alpha);
    value.clamp(0.0, 1.0) as f32
}

#[inline(always)]
fn alpha_without_mask(state: &PyState) -> f32 {
    (state.alpha * 1.0).clamp(0.0, 1.0)
}

#[derive(Clone, Copy)]
struct Event {
    kind: u8,
    blend: Blend,
    color: [f32; 3],
    alpha: f32,
    alpha_off: u32,
    shading: u32,
    domain_off: u32,
    depth: u16,
    mask: Mask,
}

#[derive(Default)]
struct Arena {
    events: Vec<Event>,
    alphas: Vec<f32>,
    shade_points: Vec<Vec<Point>>,
    shade_colors: Vec<Vec<Option<[f32; 3]>>>,
    ranges: Vec<(u32, u32)>,
}

/// Buffers reutilizables entre filas del mismo hilo para no reasignar ni
/// copiar en cada fila.
#[derive(Default)]
struct Workspace {
    events: Vec<Event>,
    alphas: Vec<f32>,
    shade_points: Vec<Vec<Point>>,
    shade_colors: Vec<Vec<Option<[f32; 3]>>>,
    ranges: Vec<(u32, u32)>,
    xs_all: Vec<f64>,
}

thread_local! {
    static WORKSPACE: std::cell::RefCell<Option<Workspace>> = const { std::cell::RefCell::new(None) };
}

#[derive(Default)]
struct TileTree {
    nodes: Vec<PruneNode>,
    edges: Vec<PruneChild>,
    prefix_dirs: Vec<Point>,
    root: Option<u32>,
    prefix_origins: Vec<Point>,
    node_origins: Vec<Point>,
    node_bounds: Vec<[f64; 4]>,
    edge_origins: Vec<Point>,
    edge_bounds: Vec<[f64; 4]>,
}

fn bounds_of(points: &[Point]) -> [f64; 4] {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in points {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    [min_x, max_x, min_y, max_y]
}

fn sample_bbox(origin_bounds: [f64; 4], dir: Point, col: f64) -> [f64; 4] {
    let xa = dir.x * col;
    let xb = dir.x * (col + 1.0);
    let ya = dir.y * col;
    let yb = dir.y * (col + 1.0);
    let mut x0 = origin_bounds[0] + xa.min(xb);
    let mut x1 = origin_bounds[1] + xa.max(xb);
    let mut y0 = origin_bounds[2] + ya.min(yb);
    let mut y1 = origin_bounds[3] + ya.max(yb);
    let scale = 1.0 + x0.abs().max(x1.abs()).max(y0.abs()).max(y1.abs());
    let e = 1e-9 * scale;
    x0 -= e;
    x1 += e;
    y0 -= e;
    y1 += e;
    [x0, x1, y0, y1]
}

/// 1: disjoint, 2: fully inside, 0: mixed.
fn rect_relation(bb: &[f64; 4], rect: &crate::geom::Rect) -> u8 {
    if bb[1] < rect.x0() || bb[0] > rect.x1() || bb[3] < rect.y0() || bb[2] > rect.y1() {
        return 1;
    }
    if bb[0] >= rect.x0() && bb[1] <= rect.x1() && bb[2] >= rect.y0() && bb[3] <= rect.y1() {
        return 2;
    }
    0
}

impl TileTree {
    fn prepare_node(&mut self, plan: &Plan, node_idx: u32, s: usize) {
        let node = self.nodes[node_idx as usize];
        let start = node.start as usize;
        let end = start + node.count as usize;
        let base = node_idx as usize * s;
        self.node_bounds[node_idx as usize] = bounds_of(&self.node_origins[base..base + s]);
        for edge_index in start..end {
            let entry = self.edges[edge_index];
            if node.level == 0 {
                let op = &plan.bottom[entry.op as usize];
                let ebase = edge_index * s;
                for lane in 0..s {
                    self.edge_origins[ebase + lane] = op.inv.apply(self.node_origins[base + lane]);
                }
                self.edge_bounds[edge_index] = bounds_of(&self.edge_origins[ebase..ebase + s]);
            } else {
                let op = &plan.template[entry.op as usize];
                let child = entry.child as usize;
                let cbase = child * s;
                for lane in 0..s {
                    self.node_origins[cbase + lane] = op.inv.apply(self.node_origins[base + lane]);
                }
                self.prepare_node(plan, entry.child, s);
            }
        }
    }

    fn prepare(&mut self, plan: &Plan, prefix: &Prefix, root_origins: &[Point], s: usize) {
        self.prefix_origins.clear();
        self.prefix_origins
            .resize(self.prefix_dirs.len() * s, Point::new(0.0, 0.0));
        let levels = prefix.depth as usize;
        for lane in 0..s {
            let mut origin = root_origins[lane];
            for level in 0..levels {
                self.prefix_origins[level * s + lane] = origin;
                let op = &plan.template[prefix.path[level] as usize];
                origin = op.inv.apply(origin);
            }
            self.prefix_origins[levels * s + lane] = origin;
        }
        self.root = None;
        if self.nodes.is_empty() {
            return;
        }
        let root = 0u32;
        self.root = Some(root);
        self.node_origins.clear();
        self.node_origins
            .resize(self.nodes.len() * s, Point::new(0.0, 0.0));
        self.node_bounds.clear();
        self.node_bounds.resize(self.nodes.len(), [0.0; 4]);
        self.edge_origins.clear();
        self.edge_origins
            .resize(self.edges.len() * s, Point::new(0.0, 0.0));
        self.edge_bounds.clear();
        self.edge_bounds.resize(self.edges.len(), [0.0; 4]);
        let rbase = root as usize * s;
        for lane in 0..s {
            self.node_origins[rbase + lane] = self.prefix_origins[levels * s + lane];
        }
        self.prepare_node(plan, root, s);
    }
}

struct TileRenderer<'a> {
    ctx: &'a EvalCtx<'a>,
    s: usize,
    frames: Vec<Sample>,
    geom: crate::render::exact::geometry::Scratch,
    ranges: Vec<std::ops::Range<usize>>,
    arena: Arena,
    pixel_start: usize,
    overflow: bool,
    page_dir: Point,
    root_dir: Point,
    radicals: Vec<f64>,
    points_buf: Vec<Point>,
    domains_buf: Vec<Point>,
    page_bounds: [f64; 4],
    root_bounds: [f64; 4],
}

fn emit_raw(arena: &mut Arena, pixel_start: usize, overflow: &mut bool, mut ev: Event, mask: Mask) {
    if mask_empty(mask) {
        return;
    }
    if arena.events.len() - pixel_start >= MAX_PIXEL_EVENTS {
        *overflow = true;
        return;
    }
    ev.mask = mask;
    arena.events.push(ev);
}

fn alloc_alpha(arena: &mut Arena, s: usize, mask: Mask, values: &[f32; MAX_LANES]) -> u32 {
    let off = arena.alphas.len() as u32;
    let start = arena.alphas.len();
    arena.alphas.resize(start + s, 0.0);
    for lane in lanes(mask) {
        arena.alphas[start + lane] = values[lane];
    }
    off
}

fn alloc_shade(arena: &mut Arena, shading: usize, mask: Mask, domains: &[Point]) -> u32 {
    let off = arena.shade_points[shading].len() as u32;
    for lane in lanes(mask) {
        arena.shade_points[shading].push(domains[lane]);
        arena.shade_colors[shading].push(None);
    }
    off
}

/// Colapsa marcos de un solo hijo: sus ops pasan al marco padre y el POP del
/// hijo se convierte en un FACTOR de alfa (sobre transparente el modo no cuenta).
#[allow(clippy::needless_range_loop, clippy::mut_range_bound)]
fn simplify_events(events: &mut [Event], mut len: usize) -> usize {
    loop {
        let mut changed = false;
        'outer: for p in 0..len {
            if events[p].kind != EV_PUSH {
                continue;
            }
            let d = events[p].depth;
            if p + 1 >= len || events[p + 1].kind != EV_PUSH || events[p + 1].depth != d + 1 {
                continue;
            }
            let mut bal = 0usize;
            let mut r_opt = None;
            for j in p + 2..len {
                match events[j].kind {
                    EV_PUSH => bal += 1,
                    EV_POP => {
                        if bal == 0 {
                            r_opt = Some(j);
                            break;
                        }
                        bal -= 1;
                    }
                    _ => {}
                }
            }
            let Some(r) = r_opt else {
                continue;
            };
            let mut q_opt = None;
            let mut ok = true;
            for j in r + 1..len {
                if events[j].kind == EV_FACTOR && events[j].depth == d {
                    continue;
                }
                if events[j].kind == EV_POP && events[j].depth == d {
                    q_opt = Some(j);
                    break;
                }
                ok = false;
                break;
            }
            let Some(q) = q_opt else {
                continue;
            };
            if !ok {
                continue;
            }
            let _ = q;
            let pop = events[r];
            for j in p + 2..=r {
                events[j].depth -= 1;
            }
            events.copy_within(p + 2..=r, p + 1);
            events[r - 1] = Event {
                kind: EV_FACTOR,
                blend: Blend::Normal,
                color: [0.0; 3],
                alpha: if pop.alpha_off == NO_OFF {
                    pop.alpha
                } else {
                    1.0
                },
                alpha_off: pop.alpha_off,
                shading: 0,
                domain_off: NO_OFF,
                depth: d,
                mask: pop.mask,
            };
            events.copy_within(r + 1..len, r);
            len -= 1;
            changed = true;
            break 'outer;
        }
        if !changed {
            return len;
        }
    }
}

/// Calcula el alfa del estado para los carriles de `mask`, descartando los de alfa 0.
#[allow(clippy::too_many_arguments)]
fn resolve_alpha(
    plan: &Plan,
    state: &PyState,
    origins: &[Point],
    dir: Point,
    xs: &[f64],
    mask: Mask,
    arena: &mut Arena,
    s: usize,
) -> (f32, u32, Mask) {
    if state.mask.is_none() {
        let alpha = alpha_without_mask(state);
        if alpha <= 0.0 {
            return (alpha, NO_OFF, [0, 0]);
        }
        return (alpha, NO_OFF, mask);
    }
    let m = state.mask.expect("máscara");
    let def = plan.masks.get(m.mask);
    let mask_ident = is_identity(&m.to_mask_node);
    let domain_ident = def.is_some_and(|d| is_identity(&d.to_domain));
    let mut values = [0.0f32; MAX_LANES];
    let mut out = [0u64; 2];
    for lane in lanes(mask) {
        let mv = mask_value_fast(
            def,
            m,
            mask_ident,
            domain_ident,
            origins[lane],
            dir,
            xs[lane],
        );
        let alpha = (state.alpha * mv).clamp(0.0, 1.0);
        values[lane] = alpha;
        if alpha > 0.0 {
            mask_set(&mut out, lane);
        }
    }
    if mask_empty(out) {
        return (0.0, NO_OFF, [0, 0]);
    }
    let off = alloc_alpha(arena, s, out, &values);
    (0.0, off, out)
}

/// Alfa de borde para un `POP`, sin descartar carriles (el replay ya comprueba el alfa).
#[allow(clippy::too_many_arguments)]
fn edge_alpha(
    plan: &Plan,
    state: &PyState,
    origins: &[Point],
    dir: Point,
    xs: &[f64],
    mask: Mask,
    arena: &mut Arena,
    s: usize,
) -> (f32, u32) {
    if state.mask.is_none() {
        return (alpha_without_mask(state), NO_OFF);
    }
    let m = state.mask.expect("máscara");
    let def = plan.masks.get(m.mask);
    let mask_ident = is_identity(&m.to_mask_node);
    let domain_ident = def.is_some_and(|d| is_identity(&d.to_domain));
    let mut values = [0.0f32; MAX_LANES];
    for lane in lanes(mask) {
        let mv = mask_value_fast(
            def,
            m,
            mask_ident,
            domain_ident,
            origins[lane],
            dir,
            xs[lane],
        );
        values[lane] = (state.alpha * mv).clamp(0.0, 1.0);
    }
    let off = alloc_alpha(arena, s, mask, &values);
    (0.0, off)
}

fn clips_mask(state: &PyState, origins: &[Point], dir: Point, xs: &[f64], mut mask: Mask) -> Mask {
    for clip in &state.clips {
        let Some(fast) = &clip.fast else {
            return [0, 0];
        };
        let mut out = [0u64; 2];
        for lane in lanes(mask) {
            let q = transformed_point(&clip.inv, origins[lane], dir, xs[lane]);
            if fast.contains(q, clip.rule) {
                mask_set(&mut out, lane);
            }
        }
        mask = out;
        if mask_empty(mask) {
            return mask;
        }
    }
    mask
}

impl<'a> TileRenderer<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(ctx: &'a EvalCtx<'a>, samples: u32) -> Self {
        let s = samples as usize;
        let plan = ctx.plan;
        let page = plan.device_to_root;
        let page_dir = page.apply_vector(Point::new(1.0, 0.0));
        let root_dir = plan.root_inv.apply_vector(page_dir);
        let radicals: Vec<f64> = (0..samples)
            .map(|k| f64::from(k.reverse_bits()) / 4_294_967_296.0)
            .collect();
        let depth_count = plan.template_count + 4;
        Self {
            ctx,
            s,
            frames: vec![[0.0f32; 4]; depth_count * s],
            geom: Default::default(),
            ranges: Vec::new(),
            arena: Arena {
                shade_points: vec![Vec::new(); ctx.scene.shadings.len()],
                shade_colors: vec![Vec::new(); ctx.scene.shadings.len()],
                ..Arena::default()
            },
            pixel_start: 0,
            overflow: false,
            page_dir,
            root_dir,
            radicals,
            points_buf: vec![Point::new(0.0, 0.0); MAX_LANES],
            domains_buf: vec![Point::new(0.0, 0.0); MAX_LANES],
            page_bounds: [0.0; 4],
            root_bounds: [0.0; 4],
        }
    }

    fn emit_op(
        &mut self,
        depth: usize,
        mask: Mask,
        color: [f32; 3],
        blend: Blend,
        alpha: f32,
        alpha_off: u32,
    ) {
        let ev = Event {
            kind: EV_OP,
            blend,
            color,
            alpha,
            alpha_off,
            shading: 0,
            domain_off: NO_OFF,
            depth: depth as u16,
            mask,
        };
        emit_raw(
            &mut self.arena,
            self.pixel_start,
            &mut self.overflow,
            ev,
            mask,
        );
    }

    fn emit_push(&mut self, depth: usize, mask: Mask) {
        let ev = Event {
            kind: EV_PUSH,
            blend: Blend::Normal,
            color: [0.0; 3],
            alpha: 0.0,
            alpha_off: NO_OFF,
            shading: 0,
            domain_off: NO_OFF,
            depth: depth as u16,
            mask,
        };
        emit_raw(
            &mut self.arena,
            self.pixel_start,
            &mut self.overflow,
            ev,
            mask,
        );
    }

    fn emit_pop(&mut self, depth: usize, mask: Mask, alpha: f32, alpha_off: u32, blend: Blend) {
        let ev = Event {
            kind: EV_POP,
            blend,
            color: [0.0; 3],
            alpha,
            alpha_off,
            shading: 0,
            domain_off: NO_OFF,
            depth: depth as u16,
            mask,
        };
        emit_raw(
            &mut self.arena,
            self.pixel_start,
            &mut self.overflow,
            ev,
            mask,
        );
    }

    fn emit_factor(&mut self, mask: Mask, alpha: f32, aux_off: u32) {
        let ev = Event {
            kind: EV_FACTOR,
            blend: Blend::Normal,
            color: [0.0; 3],
            alpha,
            alpha_off: aux_off,
            shading: 0,
            domain_off: NO_OFF,
            depth: 1,
            mask,
        };
        emit_raw(
            &mut self.arena,
            self.pixel_start,
            &mut self.overflow,
            ev,
            mask,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_shade(
        &mut self,
        depth: usize,
        mask: Mask,
        shading: usize,
        domain_off: u32,
        blend: Blend,
        alpha: f32,
        alpha_off: u32,
    ) {
        let ev = Event {
            kind: EV_SHADE,
            blend,
            color: [0.0; 3],
            alpha,
            alpha_off,
            shading: shading as u32,
            domain_off,
            depth: depth as u16,
            mask,
        };
        emit_raw(
            &mut self.arena,
            self.pixel_start,
            &mut self.overflow,
            ev,
            mask,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_leaf_ops(
        &mut self,
        leaf: &LeafModelDef,
        depth: usize,
        leaf_mask: Mask,
        dir: Point,
        xs: &[f64],
        origins: &[Point],
        leaf_bbox: [f64; 4],
    ) -> Mask {
        let plan = self.ctx.plan;
        let full = mask_full(self.s);
        let mut total = [0u64; 2];
        let mut points = std::mem::take(&mut self.points_buf);
        for lane in lanes(leaf_mask) {
            points[lane] = point_at(origins[lane], dir, xs[lane]);
        }
        for op in &leaf.ops {
            if mask_empty(leaf_mask) {
                break;
            }
            let state = &op.state;
            if state.alpha <= 0.0 {
                continue;
            }
            let mut mask = leaf_mask;
            if let Some(bounds) = op.bounds {
                match rect_relation(&leaf_bbox, &bounds) {
                    1 => continue,
                    2 => {}
                    _ => {
                        let mut out = [0u64; 2];
                        for lane in lanes(mask) {
                            if bounds.contains(points[lane]) {
                                mask_set(&mut out, lane);
                            }
                        }
                        mask = out;
                        if mask_empty(mask) {
                            continue;
                        }
                    }
                }
            }
            let mut clipped = mask;
            for clip in &state.clips {
                let Some(fast) = &clip.fast else {
                    clipped = [0, 0];
                    break;
                };
                let out = if is_identity(&clip.inv) {
                    if clipped == full {
                        fast.contains_all(&points[..self.s], clip.rule)
                    } else {
                        fast.contains_mask(&points, clipped, clip.rule)
                    }
                } else {
                    let mut out = [0u64; 2];
                    for lane in lanes(clipped) {
                        let q = transformed_point(&clip.inv, origins[lane], dir, xs[lane]);
                        if fast.contains(q, clip.rule) {
                            mask_set(&mut out, lane);
                        }
                    }
                    out
                };
                clipped = out;
                if mask_empty(clipped) {
                    break;
                }
            }
            if mask_empty(clipped) {
                continue;
            }
            let (alpha_const, alpha_off, alpha_mask) = resolve_alpha(
                plan,
                state,
                origins,
                dir,
                xs,
                clipped,
                &mut self.arena,
                self.s,
            );
            if mask_empty(alpha_mask) {
                continue;
            }
            match &op.kind {
                LeafKindDef::Fill {
                    fast,
                    inv,
                    rule,
                    color,
                } => {
                    let out = if is_identity(inv) {
                        if alpha_mask == full {
                            fast.contains_all(&points[..self.s], *rule)
                        } else {
                            fast.contains_mask(&points, alpha_mask, *rule)
                        }
                    } else {
                        let mut out = [0u64; 2];
                        for lane in lanes(alpha_mask) {
                            let q = transformed_point(inv, origins[lane], dir, xs[lane]);
                            if fast.contains(q, *rule) {
                                mask_set(&mut out, lane);
                            }
                        }
                        out
                    };
                    if !mask_empty(out) {
                        self.emit_op(depth, out, *color, state.blend, alpha_const, alpha_off);
                        total[0] |= out[0];
                        total[1] |= out[1];
                    }
                }
                LeafKindDef::Stroke { shape, inv, color } => {
                    let out = if is_identity(inv) {
                        if alpha_mask == full {
                            shape.point_covered_all(
                                &points[..self.s],
                                origins,
                                dir,
                                xs,
                                shape.grid_inside(&leaf_bbox),
                                &mut self.geom,
                                &mut self.ranges,
                            )
                        } else {
                            shape.point_covered_many(
                                &points,
                                origins,
                                dir,
                                xs,
                                alpha_mask,
                                &mut self.geom,
                                &mut self.ranges,
                            )
                        }
                    } else {
                        let mut out = [0u64; 2];
                        for lane in lanes(alpha_mask) {
                            let (lo, ld) = transformed_run(inv, origins[lane], dir);
                            let t = [xs[lane]];
                            let local = crate::render::exact::geometry::Run {
                                origin: lo,
                                dir: ld,
                                t: &t,
                            };
                            if shape.point_covered(&local, &mut self.geom, &mut self.ranges) {
                                mask_set(&mut out, lane);
                            }
                        }
                        out
                    };
                    if !mask_empty(out) {
                        self.emit_op(depth, out, *color, state.blend, alpha_const, alpha_off);
                        total[0] |= out[0];
                        total[1] |= out[1];
                    }
                }
                LeafKindDef::Shade { eval } => {
                    let mut bounded = alpha_mask;
                    if let Some(bbox) = eval.bbox {
                        match rect_relation(&leaf_bbox, &bbox) {
                            1 => continue,
                            2 => {}
                            _ => {
                                let mut out = [0u64; 2];
                                if is_identity(&eval.to_shade) {
                                    for lane in lanes(alpha_mask) {
                                        if bbox.contains(points[lane]) {
                                            mask_set(&mut out, lane);
                                        }
                                    }
                                } else {
                                    for lane in lanes(alpha_mask) {
                                        let space = transformed_point(
                                            &eval.to_shade,
                                            origins[lane],
                                            dir,
                                            xs[lane],
                                        );
                                        if bbox.contains(space) {
                                            mask_set(&mut out, lane);
                                        }
                                    }
                                }
                                bounded = out;
                            }
                        }
                    }
                    if mask_empty(bounded) {
                        continue;
                    }
                    let mut domains = std::mem::take(&mut self.domains_buf);
                    if is_identity(&eval.to_domain) {
                        for lane in lanes(bounded) {
                            domains[lane] = points[lane];
                        }
                    } else {
                        for lane in lanes(bounded) {
                            domains[lane] =
                                transformed_point(&eval.to_domain, origins[lane], dir, xs[lane]);
                        }
                    }
                    let domain_off = alloc_shade(&mut self.arena, eval.shading, bounded, &domains);
                    self.domains_buf = domains;
                    self.emit_shade(
                        depth,
                        bounded,
                        eval.shading,
                        domain_off,
                        state.blend,
                        alpha_const,
                        alpha_off,
                    );
                    total[0] |= bounded[0];
                    total[1] |= bounded[1];
                }
            }
        }
        self.points_buf = points;
        total
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_node(
        &mut self,
        tree: &TileTree,
        node_idx: u32,
        depth: usize,
        active: Mask,
        dir: Point,
        xs: &[f64],
        col: f64,
    ) -> Mask {
        let plan = self.ctx.plan;
        let mut total = [0u64; 2];
        let s = self.s;
        let node = tree.nodes[node_idx as usize];
        let start = node.start as usize;
        let end = start + node.count as usize;
        let base = node_idx as usize * s;
        let node_bounds = tree.node_bounds[node_idx as usize];
        let parent_bbox = sample_bbox(node_bounds, dir, col);
        if node.level == 0 {
            for edge_index in start..end {
                let entry = tree.edges[edge_index];
                let op: &BottomOp = &plan.bottom[entry.op as usize];
                let mut m = active;
                if entry.flags & 1 == 0 {
                    match rect_relation(&parent_bbox, &op.placed) {
                        1 => continue,
                        2 => {}
                        _ => {
                            let mut out = [0u64; 2];
                            for lane in lanes(m) {
                                let org = tree.node_origins[base + lane];
                                let p = point_at(org, dir, xs[lane]);
                                if rect_contains(&op.placed, p) {
                                    mask_set(&mut out, lane);
                                }
                            }
                            m = out;
                            if mask_empty(m) {
                                continue;
                            }
                        }
                    }
                }
                let ebase = edge_index * s;
                let leaf = &plan.leaves[op.leaf];
                let leaf_bbox = sample_bbox(tree.edge_bounds[edge_index], entry.dir, col);
                if entry.flags & 2 == 0 {
                    match rect_relation(&leaf_bbox, &leaf.content_bounds) {
                        1 => continue,
                        2 => {}
                        _ => {
                            let mut out = [0u64; 2];
                            for lane in lanes(m) {
                                let p =
                                    point_at(tree.edge_origins[ebase + lane], entry.dir, xs[lane]);
                                if rect_contains(&leaf.content_bounds, p) {
                                    mask_set(&mut out, lane);
                                }
                            }
                            m = out;
                            if mask_empty(m) {
                                continue;
                            }
                        }
                    }
                }
                let u = self.eval_leaf_ops(
                    leaf,
                    depth,
                    m,
                    entry.dir,
                    xs,
                    &tree.edge_origins[ebase..ebase + s],
                    leaf_bbox,
                );
                total[0] |= u[0];
                total[1] |= u[1];
            }
            return total;
        }
        for edge_index in start..end {
            let entry = tree.edges[edge_index];
            let op = &plan.template[entry.op as usize];
            let mut m = active;
            if entry.flags & 1 == 0 {
                match rect_relation(&parent_bbox, &op.placed) {
                    1 => continue,
                    2 => {}
                    _ => {
                        let mut out = [0u64; 2];
                        for lane in lanes(m) {
                            let org = tree.node_origins[base + lane];
                            let p = point_at(org, dir, xs[lane]);
                            if rect_contains(&op.placed, p) {
                                mask_set(&mut out, lane);
                            }
                        }
                        m = out;
                        if mask_empty(m) {
                            continue;
                        }
                    }
                }
            }
            if entry.flags & 2 == 0 {
                let child_bbox =
                    sample_bbox(tree.node_bounds[entry.child as usize], entry.dir, col);
                match rect_relation(&child_bbox, &plan.base_bbox) {
                    1 => continue,
                    2 => {}
                    _ => {
                        let cbase = entry.child as usize * s;
                        let mut out = [0u64; 2];
                        for lane in lanes(m) {
                            let p = point_at(tree.node_origins[cbase + lane], entry.dir, xs[lane]);
                            if rect_contains(&plan.base_bbox, p) {
                                mask_set(&mut out, lane);
                            }
                        }
                        m = out;
                        if mask_empty(m) {
                            continue;
                        }
                    }
                }
            }
            let push_index = self.arena.events.len();
            self.emit_push(depth + 1, m);
            if self.overflow || self.arena.events.len() == push_index {
                return total;
            }
            let child_used = self.visit_node(tree, entry.child, depth + 1, m, entry.dir, xs, col);
            if mask_empty(child_used) {
                if self.arena.events.len() == push_index + 1 {
                    self.arena.events.truncate(push_index);
                }
                continue;
            }
            self.arena.events[push_index].mask = child_used;
            let (ac, ao) = edge_alpha(
                plan,
                &op.state,
                &tree.node_origins[base..base + s],
                dir,
                xs,
                child_used,
                &mut self.arena,
                s,
            );
            self.emit_pop(depth + 1, child_used, ac, ao, op.state.blend);
            total[0] |= child_used[0];
            total[1] |= child_used[1];
        }
        total
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_root_op(&mut self, op: &RootOp, xs: &[f64], full: Mask, origins: &[Point], col: f64) {
        let plan = self.ctx.plan;
        let state = &op.state;
        if state.alpha <= 0.0 {
            return;
        }
        let dir = self.page_dir;
        let page_bbox = sample_bbox(self.page_bounds, dir, col);
        match &op.kind {
            RootKind::Glyphs {
                shapes,
                bbox,
                color,
            } => {
                let mut m = full;
                if let Some(bbox) = bbox {
                    match rect_relation(&page_bbox, bbox) {
                        1 => return,
                        2 => {}
                        _ => {
                            let mut out = [0u64; 2];
                            for lane in lanes(m) {
                                if rect_contains(bbox, point_at(origins[lane], dir, xs[lane])) {
                                    mask_set(&mut out, lane);
                                }
                            }
                            m = out;
                        }
                    }
                }
                if mask_empty(m) {
                    return;
                }
                let m = clips_mask(state, origins, dir, xs, m);
                if mask_empty(m) {
                    return;
                }
                let (alpha_const, alpha_off, alpha_mask) =
                    resolve_alpha(plan, state, origins, dir, xs, m, &mut self.arena, self.s);
                if mask_empty(alpha_mask) {
                    return;
                }
                for glyph in shapes {
                    let mut gm = alpha_mask;
                    if let Some(pb) = glyph.page_bbox
                        && rect_relation(&page_bbox, &pb) == 1
                    {
                        continue;
                    }
                    if let Some(gbbox) = glyph.bbox {
                        let corners = [
                            Point::new(page_bbox[0], page_bbox[2]),
                            Point::new(page_bbox[1], page_bbox[2]),
                            Point::new(page_bbox[1], page_bbox[3]),
                            Point::new(page_bbox[0], page_bbox[3]),
                        ];
                        let mut bx0 = f64::INFINITY;
                        let mut bx1 = f64::NEG_INFINITY;
                        let mut by0 = f64::INFINITY;
                        let mut by1 = f64::NEG_INFINITY;
                        for corner in corners {
                            let q = glyph.inv.apply(corner);
                            bx0 = bx0.min(q.x);
                            bx1 = bx1.max(q.x);
                            by0 = by0.min(q.y);
                            by1 = by1.max(q.y);
                        }
                        let e =
                            1e-9 * (1.0 + bx0.abs().max(bx1.abs()).max(by0.abs()).max(by1.abs()));
                        let gb = [bx0 - e, bx1 + e, by0 - e, by1 + e];
                        match rect_relation(&gb, &gbbox) {
                            1 => continue,
                            2 => {}
                            _ => {
                                let mut out = [0u64; 2];
                                for lane in lanes(alpha_mask) {
                                    let q =
                                        transformed_point(&glyph.inv, origins[lane], dir, xs[lane]);
                                    if rect_contains(&gbbox, q) {
                                        mask_set(&mut out, lane);
                                    }
                                }
                                gm = out;
                            }
                        }
                    }
                    let mut out = [0u64; 2];
                    for lane in lanes(gm) {
                        let q = transformed_point(&glyph.inv, origins[lane], dir, xs[lane]);
                        if glyph.fast.contains(q, FillRule::NonZero) {
                            mask_set(&mut out, lane);
                        }
                    }
                    if !mask_empty(out) {
                        self.emit_op(0, out, *color, state.blend, alpha_const, alpha_off);
                    }
                }
            }
            RootKind::Fill {
                fast,
                inv,
                rule,
                color,
            } => {
                let m = clips_mask(state, origins, dir, xs, full);
                if mask_empty(m) {
                    return;
                }
                let (alpha_const, alpha_off, alpha_mask) =
                    resolve_alpha(plan, state, origins, dir, xs, m, &mut self.arena, self.s);
                if mask_empty(alpha_mask) {
                    return;
                }
                let mut out = [0u64; 2];
                for lane in lanes(alpha_mask) {
                    let q = transformed_point(inv, origins[lane], dir, xs[lane]);
                    if fast.contains(q, *rule) {
                        mask_set(&mut out, lane);
                    }
                }
                if !mask_empty(out) {
                    self.emit_op(0, out, *color, state.blend, alpha_const, alpha_off);
                }
            }
            RootKind::Stroke { shape, inv, color } => {
                let m = clips_mask(state, origins, dir, xs, full);
                if mask_empty(m) {
                    return;
                }
                let (alpha_const, alpha_off, alpha_mask) =
                    resolve_alpha(plan, state, origins, dir, xs, m, &mut self.arena, self.s);
                if mask_empty(alpha_mask) {
                    return;
                }
                let mut out = [0u64; 2];
                for lane in lanes(alpha_mask) {
                    let (lo, ld) = transformed_run(inv, origins[lane], dir);
                    let t = [xs[lane]];
                    let local = crate::render::exact::geometry::Run {
                        origin: lo,
                        dir: ld,
                        t: &t,
                    };
                    if shape.point_covered(&local, &mut self.geom, &mut self.ranges) {
                        mask_set(&mut out, lane);
                    }
                }
                if !mask_empty(out) {
                    self.emit_op(0, out, *color, state.blend, alpha_const, alpha_off);
                }
            }
            RootKind::Shade { eval } => {
                let m = clips_mask(state, origins, dir, xs, full);
                if mask_empty(m) {
                    return;
                }
                let (alpha_const, alpha_off, alpha_mask) =
                    resolve_alpha(plan, state, origins, dir, xs, m, &mut self.arena, self.s);
                if mask_empty(alpha_mask) {
                    return;
                }
                let mut bound = [0u64; 2];
                for lane in lanes(alpha_mask) {
                    let p = point_at(origins[lane], dir, xs[lane]);
                    let space = eval.to_shade.apply(p);
                    if let Some(bbox) = eval.bbox
                        && !bbox.contains(space)
                    {
                        continue;
                    }
                    mask_set(&mut bound, lane);
                }
                if mask_empty(bound) {
                    return;
                }
                let mut domains = [Point::new(0.0, 0.0); MAX_LANES];
                for lane in lanes(bound) {
                    let p = point_at(origins[lane], dir, xs[lane]);
                    domains[lane] = eval.to_domain.apply(p);
                }
                let domain_off = alloc_shade(&mut self.arena, eval.shading, bound, &domains);
                self.emit_shade(
                    0,
                    bound,
                    eval.shading,
                    domain_off,
                    state.blend,
                    alpha_const,
                    alpha_off,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pass1_pixel(
        &mut self,
        xs: &[f64],
        full: Mask,
        prefix: &Prefix,
        tree: &TileTree,
        page_origins: &[Point],
        root_origins: &[Point],
        local_px: usize,
        col: f64,
    ) {
        let plan = self.ctx.plan;
        self.pixel_start = self.arena.events.len();
        for op in &plan.root_before {
            self.eval_root_op(op, xs, full, page_origins, col);
        }
        if !prefix.empty
            && let Some(root_node) = tree.root
        {
            let levels = prefix.depth as usize;
            let positive = (0..levels)
                .all(|level| plan.template[prefix.path[level] as usize].state.alpha > 0.0);
            let mut active = full;
            if prefix.check_top {
                let dir0 = tree
                    .prefix_dirs
                    .first()
                    .copied()
                    .unwrap_or(Point::new(0.0, 0.0));
                let bbox0 = sample_bbox(self.root_bounds, dir0, col);
                match rect_relation(&bbox0, &plan.base_bbox) {
                    1 => active = [0, 0],
                    2 => {}
                    _ => {
                        let mut out = [0u64; 2];
                        for lane in lanes(active) {
                            let p = point_at(root_origins[lane], dir0, xs[lane]);
                            if rect_contains(&plan.base_bbox, p) {
                                mask_set(&mut out, lane);
                            }
                        }
                        active = out;
                    }
                }
            }
            if positive && !mask_empty(active) {
                let mut factor_offs = [NO_OFF; super::MAX_LEVELS];
                for level in 0..levels {
                    let op = &plan.template[prefix.path[level] as usize];
                    if let Some(m) = op.state.mask {
                        let mut values = [0.0f32; MAX_LANES];
                        let obase = level * self.s;
                        for lane in lanes(active) {
                            values[lane] = mask_value_lane(
                                plan,
                                m,
                                tree.prefix_origins[obase + lane],
                                tree.prefix_dirs[level],
                                xs[lane],
                            );
                        }
                        factor_offs[level] = alloc_alpha(&mut self.arena, self.s, active, &values);
                    }
                }
                let root_dir = tree.prefix_dirs[levels];
                let push_index = self.arena.events.len();
                self.emit_push(1, active);
                let used = self.visit_node(tree, root_node, 1, active, root_dir, xs, col);
                if mask_empty(used) {
                    if self.arena.events.len() == push_index + 1 {
                        self.arena.events.truncate(push_index);
                    }
                } else {
                    self.arena.events[push_index].mask = used;
                    for level in (0..levels).rev() {
                        let op = &plan.template[prefix.path[level] as usize];
                        self.emit_factor(used, op.state.alpha, factor_offs[level]);
                    }
                    self.emit_pop(1, used, 1.0, NO_OFF, Blend::Normal);
                }
            }
        }
        for op in &plan.root_after {
            self.eval_root_op(op, xs, full, page_origins, col);
        }
        let count = (self.arena.events.len() - self.pixel_start) as u32;
        self.arena.ranges[local_px] = (self.pixel_start as u32, count);
    }

    fn eval_shades(&mut self) {
        let Self { ctx, arena, .. } = self;
        for idx in 0..arena.shade_points.len() {
            let points = &mut arena.shade_points[idx];
            if points.is_empty() {
                continue;
            }
            let colors = &mut arena.shade_colors[idx];
            let Some(shading) = ctx.scene.shadings.get(idx) else {
                continue;
            };
            if let Some(Some(batch)) = ctx.batches.get(idx) {
                shading.colors_at(batch, points, colors);
            } else {
                for (slot, &point) in colors.iter_mut().zip(points.iter()) {
                    *slot = shading.color_at(point);
                }
            }
        }
    }

    fn replay_pixel(&mut self, local_px: usize) -> [f64; 3] {
        let s = self.s;
        for frame in &mut self.frames[..s] {
            *frame = [0.0f32; 4];
        }
        let (start, count) = self.arena.ranges[local_px];
        let start = start as usize;
        let end = start + count as usize;
        let count = simplify_events(&mut self.arena.events[start..end], count as usize);
        for idx in start..start + count {
            let ev = self.arena.events[idx];
            let base = ev.depth as usize * s;
            let off = ev.alpha_off;
            match ev.kind {
                EV_PUSH => {
                    if ev.mask == mask_full(s) {
                        self.frames[base..base + s].fill([0.0f32; 4]);
                    } else {
                        for lane in lanes(ev.mask) {
                            self.frames[base + lane] = [0.0f32; 4];
                        }
                    }
                }
                EV_OP => {
                    if off == NO_OFF {
                        let alpha = ev.alpha;
                        if ev.mask == mask_full(s) {
                            for lane in 0..s {
                                composite(&mut self.frames[base + lane], ev.color, alpha, ev.blend);
                            }
                        } else {
                            for lane in lanes(ev.mask) {
                                composite(&mut self.frames[base + lane], ev.color, alpha, ev.blend);
                            }
                        }
                    } else {
                        for lane in lanes(ev.mask) {
                            composite(
                                &mut self.frames[base + lane],
                                ev.color,
                                self.arena.alphas[off as usize + lane],
                                ev.blend,
                            );
                        }
                    }
                }
                EV_SHADE => {
                    let coff = ev.domain_off as usize;
                    let colors = &self.arena.shade_colors[ev.shading as usize][coff..];
                    if off == NO_OFF {
                        let alpha = ev.alpha;
                        for (k, lane) in lanes(ev.mask).enumerate() {
                            if let Some(color) = colors[k] {
                                composite(&mut self.frames[base + lane], color, alpha, ev.blend);
                            }
                        }
                    } else {
                        for (k, lane) in lanes(ev.mask).enumerate() {
                            if let Some(color) = colors[k] {
                                composite(
                                    &mut self.frames[base + lane],
                                    color,
                                    self.arena.alphas[off as usize + lane],
                                    ev.blend,
                                );
                            }
                        }
                    }
                }
                EV_POP => {
                    if off == NO_OFF {
                        let edge = ev.alpha;
                        for lane in lanes(ev.mask) {
                            let child = self.frames[base + lane];
                            let alpha = child[3] * edge;
                            if alpha > 0.0 {
                                composite(
                                    &mut self.frames[base - s + lane],
                                    [child[0], child[1], child[2]],
                                    alpha,
                                    ev.blend,
                                );
                            }
                        }
                    } else {
                        for lane in lanes(ev.mask) {
                            let child = self.frames[base + lane];
                            let alpha = child[3] * self.arena.alphas[off as usize + lane];
                            if alpha > 0.0 {
                                composite(
                                    &mut self.frames[base - s + lane],
                                    [child[0], child[1], child[2]],
                                    alpha,
                                    ev.blend,
                                );
                            }
                        }
                    }
                }
                EV_FACTOR => {
                    if off == NO_OFF {
                        let alpha = ev.alpha;
                        if alpha == 1.0 {
                            for lane in lanes(ev.mask) {
                                let v = &mut self.frames[base + lane][3];
                                *v = v.clamp(0.0, 1.0);
                            }
                        } else {
                            for lane in lanes(ev.mask) {
                                let v = &mut self.frames[base + lane][3];
                                *v = (*v * alpha).clamp(0.0, 1.0);
                            }
                        }
                    } else if ev.alpha == 1.0 {
                        for lane in lanes(ev.mask) {
                            let v = &mut self.frames[base + lane][3];
                            *v = (*v * self.arena.alphas[off as usize + lane]).clamp(0.0, 1.0);
                        }
                    } else {
                        for lane in lanes(ev.mask) {
                            let v = &mut self.frames[base + lane][3];
                            *v = ((*v * ev.alpha) * self.arena.alphas[off as usize + lane])
                                .clamp(0.0, 1.0);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut sums = [0.0f64; 3];
        for sample in &self.frames[..s] {
            accumulate_sample(sample, &mut sums);
        }
        sums
    }
}

fn supported(ctx: &EvalCtx<'_>, samples: u32) -> bool {
    if !ctx.prune || samples < 2 || samples as usize > MAX_LANES {
        return false;
    }
    let plan = ctx.plan;
    if plan.template.len() > 64 || plan.bottom.len() > u8::MAX as usize {
        return false;
    }
    let batches = ctx.batches;
    let ok_state = |state: &PyState| state.clips.iter().all(|clip| clip.fast.is_some());
    for leaf in &plan.leaves {
        for op in &leaf.ops {
            if !ok_state(&op.state) {
                return false;
            }
            if let LeafKindDef::Shade { eval } = &op.kind
                && batches.get(eval.shading).and_then(|b| b.as_ref()).is_none()
            {
                return false;
            }
        }
    }
    for op in plan.root_before.iter().chain(&plan.root_after) {
        if !ok_state(&op.state) {
            return false;
        }
        if let RootKind::Shade { eval } = &op.kind
            && batches.get(eval.shading).and_then(|b| b.as_ref()).is_none()
        {
            return false;
        }
    }
    true
}

fn page_origins(plan: &Plan, row: u32, samples: u32, seed: u32) -> Vec<Point> {
    let page = plan.device_to_root;
    let n = f64::from(samples);
    let ry = hash_unit(hash_ry(row, seed));
    (0..samples)
        .map(|k| {
            let y = f64::from(row) + frac((f64::from(k) + 0.5) / n + ry);
            page.apply(Point::new(0.0, y))
        })
        .collect()
}

/// Dibuja una fila con el recorrido por teselas y carriles; `None` si el plan
/// no cumple las condiciones o algún píxel desborda los eventos.
pub(super) fn render_row_tiled(
    ctx: &EvalCtx<'_>,
    row: u32,
    samples: u32,
    seed: u32,
) -> Option<Vec<u8>> {
    if !supported(ctx, samples) {
        return None;
    }
    let plan = ctx.plan;
    let width = ctx.width;
    let s = samples as usize;
    let mut work = WORKSPACE
        .with(|slot| slot.borrow_mut().take())
        .unwrap_or_default();
    let mut renderer = TileRenderer::new(ctx, samples);
    renderer.arena.events = std::mem::take(&mut work.events);
    renderer.arena.alphas = std::mem::take(&mut work.alphas);
    renderer.arena.shade_points = std::mem::take(&mut work.shade_points);
    renderer.arena.shade_colors = std::mem::take(&mut work.shade_colors);
    renderer.arena.ranges = std::mem::take(&mut work.ranges);
    let nsh = ctx.scene.shadings.len();
    renderer.arena.shade_points.resize(nsh, Vec::new());
    renderer.arena.shade_colors.resize(nsh, Vec::new());
    renderer.arena.shade_points.truncate(nsh);
    renderer.arena.shade_colors.truncate(nsh);
    let root_dir = renderer.root_dir;
    let radicals = std::mem::take(&mut renderer.radicals);
    let page_origins = page_origins(plan, row, samples, seed);
    let root_origins: Vec<Point> = page_origins
        .iter()
        .map(|&origin| plan.root_inv.apply(origin))
        .collect();
    renderer.page_bounds = bounds_of(&page_origins);
    renderer.root_bounds = bounds_of(&root_origins);
    let full = mask_full(s);
    let inv = 1.0 / f64::from(samples);
    let mut out = Vec::with_capacity(width * 3);
    let mut tree = TileTree::default();
    let result = (|| -> Option<Vec<u8>> {
        for block_start in (0..width).step_by(BLOCK_COLS) {
            let block_end = (block_start + BLOCK_COLS).min(width);
            let pixels = block_end - block_start;
            renderer.arena.events.clear();
            renderer.arena.alphas.clear();
            for list in &mut renderer.arena.shade_points {
                list.clear();
            }
            for list in &mut renderer.arena.shade_colors {
                list.clear();
            }
            renderer.arena.ranges.clear();
            renderer.arena.ranges.resize(pixels, (0, 0));
            renderer.overflow = false;
            let mut xs_all = std::mem::take(&mut work.xs_all);
            xs_all.clear();
            xs_all.reserve(pixels * s);
            for col in block_start..block_end {
                let base = hash_unit(hash_rx(row, col as u32, seed));
                for &radical in &radicals {
                    xs_all.push(col as f64 + frac(radical + base));
                }
            }
            let mut tile_start = block_start;
            while tile_start < block_end {
                let tile_end = (tile_start + TILE_COLS).min(block_end);
                tree.nodes.clear();
                tree.edges.clear();
                tree.prefix_dirs.clear();
                tree.root = None;
                let (prefix, tile) = rect_prefix(
                    plan,
                    tile_start as f64,
                    f64::from(row),
                    tile_end as f64,
                    f64::from(row) + 1.0,
                );
                if !prefix.empty {
                    tree.root = build_pixel_tree(
                        ctx,
                        &prefix,
                        &tile,
                        root_dir,
                        &mut tree.nodes,
                        &mut tree.edges,
                        &mut tree.prefix_dirs,
                    );
                }
                if tree.root.is_some() {
                    tree.prepare(plan, &prefix, &root_origins, s);
                }
                for col in tile_start..tile_end {
                    let local = col - block_start;
                    let xs = &xs_all[local * s..(local + 1) * s];
                    renderer.pass1_pixel(
                        xs,
                        full,
                        &prefix,
                        &tree,
                        &page_origins,
                        &root_origins,
                        local,
                        col as f64,
                    );
                    if renderer.overflow {
                        return None;
                    }
                }
                tile_start = tile_end;
            }
            renderer.eval_shades();
            for local in 0..pixels {
                let sums = renderer.replay_pixel(local);
                push_pixel_bytes(&sums, inv, &mut out);
            }
            work.xs_all = xs_all;
        }
        Some(out)
    })();
    renderer.radicals = radicals;
    work.events = std::mem::take(&mut renderer.arena.events);
    work.alphas = std::mem::take(&mut renderer.arena.alphas);
    work.shade_points = std::mem::take(&mut renderer.arena.shade_points);
    work.shade_colors = std::mem::take(&mut renderer.arena.shade_colors);
    work.ranges = std::mem::take(&mut renderer.arena.ranges);
    WORKSPACE.with(|slot| *slot.borrow_mut() = Some(work));
    result
}
