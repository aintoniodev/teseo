//! Celdas con figuras que no son rectángulos, contra un modelo lento que
//! muestrea cada punto con su propio número de vueltas sobre las curvas, sin
//! compartir código con `shapes.rs` ni `area.rs`.

use super::Model;
use super::area::{Coverage, Polygon};
use super::eval::Instance;
use super::model::STOP_AREA;
use super::tests::{push_fill, rect_path};
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{FillRule, Node, NodeId, Paint, PathBuilder, Scene, State, Tiling, TilingId};

const CELL: f64 = 100.0;

/// Tramo de un contorno: recta o Bézier.
#[derive(Clone, Copy)]
enum Piece {
    Line(Point),
    Curve(Point, Point, Point),
}

#[derive(Clone)]
struct Figure {
    contours: Vec<(Point, Vec<Piece>)>,
    rule: FillRule,
    color: [f32; 3],
}

fn polygon(points: &[(f64, f64)]) -> (Point, Vec<Piece>) {
    let to = |&(x, y): &(f64, f64)| Point::new(x, y);
    (
        to(&points[0]),
        points[1..].iter().map(|p| Piece::Line(to(p))).collect(),
    )
}

/// Círculo de cuatro Bézier.
fn disc(x: f64, y: f64, r: f64) -> (Point, Vec<Piece>) {
    let k = 0.552_284_749_8 * r;
    let at = |dx: f64, dy: f64| Point::new(x + dx, y + dy);
    let curves = vec![
        Piece::Curve(at(r, k), at(k, r), at(0.0, r)),
        Piece::Curve(at(-k, r), at(-r, k), at(-r, 0.0)),
        Piece::Curve(at(-r, -k), at(-k, -r), at(0.0, -r)),
        Piece::Curve(at(k, -r), at(r, -k), at(r, 0.0)),
    ];
    (at(r, 0.0), curves)
}

/// Estrella de `n` puntas trazada de un tirón, que se cruza consigo misma.
fn star(x: f64, y: f64, r: f64, n: usize) -> (Point, Vec<Piece>) {
    let points: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            let a = (i * 2 % n) as f64 / n as f64 * std::f64::consts::TAU + 0.3;
            (x + r * a.cos(), y + r * a.sin())
        })
        .collect();
    polygon(&points)
}

fn figures(color: impl Fn(usize) -> [f32; 3]) -> Vec<Figure> {
    let one = |contours, rule, k| Figure {
        contours,
        rule,
        color: color(k),
    };
    vec![
        // Una letra: una «D» de curvas con su agujero.
        one(
            vec![
                (
                    Point::new(10.0, 8.0),
                    vec![Piece::Curve(
                        Point::new(52.0, 6.0),
                        Point::new(52.0, 62.0),
                        Point::new(10.0, 58.0),
                    )],
                ),
                polygon(&[(18.0, 18.0), (31.0, 22.0), (33.0, 44.0), (18.0, 48.0)]),
            ],
            FillRule::EvenOdd,
            0,
        ),
        // Estrella de cinco puntas: el centro depende de la regla.
        one(vec![star(70.0, 30.0, 26.0, 5)], FillRule::NonZero, 1),
        one(vec![star(72.0, 74.0, 22.0, 7)], FillRule::EvenOdd, 2),
        // Disco, triángulo y barra inclinada que se cruzan entre sí.
        one(vec![disc(30.0, 70.0, 19.0)], FillRule::NonZero, 3),
        one(
            vec![polygon(&[(12.0, 55.0), (64.0, 66.0), (26.0, 95.0)])],
            FillRule::NonZero,
            4,
        ),
        one(
            vec![polygon(&[
                (2.0, 90.0),
                (96.0, 41.0),
                (98.0, 46.0),
                (4.0, 95.0),
            ])],
            FillRule::NonZero,
            5,
        ),
    ]
}

