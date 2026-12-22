//! Pruebas del mosaico anidado contra un puerto lento y directo del modelo de
//! la referencia de la arena (32×32 muestras o más por píxel, bajada hasta 6 celdas
//! y color medio de la celda al parar), escrito aquí sin compartir código con
//! `eval.rs`, `leaf.rs`, `line.rs` ni `model.rs`. El modo rápido integra la
//! cobertura en vez de muestrear así, de ahí la tolerancia.

use super::Model;
use super::eval::{Block, Instance};
use crate::geom::{Matrix, Point, Rect};
use crate::render::{Mode, Options, render};
use crate::scene::{
    Clip, FillRule, LineCap, LineJoin, MatrixId, Node, NodeId, Op, Paint, PathBuilder, PathId,
    Scene, Segment, State, StrokeStyle, Tiling, TilingId,
};
use crate::view::View;
use std::collections::HashMap;

const CELL: f64 = 64.0;
/// Rejilla con la que el puerto lento integra el color medio de una celda.
/// Los bordes de las pruebas caen en múltiplos de 0,5, así que es exacta.
const MEAN_GRID: usize = 128;

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn unit(&mut self) -> f64 {
        (self.next() % 1000) as f64 / 1000.0
    }

    /// Múltiplo de 0,5 en `[lo, hi]`.
    fn half(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (self.unit() * (hi - lo) * 2.0).floor() / 2.0
    }

    fn color(&mut self) -> [f32; 3] {
        [0; 3].map(|_| (self.next() % 256) as f32 / 255.0)
    }
}

pub(super) fn rect_path(scene: &mut Scene, rect: Rect) -> PathId {
    let mut builder = PathBuilder::new();
    builder.rect(rect);
    scene.add_path(builder.finish())
}

pub(super) fn push_fill(
    scene: &mut Scene,
    node: NodeId,
    path: PathId,
    rule: FillRule,
    paint: Paint,
    state: State,
) {
    let paint = scene.add_paint(paint);
    let state = scene.add_state(state);
    scene.nodes[node.index()].ops.push(Op::Fill {
        path,
        to_node: MatrixId::from(0),
        rule,
        paint,
        state,
    });
}

/// Celda de nivel `level`: fondo liso, dos mitades con mosaicos hijos (si
/// quedan niveles) y dos piezas lisas encima.
fn build_cell(scene: &mut Scene, rng: &mut Lcg, level: usize) -> NodeId {
    let bbox = Rect::new(0.0, 0.0, CELL, CELL);
    let node = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    let path = rect_path(scene, bbox);
    push_fill(
        scene,
        node,
        path,
        FillRule::NonZero,
        Paint::Rgb(rng.color()),
        State::default(),
    );
    if level > 0 {
        for side in 0..2 {
            let half = Rect::new(side as f64 * 32.0, 0.0, 32.0 + side as f64 * 32.0, CELL);
            let child = build_cell(scene, rng, level - 1);
            let angle = if side == 0 { 0.30f64 } else { -0.50 };
            let (sin, cos) = angle.sin_cos();
            let scale = if side == 0 { 0.25 } else { 0.2 };
            let tiling = scene.add_tiling(Tiling {
                cell: child,
                to_node: Matrix::new(
                    scale * cos,
                    scale * sin,
                    -scale * sin,
                    scale * cos,
                    3.0,
                    5.0,
                ),
                bbox,
                x_step: CELL,
                y_step: CELL,
            });
            let path = rect_path(scene, half);
            push_fill(
                scene,
                node,
                path,
                FillRule::NonZero,
                Paint::Tiling(tiling),
                State::default(),
            );
        }
    }
    for _ in 0..2 {
        let (x0, y0) = (rng.half(4.0, 40.0), rng.half(4.0, 40.0));
        let piece = Rect::new(x0, y0, x0 + rng.half(3.0, 20.0), y0 + rng.half(3.0, 20.0));
        let path = rect_path(scene, piece);
        push_fill(
            scene,
            node,
            path,
            FillRule::NonZero,
            Paint::Rgb(rng.color()),
            State::default(),
        );
    }
    node
}

