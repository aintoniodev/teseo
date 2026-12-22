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

fn measure(triangles: &[[Point; 3]]) -> Vec<check::Statistic> {
    let scene = scene(triangles, FillRule::NonZero, false);
    let (path_ref, matrix, _) =
        single_fill(&scene, &scene.nodes[scene.root.index()].ops, None, &view()).unwrap();
    let grid = Grid {
        width: SIDE as usize,
        height: SIDE as usize,
    };
    match accumulate(&path_ref, &matrix, grid) {
        Some(drawn) => check::compare_by(&drawn.samples, &drawn.sheets, grid, &[64, 128, 256, 512]),
        None => Vec::new(),
    }
}

fn comb(count: usize, base: f64, height: f64, x0: f64, y0: f64) -> Vec<[Point; 3]> {
    (0..count)
        .map(|i| {
            let x = x0 + i as f64 * base;
            [
                Point::new(x, y0),
                Point::new(x + 0.5 * base, y0 + height),
                Point::new(x + base, y0),
            ]
        })
        .collect()
}

fn fan(count: usize, radius: f64) -> Vec<[Point; 3]> {
    (0..count)
        .map(|i| {
            let a = |k: f64| (k / count as f64 * std::f64::consts::TAU).sin_cos();
            let (s0, c0) = a(i as f64);
            let (s1, c1) = a(i as f64 + 1.0);
            [
                Point::new(200.0 + radius * c0, 200.0 + radius * s0),
                Point::new(200.0 + radius * c1, 200.0 + radius * s1),
                Point::new(200.0, 200.0),
            ]
        })
        .collect()
}

fn ordered(name: &str, triangles: &[[Point; 3]], expected_by_check: bool) {
    let view = view();
    let drawn = recognize(&scene(triangles, FillRule::NonZero, false), &view);
    assert!(drawn.is_none(), "{name}: debe ceder al camino general");
    if expected_by_check {
        let statistic = measure(triangles)
            .into_iter()
            .nth(3)
            .unwrap_or_else(|| panic!("{name}: lo debe descartar la comprobación"));
        assert!(!statistic.passes(), "{name}: {statistic:?}");
    }
}

#[test]
fn ordered_needles_give_way_to_the_general_path() {
    // Peine, copias, peines cruzados y tira: los descartan las condiciones de
    // dirección y de tamaño; el abanico y la bola con peine, la comprobación.
    ordered("peine", &comb(2000, 0.2, 10.0, 2.0, 100.0), false);
    ordered("peine grande", &comb(4400, 0.09, 20.0, 2.0, 100.0), false);
    ordered("copias", &vec![needles(1, spread)[0]; 500], false);
    ordered("copias grande", &vec![needles(1, spread)[0]; 5000], false);
    let mut crossed = comb(4400, 0.09, 20.0, 2.0, 100.0);
    crossed.extend(
        comb(4400, 0.09, 20.0, 2.0, 100.0)
            .into_iter()
            .map(|t| t.map(|p| Point::new(p.y + 100.0, p.x))),
    );
    ordered("peines cruzados", &crossed, false);
    // Una tira de 1000×10 px cortada en astillas de 0,5 px de base.
    let strip: Vec<[Point; 3]> = (0..2000)
        .map(|i| {
            let x = 100.0 + i as f64 * 0.5;
            [
                Point::new(x, 100.0),
                Point::new(x + 0.5, 100.0),
                Point::new(x + 0.25, 110.0),
            ]
        })
        .collect();
    ordered("tira", &strip, false);
    ordered("abanico 2000", &fan(2000, 100.0), false);
    ordered("abanico 5000", &fan(5000, 100.0), true);
    let mut ball = needles(6000, spread);
    ball.extend(comb(2200, 0.09, 200.0, 100.0, 100.0));
    ordered("bola con peine", &ball, true);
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

#[test]
fn a_random_ball_of_needles_passes_the_check() {
    let ball = needles(6000, spread);
    let statistic = measure(&ball).into_iter().nth(3).unwrap();
    assert!(statistic.passes(), "{statistic:?}");
    assert!(recognize(&scene(&ball, FillRule::NonZero, false), &view()).is_some());
}

/// Porte directo de `ref_ovillo` (`medir/referencia.py`): el área de cada
/// aguja se reparte en 2500 muestras a lo largo de su eje con peso `1 − s`.
fn reference_model(triangles: &[[Point; 3]], tint: [f32; 3]) -> Vec<u8> {
    const SAMPLES: usize = 2500;
    let side = SIDE as usize;
    let mut area = vec![0.0f64; side * side];
    for v in triangles {
        // La base es el lado más corto; la punta, el vértice opuesto.
        let d = |a: Point, b: Point| (b.x - a.x).hypot(b.y - a.y);
        let sides = [d(v[1], v[2]), d(v[2], v[0]), d(v[0], v[1])];
        let apex = (0..3)
            .min_by(|&i, &j| sides[i].total_cmp(&sides[j]))
            .unwrap();
        let (a, b) = (v[(apex + 1) % 3], v[(apex + 2) % 3]);
        let base = Point::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y));
        let (width, length) = (d(a, b), d(base, v[apex]));
        for k in 0..SAMPLES {
            let s = (k as f64 + 0.5) / SAMPLES as f64;
            let x = base.x + (v[apex].x - base.x) * s;
            let y = base.y + (v[apex].y - base.y) * s;
            if (0.0..side as f64).contains(&x) && (0.0..side as f64).contains(&y) {
                area[y as usize * side + x as usize] += length / SAMPLES as f64 * width * (1.0 - s);
            }
        }
    }
    area.iter()
        .flat_map(|a| {
            let coverage = 1.0 - (-a).exp();
            tint.map(|t| ((1.0 + coverage * (f64::from(t) - 1.0)) * 255.0 + 0.5) as u8)
        })
        .collect()
}

