//! El recorte estrecho frente al modo exacto.

use super::recognize_with;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::render::{self, Mode, Options};
use crate::scene::{Clip, ClipId, FillRule, Op, Paint, PathBuilder, PathId, Scene, State};
use crate::view::View;

const SIDE: u32 = 64;

fn view() -> View {
    View {
        width: SIDE,
        height: SIDE,
        page_to_pixel: Matrix::identity(),
    }
}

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

/// Compara con el modo exacto: media ≤ 1 y p99 ≤ 8 sobre 255.
fn check(scene: &Scene) {
    let fast: Image = recognize_with(scene, &view(), 1)
        .expect("reconocida")
        .render()
        .expect("sin desbordar");
    let options = Options {
        mode: Mode::exact(256),
    };
    let exact = render::render(scene, &view(), &options).expect("exacto");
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