/// Mosaico raíz de tres niveles de anidado con la matriz `to_node`.
fn build_tiling(scene: &mut Scene, to_node: Matrix, levels: usize) -> TilingId {
    let mut rng = Lcg(0x5eed + levels as u64);
    let cell = build_cell(scene, &mut rng, levels);
    scene.add_tiling(Tiling {
        cell,
        to_node,
        bbox: Rect::new(0.0, 0.0, CELL, CELL),
        x_step: CELL,
        y_step: CELL,
    })
}

// ---- Puerto lento del modelo ---------------------------------------------

fn bounds(scene: &Scene, path: PathId) -> Rect {
    let data = scene.paths.get(path).expect("trazado");
    let (mut lo, mut hi) = ((f64::MAX, f64::MAX), (f64::MIN, f64::MIN));
    for segment in data.segments() {
        if let Segment::Line(p) | Segment::Move(p) = segment {
            lo = (lo.0.min(p.x), lo.1.min(p.y));
            hi = (hi.0.max(p.x), hi.1.max(p.y));
        }
    }
    Rect::new(lo.0, lo.1, hi.0, hi.1)
}

/// Puerto lento: cada muestra baja por las celdas y para con el color medio.
struct Slow<'a> {
    scene: &'a Scene,
    means: HashMap<usize, [f64; 3]>,
}

impl<'a> Slow<'a> {
    fn new(scene: &'a Scene) -> Self {
        Self {
            scene,
            means: HashMap::new(),
        }
    }

    /// Pintura del último relleno de la celda que contiene `local`.
    fn top_op(&self, tiling: &Tiling, local: Point) -> Option<&Paint> {
        self.scene.nodes[tiling.cell.index()]
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                Op::Fill { path, paint, .. } if bounds(self.scene, *path).contains(local) => {
                    Some(&self.scene.paints[paint.index()])
                }
                _ => None,
            })
    }

    fn mean(&mut self, id: TilingId) -> [f64; 3] {
        if let Some(mean) = self.means.get(&id.index()) {
            return *mean;
        }
        let tiling = self.scene.tilings[id.index()].clone();
        let step = CELL / MEAN_GRID as f64;
        let mut sum = [0.0; 3];
        for iy in 0..MEAN_GRID {
            for ix in 0..MEAN_GRID {
                let at = Point::new((ix as f64 + 0.5) * step, (iy as f64 + 0.5) * step);
                let color = match self.top_op(&tiling, at).expect("fondo").clone() {
                    Paint::Rgb(c) => c.map(f64::from),
                    Paint::Tiling(child) => self.mean(child),
                };
                for (total, value) in sum.iter_mut().zip(color) {
                    *total += value;
                }
            }
        }
        let mean = sum.map(|total| total / (MEAN_GRID * MEAN_GRID) as f64);
        self.means.insert(id.index(), mean);
        mean
    }

    /// Una muestra: `point` en el espacio del nodo del relleno y `area` el
    /// área de un píxel en ese espacio.
    fn sample(&mut self, id: TilingId, point: Point, area: f64) -> [f64; 3] {
        let tiling = self.scene.tilings[id.index()].clone();
        let inv = tiling.to_node.invert().expect("matriz invertible");
        let area = area * inv.determinant().abs();
        if area > 36.0 * CELL * CELL {
            return self.mean(id);
        }
        let p = inv.apply(point);
        let local = Point::new(
            p.x - (p.x / CELL).floor() * CELL,
            p.y - (p.y / CELL).floor() * CELL,
        );
        match self.top_op(&tiling, local).expect("fondo").clone() {
            Paint::Rgb(c) => c.map(f64::from),
            Paint::Tiling(child) => self.sample(child, local, area),
        }
    }
}

/// Lo que se pinta en la escena de prueba, en el orden del lienzo.
enum Paints {
    Solid([f32; 3]),
    Nest(TilingId),
}

struct Item {
    /// Pertenencia en el espacio de la página.
    inside: Box<dyn Fn(Point) -> bool>,
    paint: Paints,
    /// Del espacio del nodo del relleno (donde vive el mosaico) a la página.
    to_page: Matrix,
}

struct Case {
    scene: Scene,
    view: View,
    items: Vec<Item>,
}

fn pixel_view(size: u32, page_to_pixel: Matrix) -> View {
    View {
        width: size,
        height: size,
        page_to_pixel,
    }
}

