//! Reconocimiento y compilación de las celdas de un mosaico anidado.

use super::{
    Cell, ChildRef, Coverage, DeviceMap, MAX_DEPTH, MEAN_CELL_AREA, Nest, OrientedRect, Period,
    Root, RootLayer, RootTiling, SHALLOW_DEPTH, Slot, StackEntry, TilingGeom,
};
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{
    Blend, ClipId, FillRule, LineJoin, NodeId, Op, Paint, PaintId, PathId, Scene, StateId,
    StrokeId, Tiling, TilingId,
};
use crate::view::View;
use std::collections::HashMap;

struct RawLayer {
    coverage: Coverage,
    rects: Option<Vec<Rect>>,
    solid: Option<[f32; 3]>,
    child: Option<u32>,
}

struct Compiler<'a> {
    scene: &'a Scene,
    cells: Vec<Cell>,
    cache: HashMap<(u32, [u64; 4], bool), u32>,
    active: Vec<u32>,
    max_depth: usize,
    deep: bool,
}

pub(super) fn build_nest(scene: &Scene, view: &View) -> Option<Nest> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if root.bbox.is_some() || root.group.is_some() {
        return None;
    }
    let node_map = DeviceMap::from_to_device(&view.page_to_pixel)?;
    let (layers, tiling_layer, tiling_id) = parse_root_layers(scene, view, &root.ops)?;
    let tiling = scene.tilings.get(tiling_id.index())?;
    let geom = check_geom(tiling, scene)?;
    let to_device = tiling.to_node.then(view.page_to_pixel);
    let det = to_device.determinant();
    if !det.is_finite() || det == 0.0 {
        return None;
    }
    let area_scale = det.abs();
    let pattern_map = DeviceMap::from_to_device(&to_device)?;
    let mut compiler = Compiler {
        scene,
        cells: Vec::new(),
        cache: HashMap::new(),
        active: Vec::new(),
        max_depth: 0,
        deep: tiling_depth(scene, tiling.cell) > SHALLOW_DEPTH,
    };
    let cell = compiler.compile_node(tiling.cell, geom, 0, area_scale)?;
    let max_depth = compiler.max_depth;
    let cells = compiler.cells;
    let view_box = view_box_in_root(&node_map, view)?;
    let tiling_cov = &layers[tiling_layer].coverage;
    let covers = coverage_covers_box(tiling_cov, &view_box);
    let later_clear = layers[tiling_layer + 1..]
        .iter()
        .all(|layer| !coverage_hits_box(&layer.coverage, &view_box));
    let fast = covers && cells[cell as usize].opaque && later_clear;
    let root = Root {
        layers,
        tiling_layer,
        tiling: RootTiling {
            cell,
            geom,
            to_device,
            area_scale,
        },
        pattern_map,
        node_map,
        fast,
    };
    let shallow = max_depth <= SHALLOW_DEPTH;
    let mean_area = if shallow { 0.0 } else { MEAN_CELL_AREA };
    let mut cells = cells;
    let flat_scales: Vec<f64> = cells
        .iter()
        .map(|cell| flat_max_scale(&cells, cell, mean_area))
        .collect();
    for (cell, flat_max_scale) in cells.iter_mut().zip(flat_scales) {
        cell.flat_max_scale = flat_max_scale;
        cell.mean_scale = if cell.opaque && mean_area > 0.0 {
            mean_area / cell.area
        } else {
            0.0
        };
    }
    let simple = cells.iter().all(|cell| {
        cell.rects
            .iter()
            .all(|rect| !matches!(rect.slot, Slot::Stack(_)))
    });
    let mut nest = Nest {
        width: view.width,
        height: view.height,
        cells,
        root,
        period: None,
        mean_area,
        simple,
    };
    if fast {
        nest.period = detect_period(&nest);
    }
    Some(nest)
}

fn parse_root_layers(
    scene: &Scene,
    view: &View,
    ops: &[Op],
) -> Option<(Vec<RootLayer>, usize, TilingId)> {
    let mut layers = Vec::new();
    let mut tiling_layer = None;
    let mut tiling_id = None;
    for op in ops {
        let Op::Fill {
            path,
            to_node,
            rule,
            paint,
            state,
        } = *op
        else {
            return None;
        };
        if !root_state_ok(scene, state, view) {
            return None;
        }
        let coverage = fill_coverage(scene, path, to_node, rule)?;
        let paint_ref = scene.paints.get(paint.index())?;
        match paint_ref {
            Paint::Rgb(rgb) => {
                let color = parse_color(rgb)?;
                layers.push(RootLayer {
                    coverage,
                    solid: Some(color),
                });
            }
            Paint::Tiling(tid) => {
                if tiling_id.is_some() {
                    return None;
                }
                tiling_id = Some(*tid);
                tiling_layer = Some(layers.len());
                layers.push(RootLayer {
                    coverage,
                    solid: None,
                });
            }
        }
    }
    Some((layers, tiling_layer?, tiling_id?))
}

fn check_geom(tiling: &Tiling, scene: &Scene) -> Option<TilingGeom> {
    let bbox = tiling.bbox;
    let width = bbox.width();
    let height = bbox.height();
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    if !tiling.x_step.is_finite() || !tiling.y_step.is_finite() {
        return None;
    }
    if tiling.x_step <= 0.0 || tiling.y_step <= 0.0 {
        return None;
    }
    if tiling.x_step < width || tiling.y_step < height {
        return None;
    }
    tiling.to_node.invert()?;
    let node = scene.nodes.get(tiling.cell.index())?;
    if node.group.is_some() {
        return None;
    }
    Some(TilingGeom::new(bbox, tiling.x_step, tiling.y_step))
}

