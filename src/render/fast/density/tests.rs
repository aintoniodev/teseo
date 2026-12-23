use super::*;
use crate::render::{Mode, Options};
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

#[test]
fn dense_needles_stay_close_to_the_exact_drawing() {
    assert_exact(&needles(6000, spread), "bola", 1.0);
}

/// Dibuja las agujas por las dos rutas y compara la diferencia media.
fn assert_exact(triangles: &[[Point; 3]], name: &str, tolerance: f64) {
    let scene = scene(triangles, FillRule::NonZero, false);
    let drawn = recognize(&scene, &view()).unwrap().render();
    let exact = union_oracle(triangles, [0.1, 0.1, 0.35]);
    assert_close(&drawn.rgb, &exact, name, tolerance, 8);
}

/// La media dentro de la tolerancia y el 99 % de los canales a `limit` niveles
/// o menos.
fn assert_close(drawn: &[u8], exact: &[u8], name: &str, tolerance: f64, limit: u8) {
    let error = mean_error(drawn, exact);
    let mut differences: Vec<u8> = drawn
        .iter()
        .zip(exact)
        .map(|(x, y)| x.abs_diff(*y))
        .collect();
    differences.sort_unstable();
    let p99 = differences[differences.len() * 99 / 100];
    eprintln!("{name}: media {error:.3}, p99 {p99}");
    assert!(
        error <= tolerance && p99 <= limit,
        "{name}: {error}, p99 {p99}"
    );
}

/// La unión de los triángulos calculada sin atajos, como la referencia de la
/// arena (`cobertura_agujas` en `medir/referencia.py`): en 16 líneas por fila,
/// los intervalos de todos, ordenados y fundidos, con su longitud exacta.
fn union_oracle(triangles: &[[Point; 3]], tint: [f32; 3]) -> Vec<u8> {
    const LINES: usize = 16;
    let side = SIDE as usize;
    let mut coverage = vec![0.0f64; side * side];
    for line in 0..side * LINES {
        let y = (line as f64 + 0.5) / LINES as f64;
        let mut spans: Vec<(f64, f64)> = triangles
            .iter()
            .filter_map(|t| {
                let (mut left, mut right) = (f64::INFINITY, f64::NEG_INFINITY);
                for (a, b) in [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])] {
                    if (a.y <= y) != (b.y <= y) {
                        let x = a.x + (y - a.y) * (b.x - a.x) / (b.y - a.y);
                        (left, right) = (left.min(x), right.max(x));
                    }
                }
                (left < right).then_some((left.max(0.0), right.min(side as f64)))
            })
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let row = &mut coverage[line / LINES * side..][..side];
        let mut done = 0.0f64;
        for (left, right) in spans {
            let mut x = left.max(done);
            done = done.max(right);
            while x < right {
                let end = right.min(x.floor() + 1.0);
                row[x as usize] += (end - x) / LINES as f64;
                x = end;
            }
        }
    }
    coverage
        .iter()
        .flat_map(|&c| tint.map(|t| ((1.0 + c * (f64::from(t) - 1.0)) * 255.0 + 0.5) as u8))
        .collect()
}