fn polygon_contains(points: &[Point], p: Point, even_odd: bool) -> bool {
    let (mut winding, mut crossings) = (0i32, 0usize);
    for i in 0..points.len() {
        let (a, b) = (points[i], points[(i + 1) % points.len()]);
        let side = (b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y);
        if a.y <= p.y && b.y > p.y && side > 0.0 {
            winding += 1;
            crossings += 1;
        } else if a.y > p.y && b.y <= p.y && side < 0.0 {
            winding -= 1;
            crossings += 1;
        }
    }
    if even_odd {
        crossings % 2 == 1
    } else {
        winding != 0
    }
}

fn circle_path(scene: &mut Scene, cx: f64, cy: f64, r: f64) -> PathId {
    let k = 0.5522847498 * r;
    let mut b = PathBuilder::new();
    b.move_to(Point::new(cx + r, cy));
    b.cubic_to(
        Point::new(cx + r, cy + k),
        Point::new(cx + k, cy + r),
        Point::new(cx, cy + r),
    );
    b.cubic_to(
        Point::new(cx - k, cy + r),
        Point::new(cx - r, cy + k),
        Point::new(cx - r, cy),
    );
    b.cubic_to(
        Point::new(cx - r, cy - k),
        Point::new(cx - k, cy - r),
        Point::new(cx, cy - r),
    );
    b.cubic_to(
        Point::new(cx + k, cy - r),
        Point::new(cx + r, cy - k),
        Point::new(cx + r, cy),
    );
    b.close();
    scene.add_path(b.finish())
}

fn star_points(cx: f64, cy: f64, r: f64) -> Vec<Point> {
    (0..5)
        .map(|i| {
            let angle = std::f64::consts::FRAC_PI_2 + i as f64 * 4.0 * std::f64::consts::PI / 5.0;
            Point::new(cx + r * angle.cos(), cy + r * angle.sin())
        })
        .collect()
}

pub(super) fn nest_case(root: Matrix) -> (Scene, TilingId) {
    let mut scene = Scene::new();
    let tiling = build_tiling(&mut scene, root, 3);
    (scene, tiling)
}

fn identity_view() -> View {
    pixel_view(64, Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 64.0))
}

fn big_rect() -> Rect {
    Rect::new(-100.0, -100.0, 200.0, 200.0)
}

fn rect_case(root: Matrix) -> Case {
    let (mut scene, tiling) = nest_case(root);
    let path = rect_path(&mut scene, big_rect());
    push_fill(
        &mut scene,
        NodeId::from(0),
        path,
        FillRule::NonZero,
        Paint::Tiling(tiling),
        State::default(),
    );
    Case {
        scene,
        view: identity_view(),
        items: vec![Item {
            inside: Box::new(|p| big_rect().contains(p)),
            paint: Paints::Nest(tiling),
            to_page: Matrix::identity(),
        }],
    }
}

fn root_matrix() -> Matrix {
    Matrix::new(0.6, 0.0, 0.0, 0.6, 2.0, 3.0)
}

fn circle_case() -> Case {
    let (mut scene, tiling) = nest_case(root_matrix());
    let path = circle_path(&mut scene, 32.0, 32.0, 26.0);
    push_fill(
        &mut scene,
        NodeId::from(0),
        path,
        FillRule::NonZero,
        Paint::Tiling(tiling),
        State::default(),
    );
    Case {
        scene,
        view: identity_view(),
        items: vec![Item {
            inside: Box::new(|p| (p.x - 32.0).hypot(p.y - 32.0) <= 26.0),
            paint: Paints::Nest(tiling),
            to_page: Matrix::identity(),
        }],
    }
}

fn star_case() -> Case {
    let (mut scene, tiling) = nest_case(root_matrix());
    let points = star_points(32.0, 32.0, 28.0);
    let mut b = PathBuilder::new();
    b.move_to(points[0]);
    for p in &points[1..] {
        b.line_to(*p);
    }
    b.close();
    let path = scene.add_path(b.finish());
    push_fill(
        &mut scene,
        NodeId::from(0),
        path,
        FillRule::EvenOdd,
        Paint::Tiling(tiling),
        State::default(),
    );
    Case {
        scene,
        view: identity_view(),
        items: vec![Item {
            inside: Box::new(move |p| polygon_contains(&points, p, true)),
            paint: Paints::Nest(tiling),
            to_page: Matrix::identity(),
        }],
    }
}