fn root_state_ok(scene: &Scene, state_id: StateId, view: &View) -> bool {
    let Some(state) = scene.states.get(state_id.index()) else {
        return false;
    };
    if state.blend != Blend::Normal
        || state.fill_alpha != 1.0
        || state.stroke_alpha != 1.0
        || state.soft_mask.is_some()
    {
        return false;
    }
    clip_covers_view(scene, state.clip, view)
}

fn cell_state_ok(scene: &Scene, state_id: StateId) -> bool {
    let Some(state) = scene.states.get(state_id.index()) else {
        return false;
    };
    state.blend == Blend::Normal
        && state.fill_alpha == 1.0
        && state.stroke_alpha == 1.0
        && state.soft_mask.is_none()
        && state.clip.is_none()
}

fn clip_covers_view(scene: &Scene, clip: Option<ClipId>, view: &View) -> bool {
    let mut current = clip;
    let mut steps = scene.clips.len() + 1;
    while let Some(id) = current {
        if steps == 0 {
            return false;
        }
        steps -= 1;
        let Some(item) = scene.clips.get(id.index()) else {
            return false;
        };
        let Some(rect) = rectangle_path_bounds(scene, item.path) else {
            return false;
        };
        let Some(inverse) = item.to_node.then(view.page_to_pixel).invert() else {
            return false;
        };
        for (x, y) in view_corners(view) {
            let point = inverse.apply(Point::new(x, y));
            if !rect_contains(rect, point) {
                return false;
            }
        }
        current = item.parent;
    }
    true
}

fn view_corners(view: &View) -> [(f64, f64); 4] {
    let w = f64::from(view.width);
    let h = f64::from(view.height);
    [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]
}

fn rect_contains(rect: Rect, point: Point) -> bool {
    let eps = 1e-9 * (1.0 + rect.x0().abs().max(rect.x1().abs()));
    point.x >= rect.x0() - eps
        && point.x <= rect.x1() + eps
        && point.y >= rect.y0() - eps
        && point.y <= rect.y1() + eps
}

fn rectangle_path_bounds(scene: &Scene, path: PathId) -> Option<Rect> {
    let rects = parse_rect_path(scene, path)?;
    if rects.len() != 1 {
        return None;
    }
    let (rect, _) = axis_rect(&rects[0])?;
    Some(rect)
}

fn parse_color(rgb: &[f32; 3]) -> Option<[f32; 3]> {
    let mut out = [0.0f32; 3];
    for index in 0..3 {
        let value = f64::from(rgb[index]);
        if !value.is_finite() {
            return None;
        }
        out[index] = value.clamp(0.0, 1.0) as f32;
    }
    Some(out)
}

fn fill_coverage(
    scene: &Scene,
    path: PathId,
    to_node: crate::scene::MatrixId,
    rule: FillRule,
) -> Option<Coverage> {
    let matrix = scene.matrices.get(to_node.index())?;
    matrix.invert()?;
    let raw = parse_rect_path(scene, path)?;
    let mut rects = Vec::with_capacity(raw.len());
    for polygon in raw {
        let transformed = polygon.map(|point| matrix.apply(point));
        let (rect, sign) = axis_rect(&transformed)?;
        rects.push(OrientedRect { rect, sign });
    }
    Some(Coverage { rects, rule })
}

fn stroke_coverage(
    scene: &Scene,
    path: PathId,
    to_node: crate::scene::MatrixId,
    style_id: StrokeId,
) -> Option<Coverage> {
    let matrix = scene.matrices.get(to_node.index())?;
    matrix.invert()?;
    if !(matrix.b == 0.0 && matrix.c == 0.0) && !(matrix.a == 0.0 && matrix.d == 0.0) {
        return None;
    }
    let style = scene.strokes.get(style_id.index())?;
    if !style.width.is_finite() || style.width <= 0.0 || style.join != LineJoin::Miter {
        return None;
    }
    if !style.miter_limit.is_finite()
        || style.miter_limit < std::f64::consts::SQRT_2 - 1e-9
        || !style.dash.is_empty()
    {
        return None;
    }
    let raw = parse_rect_path(scene, path)?;
    if raw.len() != 1 {
        return None;
    }
    let (rect, _) = axis_rect(&raw[0])?;
    let half = style.width * 0.5;
    let outer_path = Rect::new(
        rect.x0() - half,
        rect.y0() - half,
        rect.x1() + half,
        rect.y1() + half,
    );
    let outer = transformed_bounds(&outer_path, matrix)?;
    let inner_path = Rect::new(
        rect.x0() + half,
        rect.y0() + half,
        rect.x1() - half,
        rect.y1() - half,
    );
    if inner_path.width() <= 0.0 || inner_path.height() <= 0.0 {
        return Some(union_coverage(vec![outer]));
    }
    let inner = transformed_bounds(&inner_path, matrix)?;
    let strips = stroke_strips(outer, inner);
    Some(union_coverage(strips))
}

fn transformed_bounds(rect: &Rect, matrix: &Matrix) -> Option<Rect> {
    let bounds = rect.transform_bbox(matrix);
    if !bounds.width().is_finite()
        || !bounds.height().is_finite()
        || bounds.x0().is_nan()
        || bounds.y0().is_nan()
    {
        return None;
    }
    Some(bounds)
}