fn flat(figure: &Figure) -> Vec<Vec<Point>> {
    figure
        .contours
        .iter()
        .map(|(start, pieces)| {
            let mut out = vec![*start];
            for piece in pieces {
                let from = *out.last().expect("punto");
                match *piece {
                    Piece::Line(to) => out.push(to),
                    Piece::Curve(a, b, c) => out.extend((1..=64).map(|i| {
                        let t = f64::from(i) / 64.0;
                        let u = 1.0 - t;
                        let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                        Point::new(
                            w[0] * from.x + w[1] * a.x + w[2] * b.x + w[3] * c.x,
                            w[0] * from.y + w[1] * a.y + w[2] * b.y + w[3] * c.y,
                        )
                    })),
                }
            }
            out
        })
        .collect()
}

fn inside(contours: &[Vec<Point>], rule: FillRule, x: f64, y: f64) -> bool {
    let out = |f: fn(&Point) -> f64, v: f64| {
        let all = || contours.iter().flatten().map(f);
        all().all(|p| p < v) || all().all(|p| p > v)
    };
    if out(|p| p.x, x) || out(|p| p.y, y) {
        return false;
    }
    let mut winding = 0i32;
    for contour in contours {
        let mut from = *contour.last().expect("punto");
        for &to in contour {
            if (from.y <= y) != (to.y <= y) {
                let at = from.x + (to.x - from.x) * (y - from.y) / (to.y - from.y);
                if at < x {
                    winding += if to.y > from.y { 1 } else { -1 };
                }
            }
            from = to;
        }
    }
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => winding % 2 != 0,
    }
}

/// El modelo lento: fondo liso o hijo en cada mitad, y las figuras encima.
struct Slow {
    background: [[f32; 3]; 2],
    figures: Vec<(Vec<Vec<Point>>, FillRule, [f32; 3])>,
    child: Option<(Box<Slow>, [Matrix; 2])>,
    mean: [f64; 3],
}

impl Slow {
    fn at(&self, x: f64, y: f64, area: f64) -> [f64; 3] {
        if area > STOP_AREA * CELL * CELL {
            return self.mean;
        }
        let (x, y) = (x.rem_euclid(CELL), y.rem_euclid(CELL));
        let top = self
            .figures
            .iter()
            .rev()
            .find(|(contours, rule, _)| inside(contours, *rule, x, y));
        if let Some((_, _, color)) = top {
            return color.map(f64::from);
        }
        let half = usize::from(x >= 0.5 * CELL);
        match &self.child {
            None => self.background[half].map(f64::from),
            Some((child, matrices)) => {
                let inv = matrices[half].invert().expect("invertible");
                let p = inv.apply(Point::new(x, y));
                child.at(p.x, p.y, area * inv.determinant().abs())
            }
        }
    }

    fn measure(&mut self) {
        const N: usize = 512;
        let mut sum = [0.0; 3];
        for j in 0..N {
            for i in 0..N {
                let step = CELL / N as f64;
                let color = self.at((i as f64 + 0.5) * step, (j as f64 + 0.5) * step, 0.0);
                sum = std::array::from_fn(|k| sum[k] + color[k]);
            }
        }
        self.mean = sum.map(|v| v / (N * N) as f64);
    }
}

fn path(scene: &mut Scene, figure: &Figure) -> crate::scene::PathId {
    let mut builder = PathBuilder::new();
    for (start, pieces) in &figure.contours {
        builder.move_to(*start);
        for piece in pieces {
            match *piece {
                Piece::Line(to) => builder.line_to(to),
                Piece::Curve(a, b, c) => builder.cubic_to(a, b, c),
            }
        }
        builder.close();
    }
    scene.add_path(builder.finish())
}

fn matrices(level: usize) -> [Matrix; 2] {
    let turn = 0.4 * (level as f64 - 1.0);
    [0.31f64 + turn, -0.57 - turn].map(|angle| {
        let (sin, cos) = angle.sin_cos();
        let s = 0.1;
        Matrix::new(s * cos, s * sin, -s * sin, s * cos, 1.7, -2.3)
    })
}

fn colors(level: usize) -> impl Fn(usize) -> [f32; 3] {
    move |k| {
        let v = |m: usize| ((k * m + level * 3 + 1) % 7) as f32 / 6.0;
        [v(1), v(3), v(5)]
    }
}