fn skewed_case() -> Case {
    let mut case = rect_case(Matrix::new(0.7, 0.2, -0.1, 0.45, 5.0, 1.0));
    let (sin, cos) = 0.35f64.sin_cos();
    let page_to_pixel = Matrix::new(1.3 * cos, 1.3 * sin, -0.8 * sin, 0.8 * cos, 12.0, 6.0);
    case.view = pixel_view(64, page_to_pixel);
    case
}

fn clip_case() -> Case {
    let (mut scene, tiling) = nest_case(root_matrix());
    let clip_path = circle_path(&mut scene, 30.0, 34.0, 24.0);
    let clip = scene.add_clip(Clip {
        parent: None,
        path: clip_path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    let state = State {
        clip: Some(clip),
        ..State::default()
    };
    let path = rect_path(&mut scene, Rect::new(6.0, 6.0, 58.0, 58.0));
    push_fill(
        &mut scene,
        NodeId::from(0),
        path,
        FillRule::NonZero,
        Paint::Tiling(tiling),
        state,
    );
    Case {
        scene,
        view: identity_view(),
        items: vec![Item {
            inside: Box::new(|p| {
                Rect::new(6.0, 6.0, 58.0, 58.0).contains(p)
                    && (p.x - 30.0).hypot(p.y - 34.0) <= 24.0
            }),
            paint: Paints::Nest(tiling),
            to_page: Matrix::identity(),
        }],
    }
}

fn solid_item(rect: Rect, color: [f32; 3]) -> Item {
    Item {
        inside: Box::new(move |p| rect.contains(p)),
        paint: Paints::Solid(color),
        to_page: Matrix::identity(),
    }
}

fn pieces_case() -> Case {
    let (mut scene, tiling) = nest_case(root_matrix());
    let root = NodeId::from(0);
    let (below, above) = (
        Rect::new(4.0, 4.0, 40.0, 30.0),
        Rect::new(20.0, 22.0, 60.0, 50.0),
    );
    let nest = Rect::new(10.0, 10.0, 54.0, 54.0);
    let mut items = Vec::new();
    for (rect, color) in [
        (below, [230.0 / 255.0, 26.0 / 255.0, 26.0 / 255.0]),
        (nest, [0.0; 3]),
        (above, [26.0 / 255.0, 51.0 / 255.0, 230.0 / 255.0]),
    ] {
        let path = rect_path(&mut scene, rect);
        if rect == nest {
            push_fill(
                &mut scene,
                root,
                path,
                FillRule::NonZero,
                Paint::Tiling(tiling),
                State::default(),
            );
            items.push(Item {
                inside: Box::new(move |p| nest.contains(p)),
                paint: Paints::Nest(tiling),
                to_page: Matrix::identity(),
            });
        } else {
            push_fill(
                &mut scene,
                root,
                path,
                FillRule::NonZero,
                Paint::Rgb(color),
                State::default(),
            );
            items.push(solid_item(rect, color));
        }
    }
    Case {
        scene,
        view: identity_view(),
        items,
    }
}

fn form_case() -> Case {
    let (mut scene, tiling) = nest_case(root_matrix());
    let form = scene.add_node(Node {
        bbox: None,
        group: None,
        ops: Vec::new(),
    });
    let path = circle_path(&mut scene, 20.0, 20.0, 18.0);
    push_fill(
        &mut scene,
        form,
        path,
        FillRule::NonZero,
        Paint::Tiling(tiling),
        State::default(),
    );
    let to_page = Matrix::new(1.2, 0.0, 0.0, 1.2, 6.0, 9.0);
    let matrix = scene.add_matrix(to_page);
    let state = scene.add_state(State::default());
    scene.nodes[0].ops.push(Op::Child {
        node: form,
        to_node: matrix,
        state,
    });
    Case {
        scene,
        view: identity_view(),
        items: vec![Item {
            inside: Box::new(move |p| {
                let q = to_page.invert().expect("invertible").apply(p);
                (q.x - 20.0).hypot(q.y - 20.0) <= 18.0
            }),
            paint: Paints::Nest(tiling),
            to_page,
        }],
    }
}

/// Imagen esperada: `None` en los píxeles donde algún borde pone en duda la
/// cobertura (no son cosa del modelo de color).
fn expected(case: &Case, samples: usize) -> Vec<Option<[u8; 3]>> {
    let size = case.view.width as usize;
    let to_page = case.view.page_to_pixel.invert().expect("vista invertible");
    let mut slow = Slow::new(&case.scene);
    let mut out = vec![None; size * size];
    for y in 0..size {
        for x in 0..size {
            let (xf, yf) = (x as f64, y as f64);
            let mut color = Some([255u8; 3]);
            for item in &case.items {
                let mut hits = 0;
                for j in 0..7 {
                    for i in 0..7 {
                        let d = Point::new(
                            xf - 0.5 + i as f64 / 6.0 * 2.0,
                            yf - 0.5 + j as f64 / 6.0 * 2.0,
                        );
                        hits += usize::from((item.inside)(to_page.apply(d)));
                    }
                }
                color = match hits {
                    0 => color,
                    49 => Some(item_color(&mut slow, item, &to_page, (x, y), samples)),
                    _ => None,
                };
                if color.is_none() {
                    break;
                }
            }
            out[y * size + x] = color;
        }
    }
    out
}

fn item_color(
    slow: &mut Slow<'_>,
    item: &Item,
    to_page: &Matrix,
    (x, y): (usize, usize),
    samples: usize,
) -> [u8; 3] {
    let tiling = match item.paint {
        Paints::Solid(color) => return color.map(|v| (f64::from(v) * 255.0).round() as u8),
        Paints::Nest(tiling) => tiling,
    };
    let to_node = item.to_page.invert().expect("invertible");
    let area = to_page.determinant().abs() * to_node.determinant().abs();
    let mut sum = [0.0; 3];
    let at = |i: usize| (i as f64 + 0.5) / samples as f64;
    for j in 0..samples {
        for i in 0..samples {
            let d = Point::new(x as f64 + at(i), y as f64 + at(j));
            let node = to_node.apply(to_page.apply(d));
            let color = slow.sample(tiling, node, area);
            for (total, value) in sum.iter_mut().zip(color) {
                *total += value;
            }
        }
    }
    let count = (samples * samples) as f64;
    sum.map(|total| (total / count * 255.0).round() as u8)
}

fn check_against_slow_port(case: &Case) {
    check_with_samples(case, 32, 0.5);
}

/// Como `check_against_slow_port`, para los casos que la rejilla gruesa (10
/// nodos por lado de huella, a cambio de coste) y la textura que aplana hijos
/// dejan por encima de 0,5 de media.
fn check_coarse(case: &Case, limit: f64) {
    check_with_samples(case, 32, limit);
}

/// El puerto lento muestrea en rejilla: con píxeles de varias celdas hace
/// falta una más fina para que su propio ruido no tape la diferencia.
fn check_with_samples(case: &Case, samples: usize, limit: f64) {
    let want = expected(case, samples);
    let got = render(&case.scene, &case.view, &Options { mode: Mode::Fast }).expect("dibujo");
    let (mut total, mut count) = (0.0f64, 0usize);
    for (index, color) in want.iter().enumerate() {
        let Some(color) = color else { continue };
        for channel in 0..3 {
            total += f64::from(got.rgb[index * 3 + channel].abs_diff(color[channel]));
        }
        count += 3;
    }
    assert!(
        count * 4 > want.len() * 3,
        "se comparó muy poco: {count} valores"
    );
    let mean = total / count as f64;
    assert!(
        mean <= limit,
        "diferencia media {mean:.4} con el puerto lento"
    );
}

#[test]
fn plain_rectangle_matches_slow_port() {
    // Medido: 0,59.
    check_coarse(&rect_case(root_matrix()), 0.6);
}

#[test]
fn integer_period_matches_slow_port() {
    // Medido: 0,57.
    check_coarse(&rect_case(Matrix::new(1.0, 0.0, 0.0, 1.0, 7.5, 3.25)), 0.6);
}

#[test]
fn circle_matches_slow_port() {
    check_against_slow_port(&circle_case());
}

#[test]
fn even_odd_star_matches_slow_port() {
    check_against_slow_port(&star_case());
}

#[test]
fn rotated_unevenly_scaled_ctm_matches_slow_port() {
    // Medido: 0,52.
    check_coarse(&skewed_case(), 0.55);
}

#[test]
fn turned_cells_match_slow_port() {
    for degrees in [30.0f64, 45.0] {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let (c, s) = (0.6 * cos, 0.6 * sin);
        // Medido: 0,54 a 30° y 0,62 a 45°.
        check_coarse(&rect_case(Matrix::new(c, s, -s, c, 30.0, 3.0)), 0.65);
    }
}

#[test]
fn active_clip_matches_slow_port() {
    check_against_slow_port(&clip_case());
}

#[test]
fn solid_pieces_below_and_above_match_slow_port() {
    check_against_slow_port(&pieces_case());
}

#[test]
fn tiling_inside_a_form_matches_slow_port() {
    check_against_slow_port(&form_case());
}

#[test]
fn ten_pieces_match_slow_port() {
    let mut case = pieces_case();
    let root = NodeId::from(0);
    let mut rng = Lcg(99);
    for _ in 0..7 {
        let (x0, y0) = (rng.half(0.0, 50.0), rng.half(0.0, 50.0));
        let rect = Rect::new(x0, y0, x0 + rng.half(2.0, 12.0), y0 + rng.half(2.0, 12.0));
        let color = rng.color();
        let path = rect_path(&mut case.scene, rect);
        push_fill(
            &mut case.scene,
            root,
            path,
            FillRule::NonZero,
            Paint::Rgb(color),
            State::default(),
        );
        case.items.push(solid_item(rect, color));
    }
    check_against_slow_port(&case);
}

#[test]
fn cell_with_a_curve_falls_back_to_the_general_path() {
    let mut scene = Scene::new();
    let cell = scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 16.0, 16.0)),
        group: None,
        ops: Vec::new(),
    });
    let path = circle_path(&mut scene, 8.0, 8.0, 6.0);
    push_fill(
        &mut scene,
        cell,
        path,
        FillRule::NonZero,
        Paint::Rgb([0.8, 0.1, 0.2]),
        State::default(),
    );
    let bbox = Rect::new(0.0, 0.0, 16.0, 16.0);
    let child = scene.add_tiling(Tiling {
        cell,
        to_node: Matrix::scale(0.5, 0.5),
        bbox,
        x_step: 16.0,
        y_step: 16.0,
    });
    let outer = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    let path = rect_path(&mut scene, bbox);
    push_fill(
        &mut scene,
        outer,
        path,
        FillRule::NonZero,
        Paint::Tiling(child),
        State::default(),
    );
    let root = scene.add_tiling(Tiling {
        cell: outer,
        to_node: Matrix::scale(0.9, 0.9),
        bbox,
        x_step: 16.0,
        y_step: 16.0,
    });
    let path = rect_path(&mut scene, big_rect());
    push_fill(
        &mut scene,
        NodeId::from(0),
        path,
        FillRule::NonZero,
        Paint::Tiling(root),
        State::default(),
    );
    assert!(
        Model::build(&scene).is_empty(),
        "una celda con curva no se compila"
    );
    let view = pixel_view(32, Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 32.0));
    let fast = render(&scene, &view, &Options { mode: Mode::Fast }).expect("rápido");
    let exact = render(
        &scene,
        &view,
        &Options {
            mode: Mode::Exact {
                samples: 64,
                seed: 1,
            },
        },
    )
    .expect("exacto");
    let total: u64 = fast
        .rgb
        .iter()
        .zip(&exact.rgb)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    let mean = total as f64 / fast.rgb.len() as f64;
    assert!(
        mean <= 2.0,
        "el camino general se aparta del exacto: {mean:.3}"
    );
}

