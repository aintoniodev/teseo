use super::cache::ColorCache;
use super::torus::{torus_covariation_primitive, torus_intersection};
use super::*;
use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::render::{Mode, Options};
use crate::scene::{
    FillRule, LineCap, LineJoin, MatrixId, Node, NodeId, PaintId, PathBuilder, PathId, PathStore,
    Scene, SoftMask, State, StateId, StrokeStyle, TilingId,
};

struct Random(u64);

impl Random {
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

    fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.unit()
    }
}

fn metrics(a: &Image, b: &Image) -> (f64, u8, u8) {
    assert_eq!(a.width, b.width);
    assert_eq!(a.height, b.height);
    let mut sum = 0u64;
    let mut histogram = [0u64; 256];
    for (pa, pb) in a
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .zip(b.rgb.as_chunks::<3>().0.iter())
    {
        let mut largest = 0u8;
        for channel in 0..3 {
            let diff = pa[channel].abs_diff(pb[channel]);
            sum += u64::from(diff);
            largest = largest.max(diff);
        }
        histogram[usize::from(largest)] += 1;
    }
    let samples = a.rgb.len() as f64;
    let pixels = (a.rgb.len() / 3) as u128;
    let cutoff = (pixels * 99).div_ceil(100).max(1);
    let mut accumulated = 0u128;
    let mut p99 = 0u8;
    for (value, &count) in histogram.iter().enumerate() {
        accumulated += u128::from(count);
        if accumulated >= cutoff {
            p99 = value as u8;
            break;
        }
    }
    let max = histogram.iter().rposition(|&count| count > 0).unwrap_or(0) as u8;
    (sum as f64 / samples, p99, max)
}

fn grid_radius(p: f64, n: usize) -> usize {
    let count = (p * n as f64 - 0.5).ceil();
    count.clamp(0.0, n as f64) as usize
}

fn grid_intersection(p0: f64, p1: f64, p2: f64, delta: f64, n: usize) -> f64 {
    let step = 1.0 / n as f64;
    let count0 = grid_radius(p0, n);
    let count1 = grid_radius(p1, n);
    let mut count = 0u64;
    for row in 0..count0 {
        let y = (row as f64 + 0.5) * step;
        for col in 0..count1 {
            let x = (col as f64 + 0.5) * step;
            let value = delta - y - x;
            let z = value - value.floor();
            if z < p2 {
                count += 1;
            }
        }
    }
    count as f64 / (n * n) as f64
}

#[test]
fn torus_area_matches_fine_grid() {
    const N: usize = 2000;
    let mut rng = Random(0x51_A7_00_01);
    let mut cases = vec![
        ([0.0, 0.5, 0.5], 0.0),
        ([1.0, 0.5, 0.5], 0.999_999),
        ([0.5, 0.5, 0.5], 0.0),
        ([0.5, 0.5, 0.5], 0.999_999),
        ([1.0, 1.0, 1.0], 0.0),
        ([0.0, 0.0, 0.0], 0.5),
        ([0.75, 0.75, 0.75], 0.0),
    ];
    while cases.len() < 200 {
        let p = [
            rng.range(0.0, 1.0),
            rng.range(0.0, 1.0),
            rng.range(0.0, 1.0),
        ];
        let delta = if rng.unit() < 0.1 {
            1.0 - 1e-9
        } else if rng.unit() < 0.1 {
            0.0
        } else {
            rng.range(0.0, 1.0)
        };
        cases.push((p, delta));
    }
    for (index, (p, delta)) in cases.into_iter().enumerate() {
        let closed = torus_intersection(p[0], p[1], p[2], delta);
        let grid = grid_intersection(p[0], p[1], p[2], delta, N);
        let difference = (closed - grid).abs();
        assert!(
            difference <= 1e-3,
            "caso {index}: p={p:?} delta={delta} cerrada={closed} rejilla={grid} dif={difference}"
        );
    }
}

#[test]
fn torus_primitive_and_average_are_consistent() {
    let p = [0.73, 0.31, 0.58];
    let at_one = torus_covariation_primitive(p[0], p[1], p[2], 1.0);
    assert!(
        at_one.abs() < 1e-9,
        "la primitiva periódica no cierra: {at_one}"
    );
    let delta = 0.37;
    let h = 1e-6;
    let difference = (torus_covariation_primitive(p[0], p[1], p[2], delta + h)
        - torus_covariation_primitive(p[0], p[1], p[2], delta - h))
        / (2.0 * h);
    let covariation = torus_intersection(p[0], p[1], p[2], delta) - p[0] * p[1] * p[2];
    assert!((difference - covariation).abs() < 1e-4);
    let mean = torus_covariation_average(p[0], p[1], p[2], 0.1, 1.0);
    assert!(mean.abs() < 1e-9);
}

struct FamilyLine {
    center: Point,
    dir: Point,
    period: f64,
    phase: f64,
    ink: f64,
}

fn sample_corners(width: f64, height: f64) -> [Point; 4] {
    [
        Point::new(0.0, 0.0),
        Point::new(width, 0.0),
        Point::new(width, height),
        Point::new(0.0, height),
    ]
}

fn family_line(
    rng: &mut Random,
    normal: Point,
    offset: f64,
    dir: Point,
    period: f64,
) -> FamilyLine {
    FamilyLine {
        center: Point::new(normal.x * offset, normal.y * offset),
        dir,
        period,
        phase: rng.range(0.0, 1.0),
        ink: rng.range(0.2, 0.8),
    }
}

fn append_family(
    scene: &mut Scene,
    lines: &[FamilyLine],
    width: f64,
    paint: PaintId,
    state: StateId,
) {
    for line in lines {
        let a = line.center - line.dir * 100.0;
        let b = line.center + line.dir * 100.0;
        let mut path = PathBuilder::new();
        path.move_to(a);
        path.line_to(b);
        let path_id = scene.add_path(path.finish());
        let period = line.period;
        let style = scene.add_stroke(StrokeStyle {
            width,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 10.0,
            dash: vec![line.ink * period, (1.0 - line.ink) * period],
            dash_phase: line.phase,
        });
        scene.nodes[0].ops.push(Op::Stroke {
            path: path_id,
            to_node: MatrixId(0),
            style,
            paint,
            state,
        });
    }
}

