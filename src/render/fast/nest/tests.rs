use super::{area, green, phase, *};
use crate::render::{Mode, Options, render as render_scene};
use crate::scene::{
    Blend, Clip, FillRule, Group, LineCap, LineJoin, MatrixId, Node, NodeId, Op, Paint,
    PathBuilder, PathId, Scene, Segment, SoftMask, State, StateId, StrokeId, StrokeStyle, Tiling,
    TilingId,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    fn color(&mut self) -> [f32; 3] {
        [
            self.range(0.0, 1.0) as f32,
            self.range(0.0, 1.0) as f32,
            self.range(0.0, 1.0) as f32,
        ]
    }
}

struct Kit {
    state: StateId,
}

impl Kit {
    fn new(scene: &mut Scene) -> Self {
        Self {
            state: scene.add_state(State::default()),
        }
    }
}

fn rect_path(scene: &mut Scene, rects: &[Rect]) -> PathId {
    let mut builder = PathBuilder::new();
    for rect in rects {
        builder.rect(*rect);
    }
    scene.add_path(builder.finish())
}

fn add_solid_fill(scene: &mut Scene, kit: &Kit, node: NodeId, rects: &[Rect], color: [f32; 3]) {
    let path = rect_path(scene, rects);
    let paint = scene.add_paint(Paint::Rgb(color));
    scene.nodes[node.index()].ops.push(Op::Fill {
        path,
        to_node: MatrixId::from(0),
        rule: FillRule::NonZero,
        paint,
        state: kit.state,
    });
}

fn add_tiling_fill(scene: &mut Scene, kit: &Kit, node: NodeId, rect: Rect, tiling: TilingId) {
    let path = rect_path(scene, &[rect]);
    let paint = scene.add_paint(Paint::Tiling(tiling));
    scene.nodes[node.index()].ops.push(Op::Fill {
        path,
        to_node: MatrixId::from(0),
        rule: FillRule::NonZero,
        paint,
        state: kit.state,
    });
}

fn add_stroke(scene: &mut Scene, kit: &Kit, node: NodeId, rect: Rect, width: f64, color: [f32; 3]) {
    let path = rect_path(scene, &[rect]);
    let paint = scene.add_paint(Paint::Rgb(color));
    let style = scene.add_stroke(StrokeStyle {
        width,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 10.0,
        dash: Vec::new(),
        dash_phase: 0.0,
    });
    scene.nodes[node.index()].ops.push(Op::Stroke {
        path,
        to_node: MatrixId::from(0),
        style,
        paint,
        state: kit.state,
    });
}

fn add_tiling(
    scene: &mut Scene,
    cell: NodeId,
    to_node: Matrix,
    bbox: Rect,
    x_step: f64,
    y_step: f64,
) -> TilingId {
    scene.add_tiling(Tiling {
        cell,
        to_node,
        bbox,
        x_step,
        y_step,
    })
}

fn random_affine(rng: &mut Rng) -> Matrix {
    let angle = rng.range(0.0, std::f64::consts::TAU);
    let scale = rng.range(0.28, 0.52);
    let shear = rng.range(-0.35, 0.35);
    let (sin, cos) = angle.sin_cos();
    let a = scale * cos;
    let b = scale * sin;
    let c = scale * (-sin + shear * cos);
    let d = scale * (cos + shear * sin);
    let e = rng.range(-8.0, 8.0);
    let f = rng.range(-8.0, 8.0);
    Matrix::new(a, b, c, d, e, f)
}

