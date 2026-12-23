//! El recorte estrecho frente al modo exacto.

use super::recognize_with;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::render::{self, Mode, Options};
use crate::scene::{Clip, ClipId, FillRule, Op, Paint, PathBuilder, PathId, Scene, State};
use crate::view::View;

mod limits;

const SIDE: u32 = 64;

fn polygon(scene: &mut Scene, points: &[(f64, f64)]) -> PathId {
    let mut builder = PathBuilder::new();
    builder.move_to(Point::new(points[0].0, points[0].1));
    for &(x, y) in &points[1..] {
        builder.line_to(Point::new(x, y));
    }
    builder.close();
    scene.add_path(builder.finish())
}

fn rect(scene: &mut Scene, x0: f64, y0: f64, x1: f64, y1: f64) -> PathId {
    let mut builder = PathBuilder::new();
    builder.rect(Rect::new(x0, y0, x1, y1));
    scene.add_path(builder.finish())
}

fn circle(scene: &mut Scene, cx: f64, cy: f64, r: f64) -> PathId {
    let h = r * 4.0 / 3.0 * (std::f64::consts::PI / 16.0).tan();
    let at = |k: usize| {
        let a = k as f64 * std::f64::consts::FRAC_PI_4;
        (Point::new(a.cos(), a.sin()), Point::new(-a.sin(), a.cos()))
    };
    let center = Point::new(cx, cy);
    let mut builder = PathBuilder::new();
    builder.move_to(center + at(0).0 * r);
    for k in 0..8 {
        let ((from, t0), (to, t1)) = (at(k), at(k + 1));
        builder.cubic_to(
            center + from * r + t0 * h,
            center + to * r - t1 * h,
            center + to * r,
        );
    }
    builder.close();
    scene.add_path(builder.finish())
}

fn clip(scene: &mut Scene, parent: Option<ClipId>, path: PathId, rule: FillRule) -> ClipId {
    scene.add_clip(Clip {
        parent,
        path,
        to_node: Matrix::identity(),
        rule,
    })
}

fn fill(scene: &mut Scene, path: PathId, clip: Option<ClipId>, color: [f32; 3], alpha: f32) {
    let paint = scene.add_paint(Paint::Rgb(color));
    let state = scene.add_state(State {
        clip,
        fill_alpha: alpha,
        ..State::default()
    });
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Fill {
        path,
        to_node: crate::scene::MatrixId(0),
        rule: FillRule::NonZero,
        paint,
        state,
    });
}

fn view_at(scale: u32) -> View {
    View {
        width: SIDE * scale,
        height: SIDE * scale,
        page_to_pixel: Matrix::scale(f64::from(scale), f64::from(scale)),
    }
}

/// Compara con el modo exacto: media ≤ 1 y p99 ≤ 8 sobre 255.
fn check(scene: &Scene) {
    check_at(scene, 1);
}

/// Como `check`, con la página ampliada: en 64 px casi todo es borde y el
/// error de muestrear cuatro subfilas pasa del p99.
fn check_at(scene: &Scene, scale: u32) {
    let view = view_at(scale);
    let fast: Image = recognize_with(scene, &view, 1)
        .expect("reconocida")
        .render()
        .expect("sin desbordar");
    let options = Options {
        mode: Mode::exact(256),
    };
    let exact = render::render(scene, &view, &options).expect("exacto");
    let mut diffs: Vec<u8> = fast
        .rgb
        .iter()
        .zip(&exact.rgb)
        .map(|(a, b)| a.abs_diff(*b))
        .collect();
    diffs.sort_unstable();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    let p99 = diffs[diffs.len() * 99 / 100];
    assert!(mean <= 1.0 && p99 <= 8, "media {mean}, p99 {p99}");
}

#[test]
fn nested_circles_with_full_page_fills() {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let mut parent = None;
    for i in 0..40 {
        let t = f64::from(i);
        let path = circle(
            &mut scene,
            32.0 + 3.0 * t.sin(),
            32.0 + 3.0 * t.cos(),
            30.0 - 0.5 * t,
        );
        parent = Some(clip(&mut scene, parent, path, FillRule::NonZero));
        let v = i as f32 / 40.0;
        fill(&mut scene, page, parent, [v, 1.0 - v, 0.5], 1.0);
    }
    check(&scene);
}

