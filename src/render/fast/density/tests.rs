use super::*;
use crate::render::{self, Mode, Options};
use crate::scene::{MatrixId, PathBuilder, State};

const SIDE: u32 = 400;

fn view() -> View {
    View {
        width: SIDE,
        height: SIDE,
        page_to_pixel: Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
    }
}

/// `count` agujas de 0,05 px de base en posiciones repartidas; `turn` da el
/// ángulo de cada una.
fn needles(count: usize, turn: impl Fn(usize) -> f64) -> Vec<[Point; 3]> {
    (0..count)
        .map(|i| {
            let (sin, cos) = turn(i).sin_cos();
            let cx = 200.0 + 90.0 * (i as f64 * 0.7548).fract() - 45.0;
            let cy = 200.0 + 90.0 * (i as f64 * 0.5698).fract() - 45.0;
            let (nx, ny) = (-sin * 0.025, cos * 0.025);
            let (ax, ay) = (cx - cos * 100.0, cy - sin * 100.0);
            [
                Point::new(ax + nx, ay + ny),
                Point::new(cx + cos * 100.0, cy + sin * 100.0),
                Point::new(ax - nx, ay - ny),
            ]
        })
        .collect()
}

fn scene(triangles: &[[Point; 3]], rule: FillRule, explicit_close: bool) -> Scene {
    let mut scene = Scene::new();
    let mut builder = PathBuilder::new();
    for p in triangles {
        builder.move_to(p[0]);
        builder.line_to(p[1]);
        builder.line_to(p[2]);
        if explicit_close {
            builder.line_to(p[0]);
        }
        builder.close();
    }
    let path = scene.add_path(builder.finish());
    let state = scene.add_state(State::default());
    let paint = scene.add_paint(Paint::Rgb([0.1, 0.1, 0.35]));
    scene.nodes[scene.root.index()].ops.push(Op::Fill {
        path,
        to_node: MatrixId(0),
        rule,
        paint,
        state,
    });
    scene
}

fn spread(i: usize) -> f64 {
    i as f64 * 2.399_963
}

fn mean_red(image: &Image) -> f64 {
    let sum: u64 = image
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|p| u64::from(p[0]))
        .sum();
    sum as f64 / (image.rgb.len() / 3) as f64
}

#[test]
fn dense_needles_stay_close_to_the_exact_drawing() {
    let scene = scene(&needles(6000, spread), FillRule::NonZero, false);
    let drawn = recognize(&scene, &view()).unwrap().render();
    let options = Options {
        mode: Mode::Exact {
            samples: 16,
            seed: 1,
        },
    };
    let exact = render::render(&scene, &view(), &options).unwrap();
    let (drawn, exact) = (mean_red(&drawn), mean_red(&exact));
    assert!((drawn - exact).abs() < 4.0, "{drawn} frente a {exact}");
}

#[test]
fn explicit_closing_line_draws_the_same() {
    let triangles = needles(5000, spread);
    let draw = |explicit| {
        recognize(&scene(&triangles, FillRule::NonZero, explicit), &view())
            .unwrap()
            .render()
            .rgb
    };
    assert_eq!(draw(false), draw(true));
}

#[test]
fn other_shapes_keep_the_previous_path() {
    let good = needles(5000, spread);
    let rejected = |scene: Scene| recognize(&scene, &view()).is_none();
    assert!(rejected(scene(&good, FillRule::EvenOdd, false)));
    assert!(rejected(scene(&good[..1000], FillRule::NonZero, false)));
    // Un haz paralelo no se solapa al azar.
    let parallel = needles(5000, |_| 0.2);
    assert!(rejected(scene(&parallel, FillRule::NonZero, false)));
    let mut mixed = good.clone();
    mixed[2500].swap(0, 2);
    assert!(rejected(scene(&mixed, FillRule::NonZero, false)));
}