/// La escena y su modelo lento, con `level` niveles de hijos.
fn build(scene: &mut Scene, level: usize) -> (NodeId, Slow) {
    let bbox = Rect::new(0.0, 0.0, CELL, CELL);
    let node = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    let background = [[0.9, 0.8, 0.2], [0.1, 0.4, 0.7]];
    let mut slow = Slow {
        background,
        figures: Vec::new(),
        child: None,
        mean: [0.0; 3],
    };
    let child = (level > 0).then(|| build(scene, level - 1));
    for (half, fill) in background.iter().enumerate() {
        let x = half as f64 * 0.5 * CELL;
        let rect = rect_path(scene, Rect::new(x, 0.0, x + 0.5 * CELL, CELL));
        let paint = match &child {
            None => Paint::Rgb(*fill),
            Some((cell, _)) => Paint::Tiling(scene.add_tiling(Tiling {
                cell: *cell,
                to_node: matrices(level)[half],
                bbox,
                x_step: CELL,
                y_step: CELL,
            })),
        };
        push_fill(
            scene,
            node,
            rect,
            FillRule::NonZero,
            paint,
            State::default(),
        );
    }
    slow.child = child.map(|(_, below)| (Box::new(below), matrices(level)));
    for figure in figures(colors(level)) {
        let path = path(scene, &figure);
        push_fill(
            scene,
            node,
            path,
            figure.rule,
            Paint::Rgb(figure.color),
            State::default(),
        );
        slow.figures
            .push((flat(&figure), figure.rule, figure.color));
    }
    slow.measure();
    (node, slow)
}

fn case(levels: usize) -> (Scene, TilingId, Slow) {
    let mut scene = Scene::new();
    let (cell, slow) = build(&mut scene, levels);
    let tiling = scene.add_tiling(Tiling {
        cell,
        to_node: Matrix::identity(),
        bbox: Rect::new(0.0, 0.0, CELL, CELL),
        x_step: CELL,
        y_step: CELL,
    });
    (scene, tiling, slow)
}

#[test]
fn mean_of_a_cell_with_shapes_is_its_area() {
    let (scene, tiling, slow) = case(1);
    let model = Model::build_at(&scene, &Matrix::identity());
    let root = model.root(tiling).expect("se compila");
    let mean = model.cells[root as usize].mean;
    // El hijo pesa su media aunque las figuras tapen parte de sus periodos.
    for (got, want) in mean.iter().zip(slow.mean) {
        assert!(
            (f64::from(*got) - want).abs() < 6e-3,
            "{mean:?} contra {:?}",
            slow.mean
        );
    }
}

/// Media y percentil 99 de la diferencia por canal, en niveles de 255.
fn difference(scene: &Scene, tiling: TilingId, slow: &Slow, to_device: Matrix) -> (f64, f64) {
    const SIZE: i32 = 48;
    // Con 12, el muestreo solo ya daba 1,3 de media y 6 de p99 en la vista a
    // 0,8, donde con 48 quedan 0,4 y 1,7.
    const SAMPLES: i32 = 32;
    let mut scene = scene.clone();
    scene.tilings[tiling.index()].to_node = to_device;
    let model = Model::build_at(&scene, &Matrix::identity());
    let root = model.root(tiling).expect("se compila");
    let instance = Instance::new(&model, root, &to_device).expect("instancia");
    let inv = to_device.invert().expect("invertible");
    let area = inv.determinant().abs();
    let mut all = Vec::new();
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut sum = [0.0; 3];
            for j in 0..SAMPLES {
                for i in 0..SAMPLES {
                    let at =
                        |p: i32, s: i32| f64::from(p) + (f64::from(s) + 0.5) / f64::from(SAMPLES);
                    let p = inv.apply(Point::new(at(x, i), at(y, j)));
                    let color = slow.at(p.x, p.y, area);
                    sum = std::array::from_fn(|k| sum[k] + color[k]);
                }
            }
            let want = sum.map(|v| v / f64::from(SAMPLES * SAMPLES) * 255.0);
            let got = instance.pixel(x, y);
            all.extend((0..3).map(|k| (f64::from(got[k]) - want[k]).abs()));
        }
    }
    all.sort_by(f64::total_cmp);
    let mean = all.iter().sum::<f64>() / all.len() as f64;
    (mean, all[all.len() * 99 / 100])
}