#[test]
fn concave_and_even_odd_clips_with_partial_fills_and_alpha() {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let star = polygon(
        &mut scene,
        &[
            (32.0, 2.0),
            (50.0, 60.0),
            (3.0, 23.0),
            (61.0, 23.0),
            (14.0, 60.0),
        ],
    );
    let comb = polygon(
        &mut scene,
        &[
            (4.0, 4.0),
            (60.0, 6.0),
            (58.0, 60.0),
            (44.0, 60.0),
            (42.0, 14.0),
            (24.0, 15.0),
            (22.0, 59.0),
            (6.0, 58.0),
        ],
    );
    let patch = rect(&mut scene, 10.3, 20.7, 50.2, 44.9);
    let dot = circle(&mut scene, 30.0, 30.0, 18.0);
    let first = clip(&mut scene, None, star, FillRule::EvenOdd);
    fill(&mut scene, page, Some(first), [0.9, 0.1, 0.1], 1.0);
    fill(&mut scene, patch, Some(first), [0.1, 0.8, 0.2], 1.0);
    let second = clip(&mut scene, Some(first), comb, FillRule::NonZero);
    fill(&mut scene, dot, Some(second), [0.1, 0.2, 0.9], 0.5);
    let third = clip(&mut scene, Some(second), dot, FillRule::NonZero);
    fill(&mut scene, patch, Some(third), [0.9, 0.9, 0.1], 0.7);
    check(&scene);
}

#[test]
fn restored_clips_paint_again_where_they_were_removed() {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let outer = circle(&mut scene, 30.0, 33.0, 28.0);
    let inner = circle(&mut scene, 40.0, 30.0, 12.0);
    let other = polygon(&mut scene, &[(2.0, 40.0), (34.0, 8.0), (40.0, 62.0)]);
    let small = rect(&mut scene, 20.5, 20.5, 45.5, 45.5);
    fill(&mut scene, page, None, [0.3, 0.3, 0.3], 1.0);
    let a = clip(&mut scene, None, outer, FillRule::NonZero);
    fill(&mut scene, page, Some(a), [0.8, 0.2, 0.2], 1.0);
    let b = clip(&mut scene, Some(a), inner, FillRule::NonZero);
    fill(&mut scene, page, Some(b), [0.2, 0.8, 0.2], 1.0);
    let c = clip(&mut scene, Some(a), other, FillRule::NonZero);
    fill(&mut scene, page, Some(c), [0.2, 0.2, 0.8], 1.0);
    fill(&mut scene, small, Some(a), [0.9, 0.9, 0.9], 0.6);
    fill(&mut scene, inner, None, [0.0, 0.0, 0.0], 0.4);
    let d = clip(&mut scene, None, small, FillRule::NonZero);
    fill(&mut scene, page, Some(d), [0.7, 0.4, 0.1], 0.5);
    check(&scene);
}

/// Un recorte que se sale por la derecha de la página: sus lados de más allá
/// no se recorren, y el tramo de la fila sigue hasta el borde.
#[test]
fn clips_crossing_the_right_edge() {
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        let mut scene = Scene::new();
        let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
        let star = polygon(
            &mut scene,
            &[
                (90.0, 32.0),
                (38.0, 40.0),
                (20.0, 90.0),
                (16.0, 34.0),
                (-30.0, 20.0),
                (30.0, 18.0),
                (40.0, -20.0),
                (44.0, 24.0),
            ],
        );
        let slant = polygon(
            &mut scene,
            &[(5.0, 3.0), (120.0, 10.0), (100.0, 61.0), (8.0, 55.0)],
        );
        // Un relleno parcial obliga a seguir por filas, el otro camino.
        let patch = rect(&mut scene, 1.0, 1.0, 9.0, 9.0);
        fill(&mut scene, patch, None, [0.0, 0.0, 0.0], 0.5);
        let a = clip(&mut scene, None, star, rule);
        fill(&mut scene, page, Some(a), [0.8, 0.2, 0.2], 1.0);
        let b = clip(&mut scene, Some(a), slant, rule);
        fill(&mut scene, page, Some(b), [0.2, 0.8, 0.2], 1.0);
        check(&scene);
    }
}

/// Estrella de `points` puntas, girada `turn` radianes.
fn star_points(points: usize, cx: f64, cy: f64, r: f64, turn: f64) -> Vec<(f64, f64)> {
    (0..2 * points)
        .map(|i| {
            let a = turn + i as f64 * std::f64::consts::PI / points as f64;
            let radius = if i % 2 == 0 { r * 1.35 } else { r * 0.8 };
            (cx + radius * a.cos(), cy + radius * a.sin())
        })
        .collect()
}

/// Muchos recortes encadenados con la página entera pintada tras cada uno.
fn onion(rule: FillRule, shape: impl FnMut(&mut Scene, usize) -> PathId) {
    onion_at(1, rule, shape);
}