fn stroke_strips(outer: Rect, inner: Rect) -> Vec<Rect> {
    let mut out = Vec::with_capacity(4);
    if inner.y0() > outer.y0() {
        out.push(Rect::new(outer.x0(), outer.y0(), outer.x1(), inner.y0()));
    }
    if outer.y1() > inner.y1() {
        out.push(Rect::new(outer.x0(), inner.y1(), outer.x1(), outer.y1()));
    }
    if inner.x0() > outer.x0() && inner.y1() > inner.y0() {
        out.push(Rect::new(outer.x0(), inner.y0(), inner.x0(), inner.y1()));
    }
    if outer.x1() > inner.x1() && inner.y1() > inner.y0() {
        out.push(Rect::new(inner.x1(), inner.y0(), outer.x1(), inner.y1()));
    }
    out
}

fn union_coverage(rects: Vec<Rect>) -> Coverage {
    Coverage {
        rects: rects
            .into_iter()
            .map(|rect| OrientedRect { rect, sign: 1.0 })
            .collect(),
        rule: FillRule::NonZero,
    }
}

fn parse_rect_path(scene: &Scene, path: PathId) -> Option<Vec<[Point; 4]>> {
    let data = scene.paths.get(path)?;
    let mut out = Vec::new();
    let mut current: Vec<Point> = Vec::with_capacity(4);
    for segment in data.segments() {
        match segment {
            crate::scene::Segment::Move(point) => {
                if !current.is_empty() {
                    push_subpath(&current, &mut out)?;
                    current.clear();
                }
                current.push(point);
            }
            crate::scene::Segment::Line(point) => {
                if current.is_empty() {
                    return None;
                }
                current.push(point);
            }
            crate::scene::Segment::Close => {
                if current.is_empty() {
                    return None;
                }
                push_subpath(&current, &mut out)?;
                current.clear();
            }
            crate::scene::Segment::Cubic(..) => return None,
        }
    }
    if !current.is_empty() {
        push_subpath(&current, &mut out)?;
    }
    if out.is_empty() { None } else { Some(out) }
}

fn push_subpath(points: &[Point], out: &mut Vec<[Point; 4]>) -> Option<()> {
    if points.len() != 4 || points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return None;
    }
    out.push([points[0], points[1], points[2], points[3]]);
    Some(())
}

fn axis_rect(points: &[Point; 4]) -> Option<(Rect, f64)> {
    let min_x = points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
    let max_x = points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    let min_y = points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
    let max_y = points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
    if !(max_x > min_x && max_y > min_y) || !max_x.is_finite() || !max_y.is_finite() {
        return None;
    }
    let scale = 1.0 + max_x.abs().max(max_y.abs());
    let eps = 1e-9 * scale;
    let mut corners = [false; 4];
    for point in points {
        let x_ok = (point.x - min_x).abs() <= eps || (point.x - max_x).abs() <= eps;
        let y_ok = (point.y - min_y).abs() <= eps || (point.y - max_y).abs() <= eps;
        if !x_ok || !y_ok {
            return None;
        }
        let x_bit = usize::from((point.x - min_x).abs() > eps);
        let y_bit = usize::from((point.y - min_y).abs() > eps);
        let corner = x_bit * 2 + y_bit;
        if corners[corner] {
            return None;
        }
        corners[corner] = true;
    }
    let mut area2 = 0.0;
    for index in 0..4 {
        let a = points[index];
        let b = points[(index + 1) % 4];
        area2 += a.x * b.y - b.x * a.y;
    }
    if area2 == 0.0 {
        return None;
    }
    let sign = if area2 > 0.0 { 1.0 } else { -1.0 };
    Some((Rect::new(min_x, min_y, max_x, max_y), sign))
}

fn view_box_in_root(node_map: &DeviceMap, view: &View) -> Option<Rect> {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (x, y) in view_corners(view) {
        let (px, py) = node_map.apply(x, y);
        if !px.is_finite() || !py.is_finite() {
            return None;
        }
        min_x = min_x.min(px);
        max_x = max_x.max(px);
        min_y = min_y.min(py);
        max_y = max_y.max(py);
    }
    Some(Rect::new(min_x, min_y, max_x, max_y))
}

fn box_cuts(box_rect: &Rect, coverage: &Coverage) -> (Vec<f64>, Vec<f64>) {
    let mut xs = vec![box_rect.x0(), box_rect.x1()];
    let mut ys = vec![box_rect.y0(), box_rect.y1()];
    for item in &coverage.rects {
        for x in [item.rect.x0(), item.rect.x1()] {
            if x > box_rect.x0() && x < box_rect.x1() {
                xs.push(x);
            }
        }
        for y in [item.rect.y0(), item.rect.y1()] {
            if y > box_rect.y0() && y < box_rect.y1() {
                ys.push(y);
            }
        }
    }
    xs.sort_by(f64::total_cmp);
    ys.sort_by(f64::total_cmp);
    xs.dedup();
    ys.dedup();
    (xs, ys)
}

fn coverage_covers_box(coverage: &Coverage, box_rect: &Rect) -> bool {
    let (xs, ys) = box_cuts(box_rect, coverage);
    for pair in ys.windows(2) {
        let cy = 0.5 * (pair[0] + pair[1]);
        for pair_x in xs.windows(2) {
            let cx = 0.5 * (pair_x[0] + pair_x[1]);
            if !coverage.contains(cx, cy) {
                return false;
            }
        }
    }
    true
}