fn build_random_cell(
    scene: &mut Scene,
    kit: &Kit,
    rng: &mut Rng,
    depth: usize,
    bbox: Rect,
) -> NodeId {
    let node = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    add_solid_fill(scene, kit, node, &[bbox], rng.color());
    if depth > 1 {
        for side in 0..2 {
            let mid = 0.5 * (bbox.x0() + bbox.x1());
            let half = if side == 0 {
                Rect::new(bbox.x0(), bbox.y0(), mid, bbox.y1())
            } else {
                Rect::new(mid, bbox.y0(), bbox.x1(), bbox.y1())
            };
            let child = build_random_cell(scene, kit, rng, depth - 1, bbox);
            let factor = if rng.unit() < 0.65 {
                1.0
            } else {
                rng.range(1.05, 1.5)
            };
            let tiling = add_tiling(
                scene,
                child,
                random_affine(rng),
                bbox,
                bbox.width() * factor,
                bbox.height() * factor,
            );
            add_tiling_fill(scene, kit, node, half, tiling);
        }
    }
    for _ in 0..2 {
        let x0 = rng.range(bbox.x0() + 4.0, bbox.x1() - 8.0);
        let y0 = rng.range(bbox.y0() + 4.0, bbox.y1() - 8.0);
        let x1 = rng.range(x0 + 3.0, (x0 + 22.0).min(bbox.x1() - 1.0));
        let y1 = rng.range(y0 + 3.0, (y0 + 22.0).min(bbox.y1() - 1.0));
        add_solid_fill(scene, kit, node, &[Rect::new(x0, y0, x1, y1)], rng.color());
    }
    let inset = rng.range(4.0, 10.0);
    let frame = Rect::new(
        bbox.x0() + inset,
        bbox.y0() + inset,
        bbox.x1() - inset,
        bbox.y1() - inset,
    );
    add_stroke(scene, kit, node, frame, rng.range(1.5, 4.0), rng.color());
    node
}

struct RandomScene {
    scene: Scene,
    root_tiling: TilingId,
    view: View,
}

fn random_scene(seed: u64, depth: usize) -> RandomScene {
    let mut rng = Rng::new(
        seed.wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407),
    );
    let mut scene = Scene::new();
    let kit = Kit::new(&mut scene);
    let size = 48.0;
    let bbox = Rect::new(0.0, 0.0, size, size);
    let cell = build_random_cell(&mut scene, &kit, &mut rng, depth, bbox);
    let root_tiling = add_tiling(&mut scene, cell, Matrix::scale(0.9, 0.9), bbox, size, size);
    let path = rect_path(&mut scene, &[bbox]);
    let paint = scene.add_paint(Paint::Tiling(root_tiling));
    scene.nodes[0].ops.push(Op::Fill {
        path,
        to_node: MatrixId::from(0),
        rule: FillRule::NonZero,
        paint,
        state: kit.state,
    });
    let view = View {
        width: size as u32,
        height: size as u32,
        page_to_pixel: Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, size),
    };
    RandomScene {
        scene,
        root_tiling,
        view,
    }
}

fn path_fill_contains(
    scene: &Scene,
    path: PathId,
    matrix: Matrix,
    rule: FillRule,
    point: Point,
) -> bool {
    let data = scene.paths.get(path).unwrap();
    let mut winding = 0i32;
    let mut hits = 0usize;
    let mut current = Vec::new();
    let flush = |poly: &mut Vec<Point>, winding: &mut i32, hits: &mut usize| {
        if poly.len() < 2 {
            poly.clear();
            return;
        }
        let mut wn = 0i32;
        for index in 0..poly.len() {
            let a = poly[index];
            let b = poly[(index + 1) % poly.len()];
            if a.y <= point.y {
                if b.y > point.y
                    && (b.x - a.x) * (point.y - a.y) - (point.x - a.x) * (b.y - a.y) > 0.0
                {
                    wn += 1;
                }
            } else if b.y <= point.y
                && (b.x - a.x) * (point.y - a.y) - (point.x - a.x) * (b.y - a.y) < 0.0
            {
                wn -= 1;
            }
        }
        *winding += wn;
        if wn != 0 {
            *hits += 1;
        }
        poly.clear();
    };
    for segment in data.segments() {
        match segment {
            Segment::Move(p) => {
                flush(&mut current, &mut winding, &mut hits);
                current.push(matrix.apply(p));
            }
            Segment::Line(p) => current.push(matrix.apply(p)),
            Segment::Close => flush(&mut current, &mut winding, &mut hits),
            Segment::Cubic(..) => panic!("no hay curvas en las escenas de prueba"),
        }
    }
    flush(&mut current, &mut winding, &mut hits);
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => !hits.is_multiple_of(2),
    }
}