/// Celdas de 80, 31 y 320 píxeles; rectas, giradas y sesgadas.
const VIEWS: [[f64; 6]; 4] = [
    [0.8, 0.0, 0.0, 0.8, 3.3, 1.9],
    [0.31, 0.0, 0.0, -0.31, 0.4, 70.2],
    [2.9, 1.3, -1.3, 2.9, 40.0, -17.0],
    [0.9, 0.2, 0.5, 0.7, -11.0, 5.0],
];

#[test]
fn shapes_match_the_slow_model_at_every_size() {
    // Medido: con un nivel, hasta 0,4 y 2,0; con dos, hasta 0,7 y 3,4.
    for (levels, mean_limit, p99_limit) in [(1, 0.6, 3.0), (2, 1.0, 5.0)] {
        let (scene, tiling, slow) = case(levels);
        for [a, b, c, d, e, f] in VIEWS {
            let view = Matrix::new(a, b, c, d, e, f);
            let (mean, p99) = difference(&scene, tiling, &slow, view);
            assert!(
                mean <= mean_limit && p99 <= p99_limit,
                "{levels} niveles, {view:?}: media {mean:.3} p99 {p99:.2}"
            );
        }
    }
}

/// Una madre solo de rectángulos cuyas dos mitades son mosaicos de `case(1)`.
fn mother() -> (Scene, TilingId, Slow) {
    let mut scene = Scene::new();
    let bbox = Rect::new(0.0, 0.0, CELL, CELL);
    let (child, below) = build(&mut scene, 1);
    let node = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    let mut tiling = Tiling {
        cell: child,
        to_node: Matrix::identity(),
        bbox,
        x_step: CELL,
        y_step: CELL,
    };
    for (half, to_node) in matrices(2).into_iter().enumerate() {
        let x = half as f64 * 0.5 * CELL;
        let rect = rect_path(&mut scene, Rect::new(x, 0.0, x + 0.5 * CELL, CELL));
        tiling.to_node = to_node;
        let paint = Paint::Tiling(scene.add_tiling(tiling.clone()));
        push_fill(
            &mut scene,
            node,
            rect,
            FillRule::NonZero,
            paint,
            State::default(),
        );
    }
    tiling.cell = node;
    tiling.to_node = Matrix::identity();
    let root = scene.add_tiling(tiling);
    let mut slow = Slow {
        background: [[0.0; 3]; 2],
        figures: Vec::new(),
        child: Some((Box::new(below), matrices(2))),
        mean: [0.0; 3],
    };
    slow.measure();
    (scene, root, slow)
}

/// Las figuras de los descendientes piden el mismo presupuesto que las propias.
#[test]
fn a_mother_of_rects_over_shapes_matches_the_slow_model() {
    let (scene, tiling, slow) = mother();
    for [a, b, c, d, e, f] in VIEWS {
        let view = Matrix::new(a, b, c, d, e, f);
        let (mean, p99) = difference(&scene, tiling, &slow, view);
        println!("madre {}: media {mean:.3} p99 {p99:.2}", view.a);
        // Con el presupuesto de una celda lisa, p99 5,8 en la vista sesgada.
        assert!(
            mean <= 1.0 && p99 <= 5.0,
            "{view:?}: media {mean:.3} p99 {p99:.2}"
        );
    }
}