/// Mosaico de dos niveles cuya celda de dentro lleva un fondo liso y un
/// rectángulo trazado, cerrado con `h` o abierto (tres lados).
fn stroked_cell_scene(closed: bool) -> Scene {
    let mut scene = Scene::new();
    let bbox = Rect::new(0.0, 0.0, 16.0, 16.0);
    let cell = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    let path = rect_path(&mut scene, bbox);
    push_fill(
        &mut scene,
        cell,
        path,
        FillRule::NonZero,
        Paint::Rgb([0.1, 0.2, 0.9]),
        State::default(),
    );
    let mut b = PathBuilder::new();
    b.move_to(Point::new(4.0, 4.0));
    b.line_to(Point::new(12.0, 4.0));
    b.line_to(Point::new(12.0, 12.0));
    b.line_to(Point::new(4.0, 12.0));
    if closed {
        b.close();
    }
    let path = scene.add_path(b.finish());
    let style = scene.add_stroke(StrokeStyle {
        width: 2.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 10.0,
        dash: Vec::new(),
        dash_phase: 0.0,
    });
    let paint = scene.add_paint(Paint::Rgb([0.9, 0.1, 0.1]));
    let state = scene.add_state(State::default());
    scene.nodes[cell.index()].ops.push(Op::Stroke {
        path,
        to_node: MatrixId::from(0),
        style,
        paint,
        state,
    });
    let child = scene.add_tiling(Tiling {
        cell,
        to_node: Matrix::scale(0.5, 0.5),
        bbox,
        x_step: 16.0,
        y_step: 16.0,
    });
    let outer = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    let path = rect_path(&mut scene, bbox);
    push_fill(
        &mut scene,
        outer,
        path,
        FillRule::NonZero,
        Paint::Tiling(child),
        State::default(),
    );
    let root = scene.add_tiling(Tiling {
        cell: outer,
        to_node: Matrix::scale(2.0, 2.0),
        bbox,
        x_step: 16.0,
        y_step: 16.0,
    });
    let path = rect_path(&mut scene, big_rect());
    push_fill(
        &mut scene,
        NodeId::from(0),
        path,
        FillRule::NonZero,
        Paint::Tiling(root),
        State::default(),
    );
    scene
}

