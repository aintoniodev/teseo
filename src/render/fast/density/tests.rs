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

fn fill_scene(rule: FillRule, build: impl FnOnce(&mut PathBuilder)) -> Scene {
    let mut scene = scene(&[], rule, false);
    let mut builder = PathBuilder::new();
    build(&mut builder);
    let path = scene.add_path(builder.finish());
    if let Op::Fill { path: slot, .. } = &mut scene.nodes[0].ops[0] {
        *slot = path;
    }
    scene
}

/// Un lado recto de `from` a `to`: `l`, o una Bézier como `c`, `v` o `y`.
fn side(builder: &mut PathBuilder, from: Point, to: Point, kind: usize) {
    match kind % 4 {
        0 => builder.line_to(to),
        1 => builder.cubic_to(from, to, to),
        2 => builder.cubic_to(to, to, to),
        _ => builder.cubic_to(from, from, to),
    }
}

/// Las agujas en cadenas de `chain` por subtrazado, unidas por puentes que se
/// deshacen al final. `vertex` elige por dónde se entra en cada aguja.
fn bridged(
    triangles: &[[Point; 3]],
    chain: usize,
    vertex: impl Fn(usize) -> usize,
    curves: bool,
) -> Scene {
    fill_scene(FillRule::NonZero, |builder| {
        for (g, group) in triangles.chunks(chain).enumerate() {
            let mut entries = Vec::new();
            for (i, t) in group.iter().enumerate() {
                let n = g * chain + i;
                let v: [Point; 3] = std::array::from_fn(|k| t[(vertex(n) + k) % 3]);
                match entries.last() {
                    None => builder.move_to(v[0]),
                    Some(_) => builder.line_to(v[0]),
                }
                entries.push(v[0]);
                for k in 0..3 {
                    let kind = if curves { n + k } else { 0 };
                    side(builder, v[k], v[(k + 1) % 3], kind);
                }
            }
            for &back in entries.iter().rev().skip(1) {
                builder.line_to(back);
            }
            builder.close();
        }
    })
}

fn draw(scene: &Scene) -> Vec<u8> {
    recognize(scene, &view()).unwrap().render().rgb
}

/// Girar los vértices de un triángulo solo puede mover el redondeo.
fn assert_near(a: &[u8], b: &[u8]) {
    assert!(a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 1));
}

#[test]
fn bridges_and_straight_curves_draw_the_same_needles() {
    let triangles = needles(5000, spread);
    let plain = draw(&scene(&triangles, FillRule::NonZero, false));
    // Un puente por subtrazado, cadenas largas y todo en uno solo.
    for chain in [2, 700, 5000] {
        assert_eq!(plain, draw(&bridged(&triangles, chain, |_| 0, false)));
        assert_eq!(plain, draw(&bridged(&triangles, chain, |_| 0, true)));
    }
}

#[test]
fn bridges_may_leave_from_any_vertex() {
    let triangles = needles(5000, spread);
    let plain = draw(&scene(&triangles, FillRule::NonZero, false));
    assert_near(&plain, &draw(&bridged(&triangles, 600, |_| 2, false)));
    assert_near(&plain, &draw(&bridged(&triangles, 600, |i| i % 3, true)));
}

#[test]
fn what_does_not_split_into_needles_keeps_the_general_path() {
    let good = needles(5000, spread);
    let with_extra = |extra: &dyn Fn(&mut PathBuilder)| {
        fill_scene(FillRule::NonZero, |builder| {
            for t in &good {
                builder.move_to(t[0]);
                builder.line_to(t[1]);
                builder.line_to(t[2]);
                builder.close();
            }
            extra(builder);
        })
    };
    let [a, b, c] = good[0];
    let d = Point::new(c.x + 7.0, c.y + 3.0);
    let rejected = |scene: Scene| recognize(&scene, &view()).is_none();
    assert!(!rejected(with_extra(&|_| {})));
    // Un cuadrilátero.
    assert!(rejected(with_extra(&|p| {
        p.move_to(a);
        p.line_to(b);
        p.line_to(c);
        p.line_to(d);
    })));
    // Una curva de verdad.
    assert!(rejected(with_extra(&|p| {
        p.move_to(a);
        p.cubic_to(d, b, b);
        p.line_to(c);
    })));
    // Los puentes cancelan también con par-impar, pero el modelo no vale.
    let mut odd = bridged(&good, 500, |_| 0, false);
    if let Op::Fill { rule, .. } = &mut odd.nodes[0].ops[0] {
        *rule = FillRule::EvenOdd;
    }
    assert!(rejected(odd));
    // Muchos subtrazados que solo son ida y vuelta no son agujas.
    assert!(rejected(fill_scene(FillRule::NonZero, |p| {
        for t in &good {
            p.move_to(t[0]);
            p.line_to(t[1]);
            p.line_to(t[0]);
        }
    })));
}