#[test]
fn follows_the_arena_reference_model() {
    let ball = needles(6000, spread);
    let image = recognize(&scene(&ball, FillRule::NonZero, false), &view())
        .unwrap()
        .render();
    let reference = reference_model(&ball, [0.1, 0.1, 0.35]);
    let total: u64 = image
        .rgb
        .iter()
        .zip(&reference)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    let mean = total as f64 / reference.len() as f64;
    assert!(mean < 0.5, "{mean}");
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
fn strips_beside_the_needles_are_computed_not_estimated() {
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

/// Rayas verticales de 1 px cada 2 px en un parche de 32 × 48 px, hechas de dos
/// agujas de 0,48 px; cada aguja se repite `copies` veces.
fn stripes(copies: usize) -> Vec<[Point; 3]> {
    let mut out = Vec::new();
    for i in 0..32 {
        let x = 32.0 + f64::from(i / 2 * 2) + f64::from(i % 2) * 0.5;
        let needle = [
            Point::new(x, 24.0),
            Point::new(x + 0.48, 24.0),
            Point::new(x + 0.24, 72.0),
        ];
        out.extend(std::iter::repeat_n(needle, copies));
    }
    out
}

/// Error medio del rojo en `32..64` frente a la unión de las rayas: en cada
/// fila, las columnas pares tapan dos veces el ancho de una aguja.
fn stripes_error(rgb: &[u8]) -> f64 {
    let mut total = 0.0;
    for y in 32..64u8 {
        let width = 0.48 * (1.0 - (f64::from(y) + 0.5 - 24.0) / 48.0);
        for x in 32..64usize {
            let coverage = if x % 2 == 0 { 2.0 * width } else { 0.0 };
            let expected = 255.0 * (1.0 - coverage * 0.9);
            let red = rgb[(usize::from(y) * SIDE as usize + x) * 3];
            total += (f64::from(red) - expected).abs();
        }
    }
    total / (32.0 * 32.0)
}

#[test]
fn an_ordered_patch_inside_random_needles_is_computed() {
    for copies in [4, 5] {
        // Las agujas al azar giran al revés que las rayas: se les da la vuelta.
        let mut triangles = needles(6000, spread);
        triangles.iter_mut().for_each(|t| t.swap(1, 2));
        triangles.extend(stripes(copies));
        let scene = scene(&triangles, FillRule::NonZero, false);
        let drawn = recognize(&scene, &view()).unwrap().render();
        let error = stripes_error(&drawn.rgb);
        assert!(error < 15.0, "copias {copies}: {error}");
    }
}

#[test]
fn a_tile_with_few_needles_is_computed() {
    // La bola, en el centro; aparte, 20 agujas sueltas de 0,5 px, una por
    // columna: el modelo daría 0,39 donde la unión exacta llega a 0,5.
    let mut triangles = needles(5000, spread);
    triangles.iter_mut().for_each(|t| t.swap(1, 2));
    triangles.extend((0..20).map(|i| {
        let x = 300.0 + f64::from(i);
        [
            Point::new(x, 20.0),
            Point::new(x + 0.5, 20.0),
            Point::new(x + 0.25, 50.0),
        ]
    }));
    let density = recognize(&scene(&triangles, FillRule::NonZero, false), &view()).unwrap();
    let image = density.render();
    // Fila cerca de la base: cada aguja cubre media columna.
    let half = 255.0 * (1.0 - 0.5 * 0.9);
    for i in 0..20 {
        let red = image.rgb[(22 * SIDE as usize + 300 + i) * 3];
        assert!((f64::from(red) - half).abs() < 12.0, "columna {i}: {red}");
    }
}