fn onion_at(scale: u32, rule: FillRule, mut shape: impl FnMut(&mut Scene, usize) -> PathId) {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let mut parent = None;
    for i in 0..40 {
        let path = shape(&mut scene, i);
        parent = Some(clip(&mut scene, parent, path, rule));
        let v = i as f32 / 40.0;
        fill(
            &mut scene,
            page,
            parent,
            [v, 1.0 - v, (v * 7.0).fract()],
            1.0,
        );
    }
    check_at(&scene, scale);
}

#[test]
fn turning_stars_leave_several_spans_per_row() {
    for points in [3, 5, 8] {
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            onion(rule, |scene, i| {
                let t = i as f64;
                let (cx, cy) = (32.0 + t.sin(), 32.0 + t.cos());
                let star = star_points(points, cx, cy, 34.0 - 0.6 * t, 0.37 * t);
                polygon(scene, &star)
            });
        }
    }
}

#[test]
fn rings_with_a_hole_and_crossing_polygons() {
    onion(FillRule::EvenOdd, |scene, i| {
        let t = i as f64;
        let mut builder = PathBuilder::new();
        for (r, turn) in [(34.0 - 0.3 * t, 0.2 * t), (4.0 + 0.2 * t, -0.1 * t)] {
            let points = star_points(9, 31.0, 33.0, r, turn);
            builder.move_to(Point::new(points[0].0, points[0].1));
            for &(x, y) in &points[1..] {
                builder.line_to(Point::new(x, y));
            }
            builder.close();
        }
        scene.add_path(builder.finish())
    });
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        onion(rule, |scene, i| {
            // Un pentágono recorrido saltando vértices: sus lados se cruzan.
            let t = i as f64;
            let points: Vec<(f64, f64)> = (0..5)
                .map(|k| {
                    let a = 0.23 * t + f64::from(k) * 0.8 * std::f64::consts::PI;
                    let r = 44.0 - 0.5 * t;
                    (32.0 + r * a.cos(), 32.0 + r * a.sin())
                })
                .collect();
            polygon(scene, &points)
        });
    }
}

#[test]
fn curved_letter_clips_and_straight_curves() {
    // Una «S» gruesa de curvas y lados escritos como curvas degeneradas.
    onion_at(4, FillRule::NonZero, |scene, i| {
        let s = 1.0 - 0.004 * i as f64;
        let at = |x: f64, y: f64| Point::new(32.0 + (x - 32.0) * s, 32.0 + (y - 32.0) * s);
        let mut builder = PathBuilder::new();
        builder.move_to(at(52.0, 12.0));
        builder.cubic_to(at(20.0, -8.0), at(-6.0, 30.0), at(32.0, 34.0));
        builder.cubic_to(at(60.0, 38.0), at(36.0, 58.0), at(8.0, 46.0));
        builder.cubic_to(at(8.0, 46.0), at(8.0, 62.0), at(8.0, 62.0));
        builder.cubic_to(at(48.0, 76.0), at(78.0, 30.0), at(32.0, 26.0));
        builder.cubic_to(at(10.0, 24.0), at(30.0, 8.0), at(52.0, 24.0));
        builder.close();
        scene.add_path(builder.finish())
    });
}

/// Rellenos parciales, translúcidos y fuera de lo vivo sobre tramos partidos.
#[test]
fn partial_fills_over_split_rows() {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let comb = polygon(
        &mut scene,
        &[
            (2.0, 2.0),
            (62.0, 3.0),
            (60.0, 60.0),
            (44.0, 60.0),
            (42.0, 14.0),
            (24.0, 15.0),
            (22.0, 59.0),
            (3.0, 58.0),
        ],
    );
    let far = rect(&mut scene, 28.0, 40.0, 36.0, 50.0);
    let patch = polygon(&mut scene, &star_points(5, 20.0, 30.0, 14.0, 0.1));
    let a = clip(&mut scene, None, comb, FillRule::NonZero);
    fill(&mut scene, page, Some(a), [0.8, 0.2, 0.2], 1.0);
    fill(&mut scene, far, Some(a), [0.0, 0.0, 0.0], 1.0);
    fill(&mut scene, patch, Some(a), [0.1, 0.8, 0.2], 0.5);
    let b = clip(&mut scene, Some(a), patch, FillRule::NonZero);
    fill(&mut scene, page, Some(b), [0.1, 0.2, 0.9], 1.0);
    check_at(&scene, 4);
}