/// Diferencia media por canal entre el modo rápido y el exacto.
fn mean_from_exact(scene: &Scene) -> f64 {
    let view = pixel_view(64, Matrix::new(1.0, 0.0, 0.0, -1.0, 0.0, 64.0));
    let fast = render(scene, &view, &Options { mode: Mode::Fast }).expect("rápido");
    let exact = render(
        scene,
        &view,
        &Options {
            mode: Mode::Exact {
                samples: 64,
                seed: 1,
            },
        },
    )
    .expect("exacto");
    let total: u64 = fast
        .rgb
        .iter()
        .zip(&exact.rgb)
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    total as f64 / fast.rgb.len() as f64
}

#[test]
fn closed_stroked_rectangle_in_a_cell_matches_exact() {
    let scene = stroked_cell_scene(true);
    assert!(
        !Model::build(&scene).is_empty(),
        "un rectángulo trazado y cerrado sí se compila"
    );
    let mean = mean_from_exact(&scene);
    assert!(mean <= 1.0, "el marco se aparta del exacto: {mean:.3}");
}

#[test]
fn open_stroked_path_in_a_cell_falls_back_to_the_general_path() {
    let scene = stroked_cell_scene(false);
    assert!(
        Model::build(&scene).is_empty(),
        "un trazo abierto no es un marco de cuatro tiras"
    );
    let mean = mean_from_exact(&scene);
    assert!(
        mean <= 1.0,
        "el trazo abierto se aparta del exacto: {mean:.3}"
    );
}