fn coverage_hits_box(coverage: &Coverage, box_rect: &Rect) -> bool {
    coverage
        .rects
        .iter()
        .any(|item| item.rect.intersect(box_rect).is_some())
}

fn detect_period(nest: &Nest) -> Option<Period> {
    if !nest.root.fast {
        return None;
    }
    let matrix = nest.root.tiling.to_device;
    if !matrix.a.is_finite()
        || !matrix.d.is_finite()
        || matrix.b != 0.0
        || matrix.c != 0.0
        || matrix.a == 0.0
        || matrix.d == 0.0
    {
        return None;
    }
    let geom = nest.root.tiling.geom;
    let px = matrix.a.abs() * geom.x_step;
    let py = matrix.d.abs() * geom.y_step;
    if !px.is_finite() || !py.is_finite() || px < 1.0 || py < 1.0 {
        return None;
    }
    if px.fract() != 0.0 || py.fract() != 0.0 {
        return None;
    }
    if px > f64::from(nest.width) || py > f64::from(nest.height) {
        return None;
    }
    Some(Period {
        x: px as u32,
        y: py as u32,
    })
}

fn flat_max_scale(cells: &[Cell], cell: &Cell, mean_area: f64) -> f64 {
    if !cell.opaque || !cell.flat_ok {
        return -1.0;
    }
    let mut max_scale = f64::INFINITY;
    for child in &cell.children {
        let Some(child_cell) = cells.get(child.cell as usize) else {
            return -1.0;
        };
        if !child_cell.opaque {
            return -1.0;
        }
        let denom = child_cell.area * child.det_abs;
        if denom <= 0.0 {
            return -1.0;
        }
        max_scale = max_scale.min(mean_area / denom);
    }
    max_scale
}

impl Compiler<'_> {
    fn compile_node(
        &mut self,
        node_id: NodeId,
        geom: TilingGeom,
        depth: usize,
        area_scale: f64,
    ) -> Option<u32> {
        let key = bbox_bits(&geom.bbox);
        let full = !self.deep || geom.area() * area_scale > MEAN_CELL_AREA;
        let cache_key = (node_id.0, key, full);
        if let Some(&id) = self.cache.get(&cache_key) {
            return Some(id);
        }
        if depth > MAX_DEPTH || self.active.contains(&node_id.0) {
            return None;
        }
        self.max_depth = self.max_depth.max(depth);
        let node = self.scene.nodes.get(node_id.index())?;
        if node.group.is_some() || node.bbox.is_some_and(|bbox| !same_rect(&bbox, &geom.bbox)) {
            return None;
        }
        self.active.push(node_id.0);
        let result = (|| -> Option<u32> {
            let mut children = Vec::new();
            let mut raw_layers = Vec::with_capacity(node.ops.len());
            for op in &node.ops {
                let layer = self.parse_layer(*op, depth, area_scale, &mut children)?;
                raw_layers.push(layer);
            }
            let cell = build_cell(&raw_layers, &children, &self.cells, geom, full)?;
            let id = self.cells.len() as u32;
            self.cells.push(cell);
            self.cache.insert(cache_key, id);
            Some(id)
        })();
        self.active.pop();
        result
    }

    fn parse_layer(
        &mut self,
        op: Op,
        depth: usize,
        area_scale: f64,
        children: &mut Vec<ChildRef>,
    ) -> Option<RawLayer> {
        match op {
            Op::Fill {
                path,
                to_node,
                rule,
                paint,
                state,
            } => {
                if !cell_state_ok(self.scene, state) {
                    return None;
                }
                let coverage = fill_coverage(self.scene, path, to_node, rule)?;
                self.layer_paint(coverage, paint, depth, area_scale, children)
            }
            Op::Stroke {
                path,
                to_node,
                style,
                paint,
                state,
            } => {
                if !cell_state_ok(self.scene, state) {
                    return None;
                }
                let coverage = stroke_coverage(self.scene, path, to_node, style)?;
                self.layer_paint(coverage, paint, depth, area_scale, children)
            }
            _ => None,
        }
    }

    fn layer_paint(
        &mut self,
        coverage: Coverage,
        paint: PaintId,
        depth: usize,
        area_scale: f64,
        children: &mut Vec<ChildRef>,
    ) -> Option<RawLayer> {
        let paint_ref = self.scene.paints.get(paint.index())?;
        match paint_ref {
            Paint::Rgb(rgb) => {
                let rects = simple_rects(&coverage);
                Some(RawLayer {
                    coverage,
                    rects,
                    solid: Some(parse_color(rgb)?),
                    child: None,
                })
            }
            Paint::Tiling(tid) => {
                let index = self.make_child(*tid, depth + 1, area_scale, children)?;
                let rects = simple_rects(&coverage);
                Some(RawLayer {
                    coverage,
                    rects,
                    solid: None,
                    child: Some(index),
                })
            }
        }
    }

    fn make_child(
        &mut self,
        tid: TilingId,
        depth: usize,
        area_scale: f64,
        children: &mut Vec<ChildRef>,
    ) -> Option<u32> {
        let tiling = self.scene.tilings.get(tid.index())?;
        let geom = check_geom(tiling, self.scene)?;
        let inv = tiling.to_node.invert()?;
        let det_abs = tiling.to_node.determinant().abs();
        if !det_abs.is_finite() || det_abs <= 0.0 {
            return None;
        }
        let child_cell = self.compile_node(tiling.cell, geom, depth, area_scale * det_abs)?;
        children.push(ChildRef {
            cell: child_cell,
            forward: tiling.to_node,
            inv,
            det_abs,
            inv_det_abs: 1.0 / det_abs,
            geom,
        });
        Some((children.len() - 1) as u32)
    }
}