fn random_directions_periods(
    rng: &mut Random,
    families: usize,
    relation: bool,
) -> Option<(Vec<Point>, Vec<f64>)> {
    if relation && families == 3 {
        let theta0 = rng.range(0.15, 2.95);
        let theta1 = rng.range(0.15, 2.95);
        let p0 = rng.range(0.0005, 0.0015);
        let p1 = rng.range(0.0005, 0.0015);
        let d0 = Point::new(theta0.cos(), theta0.sin());
        let d1 = Point::new(theta1.cos(), theta1.sin());
        let g0 = Point::new(d0.x / p0, d0.y / p0);
        let g1 = Point::new(d1.x / p1, d1.y / p1);
        let sign1 = if rng.unit() < 0.5 { 1.0 } else { -1.0 };
        let sign2 = if rng.unit() < 0.5 { 1.0 } else { -1.0 };
        let g2 = Point::new(
            -(g0.x + sign1 * g1.x) / sign2,
            -(g0.y + sign1 * g1.y) / sign2,
        );
        let mag = g2.x.hypot(g2.y);
        let p2 = 1.0 / mag;
        if !(0.00005..0.0018).contains(&p2) {
            return None;
        }
        let d2 = Point::new(g2.x / mag, g2.y / mag);
        let dirs = vec![d0, d1, d2];
        for first in 0..3 {
            for second in first + 1..3 {
                let cross = dirs[first].x * dirs[second].y - dirs[first].y * dirs[second].x;
                if cross.abs() < 0.05 {
                    return None;
                }
            }
        }
        return Some((dirs, vec![p0, p1, p2]));
    }
    let mut dirs = Vec::with_capacity(families);
    let mut periods = Vec::with_capacity(families);
    for _ in 0..families {
        let theta = rng.range(0.0, std::f64::consts::PI);
        dirs.push(Point::new(theta.cos(), theta.sin()));
        periods.push(rng.range(0.0004, 0.0016));
    }
    Some((dirs, periods))
}

fn family_specs(
    rng: &mut Random,
    dirs: &[Point],
    periods: &[f64],
    width: f64,
    w: f64,
    h: f64,
) -> Vec<Vec<FamilyLine>> {
    let corners = sample_corners(w, h);
    let mut all = Vec::new();
    for (family, dir) in dirs.iter().enumerate() {
        let normal = Point::new(-dir.y, dir.x);
        let mut min_n = f64::INFINITY;
        let mut max_n = f64::NEG_INFINITY;
        for &corner in &corners {
            let value = normal.x * corner.x + normal.y * corner.y;
            min_n = min_n.min(value);
            max_n = max_n.max(value);
        }
        let spacing = width + rng.range(0.6, 1.8);
        let base = min_n - spacing * rng.range(0.2, 1.2);
        let count = ((max_n - base) / spacing).floor() as usize + 2;
        let mut lines = Vec::with_capacity(count);
        for index in 0..count {
            let offset = base + index as f64 * spacing;
            lines.push(family_line(rng, normal, offset, *dir, periods[family]));
        }
        for index in (1..lines.len()).rev() {
            let swap = (rng.next() as usize) % (index + 1);
            lines.swap(index, swap);
        }
        all.push(lines);
    }
    all
}

fn random_scene(
    rng: &mut Random,
    families: usize,
    relation: bool,
    w: f64,
    h: f64,
) -> Option<Scene> {
    let (dirs, periods) = random_directions_periods(rng, families, relation)?;
    let width = rng.range(1.4, 2.8);
    let specs = family_specs(rng, &dirs, &periods, width, w, h);
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let palette = [[0.95, 0.68, 0.68], [0.68, 0.95, 0.68], [0.68, 0.68, 0.95]];
    for family in 0..families {
        let paint = scene.add_paint(Paint::Rgb(palette[family]));
        append_family(&mut scene, &specs[family], width, paint, state);
    }
    Some(scene)
}

fn identity_view(width: u32, height: u32) -> View {
    View {
        width,
        height,
        page_to_pixel: Matrix::identity(),
    }
}

#[test]
fn synthetic_families_match_exact_mode() {
    let view = identity_view(12, 12);
    let mut rng = Random(0x1234_5678);
    let cases = [
        (1, false, 12),
        (2, false, 12),
        (3, true, 18),
        (3, false, 18),
    ];
    let mut checked = 0usize;
    for (families, relation, wanted) in cases {
        let mut done = 0usize;
        while done < wanted {
            let Some(scene) = random_scene(&mut rng, families, relation, 12.0, 12.0) else {
                continue;
            };
            let Some(hatch) = recognize_legacy(&scene, &view) else {
                continue;
            };
            let image = hatch.render();
            let exact = crate::render::render(
                &scene,
                &view,
                &Options {
                    mode: Mode::Exact {
                        samples: 8_192,
                        seed: 7,
                    },
                },
            )
            .unwrap();
            let (mean, p99, max) = metrics(&image, &exact);
            assert!(
                mean <= 1.0 && p99 <= 8,
                "familias={families} relacion={relation} caso={checked}: mean={mean} p99={p99} max={max}"
            );
            done += 1;
            checked += 1;
        }
    }
    assert_eq!(checked, 60);
}

fn product_scene(rng: &mut Random) -> Scene {
    let w = 32.0;
    let h = 32.0;
    let angle0 = 0.0f64;
    let angle1 = std::f64::consts::PI / 3.0;
    let angle2 = 2.0 * std::f64::consts::PI / 3.0;
    let dirs = [
        Point::new(angle0.cos(), angle0.sin()),
        Point::new(angle1.cos(), angle1.sin()),
        Point::new(angle2.cos(), angle2.sin()),
    ];
    let width = 4.0;
    let period = 0.001;
    let corners = sample_corners(w, h);
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let palette = [[0.95, 0.05, 0.05], [0.05, 0.95, 0.05], [0.05, 0.05, 0.95]];
    for family in 0..3 {
        let dir = dirs[family];
        let normal = Point::new(-dir.y, dir.x);
        let mut min_n = f64::INFINITY;
        let mut max_n = f64::NEG_INFINITY;
        for corner in corners {
            let value = normal.x * corner.x + normal.y * corner.y;
            min_n = min_n.min(value);
            max_n = max_n.max(value);
        }
        let spacing = width;
        let base = min_n - spacing * 0.5 - 0.1 * spacing;
        let count = ((max_n - base) / spacing).floor() as usize + 2;
        let mut lines = Vec::with_capacity(count);
        for index in 0..count {
            let offset = base + index as f64 * spacing;
            let center = Point::new(normal.x * offset, normal.y * offset);
            lines.push(FamilyLine {
                center,
                dir,
                period,
                phase: rng.range(0.0, 1.0),
                ink: rng.range(0.48, 0.52),
            });
        }
        let paint = scene.add_paint(Paint::Rgb(palette[family]));
        append_family(&mut scene, &lines, width, paint, state);
    }
    scene
}