fn test_rect_bounds(scene: &Scene, path: PathId) -> Rect {
    let data = scene.paths.get(path).unwrap();
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for segment in data.segments() {
        if let Segment::Line(p) | Segment::Move(p) = segment {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
    }
    Rect::new(min_x, min_y, max_x, max_y)
}

fn stroke_contains(scene: &Scene, path: PathId, style: StrokeId, point: Point) -> bool {
    let style = &scene.strokes[style.index()];
    let rect = test_rect_bounds(scene, path);
    let half = style.width * 0.5;
    let outer = Rect::new(
        rect.x0() - half,
        rect.y0() - half,
        rect.x1() + half,
        rect.y1() + half,
    );
    let inner = Rect::new(
        rect.x0() + half,
        rect.y0() + half,
        rect.x1() - half,
        rect.y1() - half,
    );
    if !outer.contains(point) {
        return false;
    }
    inner.width() <= 0.0 || inner.height() <= 0.0 || !inner.contains(point)
}

fn brute_tiling_color(
    scene: &Scene,
    tiling: &Tiling,
    point: Point,
    depth: usize,
) -> Option<[f32; 3]> {
    if depth > 80 {
        return None;
    }
    let bbox = tiling.bbox;
    let tx = ((point.x - bbox.x0()) / tiling.x_step).floor();
    let ty = ((point.y - bbox.y0()) / tiling.y_step).floor();
    if !tx.is_finite() || !ty.is_finite() {
        return None;
    }
    let ox = if tx == 0.0 { 0.0 } else { tx * tiling.x_step };
    let oy = if ty == 0.0 { 0.0 } else { ty * tiling.y_step };
    let local = Point::new(point.x - ox, point.y - oy);
    if local.x < bbox.x0() || local.x > bbox.x1() || local.y < bbox.y0() || local.y > bbox.y1() {
        return None;
    }
    brute_node_color(scene, tiling.cell, local, depth + 1)
}

fn brute_node_color(scene: &Scene, node: NodeId, point: Point, depth: usize) -> Option<[f32; 3]> {
    let node = &scene.nodes[node.index()];
    let mut color = None;
    for op in &node.ops {
        match *op {
            Op::Fill {
                path,
                to_node,
                rule,
                paint,
                ..
            } => {
                let matrix = scene.matrices[to_node.index()];
                if !path_fill_contains(scene, path, matrix, rule, point) {
                    continue;
                }
                match &scene.paints[paint.index()] {
                    Paint::Rgb(rgb) => color = Some(*rgb),
                    Paint::Tiling(tid) => {
                        let tiling = &scene.tilings[tid.index()];
                        let inv = tiling.to_node.invert().unwrap();
                        let child_point = inv.apply(point);
                        if let Some(value) =
                            brute_tiling_color(scene, tiling, child_point, depth + 1)
                        {
                            color = Some(value);
                        }
                    }
                }
            }
            Op::Stroke {
                path,
                to_node,
                style,
                paint,
                ..
            } => {
                if to_node.index() != 0 {
                    continue;
                }
                if !stroke_contains(scene, path, style, point) {
                    continue;
                }
                if let Paint::Rgb(rgb) = &scene.paints[paint.index()] {
                    color = Some(*rgb);
                }
            }
            _ => {}
        }
    }
    color
}

fn mean_abs_and_p99(a: &[u8], b: &[u8]) -> (f64, u8) {
    let mut diff = Vec::with_capacity(a.len());
    let mut total = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let d = (i32::from(x) - i32::from(y)).unsigned_abs() as u8;
        total += f64::from(d);
        diff.push(d);
    }
    diff.sort_unstable();
    let p99 = diff[(diff.len() * 99 / 100).min(diff.len() - 1)];
    (total / a.len() as f64, p99)
}