fn bbox_bits(rect: &Rect) -> [u64; 4] {
    [
        rect.x0().to_bits(),
        rect.y0().to_bits(),
        rect.x1().to_bits(),
        rect.y1().to_bits(),
    ]
}

fn same_rect(a: &Rect, b: &Rect) -> bool {
    let scale = 1.0
        + a.x0()
            .abs()
            .max(a.x1().abs())
            .max(a.y0().abs())
            .max(a.y1().abs());
    let eps = 1e-12 * scale;
    (a.x0() - b.x0()).abs() <= eps
        && (a.x1() - b.x1()).abs() <= eps
        && (a.y0() - b.y0()).abs() <= eps
        && (a.y1() - b.y1()).abs() <= eps
}

fn cell_cuts(geom: &TilingGeom, layers: &[RawLayer]) -> (Vec<f64>, Vec<f64>) {
    let bbox = geom.bbox;
    let mut xs = vec![bbox.x0(), bbox.x1()];
    let mut ys = vec![bbox.y0(), bbox.y1()];
    for layer in layers {
        for item in &layer.coverage.rects {
            for x in [item.rect.x0(), item.rect.x1()] {
                if x > bbox.x0() && x < bbox.x1() {
                    xs.push(x);
                }
            }
            for y in [item.rect.y0(), item.rect.y1()] {
                if y > bbox.y0() && y < bbox.y1() {
                    ys.push(y);
                }
            }
        }
    }
    xs.sort_by(f64::total_cmp);
    ys.sort_by(f64::total_cmp);
    xs.dedup();
    ys.dedup();
    (xs, ys)
}

fn build_cell(
    layers: &[RawLayer],
    children: &[ChildRef],
    compiled: &[Cell],
    geom: TilingGeom,
    full: bool,
) -> Option<Cell> {
    let (xs, ys) = cell_cuts(&geom, layers);
    if xs.len() < 2 || ys.len() < 2 {
        return None;
    }
    let nx = xs.len() - 1;
    let ny = ys.len() - 1;
    let mut slots = Vec::with_capacity(nx * ny);
    let mut stacks: Vec<Vec<StackEntry>> = Vec::new();
    let mut entries = Vec::with_capacity(layers.len());
    let mut color_area = [0.0f64; 3];
    let mut coverage_area = 0.0;
    let mut opaque = true;
    for iy in 0..ny {
        let cy = 0.5 * (ys[iy] + ys[iy + 1]);
        let dy = ys[iy + 1] - ys[iy];
        for ix in 0..nx {
            let cx = 0.5 * (xs[ix] + xs[ix + 1]);
            let dx = xs[ix + 1] - xs[ix];
            collect_entries(layers, children, cx, cy, &mut entries);
            let (slot, opaque_sub) = make_slot(&entries, children, compiled, &mut stacks);
            opaque &= opaque_sub;
            let (weighted, covered) = subcell_color(&entries, children, compiled);
            let area = dx * dy;
            color_area[0] += area * weighted[0];
            color_area[1] += area * weighted[1];
            color_area[2] += area * weighted[2];
            coverage_area += area * covered;
            slots.push(slot);
        }
    }
    let total_area = geom.area();
    let coverage = coverage_area / total_area;
    let mean = if coverage_area > 0.0 {
        [
            (color_area[0] / coverage_area) as f32,
            (color_area[1] / coverage_area) as f32,
            (color_area[2] / coverage_area) as f32,
        ]
    } else {
        [0.0; 3]
    };
    let (rects, compact) = if full {
        (
            build_visible_rects(&xs, &ys, &slots),
            build_compact(layers, children, compiled, &geom.bbox),
        )
    } else {
        (Vec::new(), None)
    };
    let slot_rect = if full {
        build_slot_rect(&xs, &ys, &rects)
    } else {
        Vec::new()
    };
    let flat = if full {
        build_flat(&slots, &xs, &ys, children, compiled)
    } else {
        FlatData::empty()
    };
    let x_lut = if full {
        super::build_lut(&xs)
    } else {
        Vec::new()
    };
    let y_lut = if full {
        super::build_lut(&ys)
    } else {
        Vec::new()
    };
    let x_inv_span = if full { super::span_inverse(&xs) } else { 0.0 };
    let y_inv_span = if full { super::span_inverse(&ys) } else { 0.0 };
    Some(Cell {
        xs,
        ys,
        x_lut,
        y_lut,
        x_inv_span,
        y_inv_span,
        slots: if full { slots } else { Vec::new() },
        slot_rect,
        rects,
        compact,
        children: children.to_vec(),
        stacks,
        flat_colors: flat.colors,
        flat_prefix: flat.prefix,
        flat_cell: flat.cell,
        flat_run: flat.run,
        flat_band: std::sync::OnceLock::new(),
        flat_ok: flat.ok,
        flat_max_scale: 0.0,
        // Un periodo de la celda cubre como mucho 160 píxeles: el lado del
        // píxel es al menos 1/12,6 del periodo y la tabla de fases, con 48
        // fases por lado, lo muestrea casi cuatro veces por píxel.
        phase_max_scale: if total_area > 0.0 {
            160.0 / total_area
        } else {
            0.0
        },
        mean_scale: 0.0,
        mean,
        coverage,
        opaque,
        area: total_area,
    })
}