/// Muchos lunares sin hijos delante del anidado no le quitan el presupuesto:
/// solo se compilan los mosaicos que anidan y sus descendientes.
#[test]
fn flat_tilings_before_a_nest_do_not_use_its_budget() {
    let mut scene = Scene::new();
    let bbox = Rect::new(0.0, 0.0, CELL, CELL);
    for i in 0..120 {
        let node = scene.add_node(Node {
            bbox: Some(bbox),
            group: None,
            ops: Vec::new(),
        });
        let rect = rect_path(&mut scene, bbox);
        let white = Paint::Rgb([1.0; 3]);
        push_fill(
            &mut scene,
            node,
            rect,
            FillRule::NonZero,
            white,
            State::default(),
        );
        let mut figure = needles(60);
        // Cada una distinta: no comparten forma.
        figure.contours.push(polygon(&[
            (1.0, 1.0),
            (2.0 + f64::from(i) * 0.01, 1.0),
            (1.0, 2.0),
        ]));
        let path = path(&mut scene, &figure);
        let black = Paint::Rgb(figure.color);
        push_fill(&mut scene, node, path, figure.rule, black, State::default());
        // Cada capa de más encarece cada franja del barrido.
        for _ in 0..200 {
            let grey = Paint::Rgb([0.5; 3]);
            push_fill(
                &mut scene,
                node,
                rect,
                FillRule::NonZero,
                grey,
                State::default(),
            );
        }
        scene.add_tiling(Tiling {
            cell: node,
            to_node: Matrix::identity(),
            bbox,
            x_step: CELL,
            y_step: CELL,
        });
    }
    let (cell, _) = build(&mut scene, 1);
    let nest = scene.add_tiling(Tiling {
        cell,
        to_node: Matrix::identity(),
        bbox,
        x_step: CELL,
        y_step: CELL,
    });
    let model = Model::build_at(&scene, &Matrix::identity());
    assert!(model.root(nest).is_some(), "el anidado se compila");
}

/// Una celda con `count` triángulos finos cruzados entre sí.
fn needles(count: usize) -> Figure {
    let contours = (0..count)
        .map(|i| {
            let a = i as f64 * 7.0 % 97.0;
            polygon(&[(a, 1.0), (99.0 - a, 99.0), (99.5 - a, 98.0)])
        })
        .collect();
    Figure {
        contours,
        rule: FillRule::EvenOdd,
        color: [0.0; 3],
    }
}

#[test]
fn a_cell_with_too_many_crossing_edges_falls_back() {
    let mut scene = Scene::new();
    let bbox = Rect::new(0.0, 0.0, CELL, CELL);
    let node = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    let rect = rect_path(&mut scene, bbox);
    let white = Paint::Rgb([1.0; 3]);
    push_fill(
        &mut scene,
        node,
        rect,
        FillRule::NonZero,
        white,
        State::default(),
    );
    // 600 bordes, bajo `MAX_EDGES`: el tope que salta es el de alturas de corte
    // (`breaks`), por los cruces.
    let figure = needles(200);
    let path = path(&mut scene, &figure);
    let black = Paint::Rgb(figure.color);
    push_fill(&mut scene, node, path, figure.rule, black, State::default());
    scene.add_tiling(Tiling {
        cell: node,
        to_node: Matrix::identity(),
        bbox,
        x_step: CELL,
        y_step: CELL,
    });
    let start = std::time::Instant::now();
    let model = Model::build_at(&scene, &Matrix::identity());
    assert!(model.cells.is_empty(), "pasado el tope, no se compila");
    assert!(start.elapsed().as_secs() < 5);
}

/// Media celda con un mosaico hijo y un disco: sin fondo queda un hueco.
fn holed(background: bool) -> Model {
    let mut scene = Scene::new();
    let bbox = Rect::new(0.0, 0.0, CELL, CELL);
    let (child, _) = build(&mut scene, 0);
    let node = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    if background {
        let rect = rect_path(&mut scene, bbox);
        let white = Paint::Rgb([1.0; 3]);
        push_fill(
            &mut scene,
            node,
            rect,
            FillRule::NonZero,
            white,
            State::default(),
        );
    }
    let mut tiling = Tiling {
        cell: child,
        to_node: matrices(1)[0],
        bbox,
        x_step: CELL,
        y_step: CELL,
    };
    let paint = Paint::Tiling(scene.add_tiling(tiling.clone()));
    let half = rect_path(&mut scene, Rect::new(0.0, 0.0, 0.5 * CELL, CELL));
    push_fill(
        &mut scene,
        node,
        half,
        FillRule::NonZero,
        paint,
        State::default(),
    );
    let figure = &figures(colors(1))[3];
    let path = path(&mut scene, figure);
    let paint = Paint::Rgb(figure.color);
    push_fill(&mut scene, node, path, figure.rule, paint, State::default());
    tiling.cell = node;
    tiling.to_node = Matrix::identity();
    scene.add_tiling(tiling);
    Model::build_at(&scene, &Matrix::identity())
}