#[test]
fn blocks_of_any_shape_match_per_pixel_samples() {
    let case = rect_case(root_matrix());
    let model = Model::build(&case.scene);
    let Paints::Nest(tiling) = case.items[0].paint else {
        panic!("el primer elemento es el mosaico")
    };
    let root = model.root(tiling).expect("raíz compilada");
    let to_device = case.scene.tilings[tiling.index()]
        .to_node
        .then(case.view.page_to_pixel);
    let instance = Instance::new(&model, root, &to_device).expect("instancia");
    let size = 64usize;
    let render_blocks = |width: i32, height: i32| {
        let mut out = vec![0u8; size * size * 3];
        let mut block = Block::new(&mut out, size, 0, 0);
        for by in (0..size as i32).step_by(height as usize) {
            for bx in (0..size as i32).step_by(width as usize) {
                let (x1, y1) = (
                    (bx + width).min(size as i32),
                    (by + height).min(size as i32),
                );
                instance.render_block(&mut block, bx, by, x1, y1);
            }
        }
        out
    };
    let whole = render_blocks(size as i32, size as i32);
    assert_eq!(
        whole,
        render_blocks(7, 5),
        "el troceado del bloque cambia el resultado"
    );
    assert_eq!(whole, render_blocks(16, 16));
    for y in 0..size {
        for x in 0..size {
            let at = (y * size + x) * 3;
            let want = [whole[at], whole[at + 1], whole[at + 2]];
            assert_eq!(instance.pixel(x as i32, y as i32), want, "píxel {x},{y}");
        }
    }
}