/// Profundidad máxima de mosaicos anidados de la escena, con tope.
fn tiling_depth(scene: &Scene, root_cell: NodeId) -> usize {
    let limit = SHALLOW_DEPTH + 2;
    let mut stack = vec![(root_cell, 0usize)];
    let mut seen = HashMap::new();
    let mut max_depth = 0usize;
    while let Some((node_id, depth)) = stack.pop() {
        if depth > max_depth {
            max_depth = depth;
        }
        if depth >= limit {
            return depth;
        }
        if seen
            .insert(node_id.0, depth)
            .is_some_and(|old: usize| old >= depth)
        {
            continue;
        }
        let Some(node) = scene.nodes.get(node_id.index()) else {
            continue;
        };
        for op in &node.ops {
            let (Op::Fill { paint, .. } | Op::Stroke { paint, .. }) = *op else {
                continue;
            };
            let Some(Paint::Tiling(tid)) = scene.paints.get(paint.index()) else {
                continue;
            };
            if let Some(tiling) = scene.tilings.get(tid.index()) {
                stack.push((tiling.cell, depth + 1));
            }
        }
    }
    max_depth
}

struct FlatData {
    colors: Vec<[f64; 3]>,
    prefix: Vec<[f64; 3]>,
    cell: Vec<super::FlatCell>,
    run: Vec<[f64; 4]>,
    ok: bool,
}

impl FlatData {
    fn empty() -> Self {
        Self {
            colors: Vec::new(),
            prefix: Vec::new(),
            cell: Vec::new(),
            run: Vec::new(),
            ok: false,
        }
    }
}

fn build_flat(
    slots: &[Slot],
    xs: &[f64],
    ys: &[f64],
    children: &[ChildRef],
    compiled: &[Cell],
) -> FlatData {
    let nx = xs.len() - 1;
    let ny = ys.len() - 1;
    let mut colors = vec![[0.0f64; 3]; nx * ny];
    let mut ok = true;
    for (index, slot) in slots.iter().enumerate() {
        match *slot {
            Slot::Solid(color) => {
                for channel in 0..3 {
                    colors[index][channel] = f64::from(color[channel]);
                }
            }
            Slot::Child(child) => {
                if let Some(reference) = children.get(child as usize) {
                    if let Some(cell) = compiled.get(reference.cell as usize) {
                        for channel in 0..3 {
                            colors[index][channel] = f64::from(cell.mean[channel]);
                        }
                    } else {
                        ok = false;
                    }
                } else {
                    ok = false;
                }
            }
            Slot::Empty | Slot::Stack(_) => ok = false,
        }
    }
    let mut prefix = vec![[0.0f64; 3]; nx * ny];
    let mut cell = vec![
        super::FlatCell {
            prefix: [0.0; 4],
            color: [0.0; 4],
        };
        nx * ny
    ];
    let mut run = vec![[0.0f64; 4]; ny];
    for (iy, run_slot) in run.iter_mut().enumerate() {
        let mut running = [0.0f64; 3];
        for ix in 0..nx {
            let index = iy * nx + ix;
            prefix[index] = running;
            let width = xs[ix + 1] - xs[ix];
            let color = colors[index];
            for channel in 0..3 {
                running[channel] += color[channel] * width;
            }
        }
        *run_slot = [running[0], running[1], running[2], 0.0];
        for ix in 0..nx {
            let index = iy * nx + ix;
            let color = colors[index];
            let pre = prefix[index];
            cell[index] = super::FlatCell {
                prefix: [pre[0], pre[1], pre[2], 0.0],
                color: [color[0], color[1], color[2], 0.0],
            };
        }
    }
    FlatData {
        colors,
        prefix,
        cell,
        run,
        ok,
    }
}

fn simple_rects(coverage: &Coverage) -> Option<Vec<Rect>> {
    let rects: Vec<Rect> = coverage.rects.iter().map(|item| item.rect).collect();
    for (i, a) in rects.iter().enumerate() {
        for b in rects.iter().skip(i + 1) {
            if a.x0().max(b.x0()) < a.x1().min(b.x1()) - 1e-12
                && a.y0().max(b.y0()) < a.y1().min(b.y1()) - 1e-12
            {
                return None;
            }
        }
    }
    Some(rects)
}

fn rects_partition_box(rects: &[Rect], bbox: &Rect) -> bool {
    let mut area = 0.0;
    for (i, a) in rects.iter().enumerate() {
        if a.x0() < bbox.x0() - 1e-9
            || a.x1() > bbox.x1() + 1e-9
            || a.y0() < bbox.y0() - 1e-9
            || a.y1() > bbox.y1() + 1e-9
        {
            return false;
        }
        area += a.width() * a.height();
        for b in rects.iter().skip(i + 1) {
            let overlap = a.x0().max(b.x0()) < a.x1().min(b.x1()) - 1e-12
                && a.y0().max(b.y0()) < a.y1().min(b.y1()) - 1e-12;
            if overlap {
                return false;
            }
        }
    }
    (area - bbox.width() * bbox.height()).abs() <= 1e-9 * bbox.width() * bbox.height().max(1.0)
}