#[test]
fn compiled_cell_matches_brute_force() {
    for seed in 1..=6 {
        let built = random_scene(seed, 3);
        let nest = recognize(&built.scene, &built.view).expect("reconoce");
        let bbox = built.scene.tilings[built.root_tiling.index()].bbox;
        let mut rng = Rng::new(seed * 97 + 13);
        for _ in 0..400 {
            let p = Point::new(
                rng.range(bbox.x0() - 30.0, bbox.x1() + 30.0),
                rng.range(bbox.y0() - 30.0, bbox.y1() + 30.0),
            );
            let expected = brute_tiling_color(
                &built.scene,
                &built.scene.tilings[built.root_tiling.index()],
                p,
                0,
            );
            let actual = nest.eval_cell(
                nest.root.tiling.cell,
                nest.root.tiling.geom,
                p.x,
                p.y,
                nest.root.tiling.area_scale,
            );
            match (expected, actual) {
                (Some(a), Some(b)) => {
                    let error = (a[0] - b[0])
                        .abs()
                        .max((a[1] - b[1]).abs())
                        .max((a[2] - b[2]).abs());
                    assert!(error < 1e-4, "seed {seed} punto {p:?}: {a:?} != {b:?}");
                }
                (None, None) => {}
                other => panic!("seed {seed} punto {p:?}: {other:?}"),
            }
        }
    }
}

#[test]
fn compiled_mean_matches_fine_integration() {
    let mut scene = Scene::new();
    let kit = Kit::new(&mut scene);
    let bbox = Rect::new(0.0, 0.0, 48.0, 48.0);
    let leaf = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    add_solid_fill(&mut scene, &kit, leaf, &[bbox], [0.9, 0.8, 0.7]);
    add_solid_fill(
        &mut scene,
        &kit,
        leaf,
        &[
            Rect::new(4.0, 4.0, 20.0, 12.0),
            Rect::new(10.0, 14.0, 30.0, 22.0),
        ],
        [0.2, 0.5, 0.8],
    );
    add_stroke(
        &mut scene,
        &kit,
        leaf,
        Rect::new(6.0, 6.0, 42.0, 42.0),
        3.0,
        [0.8, 0.1, 0.2],
    );
    let mid = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    add_solid_fill(&mut scene, &kit, mid, &[bbox], [1.0, 0.95, 0.9]);
    let tiling_a = add_tiling(&mut scene, leaf, Matrix::scale(0.5, 0.5), bbox, 48.0, 48.0);
    add_tiling_fill(
        &mut scene,
        &kit,
        mid,
        Rect::new(0.0, 0.0, 24.0, 48.0),
        tiling_a,
    );
    let tiling_b = add_tiling(
        &mut scene,
        leaf,
        Matrix::new(0.5, 0.0, 0.0, 0.5, 24.0, 0.0),
        bbox,
        48.0,
        48.0,
    );
    add_tiling_fill(
        &mut scene,
        &kit,
        mid,
        Rect::new(24.0, 0.0, 48.0, 48.0),
        tiling_b,
    );
    add_solid_fill(
        &mut scene,
        &kit,
        mid,
        &[Rect::new(0.0, 0.0, 24.0, 24.0)],
        [0.1, 0.7, 0.3],
    );
    let root_tiling = add_tiling(&mut scene, mid, Matrix::identity(), bbox, 48.0, 48.0);
    let path = rect_path(&mut scene, &[bbox]);
    let paint = scene.add_paint(Paint::Tiling(root_tiling));
    scene.nodes[0].ops.push(Op::Fill {
        path,
        to_node: MatrixId::from(0),
        rule: FillRule::NonZero,
        paint,
        state: kit.state,
    });
    let view = View {
        width: 48,
        height: 48,
        page_to_pixel: Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 48.0),
    };
    let nest = recognize(&scene, &view).expect("reconoce");
    let cell = &nest.cells[nest.root.tiling.cell as usize];
    let side = 384usize;
    let mut sums = [0.0f64; 3];
    let mut count = 0usize;
    for iy in 0..side {
        let y = (iy as f64 + 0.5) * 48.0 / side as f64;
        for ix in 0..side {
            let x = (ix as f64 + 0.5) * 48.0 / side as f64;
            if let Some(color) = brute_tiling_color(
                &scene,
                &scene.tilings[root_tiling.index()],
                Point::new(x, y),
                0,
            ) {
                for channel in 0..3 {
                    sums[channel] += f64::from(color[channel]);
                }
                count += 1;
            }
        }
    }
    let expected = [
        (sums[0] / count as f64) as f32,
        (sums[1] / count as f64) as f32,
        (sums[2] / count as f64) as f32,
    ];
    for channel in 0..3 {
        let diff = (cell.mean[channel] - expected[channel]).abs();
        assert!(
            diff < 0.004,
            "canal {channel}: medio {:?} contra integración {:?}",
            cell.mean,
            expected
        );
    }
}