fn mean_error(a: &[u8], b: &[u8]) -> f64 {
    let total: u64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    total as f64 / a.len() as f64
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
    // Una estrella de cinco puntas: gira siempre hacia el mismo lado, pero no
    // es convexa.
    assert!(rejected(with_extra(&|p| {
        let tip = |k: usize| {
            let (s, c) = (k as f64 * 2.0 * std::f64::consts::TAU / 5.0).sin_cos();
            Point::new(200.0 + 50.0 * c, 200.0 + 50.0 * s)
        };
        p.move_to(tip(0));
        (1..5).for_each(|k| p.line_to(tip(k)));
    })));
    // Una curva de verdad.
    assert!(rejected(with_extra(&|p| {
        p.move_to(a);
        p.cubic_to(d, b, b);
        p.line_to(c);
    })));
    // Los puentes cancelan también con par-impar, pero la unión no vale.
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

fn comb(count: usize, step: f64, x0: f64, y0: f64) -> Vec<[Point; 3]> {
    (0..count)
        .map(|i| {
            let x = x0 + i as f64 * step;
            [
                Point::new(x, y0),
                Point::new(x + 0.2, y0 + 150.0),
                Point::new(x + 0.4, y0),
            ]
        })
        .collect()
}

/// Copia `n` de la aguja, con otro vértice de partida y el redondeo de quien
/// vuelve a escribir los números.
fn rewritten(t: [Point; 3], n: usize) -> [Point; 3] {
    let nudge = (n % 3) as f64 * 1e-5;
    std::array::from_fn(|k| {
        let p = t[(n + k) % 3];
        Point::new(p.x + nudge, p.y - nudge)
    })
}

#[test]
fn repeated_needles_paint_once() {
    let once = needles(6000, spread);
    let mut many = once.clone();
    for copy in 1..6 {
        many.extend(once[..1500].iter().map(|&t| rewritten(t, copy)));
    }
    many.reverse();
    let plain = draw(&scene(&once, FillRule::NonZero, false));
    let repeated = draw(&scene(&many, FillRule::NonZero, false));
    assert!(mean_error(&plain, &repeated) < 0.05);
    assert_exact(&many, "repetidas", 1.0);
}

#[test]
fn copies_with_the_opposite_sense_keep_the_general_path() {
    let mut triangles = needles(5000, spread);
    let back: Vec<[Point; 3]> = triangles[..700]
        .iter()
        .map(|&[a, b, c]| [a, c, b])
        .collect();
    triangles.extend(back);
    assert!(recognize(&scene(&triangles, FillRule::NonZero, false), &view()).is_none());
}

#[test]
fn nearly_repeated_needles_match_the_exact_drawing() {
    let once = needles(3000, spread);
    let mut many = once.clone();
    for shift in [0.02, 0.3, 0.6] {
        many.extend(
            once.iter()
                .map(|t| t.map(|p| Point::new(p.x + shift, p.y + 0.5 * shift))),
        );
    }
    // Y otras más cortas, contenidas en las primeras.
    many.extend(once.iter().map(|&[a, b, c]| {
        let toward = |p: Point| Point::new(b.x + 0.5 * (p.x - b.x), b.y + 0.5 * (p.y - b.y));
        [toward(a), b, toward(c)]
    }));
    assert_exact(&many, "casi repetidas", 1.0);
}

#[test]
fn ordered_needles_match_the_exact_drawing() {
    let mut combs = comb(2100, 0.1, 40.0, 40.0);
    assert_exact(&comb(4400, 0.06, 40.0, 40.0), "peine solapado", 1.0);
    combs.extend(
        comb(2100, 0.1, 40.0, 40.0)
            .into_iter()
            .map(|t| t.map(|p| Point::new(p.y, p.x)).map(|p| p))
            .map(|[a, b, c]| [a, c, b]),
    );
    // Dos rejillas regulares a 90 grados no se cortan al azar, como supone la
    // combinación de las dos familias: sale 0,23 de media y 10 de p99.
    let crossed = scene(&combs, FillRule::NonZero, false);
    let drawn = draw(&crossed);
    let exact = union_oracle(&combs, [0.1, 0.1, 0.35]);
    assert_close(&drawn, &exact, "peines cruzados", 0.3, 10);
    for degrees in [44.0f64, 45.0, 46.0] {
        let turn = move |_| degrees.to_radians();
        assert_exact(&needles(5000, turn), "a 45 grados", 1.0);
    }
    let both = |i: usize| (44.5 + 2.0 * (i % 2) as f64).to_radians();
    // Casi paralelas en familias distintas: se combinan como independientes y
    // salen algo más oscuras (0,53 de media, 10 de p99; ADR 0011).
    let straddling = needles(6000, both);
    let drawn = draw(&scene(&straddling, FillRule::NonZero, false));
    let exact = union_oracle(&straddling, [0.1, 0.1, 0.35]);
    assert_close(&drawn, &exact, "a los dos lados de 45", 0.6, 10);
    for directions in [3, 5] {
        let turn = |i: usize| (i % directions) as f64 * std::f64::consts::PI / directions as f64;
        // Rejillas de pocas direcciones repartidas entre las dos familias: 0,9
        // de media y 13 de p99, con 3 líneas por píxel o con 6 (ADR 0011).
        let scene = scene(&needles(6000, turn), FillRule::NonZero, false);
        assert_close(
            &draw(&scene),
            &union_oracle(&needles(6000, turn), [0.1, 0.1, 0.35]),
            "pocas direcciones",
            1.0,
            13,
        );
    }
}

#[test]
fn thick_rays_are_not_needles() {
    let rays: Vec<[Point; 3]> = (0..64)
        .map(|i| {
            let (s, c) = (i as f64 * 0.098).sin_cos();
            let (bx, by) = (200.0 - 100.0 * c, 200.0 - 100.0 * s);
            let (tx, ty) = (200.0 + 200.0 * c, 200.0 + 200.0 * s);
            [
                Point::new(bx - 20.0 * s, by + 20.0 * c),
                Point::new(tx, ty),
                Point::new(bx + 20.0 * s, by - 20.0 * c),
            ]
        })
        .collect();
    assert!(recognize(&scene(&rays, FillRule::NonZero, false), &view()).is_none());
}

/// Tiras de un píxel: una columna de cada `step`, unidas por puentes.
fn strips(builder: &mut PathBuilder, x0: f64, step: usize) {
    let mut entries = Vec::new();
    for i in (0..40).step_by(step) {
        let x = x0 + i as f64;
        let corners =
            [(x, 10.0), (x + 1.0, 10.0), (x + 1.0, 50.0), (x, 50.0)].map(|(x, y)| Point::new(x, y));
        match entries.last() {
            None => builder.move_to(corners[0]),
            Some(_) => builder.line_to(corners[0]),
        }
        entries.push(corners[0]);
        (1..5).for_each(|k| builder.line_to(corners[k % 4]));
    }
    for &back in entries.iter().rev().skip(1) {
        builder.line_to(back);
    }
    builder.close();
}

#[test]
fn strips_beside_the_needles_are_computed_by_tiles() {
    // Las agujas de la bola quedan en el centro; las tiras, arriba.
    let ball = needles(5000, spread);
    let scene = fill_scene(FillRule::NonZero, |builder| {
        for t in &ball {
            builder.move_to(t[0]);
            builder.line_to(t[1]);
            builder.line_to(t[2]);
            builder.close();
        }
        strips(builder, 8.0, 1);
        strips(builder, 340.0, 2);
    });
    let image = recognize(&scene, &view());
    // Estas agujas giran al revés que las tiras: camino general.
    assert!(image.is_none());
    let scene = fill_scene(FillRule::NonZero, |builder| {
        for t in &ball {
            builder.move_to(t[0]);
            builder.line_to(t[2]);
            builder.line_to(t[1]);
            builder.close();
        }
        strips(builder, 8.0, 1);
        strips(builder, 340.0, 2);
    });
    let density = recognize(&scene, &view()).unwrap();
    assert!(density.exact.len() > 0);
    let image = density.render();
    let red = |x: usize, y: usize| image.rgb[(y * SIDE as usize + x) * 3];
    let ink = 26;
    for x in 0..40 {
        assert_eq!(red(8 + x, 30), ink, "macizo, columna {x}");
        assert_eq!(
            red(340 + x, 30),
            if x % 2 == 0 { ink } else { 255 },
            "rayado, columna {x}"
        );
    }
}

#[test]
fn a_crowded_row_of_even_odd_needles_is_drawn() {
    // Miles de agujas dentro de una sola fila: el camino general no la parte
    // en franjas por cada extremo y, con par-impar, no aparta ninguna aguja.
    let triangles: Vec<[Point; 3]> = (0..6000)
        .map(|i| {
            let y = 100.0 + 0.6 * (f64::from(i) * 0.618_034).fract();
            [
                Point::new(20.0, y),
                Point::new(380.0, y + 0.3),
                Point::new(20.0, y + 0.05),
            ]
        })
        .collect();
    let scene = scene(&triangles, FillRule::EvenOdd, false);
    let image = crate::render::render(&scene, &view(), &Default::default()).unwrap();
    let exact = Options {
        mode: Mode::Exact {
            samples: 256,
            seed: 1,
        },
    };
    let exact = crate::render::render(&scene, &view(), &exact).unwrap();
    assert_close(&image.rgb, &exact.rgb, "par-impar", 0.1, 1);
}

#[test]
fn a_needle_written_from_another_vertex_keeps_its_family() {
    // Isósceles a 45 grados: sus dos lados largos caen uno a cada lado.
    let triangles = needles(5000, |_| std::f64::consts::FRAC_PI_4);
    let plain = draw(&scene(&triangles, FillRule::NonZero, false));
    for start in [1, 2] {
        let turned: Vec<[Point; 3]> = triangles
            .iter()
            .map(|t| std::array::from_fn(|k| t[(start + k) % 3]))
            .collect();
        assert_eq!(plain, draw(&scene(&turned, FillRule::NonZero, false)));
    }
}

#[test]
fn a_loop_with_a_spike_is_not_convex() {
    let spiked = [
        (2.0, 3.0),
        (2.0, 4.0),
        (2.0, 0.0),
        (3.0, 1.0),
        (0.0, 3.0),
        (1.0, 0.0),
    ];
    let mut points = spiked.map(|(x, y)| Point::new(x, y));
    assert_eq!(convex_sign(&points), None);
    points.reverse();
    assert_eq!(convex_sign(&points), None);
}

#[test]
fn coordinates_out_of_reach_keep_the_general_path() {
    for far in [2e6, 1e39] {
        let mut triangles = needles(5000, spread);
        // Sigue siendo una aguja, del mismo sentido: solo la punta se va lejos.
        triangles[7] = [
            Point::new(200.0, 200.4),
            Point::new(far, 200.0),
            Point::new(200.0, 200.0),
        ];
        let mut scene = scene(&triangles, FillRule::NonZero, false);
        assert!(recognize(&scene, &view()).is_none(), "{far}");
        scene.nodes[0].ops.clear();
    }
}

#[test]
fn a_mesh_of_tiny_triangles_is_not_dropped() {
    // 2 × 2 px de triángulos de 0,03 px: todos sus lados bajo 0,05.
    let mut triangles = needles(5000, spread);
    let at = |i: u32, j: u32| Point::new(20.0 + 0.03 * f64::from(i), 20.0 + 0.03 * f64::from(j));
    for i in 0..66 {
        for j in 0..66 {
            triangles.push([at(i, j), at(i + 1, j + 1), at(i + 1, j)]);
            triangles.push([at(i, j), at(i, j + 1), at(i + 1, j + 1)]);
        }
    }
    let rejected =
        |t: &[[Point; 3]]| recognize(&scene(t, FillRule::NonZero, false), &view()).is_none();
    assert!(rejected(&triangles));
    // Unos pocos no se notan.
    assert!(!rejected(&triangles[..5100]));
}