#[test]
fn product_of_inks_fails_equilateral_check() {
    let view = identity_view(32, 32);
    let mut rng = Random(0xABC0_1234);
    let scene = product_scene(&mut rng);
    let hatch = recognize_legacy(&scene, &view).expect("trama de 0, 60 y 120 grados");
    let exact = crate::render::render(
        &scene,
        &view,
        &Options {
            mode: Mode::Exact {
                samples: 16_384,
                seed: 11,
            },
        },
    )
    .unwrap();
    let image = hatch.render();
    let (mean, p99, max) = metrics(&image, &exact);
    assert!(
        mean <= 1.0 && p99 <= 8,
        "trama: mean={mean} p99={p99} max={max}"
    );
    let mut product = recognize_legacy(&scene, &view).expect("trama");
    product.relation = None;
    let product_image = product.render();
    let (pmean, pp99, pmax) = metrics(&product_image, &exact);
    assert!(
        pmean > 1.0 || pp99 > 8,
        "el producto de tintas pasó el filtro: mean={pmean} p99={pp99} max={pmax}"
    );
}

fn dash_style(width: f64, dash: Vec<f64>, phase: f64) -> StrokeStyle {
    StrokeStyle {
        width,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 10.0,
        dash,
        dash_phase: phase,
    }
}

fn push_line(
    scene: &mut Scene,
    from: Point,
    to: Point,
    style: StrokeStyle,
    paint: PaintId,
    state: StateId,
) {
    let mut path = PathBuilder::new();
    path.move_to(from);
    path.line_to(to);
    let path_id = scene.add_path(path.finish());
    let style_id = scene.add_stroke(style);
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Stroke {
        path: path_id,
        to_node: MatrixId(0),
        style: style_id,
        paint,
        state,
    });
}

fn base_scene() -> Scene {
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let paint = scene.add_paint(Paint::Rgb([0.8, 0.2, 0.1]));
    push_line(
        &mut scene,
        Point::new(-50.0, 10.0),
        Point::new(50.0, 10.0),
        dash_style(2.0, vec![0.0005, 0.0005], 0.0),
        paint,
        state,
    );
    scene
}

fn base_view() -> View {
    identity_view(32, 32)
}

#[test]
fn recognition_accepts_base_variants() {
    let view = base_view();
    assert!(recognize(&base_scene(), &view).is_some());

    let mut solid = base_scene();
    solid.strokes[0].dash.clear();
    assert!(recognize(&solid, &view).is_some());

    let mut odd = base_scene();
    odd.strokes[0].dash = vec![0.0008];
    assert!(recognize(&odd, &view).is_some());

    let mut capped = base_scene();
    capped.strokes[0].cap = LineCap::Round;
    assert!(recognize(&capped, &view).is_some());
}

#[test]
fn recognition_rejects_broken_conditions() {
    let view = base_view();
    assert!(recognize(&Scene::new(), &view).is_none());

    let mut non_stroke = base_scene();
    let root = non_stroke.root;
    let state = StateId(0);
    let paint = PaintId(0);
    let path = PathId(0);
    non_stroke.nodes[root.index()].ops.push(Op::Fill {
        path,
        to_node: MatrixId(0),
        rule: FillRule::NonZero,
        paint,
        state,
    });
    assert!(recognize(&non_stroke, &view).is_none());

    let mut multi = base_scene();
    let mut path = PathBuilder::new();
    path.move_to(Point::new(-50.0, 10.0));
    path.line_to(Point::new(0.0, 10.0));
    path.line_to(Point::new(50.0, 10.0));
    let new_path = multi.add_path(path.finish());
    if let Op::Stroke { path, .. } = &mut multi.nodes[0].ops[0] {
        *path = new_path;
    }
    assert!(recognize(&multi, &view).is_none());

    let mut alpha = base_scene();
    alpha.states[0].stroke_alpha = 0.5;
    assert!(recognize(&alpha, &view).is_none());

    let mut blend = base_scene();
    blend.states[0].blend = Blend::Multiply;
    assert!(recognize(&blend, &view).is_none());

    let mut mask = base_scene();
    mask.states[0].soft_mask = Some(SoftMask {
        params: None,
        node: mask.root,
        to_node: Matrix::identity(),
    });
    assert!(recognize(&mask, &view).is_none());

    let mut tiling = base_scene();
    let bad_paint = tiling.add_paint(Paint::Tiling(TilingId(0)));
    if let Op::Stroke { paint, .. } = &mut tiling.nodes[0].ops[0] {
        *paint = bad_paint;
    }
    assert!(recognize(&tiling, &view).is_none());

    let mut bbox_scene = base_scene();
    bbox_scene.nodes[0].bbox = Some(crate::geom::Rect::new(0.0, 0.0, 1.0, 1.0));
    assert!(recognize(&bbox_scene, &view).is_none());
}

#[test]
fn recognition_checks_endpoints_and_caps() {
    let view = base_view();
    let mut visible = base_scene();
    visible.paths = PathStore::new();
    let mut path = PathBuilder::new();
    path.move_to(Point::new(-50.0, 10.0));
    path.line_to(Point::new(10.0, 10.0));
    let new_path = visible.add_path(path.finish());
    if let Op::Stroke { path, .. } = &mut visible.nodes[0].ops[0] {
        *path = new_path;
    }
    assert!(recognize(&visible, &view).is_none());

    let mut capped = base_scene();
    capped.strokes[0].cap = LineCap::Square;
    let mut short = PathBuilder::new();
    short.move_to(Point::new(-50.0, 10.0));
    short.line_to(Point::new(5.0, 10.0));
    let short_path = capped.add_path(short.finish());
    if let Op::Stroke { path, .. } = &mut capped.nodes[0].ops[0] {
        *path = short_path;
    }
    assert!(recognize(&capped, &view).is_none());
}