#[test]
fn random_scenes_match_exact_mode() {
    for seed in 1..=40u64 {
        let depth = 1 + (seed % 5) as usize;
        let built = random_scene(seed, depth);
        let fast =
            render_scene(&built.scene, &built.view, &Options { mode: Mode::Fast }).expect("rápido");
        let exact = render_scene(
            &built.scene,
            &built.view,
            &Options {
                mode: Mode::Exact {
                    samples: 256,
                    seed: 1000 + seed as u32,
                },
            },
        )
        .expect("exacto");
        let (mean, p99) = mean_abs_and_p99(&fast.rgb, &exact.rgb);
        assert!(
            mean <= 1.0 && p99 <= 8,
            "semilla {seed} profundidad {depth}: media {mean:.3} p99 {p99}"
        );
    }
}

#[test]
fn integer_period_matches_general_render() {
    let mut built = random_scene(7, 3);
    built.scene.tilings[built.root_tiling.index()].to_node = Matrix::identity();
    let mut with = recognize(&built.scene, &built.view).expect("reconoce");
    assert!(with.period.is_some());
    let periodic = with.render();
    with.period = None;
    let general = with.render();
    assert_eq!(periodic.rgb, general.rgb);
}

#[test]
fn non_integer_period_is_not_copied() {
    let mut built = random_scene(7, 3);
    built.scene.tilings[built.root_tiling.index()].to_node = Matrix::identity();
    let with = recognize(&built.scene, &built.view).expect("reconoce");
    assert!(with.period.is_some());
    built.scene.tilings[built.root_tiling.index()].x_step = 48.0001;
    let loose = recognize(&built.scene, &built.view).expect("reconoce");
    assert!(loose.period.is_none());
    built.scene.tilings[built.root_tiling.index()].x_step = 48.0;
    built.scene.tilings[built.root_tiling.index()].to_node =
        Matrix::new(1.0, 1e-4, 0.0, 1.0, 0.0, 0.0);
    let rotated = recognize(&built.scene, &built.view).expect("reconoce");
    assert!(rotated.period.is_none());
}

#[test]
fn line_integral_matches_polygon_clipping() {
    let (scene, _, _, _) = base_scene();
    let view = view48();
    let nest = recognize(&scene, &view).expect("reconoce");
    let start = nest.start_state();
    let mut scratch = green::Scratch::default();
    let mut rng = Rng::new(424242);
    let geom = start.geom;
    for _ in 0..400 {
        let cx = rng.range(-8.0, bbox_max() + 8.0);
        let cy = rng.range(-8.0, bbox_max() + 8.0);
        let side = rng.range(0.5, 4.0);
        let angle = rng.range(0.0, std::f64::consts::TAU);
        let shear = rng.range(-0.8, 0.8);
        let (sin, cos) = angle.sin_cos();
        let a = side * cos;
        let b = side * sin;
        let c = side * (-sin + shear * cos);
        let d = side * (cos + shear * sin);
        let corners = [(-0.5, -0.5), (0.5, -0.5), (0.5, 0.5), (-0.5, 0.5)];
        let mut quad = [(0.0, 0.0); 4];
        for (slot, (x, y)) in quad.iter_mut().zip(corners) {
            *slot = (cx + a * x + c * y, cy + b * x + d * y);
        }
        let gpoly = green::GPoly::from_quad(quad);
        let mut mpoly = area::Poly {
            pts: [(0.0, 0.0); 16],
            len: 4,
        };
        mpoly.pts[..4].copy_from_slice(&quad);
        let expected = nest
            .integrate_tiling(start.cell, &geom, &mpoly, start.area)
            .color;
        let actual = nest
            .integrate_tiling_green(start.cell, &geom, &gpoly, start.area, &mut scratch)
            .color;
        for channel in 0..3 {
            let diff = (expected[channel] - actual[channel]).abs();
            assert!(
                diff <= 1e-9,
                "canal {channel}: {diff:e} con cuadro {quad:?}"
            );
        }
    }
}