#[test]
fn a_nest_with_shapes_that_leaves_a_hole_falls_back() {
    assert!(!holed(true).is_empty(), "con fondo se compila");
    assert!(holed(false).is_empty(), "un hueco no se compila");
}

/// Una huella de 12 vértices sobre un hijo con figuras no baja: recortada en
/// él puede llegar a 18, y solo caben 16. Con 10, sí baja.
#[test]
fn a_footprint_with_no_room_for_six_more_vertices_uses_the_mean() {
    let (scene, tiling, _) = case(2);
    let model = Model::build_at(&scene, &Matrix::identity());
    let root = model.root(tiling).expect("se compila");
    let child = model.cells[root as usize].children[1].mean.map(f64::from);
    // Sobre el fondo de la mitad derecha, bajo todas las figuras.
    let color = |corners| {
        let polygon = Polygon::regular((60.0, 1.8), 1.0, corners);
        let mut work = u32::MAX;
        Coverage::mean(&model.cells, root, 0.01, &polygon, &mut work)
    };
    let far = |a: [f64; 3]| (0..3).map(|k| (a[k] - child[k]).abs()).fold(0.0, f64::max);
    assert!(far(color(12)) < 1e-6, "{:?} contra {child:?}", color(12));
    assert!(far(color(10)) > 1e-3, "{:?} es la media", color(10));
}

/// El contorno de un cuarto de círculo de radio `r` en una celda de 100
/// unidades vista a 1000 px, y la Bézier en 4000 puntos.
fn quarter(r: f64) -> (Option<Vec<Point>>, Vec<Point>) {
    let k = 0.552_284_749_8 * r;
    let points = [(r, 0.0), (r, k), (k, r), (0.0, r)].map(|(x, y)| Point::new(x, y));
    let mut scene = Scene::new();
    let mut builder = PathBuilder::new();
    builder.move_to(points[0]);
    builder.cubic_to(points[1], points[2], points[3]);
    builder.line_to(Point::new(0.0, 0.0));
    builder.close();
    let path = scene.add_path(builder.finish());
    let to_node = scene.add_matrix(Matrix::identity());
    let tolerance = super::shapes::tolerance(100.0, 1000.0);
    let flat = super::shapes::contours(&scene, path, to_node, tolerance);
    let curve = (0..=4000)
        .map(|i| {
            let t = f64::from(i) / 4000.0;
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            let mix = |f: fn(Point) -> f64| (0..4).map(|k| w[k] * f(points[k])).sum();
            Point::new(mix(|p| p.x), mix(|p| p.y))
        })
        .collect();
    (flat.map(|mut c| c.swap_remove(0)), curve)
}

/// Distancia de `p` al segmento `ab`.
fn distance(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (p.x - a.x - t * dx).hypot(p.y - a.y - t * dy)
}

#[test]
fn a_curve_that_needs_too_many_pieces_is_rejected() {
    // La mayor que se acepta, buscada por mitades: ahí está el peor error.
    let (mut low, mut high) = (10.0, 10_000.0);
    assert!(quarter(low).0.is_some() && quarter(high).0.is_none());
    for _ in 0..40 {
        let mid = 0.5 * (low + high);
        if quarter(mid).0.is_some() {
            low = mid;
        } else {
            high = mid;
        }
    }
    let (flat, curve) = quarter(low);
    let flat = flat.expect("se acepta");
    let worst = curve
        .iter()
        .map(|&p| {
            flat.windows(2)
                .map(|w| distance(p, w[0], w[1]))
                .fold(f64::INFINITY, f64::min)
        })
        .fold(0.0, f64::max);
    // 10 px por unidad.
    let pixels = worst * 10.0;
    println!(
        "radio {low:.1}: {} puntos, error {pixels:.4} px",
        flat.len()
    );
    assert!(pixels < 1.0 / 16.0, "radio {low}: {pixels} px");
}