fn build_compact(
    layers: &[RawLayer],
    children: &[ChildRef],
    compiled: &[Cell],
    bbox: &Rect,
) -> Option<super::Compact> {
    let mut background_layers = 0usize;
    let mut rects_all: Vec<Rect> = Vec::new();
    let mut children_used: Vec<(u32, u32)> = Vec::new();
    for (index, layer) in layers.iter().enumerate() {
        let rects = layer.rects.as_ref()?;
        if layer.child.is_some_and(|child| {
            let child_ref = &children[child as usize];
            let child_cell = &compiled[child_ref.cell as usize];
            !(child_ref.geom.tiles_fully() && child_cell.opaque)
        }) {
            break;
        }
        rects_all.extend_from_slice(rects);
        if let Some(child) = layer.child {
            let child_ref = &children[child as usize];
            if !children_used.iter().any(|(c, _)| *c == child) {
                children_used.push((child, child_ref.cell));
            }
        }
        if rects_partition_box(&rects_all, bbox) {
            background_layers = index + 1;
            break;
        }
    }
    if background_layers == 0 {
        return None;
    }
    let mut base: Vec<(Rect, [f32; 3])> = Vec::new();
    for layer in &layers[..background_layers] {
        let color = match (layer.solid, layer.child) {
            (Some(color), _) => color,
            (None, Some(child)) => {
                let child_ref = &children[child as usize];
                compiled[child_ref.cell as usize].mean
            }
            _ => return None,
        };
        for rect in layer.rects.as_ref()? {
            base.push((*rect, color));
        }
    }
    let mut overlay_layers = Vec::new();
    for layer in &layers[background_layers..] {
        if layer.child.is_some() {
            return None;
        }
        let color = layer.solid?;
        let rects = layer.rects.clone()?;
        overlay_layers.push((rects, color));
    }
    let overlays = resolve_overlays(&overlay_layers, &base, bbox);
    Some(super::Compact {
        base,
        overlays,
        children: children_used,
    })
}

fn resolve_overlays(
    layers: &[(Vec<Rect>, [f32; 3])],
    base: &[(Rect, [f32; 3])],
    bbox: &Rect,
) -> Vec<(Rect, [f32; 3])> {
    if layers.is_empty() {
        return Vec::new();
    }
    let mut pieces: Vec<(Rect, [f32; 3])> = Vec::new();
    for (rects, color) in layers {
        for rect in rects {
            pieces.push((*rect, *color));
        }
    }
    let mut disjoint = true;
    'outer: for (i, a) in pieces.iter().enumerate() {
        for b in pieces.iter().skip(i + 1) {
            if a.0.x0().max(b.0.x0()) < a.0.x1().min(b.0.x1()) - 1e-12
                && a.0.y0().max(b.0.y0()) < a.0.y1().min(b.0.y1()) - 1e-12
            {
                disjoint = false;
                break 'outer;
            }
        }
    }
    let mut out: Vec<(Rect, [f32; 3])> = Vec::new();
    if disjoint {
        for (rect, color) in pieces {
            let mut xs = vec![rect.x0(), rect.x1()];
            let mut ys = vec![rect.y0(), rect.y1()];
            for (base_rect, _) in base {
                for x in [base_rect.x0(), base_rect.x1()] {
                    if x > rect.x0() && x < rect.x1() {
                        xs.push(x);
                    }
                }
                for y in [base_rect.y0(), base_rect.y1()] {
                    if y > rect.y0() && y < rect.y1() {
                        ys.push(y);
                    }
                }
            }
            xs.sort_by(f64::total_cmp);
            ys.sort_by(f64::total_cmp);
            xs.dedup();
            ys.dedup();
            for iy in 0..ys.len() - 1 {
                for ix in 0..xs.len() - 1 {
                    let sub = Rect::new(xs[ix], ys[iy], xs[ix + 1], ys[iy + 1]);
                    let cx = 0.5 * (sub.x0() + sub.x1());
                    let cy = 0.5 * (sub.y0() + sub.y1());
                    let base_color = base
                        .iter()
                        .find(|(r, _)| cx >= r.x0() && cx <= r.x1() && cy >= r.y0() && cy <= r.y1())
                        .map(|(_, c)| *c)
                        .unwrap_or([0.0; 3]);
                    let delta = [
                        color[0] - base_color[0],
                        color[1] - base_color[1],
                        color[2] - base_color[2],
                    ];
                    out.push((sub, delta));
                }
            }
        }
        return out;
    }
    let mut xs = vec![bbox.x0(), bbox.x1()];
    let mut ys = vec![bbox.y0(), bbox.y1()];
    for (rects, _) in layers {
        for rect in rects {
            xs.push(rect.x0());
            xs.push(rect.x1());
            ys.push(rect.y0());
            ys.push(rect.y1());
        }
    }
    for (rect, _) in base {
        xs.push(rect.x0());
        xs.push(rect.x1());
        ys.push(rect.y0());
        ys.push(rect.y1());
    }
    xs.retain(|x| *x >= bbox.x0() - 1e-9 && *x <= bbox.x1() + 1e-9);
    ys.retain(|y| *y >= bbox.y0() - 1e-9 && *y <= bbox.y1() + 1e-9);
    xs.sort_by(f64::total_cmp);
    ys.sort_by(f64::total_cmp);
    xs.dedup();
    ys.dedup();
    for iy in 0..ys.len().saturating_sub(1) {
        let cy = 0.5 * (ys[iy] + ys[iy + 1]);
        for ix in 0..xs.len().saturating_sub(1) {
            let cx = 0.5 * (xs[ix] + xs[ix + 1]);
            let mut top: Option<[f32; 3]> = None;
            for (rects, color) in layers {
                if rects
                    .iter()
                    .any(|r| cx >= r.x0() && cx <= r.x1() && cy >= r.y0() && cy <= r.y1())
                {
                    top = Some(*color);
                }
            }
            let Some(color) = top else {
                continue;
            };
            let base_color = base
                .iter()
                .find(|(r, _)| cx >= r.x0() && cx <= r.x1() && cy >= r.y0() && cy <= r.y1())
                .map(|(_, c)| *c)
                .unwrap_or([0.0; 3]);
            let delta = [
                color[0] - base_color[0],
                color[1] - base_color[1],
                color[2] - base_color[2],
            ];
            let rect = Rect::new(xs[ix], ys[iy], xs[ix + 1], ys[iy + 1]);
            out.push((rect, delta));
        }
    }
    out
}