fn bbox_max() -> f64 {
    48.0
}

#[test]
fn raster_matches_pixel_area() {
    let (mut scene, _, root_tiling, _) = base_scene();
    scene.tilings[root_tiling.index()].to_node = Matrix::identity();
    let view = view48();
    let mut nest = recognize(&scene, &view).expect("reconoce");
    nest.period = None;
    assert!(nest.simple);
    let raster = nest.render();
    nest.simple = false;
    let pixel = nest.render();
    let (mean, p99) = mean_abs_and_p99(&raster.rgb, &pixel.rgb);
    assert!(mean <= 0.05 && p99 <= 1, "media {mean:.4} p99 {p99}");
}

fn base_scene() -> (Scene, StateId, TilingId, NodeId) {
    let mut scene = Scene::new();
    let kit = Kit::new(&mut scene);
    let bbox = Rect::new(0.0, 0.0, 48.0, 48.0);
    let leaf = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    add_solid_fill(&mut scene, &kit, leaf, &[bbox], [0.9, 0.9, 0.9]);
    add_solid_fill(
        &mut scene,
        &kit,
        leaf,
        &[Rect::new(8.0, 8.0, 30.0, 24.0)],
        [0.2, 0.4, 0.6],
    );
    add_stroke(
        &mut scene,
        &kit,
        leaf,
        Rect::new(4.0, 4.0, 44.0, 44.0),
        2.0,
        [0.6, 0.2, 0.1],
    );
    let root_tiling = add_tiling(&mut scene, leaf, Matrix::identity(), bbox, 48.0, 48.0);
    let path = rect_path(&mut scene, &[bbox]);
    let paint = scene.add_paint(Paint::Tiling(root_tiling));
    scene.nodes[0].ops.push(Op::Fill {
        path,
        to_node: MatrixId::from(0),
        rule: FillRule::NonZero,
        paint,
        state: kit.state,
    });
    (scene, kit.state, root_tiling, leaf)
}

fn view48() -> View {
    View {
        width: 48,
        height: 48,
        page_to_pixel: Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 48.0),
    }
}

fn assert_rejected(mutate: impl FnOnce(&mut Scene, StateId, TilingId, NodeId)) {
    let (mut scene, state, tiling, leaf) = base_scene();
    mutate(&mut scene, state, tiling, leaf);
    assert!(recognize(&scene, &view48()).is_none());
}