#[test]
fn recognition_checks_dash_and_period() {
    let view = base_view();
    let mut bad_dash = base_scene();
    bad_dash.strokes[0].dash = vec![0.0004, 0.0003, 0.0002, 0.0001];
    assert!(recognize(&bad_dash, &view).is_some());

    let mut zero_gap = base_scene();
    zero_gap.strokes[0].dash = vec![0.001, 0.0];
    assert!(recognize(&zero_gap, &view).is_none());

    let mut negative = base_scene();
    negative.strokes[0].dash = vec![-0.001, 0.001];
    assert!(recognize(&negative, &view).is_none());

    let mut long_period = base_scene();
    long_period.strokes[0].dash = vec![0.001, 0.001];
    assert!(recognize(&long_period, &view).is_none());

    let mut short_period = base_scene();
    short_period.strokes[0].dash = vec![0.0009, 0.0009];
    assert!(recognize(&short_period, &view).is_some());
}

#[test]
fn recognition_checks_clips() {
    let view = base_view();
    let mut covering = base_scene();
    let mut path = PathBuilder::new();
    path.rect(crate::geom::Rect::new(-2.0, -2.0, 34.0, 34.0));
    let clip_path = covering.add_path(path.finish());
    let clip = covering.add_clip(crate::scene::Clip {
        parent: None,
        path: clip_path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    covering.states[0].clip = Some(clip);
    assert!(recognize(&covering, &view).is_some());

    let mut small = base_scene();
    let mut path = PathBuilder::new();
    path.rect(crate::geom::Rect::new(0.0, 0.0, 10.0, 10.0));
    let clip_path = small.add_path(path.finish());
    let clip = small.add_clip(crate::scene::Clip {
        parent: None,
        path: clip_path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    small.states[0].clip = Some(clip);
    assert!(recognize(&small, &view).is_none());

    let mut triangle = base_scene();
    let mut path = PathBuilder::new();
    path.move_to(Point::new(-2.0, -2.0));
    path.line_to(Point::new(34.0, -2.0));
    path.line_to(Point::new(0.0, 34.0));
    path.close();
    let clip_path = triangle.add_path(path.finish());
    let clip = triangle.add_clip(crate::scene::Clip {
        parent: None,
        path: clip_path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    triangle.states[0].clip = Some(clip);
    assert!(recognize(&triangle, &view).is_none());
}

fn add_parallel_line(scene: &mut Scene, y: f64, width: f64) {
    let paint = PaintId(0);
    let state = StateId(0);
    push_line(
        scene,
        Point::new(-50.0, y),
        Point::new(50.0, y),
        dash_style(width, vec![0.0005, 0.0005], 0.0),
        paint,
        state,
    );
}

#[test]
fn recognition_checks_families_and_overlap() {
    let view = base_view();
    let mut too_many = base_scene();
    let paint = PaintId(0);
    let state = StateId(0);
    for angle in [0.4f64, 0.9, 1.4] {
        let dir = Point::new(angle.cos(), angle.sin());
        let normal = Point::new(-dir.y, dir.x);
        let center = Point::new(normal.x * 12.0, normal.y * 12.0);
        push_line(
            &mut too_many,
            center - dir * 100.0,
            center + dir * 100.0,
            dash_style(2.0, vec![0.0005, 0.0005], 0.0),
            paint,
            state,
        );
    }
    assert!(recognize(&too_many, &view).is_none());

    let mut interleaved = base_scene();
    push_line(
        &mut interleaved,
        Point::new(10.0, -50.0),
        Point::new(10.0, 50.0),
        dash_style(2.0, vec![0.0005, 0.0005], 0.0),
        paint,
        state,
    );
    add_parallel_line(&mut interleaved, 14.0, 2.0);
    assert!(recognize(&interleaved, &view).is_none());

    let mut overlap = base_scene();
    add_parallel_line(&mut overlap, 10.5, 2.0);
    assert!(recognize(&overlap, &view).is_none());

    let mut touch = base_scene();
    add_parallel_line(&mut touch, 12.001, 2.0);
    assert!(recognize(&touch, &view).is_some());

    let mut overlap_tiny = base_scene();
    add_parallel_line(&mut overlap_tiny, 11.999, 2.0);
    assert!(recognize(&overlap_tiny, &view).is_some());

    let mut bad_width = base_scene();
    bad_width.strokes[0].width = 0.0;
    assert!(recognize(&bad_width, &view).is_none());
}

fn render_single_thread(hatch: &Hatch) -> Image {
    let width = hatch.width as usize;
    let height = hatch.height as usize;
    let mut rgb = vec![0u8; width * height * 3];
    let mut cache = ColorCache::with_capacity((height * width / 3).max(256));
    let mut sums = vec![0.0f32; width * 3];
    let mut row = vec![0u8; width * 3];
    for y in 0..height {
        hatch.render_row(y as u32, &mut sums, &mut cache);
        finish_row(&sums, &mut row);
        let start = y * width * 3;
        rgb[start..start + width * 3].copy_from_slice(&row);
    }
    Image {
        width: hatch.width,
        height: hatch.height,
        rgb,
    }
}

/// Reconoce la trama sin el modelo del centro de píxel, para probar el de
/// coberturas, que sigue dibujando las tramas que no lo cumplen.
fn recognize_legacy(scene: &Scene, view: &View) -> Option<Hatch> {
    recognize(scene, view).map(|mut hatch| {
        hatch.center = false;
        hatch
    })
}

fn render_one_thread(hatch: &Hatch) -> Image {
    if hatch.center {
        return super::fast::render_center_single(hatch);
    }
    if hatch.fast {
        return super::fast::render_fast_single(hatch);
    }
    render_single_thread(hatch)
}

fn three_family_fixture(
    rng: &mut Random,
    width: f64,
    spacing: f64,
    dash: &[f64],
    phase: f64,
    cap: LineCap,
) -> Scene {
    let angles = [
        0.0f64,
        -std::f64::consts::FRAC_PI_3,
        -2.0 * std::f64::consts::FRAC_PI_3,
    ];
    let corners = sample_corners(16.0, 16.0);
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let palette = [[0.85, 0.15, 0.2], [0.1, 0.7, 0.25], [0.15, 0.25, 0.85]];
    for (family, angle) in angles.into_iter().enumerate() {
        let dir = Point::new(angle.cos(), angle.sin());
        let normal = Point::new(-dir.y, dir.x);
        let mut min_n = f64::INFINITY;
        let mut max_n = f64::NEG_INFINITY;
        for &corner in &corners {
            let value = normal.x * corner.x + normal.y * corner.y;
            min_n = min_n.min(value);
            max_n = max_n.max(value);
        }
        let count = ((max_n - min_n) / spacing).ceil() as usize + 3;
        let base = min_n - spacing;
        let paint = scene.add_paint(Paint::Rgb(palette[family]));
        let mut lines = Vec::with_capacity(count);
        for index in 0..count {
            let offset = base + index as f64 * spacing;
            lines.push(FamilyLine {
                center: Point::new(normal.x * offset, normal.y * offset),
                dir,
                period: dash.iter().sum::<f64>() / (dash.len().max(2) as f64 / 2.0),
                phase: phase + rng.range(0.0, 1.0),
                ink: 0.5,
            });
        }
        for line in &lines {
            let a = line.center - line.dir * 100.0;
            let b = line.center + line.dir * 100.0;
            let mut path = PathBuilder::new();
            path.move_to(a);
            path.line_to(b);
            let path_id = scene.add_path(path.finish());
            let style = scene.add_stroke(StrokeStyle {
                width,
                cap,
                join: LineJoin::Miter,
                miter_limit: 10.0,
                dash: dash.to_vec(),
                dash_phase: line.phase,
            });
            scene.nodes[0].ops.push(Op::Stroke {
                path: path_id,
                to_node: MatrixId(0),
                style,
                paint,
                state,
            });
        }
    }
    scene
}

#[test]
fn fast_path_handles_phases_caps_and_multi_segment_dashes() {
    let view = identity_view(12, 12);
    let mut rng = Random(0x51_71_19_01);
    let cases: [(&[f64], f64, LineCap); 8] = [
        (&[0.0006, 0.0004], 0.0, LineCap::Butt),
        (&[0.0006, 0.0004], 0.37, LineCap::Butt),
        (&[0.0006, 0.0004], 0.81, LineCap::Round),
        (&[0.0006, 0.0004], 0.22, LineCap::Square),
        (&[0.0002, 0.0002, 0.0003, 0.0003], 0.0, LineCap::Butt),
        (&[0.0002, 0.0002, 0.0003, 0.0003], 0.61, LineCap::Butt),
        (&[0.0009, 0.0001], 0.5, LineCap::Butt),
        (&[0.0001, 0.0009], 0.13, LineCap::Butt),
    ];
    for (index, (dash, phase, cap)) in cases.into_iter().enumerate() {
        let scene = three_family_fixture(&mut rng, 2.5, 2.5, dash, phase, cap);
        let hatch = recognize_legacy(&scene, &view).expect("trama reconocida");
        if dash.len() <= 2 {
            assert!(hatch.fast, "caso {index} debía usar el camino rápido");
        } else {
            assert!(!hatch.fast, "caso {index} usa el camino de varios tramos");
        }
        let image = hatch.render();
        let exact = crate::render::render(
            &scene,
            &view,
            &Options {
                mode: Mode::Exact {
                    samples: 16_384,
                    seed: 17 + index as u32,
                },
            },
        )
        .unwrap();
        let (mean, p99, max) = metrics(&image, &exact);
        assert!(
            mean <= 1.0 && p99 <= 8,
            "caso {index}: mean={mean} p99={p99} max={max}"
        );
    }
}

#[test]
fn dash_periods_and_proportions_average_without_bias() {
    let view = identity_view(10, 10);
    let periods = [1e-6, 1e-4, 1.8e-3];
    let inks = [0.05f64, 0.25, 0.5, 0.75, 0.95];
    let mut rng = Random(0x9A_11_22_33);
    for &period in &periods {
        for &ink in &inks {
            let dash = [period * ink, period * (1.0 - ink)];
            let scene = three_family_fixture(&mut rng, 4.5, 4.5, &dash, 0.31, LineCap::Butt);
            let hatch = recognize_legacy(&scene, &view).expect("trama");
            assert!(hatch.fast);
            let image = hatch.render();
            let exact_a = crate::render::render(
                &scene,
                &view,
                &Options {
                    mode: Mode::Exact {
                        samples: 32_768,
                        seed: 3,
                    },
                },
            )
            .unwrap();
            let exact_b = crate::render::render(
                &scene,
                &view,
                &Options {
                    mode: Mode::Exact {
                        samples: 32_768,
                        seed: 4,
                    },
                },
            )
            .unwrap();
            let mut abs_sum = 0.0f64;
            let mut signed_sum = 0.0f64;
            for i in 0..image.rgb.len() {
                let expected = 0.5 * (f64::from(exact_a.rgb[i]) + f64::from(exact_b.rgb[i]));
                let diff = f64::from(image.rgb[i]) - expected;
                abs_sum += diff.abs();
                signed_sum += diff;
            }
            let count = image.rgb.len() as f64;
            let mean = abs_sum / count;
            let bias = signed_sum / count;
            assert!(
                mean <= 1.0,
                "period={period} ink={ink}: error medio={mean} sesgo={bias}"
            );
            assert!(bias.abs() <= 0.5, "sesgo={bias} period={period} ink={ink}");
        }
    }
}

#[test]
fn large_dashes_fall_back_to_general_path() {
    let view = identity_view(10, 10);
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let paint = scene.add_paint(Paint::Rgb([0.8, 0.2, 0.1]));
    push_line(
        &mut scene,
        Point::new(-20.0, 5.0),
        Point::new(30.0, 5.0),
        StrokeStyle {
            width: 2.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 10.0,
            dash: vec![1.0, 1.0],
            dash_phase: 0.0,
        },
        paint,
        state,
    );
    let hatch = recognize(&scene, &view);
    assert!(
        hatch.is_none(),
        "un periodo de 2 px no debe entrar en hatch"
    );
    let fast = crate::render::fast::render(&scene, &view, &Options { mode: Mode::Fast }).unwrap();
    let exact = crate::render::render(
        &scene,
        &view,
        &Options {
            mode: Mode::Exact {
                samples: 16_384,
                seed: 5,
            },
        },
    )
    .unwrap();
    let (mean, p99, max) = metrics(&fast, &exact);
    assert!(
        mean <= 1.0 && p99 <= 8,
        "general: mean={mean} p99={p99} max={max}"
    );
}

#[test]
fn byte_identical_with_one_thread_and_all() {
    let view = identity_view(32, 32);
    let mut rng = Random(0x7777_1111);
    let scene = product_scene(&mut rng);
    let hatch = recognize_legacy(&scene, &view).expect("trama");
    let all = hatch.render();
    let one = render_one_thread(&hatch);
    assert_eq!(all, one);
    let synthesized = base_scene();
    let hatch = recognize_legacy(&synthesized, &base_view()).expect("trama");
    assert_eq!(hatch.render(), render_one_thread(&hatch));
}

fn synchronized_three_family_fixture(
    width: f64,
    spacing: f64,
    dash: &[f64],
    phase: f64,
    cap: LineCap,
) -> Scene {
    let angles = [
        0.0f64,
        -std::f64::consts::FRAC_PI_3,
        -2.0 * std::f64::consts::FRAC_PI_3,
    ];
    let corners = sample_corners(16.0, 16.0);
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let palette = [[0.85, 0.15, 0.2], [0.1, 0.7, 0.25], [0.15, 0.25, 0.85]];
    for (family, angle) in angles.into_iter().enumerate() {
        let dir = Point::new(angle.cos(), angle.sin());
        let normal = Point::new(-dir.y, dir.x);
        let mut min_n = f64::INFINITY;
        let mut max_n = f64::NEG_INFINITY;
        for &corner in &corners {
            let value = normal.x * corner.x + normal.y * corner.y;
            min_n = min_n.min(value);
            max_n = max_n.max(value);
        }
        let count = ((max_n - min_n) / spacing).ceil() as usize + 3;
        let base = min_n - spacing;
        let paint = scene.add_paint(Paint::Rgb(palette[family]));
        let mut lines = Vec::with_capacity(count);
        for index in 0..count {
            let offset = base + index as f64 * spacing;
            lines.push(FamilyLine {
                center: Point::new(normal.x * offset, normal.y * offset),
                dir,
                period: dash.iter().sum::<f64>() / (dash.len().max(2) as f64 / 2.0),
                phase,
                ink: 0.5,
            });
        }
        for line in &lines {
            let a = line.center - line.dir * 100.0;
            let b = line.center + line.dir * 100.0;
            let mut path = PathBuilder::new();
            path.move_to(a);
            path.line_to(b);
            let path_id = scene.add_path(path.finish());
            let style = scene.add_stroke(StrokeStyle {
                width,
                cap,
                join: LineJoin::Miter,
                miter_limit: 10.0,
                dash: dash.to_vec(),
                dash_phase: line.phase,
            });
            scene.nodes[0].ops.push(Op::Stroke {
                path: path_id,
                to_node: MatrixId(0),
                style,
                paint,
                state,
            });
        }
    }
    scene
}

#[test]
fn synchronized_phases_use_coverage_path_and_match_exact() {
    let view = identity_view(12, 12);
    let scene = synchronized_three_family_fixture(2.5, 2.5, &[0.0006, 0.0004], 0.37, LineCap::Butt);
    let hatch = recognize_legacy(&scene, &view).expect("trama");
    assert!(hatch.fast);
    assert!(fast::phases_synchronized(&hatch));
    let image = hatch.render();
    assert_eq!(image, render_one_thread(&hatch));
    let exact = crate::render::render(
        &scene,
        &view,
        &Options {
            mode: Mode::Exact {
                samples: 16_384,
                seed: 23,
            },
        },
    )
    .unwrap();
    let (mean, p99, max) = metrics(&image, &exact);
    assert!(
        mean <= 1.0 && p99 <= 8,
        "sincronizada: mean={mean} p99={p99} max={max}"
    );
}

#[test]
fn dash_period_just_below_and_above_threshold() {
    let view = identity_view(12, 12);
    let mut rng = Random(0x5EED_0005);
    for (factor, recognized) in [(0.98, true), (1.02, false)] {
        let period = MAX_PERIOD_PX * factor;
        let dash = [0.7 * period, 0.3 * period];
        let scene = three_family_fixture(&mut rng, 2.5, 2.5, &dash, 0.13, LineCap::Butt);
        let hatch = recognize(&scene, &view);
        assert_eq!(
            hatch.is_some(),
            recognized,
            "periodo {period} px: se esperaba recognized={recognized}"
        );
        if let Some(hatch) = hatch {
            let image = hatch.render();
            assert_eq!(image.rgb.len(), 12 * 12 * 3);
        } else {
            let general = crate::render::render(&scene, &view, &Options::default()).unwrap();
            assert_eq!(general.rgb.len(), 12 * 12 * 3);
        }
    }
}

fn dummy_family(g: Point) -> Family {
    Family {
        normal: Point::new(0.0, 1.0),
        inv_nx: 0.0,
        g: Some(g),
        strips: Vec::new(),
        bounds: Vec::new(),
        fast_ink: Vec::new(),
        fast_shift: Vec::new(),
    }
}

#[test]
fn two_families_with_related_phases_fall_back_to_general_path() {
    let related = vec![
        dummy_family(Point::new(1000.0, 0.0)),
        dummy_family(Point::new(-999.99, 5.0)),
    ];
    assert!(detect_relation(&related).is_err());
    let independent = vec![
        dummy_family(Point::new(1000.0, 0.0)),
        dummy_family(Point::new(-300.0, 800.0)),
    ];
    assert!(detect_relation(&independent).is_ok());
}

/// Dibujar mientras se reconoce, con los hilos ya arrancados, da lo mismo
/// byte a byte que reconocer y dibujar con un hilo, por el camino rápido y por
/// los demás.
#[test]
fn render_while_recognizing_matches_one_thread() {
    let view = identity_view(40, 40);
    let mut rng = Random(0x0b_5e_55_ed);
    let cases: [(&[f64], f64); 3] = [
        (&[0.0006, 0.0004], 0.0),
        (&[0.0009, 0.0001], 0.5),
        (&[0.0002, 0.0002, 0.0003, 0.0003], 0.61),
    ];
    for (index, (dash, phase)) in cases.into_iter().enumerate() {
        let scene = three_family_fixture(&mut rng, 2.5, 2.5, dash, phase, LineCap::Butt);
        let hatch = recognize(&scene, &view).expect("trama reconocida");
        let expected = render_one_thread(&hatch);
        let image = super::recognize_and_render(&scene, &view).expect("trama dibujada");
        assert_eq!(image.rgb, expected.rgb, "caso {index}");
    }
    assert!(super::recognize_and_render(&Scene::new(), &view).is_none());
}

/// Tonos y colores de `ref_guiones` en `medir/referencia.py` y `generar.py`.
const ARENA_FAMILIES: [(f64, [f64; 3]); 3] = [
    (0.0, [0.0, 0.55, 0.8]),
    (60.0, [0.85, 0.1, 0.45]),
    (120.0, [0.95, 0.75, 0.0]),
];

fn arena_ink(line: usize, lines: usize, family: usize) -> f64 {
    let turns = (line as f64 / lines as f64) * (3 + 2 * family) as f64;
    0.5 + 0.45 * (2.0 * std::f64::consts::PI * turns).sin()
}

/// Escena de la arena en pequeño: tres familias de `lines` líneas gruesas
/// con guiones de periodo `period`, en una página cuadrada de lado `side`.
fn arena_scene(side: f64, lines: usize, period: f64) -> Scene {
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let length = side * 1.5;
    let width = length / lines as f64;
    for (family, (angle, color)) in ARENA_FAMILIES.into_iter().enumerate() {
        let (sin, cos) = angle.to_radians().sin_cos();
        let matrix = scene.add_matrix(Matrix::new(cos, sin, -sin, cos, side / 2.0, side / 2.0));
        let paint = scene.add_paint(Paint::Rgb(color.map(|c| c as f32)));
        for line in 0..lines {
            let y = -length / 2.0 + (line as f64 + 0.5) * width;
            let ink = period * arena_ink(line, lines, family);
            let mut path = PathBuilder::new();
            path.move_to(Point::new(-length / 2.0, y));
            path.line_to(Point::new(length / 2.0, y));
            let path = scene.add_path(path.finish());
            let style = scene.add_stroke(dash_style(width, vec![ink, period - ink], 0.0));
            scene.nodes[0].ops.push(Op::Stroke {
                path,
                to_node: matrix,
                style,
                paint,
                state,
            });
        }
    }
    scene
}

/// La página con el origen abajo a la izquierda, como la de un PDF.
fn page_view(side: u32) -> View {
    View {
        width: side,
        height: side,
        page_to_pixel: Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, f64::from(side)),
    }
}

/// Porte directo de `ref_guiones`: el tono de la franja que contiene el
/// centro de cada píxel y las familias compuestas en orden.
fn reference_stripes(side: usize, lines: usize) -> Vec<u8> {
    let length = side as f64 * 1.5;
    let mut image = vec![[1.0f64; 3]; side * side];
    for (family, (angle, color)) in ARENA_FAMILIES.into_iter().enumerate() {
        let (sin, cos) = angle.to_radians().sin_cos();
        for row in 0..side {
            for col in 0..side {
                let x = col as f64 + 0.5 - side as f64 / 2.0;
                let y = side as f64 / 2.0 - (row as f64 + 0.5);
                let w = -sin * x + cos * y;
                let line = ((w + length / 2.0) * lines as f64 / length)
                    .clamp(0.0, (lines - 1) as f64) as usize;
                let ink = arena_ink(line, lines, family);
                for (channel, value) in image[row * side + col].iter_mut().enumerate() {
                    *value = *value * (1.0 - ink) + ink * color[channel];
                }
            }
        }
    }
    image
        .into_iter()
        .flatten()
        .map(|v| (v * 255.0 + 0.5) as u8)
        .collect()
}

#[test]
fn stripes_follow_the_arena_reference_model() {
    let (side, lines) = (96u32, 24);
    let scene = arena_scene(f64::from(side), lines, 1e-4);
    let view = page_view(side);
    let hatch = recognize(&scene, &view).expect("trama");
    assert!(hatch.center);
    let image = hatch.render();
    let reference = reference_stripes(side as usize, lines);
    let worst = image
        .rgb
        .iter()
        .zip(&reference)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    assert!(worst <= 1, "diferencia máxima {worst}");
    assert_eq!(image, render_one_thread(&hatch));
}

#[test]
fn center_sampling_needs_strips_of_a_pixel_or_more() {
    let view = base_view();
    let with_width = |width: f64| {
        let mut scene = base_scene();
        scene.strokes[0].width = width;
        recognize(&scene, &view).expect("trama").center
    };
    assert!(with_width(2.0));
    assert!(with_width(1.0));
    // Un trazo de 0,3 px muestreado por su centro desaparecería en la mayoría
    // de los píxeles: sigue por el camino de coberturas.
    assert!(!with_width(0.3));
    assert!(!with_width(0.99));
    // Un trazo continuo necesita su borde suavizado.
    let mut solid = base_scene();
    solid.strokes[0].dash.clear();
    assert!(!recognize(&solid, &view).expect("trama").center);
}

#[test]
fn a_continuous_line_among_dashed_ones_is_not_sampled_by_its_center() {
    let view = identity_view(200, 200);
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
    let line = |scene: &mut Scene, x: f64, style: StrokeStyle| {
        push_line(
            scene,
            Point::new(x, -10.0),
            Point::new(x, 210.0),
            style,
            paint,
            state,
        );
    };
    line(&mut scene, 100.0, dash_style(2.0, vec![1e-5, 1e-5], 0.0));
    line(&mut scene, 102.3, dash_style(2.6, vec![], 0.0));
    let hatch = recognize(&scene, &view).expect("trama");
    assert!(
        !hatch.center,
        "una línea continua no se muestrea por su centro"
    );
    let exact = crate::render::render(
        &scene,
        &view,
        &Options {
            mode: Mode::Exact {
                samples: 16_384,
                seed: 5,
            },
        },
    )
    .unwrap();
    let (mean, p99, max) = metrics(&hatch.render(), &exact);
    assert!(
        mean <= 1.0 && p99 <= 8,
        "trama: mean={mean} p99={p99} max={max}"
    );
}

#[test]
fn gaps_between_strips_must_be_empty_or_a_pixel_wide() {
    let view = base_view();
    let centered = |gap: f64| {
        let mut scene = base_scene();
        let paint = PaintId(0);
        let state = StateId(0);
        for y in [20.0, 22.0 + gap] {
            push_line(
                &mut scene,
                Point::new(-50.0, y),
                Point::new(50.0, y),
                dash_style(2.0, vec![0.0005, 0.0005], 0.0),
                paint,
                state,
            );
        }
        recognize(&scene, &view).expect("trama").center
    };
    assert!(centered(0.0));
    assert!(centered(1.5));
    assert!(!centered(0.5));
}

#[test]
fn fine_dashes_outside_a_pattern_draw_as_tone() {
    let view = base_view();
    let mut scene = base_scene();
    scene.strokes[0].dash = vec![1e-7, 1e-7];
    // Una pieza lisa debajo impide reconocer la trama: va por el camino
    // general, que antes devolvía error con guiones tan finos.
    let mut square = PathBuilder::new();
    square.move_to(Point::new(0.0, 0.0));
    square.line_to(Point::new(4.0, 0.0));
    square.line_to(Point::new(4.0, 4.0));
    square.line_to(Point::new(0.0, 4.0));
    square.close();
    let path = scene.add_path(square.finish());
    let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
    scene.nodes[0].ops.push(Op::Fill {
        path,
        to_node: MatrixId(0),
        rule: FillRule::NonZero,
        paint,
        state: StateId(0),
    });
    assert!(recognize(&scene, &view).is_none());
    let image = crate::render::render(&scene, &view, &Options { mode: Mode::Fast }).unwrap();
    // Tono 0,5 de [0,8; 0,2; 0,1] sobre blanco, en las filas 9 y 10.
    let pixel = &image.rgb[(10 * 32 + 20) * 3..][..3];
    assert!(pixel[0].abs_diff(230) <= 1, "{pixel:?}");
    assert!(pixel[1].abs_diff(153) <= 1, "{pixel:?}");
}

/// Franjas contiguas de `width` px en dos direcciones, con patrones de cuatro
/// elementos cuyo periodo cambia un poco de una línea a otra (como al escribir
/// cada elemento redondeado) y fase propia. Devuelve la escena y, por familia,
/// su normal y sus líneas (centro sobre la normal y proporción de guion).
type Lines = Vec<(Point, Vec<(f64, f64)>)>;

fn uneven_periods(width: f64) -> (Scene, Lines) {
    let mut scene = Scene::new();
    let state = scene.add_state(State::default());
    let paint = scene.add_paint(Paint::Rgb([0.2, 0.4, 0.8]));
    let mut families = Vec::new();
    for angle in [0.3f64, 1.9] {
        let (s, c) = angle.sin_cos();
        let (dir, normal) = (Point::new(c, s), Point::new(-s, c));
        let mut lines = Vec::new();
        let count = (240.0 / width) as usize;
        for i in 0..count {
            let w = -120.0 + (i as f64 + 0.5) * width;
            let ink = 0.1 + 0.8 * (i as f64 * 0.37).fract();
            let period = 0.0005 * (1.0 + 1e-6 * (i % 7) as f64);
            let (a, b) = (0.3, 0.6);
            let dash = vec![
                ink * a * period,
                (1.0 - ink) * b * period,
                ink * (1.0 - a) * period,
                (1.0 - ink) * (1.0 - b) * period,
            ];
            let at = |u: f64| Point::new(normal.x * w + dir.x * u, normal.y * w + dir.y * u);
            let style = dash_style(width, dash, 0.0001 * (i % 5) as f64);
            push_line(&mut scene, at(-300.0), at(300.0), style, paint, state);
            lines.push((w, ink));
        }
        families.push((normal, lines));
    }
    (scene, families)
}

#[test]
fn uneven_periods_are_sampled_by_pixel_center() {
    let (scene, families) = uneven_periods(3.7);
    let drawn = recognize(&scene, &identity_view(64, 64))
        .expect("los periodos no iguales no descartan el muestreo por centro")
        .render();
    // Porte de `ref_guiones` (`medir/referencia.py`): cada familia compone en
    // orden la proporción de guion de la franja que contiene el centro.
    let color = [0.2, 0.4, 0.8];
    for (i, pixel) in drawn.rgb.as_chunks::<3>().0.iter().enumerate() {
        let (x, y) = ((i % 64) as f64 + 0.5, (i / 64) as f64 + 0.5);
        let mut expected = [1.0f64; 3];
        for (normal, lines) in &families {
            let w = normal.x * x + normal.y * y;
            let found = lines.iter().find(|(c, _)| (w - c).abs() < 0.5 * 3.7);
            if let Some(&(_, ink)) = found {
                for (value, tint) in expected.iter_mut().zip(color) {
                    *value = *value * (1.0 - ink) + ink * tint;
                }
            }
        }
        for (&value, expected) in pixel.iter().zip(expected) {
            assert!(
                (f64::from(value) - expected * 255.0).abs() <= 1.0,
                "{x} {y}"
            );
        }
    }
}

#[test]
fn uneven_periods_need_strips_of_a_pixel() {
    let (scene, _) = uneven_periods(0.6);
    assert!(recognize(&scene, &identity_view(64, 64)).is_none());
}

#[test]
fn a_hatch_inside_a_page_form_is_drawn_like_the_bare_one() {
    let (bare, _) = uneven_periods(3.7);
    let view = identity_view(64, 64);
    let expected = recognize(&bare, &view).expect("trama").render();
    let mut wrapped = bare.clone();
    let ops = std::mem::take(&mut wrapped.nodes[0].ops);
    let node = NodeId(wrapped.nodes.len() as u32);
    wrapped.nodes.push(Node {
        bbox: Some(crate::geom::Rect::new(-1.0, -1.0, 65.0, 65.0)),
        group: None,
        ops,
    });
    wrapped.nodes[0].ops.push(Op::Child {
        node,
        to_node: MatrixId(0),
        state: StateId(0),
    });
    let drawn = crate::render::fast::render(&wrapped, &view, &Default::default()).unwrap();
    assert_eq!(drawn.rgb, expected.rgb);
}