fn build_visible_rects(xs: &[f64], ys: &[f64], slots: &[Slot]) -> Vec<super::VisRect> {
    let nx = xs.len() - 1;
    let ny = ys.len() - 1;
    let mut out: Vec<super::VisRect> = Vec::new();
    for iy in 0..ny {
        let mut ix = 0usize;
        while ix < nx {
            let slot = slots[iy * nx + ix];
            let start = ix;
            while ix + 1 < nx && slots[iy * nx + ix + 1] == slot {
                ix += 1;
            }
            out.push(super::VisRect {
                x0: xs[start],
                y0: ys[iy],
                x1: xs[ix + 1],
                y1: ys[iy + 1],
                slot,
            });
            ix += 1;
        }
    }
    // Fusiona verticalmente rectángulos con el mismo borde x y casilla.
    let mut merged: Vec<super::VisRect> = Vec::with_capacity(out.len());
    for rect in out {
        if let Some(last) = merged
            .iter_mut()
            .rev()
            .find(|r| r.x0 == rect.x0 && r.x1 == rect.x1 && r.slot == rect.slot && r.y1 == rect.y0)
        {
            last.y1 = rect.y1;
        } else {
            merged.push(rect);
        }
    }
    merged
}

fn build_slot_rect(xs: &[f64], ys: &[f64], rects: &[super::VisRect]) -> Vec<u16> {
    let nx = xs.len() - 1;
    let ny = ys.len() - 1;
    let mut out = vec![u16::MAX; nx * ny];
    for iy in 0..ny {
        let cy = 0.5 * (ys[iy] + ys[iy + 1]);
        for ix in 0..nx {
            let cx = 0.5 * (xs[ix] + xs[ix + 1]);
            if let Some(index) = rects
                .iter()
                .position(|rect| cx >= rect.x0 && cx <= rect.x1 && cy >= rect.y0 && cy <= rect.y1)
            {
                out[iy * nx + ix] = index as u16;
            }
        }
    }
    out
}

fn collect_entries(
    layers: &[RawLayer],
    children: &[ChildRef],
    x: f64,
    y: f64,
    out: &mut Vec<StackEntry>,
) {
    out.clear();
    for layer in layers.iter().rev() {
        if !layer.coverage.contains(x, y) {
            continue;
        }
        if let Some(color) = layer.solid {
            out.push(StackEntry::Solid(color));
        } else if let Some(index) = layer.child
            && (index as usize) < children.len()
        {
            out.push(StackEntry::Child(index));
        }
    }
}

fn make_slot(
    entries: &[StackEntry],
    children: &[ChildRef],
    compiled: &[Cell],
    stacks: &mut Vec<Vec<StackEntry>>,
) -> (Slot, bool) {
    let Some(top) = entries.first() else {
        return (Slot::Empty, false);
    };
    let mut opaque = false;
    for entry in entries {
        match *entry {
            StackEntry::Solid(_) => opaque = true,
            StackEntry::Child(index) => {
                let child = &children[index as usize];
                if child.geom.tiles_fully() && compiled[child.cell as usize].opaque {
                    opaque = true;
                }
            }
        }
    }
    match *top {
        StackEntry::Solid(color) => (Slot::Solid(color), opaque),
        StackEntry::Child(index) => {
            let child = &children[index as usize];
            let child_cell = &compiled[child.cell as usize];
            if child.geom.tiles_fully() && child_cell.opaque {
                (Slot::Child(index), true)
            } else {
                let slot = stacks.len() as u32;
                stacks.push(entries.to_vec());
                (Slot::Stack(slot), opaque)
            }
        }
    }
}

fn subcell_color(
    entries: &[StackEntry],
    children: &[ChildRef],
    compiled: &[Cell],
) -> ([f64; 3], f64) {
    let mut remaining = 1.0f64;
    let mut color = [0.0f64; 3];
    for entry in entries {
        if remaining <= 0.0 {
            break;
        }
        match *entry {
            StackEntry::Solid(value) => {
                for channel in 0..3 {
                    color[channel] += remaining * f64::from(value[channel]);
                }
                remaining = 0.0;
            }
            StackEntry::Child(index) => {
                let child = &children[index as usize];
                let child_cell = &compiled[child.cell as usize];
                let fraction =
                    (child.geom.coverage_fraction() * child_cell.coverage).clamp(0.0, 1.0);
                let contribution = remaining * fraction;
                for channel in 0..3 {
                    color[channel] += contribution * f64::from(child_cell.mean[channel]);
                }
                remaining *= 1.0 - fraction;
            }
        }
    }
    (color, 1.0 - remaining)
}