#[test]
fn rejects_broken_conditions() {
    let (scene, _, _, _) = base_scene();
    assert!(recognize(&scene, &view48()).is_some());

    assert_rejected(|scene, _, _, _| {
        scene.nodes[0].group = Some(Group {
            isolated: true,
            knockout: false,
        });
    });
    assert_rejected(|scene, _, _, _| {
        scene.nodes[0].bbox = Some(Rect::new(0.0, 0.0, 48.0, 48.0));
    });
    assert_rejected(|scene, state, _, _| {
        let path = scene.paths.add({
            let mut builder = PathBuilder::new();
            builder.rect(Rect::new(0.0, 0.0, 48.0, 48.0));
            builder.finish()
        });
        let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
        let style = scene.add_stroke(StrokeStyle {
            width: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 10.0,
            dash: Vec::new(),
            dash_phase: 0.0,
        });
        scene.nodes[0].ops.push(Op::Stroke {
            path,
            to_node: MatrixId::from(0),
            style,
            paint,
            state,
        });
    });
    assert_rejected(|scene, state, _, _| {
        let tiling = scene.tilings[0].clone();
        let cell = scene.add_node(Node {
            bbox: Some(tiling.bbox),
            group: None,
            ops: Vec::new(),
        });
        let tid = scene.add_tiling(Tiling { cell, ..tiling });
        let paint = scene.add_paint(Paint::Tiling(tid));
        let path = rect_path(scene, &[Rect::new(0.0, 0.0, 48.0, 48.0)]);
        scene.nodes[0].ops.push(Op::Fill {
            path,
            to_node: MatrixId::from(0),
            rule: FillRule::NonZero,
            paint,
            state,
        });
    });
    assert_rejected(|scene, state, _, _| {
        scene.states[state.index()].blend = Blend::Multiply;
    });
    assert_rejected(|scene, state, _, _| {
        scene.states[state.index()].fill_alpha = 0.5;
    });
    assert_rejected(|scene, state, _, _| {
        scene.states[state.index()].stroke_alpha = 0.5;
    });
    assert_rejected(|scene, state, _, _| {
        scene.states[state.index()].soft_mask = Some(SoftMask {
            node: scene.root,
            to_node: Matrix::identity(),
        });
    });
    assert_rejected(|scene, state, _, _| {
        let mut builder = PathBuilder::new();
        builder.cubic_to(
            Point::new(1.0, 2.0),
            Point::new(3.0, 4.0),
            Point::new(5.0, 6.0),
        );
        let path = scene.add_path(builder.finish());
        let clip = scene.add_clip(Clip {
            parent: None,
            path,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        });
        scene.states[state.index()].clip = Some(clip);
    });
    assert_rejected(|scene, state, _, _| {
        let path = rect_path(scene, &[Rect::new(0.0, 0.0, 10.0, 10.0)]);
        let clip = scene.add_clip(Clip {
            parent: None,
            path,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        });
        scene.states[state.index()].clip = Some(clip);
    });
    assert_rejected(|scene, state, _, leaf| {
        let image = scene.add_image(crate::scene::ImageSource {
            width: 1,
            height: 1,
            interpolate: false,
            data: crate::scene::ImageData::Rgb(std::sync::Arc::from([0u8, 0, 0])),
        });
        scene.nodes[leaf.index()].ops.push(Op::Image {
            image,
            to_node: MatrixId::from(0),
            state,
        });
    });
    assert_rejected(|scene, _, tiling, _| {
        scene.tilings[tiling.index()].x_step = 20.0;
    });
    assert_rejected(|scene, _, tiling, _| {
        scene.tilings[tiling.index()].y_step = 20.0;
    });
    assert_rejected(|scene, _, tiling, _| {
        scene.tilings[tiling.index()].to_node = Matrix::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    });
    assert_rejected(|scene, _, tiling, _| {
        let cell = scene.tilings[tiling.index()].cell;
        scene.nodes[cell.index()].bbox = Some(Rect::new(0.0, 0.0, 40.0, 48.0));
    });
    assert_rejected(|scene, _, tiling, _| {
        let cell = scene.tilings[tiling.index()].cell;
        scene.nodes[cell.index()].group = Some(Group {
            isolated: false,
            knockout: false,
        });
    });
    assert_rejected(|scene, state, tiling, _| {
        let cell = scene.tilings[tiling.index()].cell;
        let path = scene.paths.add({
            let mut builder = PathBuilder::new();
            builder.rect(Rect::new(4.0, 4.0, 20.0, 20.0));
            builder.finish()
        });
        let paint = scene.add_paint(Paint::Rgb([0.1, 0.2, 0.3]));
        scene.nodes[cell.index()].ops.insert(
            0,
            Op::Fill {
                path,
                to_node: MatrixId::from(0),
                rule: FillRule::EvenOdd,
                paint,
                state,
            },
        );
        scene.states.push(State {
            blend: Blend::Screen,
            ..State::default()
        });
        let bad_state = StateId::from((scene.states.len() - 1) as u32);
        if let Op::Fill { state: s, .. } = &mut scene.nodes[cell.index()].ops[0] {
            *s = bad_state;
        }
    });
    assert_rejected(|scene, _, tiling, _| {
        let cell = scene.tilings[tiling.index()].cell;
        for op in &mut scene.nodes[cell.index()].ops {
            if let Op::Stroke { style, .. } = op {
                scene.strokes[style.index()].join = LineJoin::Round;
            }
        }
    });
    assert_rejected(|scene, _, tiling, _| {
        let cell = scene.tilings[tiling.index()].cell;
        for op in &mut scene.nodes[cell.index()].ops {
            if let Op::Stroke { style, .. } = op {
                scene.strokes[style.index()].dash = vec![2.0, 1.0];
            }
        }
    });
    assert_rejected(|scene, _, tiling, _| {
        let cell = scene.tilings[tiling.index()].cell;
        for op in &mut scene.nodes[cell.index()].ops {
            if let Op::Stroke { style, .. } = op {
                scene.strokes[style.index()].miter_limit = 1.0;
            }
        }
    });
    assert_rejected(|scene, _, _, _| {
        let mut builder = PathBuilder::new();
        builder.cubic_to(
            Point::new(1.0, 2.0),
            Point::new(3.0, 4.0),
            Point::new(5.0, 6.0),
        );
        let path = scene.add_path(builder.finish());
        let paint = scene.add_paint(Paint::Rgb([0.3, 0.2, 0.1]));
        let state = scene.add_state(State::default());
        let root = scene.root;
        scene.nodes[root.index()].ops.push(Op::Fill {
            path,
            to_node: MatrixId::from(0),
            rule: FillRule::NonZero,
            paint,
            state,
        });
    });
    assert_rejected(|scene, _, tiling, _| {
        let cell = scene.tilings[tiling.index()].cell;
        let path = scene.paths.add({
            let mut builder = PathBuilder::new();
            builder.rect(Rect::new(0.0, 0.0, 10.0, 10.0));
            builder.finish()
        });
        let paint = scene.add_paint(Paint::Rgb([0.2, 0.2, 0.2]));
        let state = StateId::from(0);
        let matrix = scene.add_matrix(Matrix::new(1.0, 1.0, 0.0, 1.0, 0.0, 0.0));
        scene.nodes[cell.index()].ops.push(Op::Fill {
            path,
            to_node: matrix,
            rule: FillRule::NonZero,
            paint,
            state,
        });
    });
}

#[test]
fn phase_tables_match_direct_integration() {
    let mut checked = 0usize;
    for seed in 1..=90u64 {
        let built = random_scene(seed, 2 + (seed % 3) as usize);
        let zoom = [0.5, 1.0, 2.0][(seed % 3) as usize];
        let view = View {
            width: (48.0 * zoom) as u32,
            height: (48.0 * zoom) as u32,
            page_to_pixel: Matrix::new(zoom, 0.0, 0.0, -zoom, 0.0, 48.0 * zoom),
        };
        let Some(nest) = recognize(&built.scene, &view) else {
            continue;
        };
        let start = nest.start_state();
        let linear = start.map.linear;
        let shape = phase::Shape {
            u: (linear.a, linear.b),
            v: (linear.c, linear.d),
            area_scale: start.area,
        };
        let set = nest.phase_set(start.cell, start.geom, shape, usize::MAX);
        let mut rng = Rng::new(seed);
        let mut scratch = green::Scratch::default();
        scratch.approx = true;
        for (cell_id, entry) in set.entries() {
            let cell = &nest.cells[cell_id as usize];
            let geom = &entry.geom;
            let (u, v) = (entry.shape.u, entry.shape.v);
            let area = (u.0 * v.1 - u.1 * v.0).abs();
            let origin = (cell.xs[0], cell.ys[0]);
            let inv_step = (geom.inv_x_step, geom.inv_y_step);
            let mut total = 0.0;
            for _ in 0..200 {
                let p = (
                    origin.0 + rng.range(-2.0, 2.0) * geom.x_step,
                    origin.1 + rng.range(-2.0, 2.0) * geom.y_step,
                );
                let quad = [
                    p,
                    (p.0 + u.0, p.1 + u.1),
                    (p.0 + u.0 + v.0, p.1 + u.1 + v.1),
                    (p.0 + v.0, p.1 + v.1),
                ];
                let direct = nest.integrate_quad_area(
                    cell_id,
                    geom,
                    quad,
                    area,
                    entry.shape.area_scale,
                    &mut scratch,
                );
                let table = phase::lookup(&entry.table, origin, inv_step, p, area);
                for channel in 0..3 {
                    total += (direct.color[channel] - table.color[channel]).abs() / area;
                }
            }
            let mean = total / 600.0;
            assert!(
                mean <= 0.02,
                "semilla {seed} celda {cell_id}: error medio {mean:.4}"
            );
            checked += 1;
        }
    }
    assert!(checked >= 4, "solo {checked} tablas de fase comprobadas");
}
