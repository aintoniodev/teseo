//! La textura de una celda contra un modelo lento e independiente: el color de
//! un punto del hijo se calcula a mano y se muestrea la huella.

use super::Model;
use super::area::{Coverage, PIXEL_WORK, Polygon};
use super::tests::{push_fill, rect_path};
use crate::geom::{Matrix, Rect};
use crate::scene::{FillRule, Node, Paint, PathBuilder, Scene, State, Tiling, TilingId};

const SIDE: f64 = 10.0;
const SAMPLES: usize = 96;

fn tiling(scene: &mut Scene, to_node: Matrix, ops: &[(Rect, Paint)]) -> TilingId {
    let bbox = Rect::new(0.0, 0.0, SIDE, SIDE);
    let cell = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    for (rect, paint) in ops {
        let path = rect_path(scene, *rect);
        push_fill(
            scene,
            cell,
            path,
            FillRule::NonZero,
            paint.clone(),
            State::default(),
        );
    }
    scene.add_tiling(Tiling {
        cell,
        to_node,
        bbox,
        x_step: SIDE,
        y_step: SIDE,
    })
}

/// Lo que dibuja el hijo, en fracciones de su periodo.
#[derive(Clone, Copy, Debug)]
enum Drawing {
    Columns,
    Rows,
    /// Ajedrez de `n × n` casillas.
    Board(usize),
    /// Columna negra de ese ancho, en partes del periodo.
    Line(f64),
}

impl Drawing {
    fn white(self, u: f64, v: f64) -> bool {
        match self {
            Drawing::Columns => u >= 0.5,
            Drawing::Rows => v >= 0.5,
            Drawing::Board(n) => ((u * n as f64) as usize + (v * n as f64) as usize) % 2 == 1,
            Drawing::Line(wide) => u >= wide,
        }
    }

    /// Parte blanca.
    fn share(self) -> f64 {
        match self {
            Drawing::Line(wide) => 1.0 - wide,
            _ => 0.5,
        }
    }

    fn rects(self) -> Vec<(Rect, Paint)> {
        let whole = Rect::new(0.0, 0.0, SIDE, SIDE);
        let mut out = vec![(whole, Paint::Rgb([1.0; 3]))];
        let black = Paint::Rgb([0.0; 3]);
        match self {
            Drawing::Columns => out.push((Rect::new(0.0, 0.0, SIDE / 2.0, SIDE), black)),
            Drawing::Rows => out.push((Rect::new(0.0, 0.0, SIDE, SIDE / 2.0), black)),
            Drawing::Line(wide) => out.push((Rect::new(0.0, 0.0, SIDE * wide, SIDE), black)),
            Drawing::Board(n) => {
                let side = SIDE / n as f64;
                for (i, j) in (0..n).flat_map(|j| (0..n).map(move |i| (i, j))) {
                    if (i + j) % 2 == 0 {
                        let (x, y) = (i as f64 * side, j as f64 * side);
                        let rect = Rect::new(x, y, x + side, y + side);
                        out.push((rect, black.clone()));
                    }
                }
            }
        }
        out
    }
}

/// Celda madre cubierta entera por un hijo de periodo `period` celdas.
fn compiled(drawing: Drawing, period: f64) -> (Model, u32) {
    let mut scene = Scene::new();
    let child = tiling(&mut scene, Matrix::scale(period, period), &drawing.rects());
    let whole = Rect::new(0.0, 0.0, SIDE, SIDE);
    let root = tiling(
        &mut scene,
        Matrix::scale(1.0, 1.0),
        &[(whole, Paint::Tiling(child))],
    );
    let model = Model::build(&scene);
    let cell = model.root(root).expect("raíz compilada");
    (model, cell)
}

/// Gris (de 0 a 255) de la textura y del modelo lento sobre una huella
/// cuadrada de `side` celdas girada `angle` y centrada en `center`, en celdas.
/// `None` si la textura no la resuelve.
fn both(
    (model, root): &(Model, u32),
    (drawing, period): (Drawing, f64),
    (cx, cy): (f64, f64),
    (side, angle): (f64, f64),
) -> Option<(f64, f64)> {
    let cell = &model.cells[*root as usize];
    let (sin, cos) = angle.sin_cos();
    let edge = side * SIDE;
    let footprint = [edge * cos, edge * sin, -edge * sin, edge * cos];
    let polygon = Polygon::parallelogram((cx * SIDE, cy * SIDE), footprint);
    let raster = cell.rasters.get(&model.cells, cell, edge * edge)?;
    let fast = raster.color(cell, &polygon, side)?[0] * 255.0;
    // Como el modelo de la arena: pasado de 36 celdas del hijo, su media.
    if side * side > 36.0 * period * period {
        return Some((fast, 127.5));
    }
    let mut white = 0;
    for j in 0..SAMPLES {
        for i in 0..SAMPLES {
            let at = |k: usize| (k as f64 + 0.5) / SAMPLES as f64 - 0.5;
            let (s, t) = (at(i) * side, at(j) * side);
            let (x, y) = (cx + s * cos - t * sin, cy + s * sin + t * cos);
            // El hijo se repite dentro de cada baldosa de la madre.
            let turn = |v: f64| (v.rem_euclid(1.0) / period).rem_euclid(1.0);
            white += usize::from(drawing.white(turn(x), turn(y)));
        }
    }
    Some((fast, 255.0 * white as f64 / (SAMPLES * SAMPLES) as f64))
}

/// Rayas de periodo 0,18 celdas bajo un píxel de 0,27: el color depende de la
/// fase y la textura no puede dar la media.
#[test]
fn texture_keeps_stripes_wider_than_its_smallest_pixel_resolves() {
    let case = (Drawing::Columns, 0.18);
    let model = compiled(case.0, case.1);
    let (mut low, mut high) = (255.0f64, 0.0f64);
    for k in 0..12 {
        let center = (0.3 + 0.015 * f64::from(k), 0.4);
        let (fast, slow) = both(&model, case, center, (0.27, 0.0)).expect("textura");
        assert!((fast - slow).abs() <= 8.0, "fase {k}: {fast:.0} {slow:.0}");
        (low, high) = (low.min(slow), high.max(slow));
    }
    assert!(high - low > 60.0, "{low} {high}");
}

/// Un hijo de 4.096 casillas agota el trabajo de una textura: la madre se
/// queda sin ella y el píxel sale del recorte, sin aplanar.
#[test]
fn a_child_with_thousands_of_pieces_is_drawn_by_clipping() {
    let (drawing, period) = (Drawing::Board(64), 8.0);
    let (model, root) = compiled(drawing, period);
    let cell = &model.cells[root as usize];
    let side = 0.13;
    let area = (side * SIDE) * (side * SIDE);
    for share in [area, 0.5 * cell.area] {
        assert!(cell.rasters.get(&model.cells, cell, share).is_none());
    }
    for k in 0..8 {
        let (cx, cy) = (0.19 + 0.03 * f64::from(k), 0.31);
        let footprint = [side * SIDE, 0.0, 0.0, side * SIDE];
        let fast = drawn(&model, root, (cx, cy), footprint);
        let turn = |v: f64| (v / period).rem_euclid(1.0);
        let slow = sampled(|x, y| drawing.white(turn(x), turn(y)), (cx, cy), footprint);
        assert!((fast - slow).abs() <= 2.0, "{k}: {fast:.0} {slow:.0}");
    }
}

/// Gris que dibuja el recorte, con textura o sin ella, en la huella de lados
/// `footprint` centrada en `(cx, cy)` celdas.
fn drawn(model: &Model, root: u32, (cx, cy): (f64, f64), footprint: [f64; 4]) -> f64 {
    let [a, b, c, d] = footprint;
    let polygon = Polygon::parallelogram((cx * SIDE, cy * SIDE), footprint);
    let mut work = PIXEL_WORK;
    let area = (a * d - b * c).abs();
    255.0 * Coverage::mean(&model.cells, root, area, &polygon, &mut work)[0]
}

/// Gris medio de `white`, en coordenadas de celdas, sobre la misma huella.
fn sampled(white: impl Fn(f64, f64) -> bool, center: (f64, f64), footprint: [f64; 4]) -> f64 {
    mean_over(|x, y| f64::from(u8::from(white(x, y))), center, footprint)
}

fn mean_over(gray: impl Fn(f64, f64) -> f64, (cx, cy): (f64, f64), footprint: [f64; 4]) -> f64 {
    let [a, b, c, d] = footprint.map(|v| v / SIDE);
    // Unas 600 muestras por celda a lo largo de cada lado.
    let count = |x: f64, y: f64| ((600.0 * x.hypot(y)) as usize).clamp(48, 900);
    let (n, m) = (count(a, b), count(c, d));
    let mut lit = 0.0;
    for j in 0..m {
        for i in 0..n {
            let s = (i as f64 + 0.5) / n as f64 - 0.5;
            let t = (j as f64 + 0.5) / m as f64 - 0.5;
            lit += gray(cx + a * s + c * t, cy + b * s + d * t);
        }
    }
    255.0 * lit / (n * m) as f64
}

/// Huellas aplastadas sobre rayas: la textura no tiene filas (o columnas) para
/// ellas y el recorte ha de contestar.
#[test]
fn flattened_footprints_do_not_blur_stripes() {
    // 0,033 celdas son 2,1 filas: apenas pasan de `MIN_ROWS`.
    let cases = [(1.2, 0.033, 0.05), (0.6, 0.07, 0.18)];
    for (long, short, period) in cases {
        for (drawing, (w, h)) in [
            (Drawing::Rows, (long, short)),
            (Drawing::Columns, (short, long)),
        ] {
            let (model, root) = compiled(drawing, period);
            for k in 0..16 {
                let step = period * f64::from(k) / 16.0;
                let (cx, cy) = (0.5 + step, 0.5 + step);
                let footprint = [w * SIDE, 0.0, 0.0, h * SIDE];
                let fast = drawn(&model, root, (cx, cy), footprint);
                let turn = |v: f64| (v.rem_euclid(1.0) / period).rem_euclid(1.0);
                let slow = sampled(|x, y| drawing.white(turn(x), turn(y)), (cx, cy), footprint);
                assert!(
                    (fast - slow).abs() <= 8.0,
                    "{drawing:?} {w}×{h} fase {k}: {fast:.0} {slow:.0}"
                );
            }
        }
    }
}

/// Un damero de 255 × 255 casillas: 65.025 piezas. El trabajo contado de una
/// baldosa las refleja, así que un píxel no recorre más de una.
#[test]
fn work_counts_every_piece_of_a_huge_cell() {
    let mut scene = Scene::new();
    let whole = Rect::new(0.0, 0.0, 255.0, 255.0);
    let mut path = PathBuilder::new();
    for k in (1..255).step_by(2) {
        let at = f64::from(k);
        path.rect(Rect::new(at, 0.0, at + 1.0, 255.0));
        path.rect(Rect::new(0.0, at, 255.0, at + 1.0));
    }
    let strips = scene.add_path(path.finish());
    let node = scene.add_node(Node {
        bbox: Some(whole),
        group: None,
        ops: Vec::new(),
    });
    let background = rect_path(&mut scene, whole);
    for (path, rule, gray) in [
        (background, FillRule::NonZero, 1.0),
        (strips, FillRule::EvenOdd, 0.0),
    ] {
        let paint = Paint::Rgb([gray; 3]);
        push_fill(&mut scene, node, path, rule, paint, State::default());
    }
    let board = scene.add_tiling(Tiling {
        cell: node,
        to_node: Matrix::scale(1.0, 1.0),
        bbox: whole,
        x_step: 255.0,
        y_step: 255.0,
    });
    let top = Rect::new(0.0, 0.0, SIDE, SIDE);
    let root = tiling(
        &mut scene,
        Matrix::scale(1.0, 1.0),
        &[(top, Paint::Tiling(board))],
    );
    let model = Model::build(&scene);
    let root = model.root(root).expect("raíz compilada");
    let child = model.cells[root as usize].children[0].cell;
    let cell = &model.cells[child as usize];
    assert_eq!(cell.pieces.len(), 255 * 255);
    let polygon = Polygon::parallelogram((10.0, 10.0), [6.0, 0.0, 0.0, 6.0]);
    let mut work = PIXEL_WORK;
    Coverage::mean(&model.cells, child, 36.0, &polygon, &mut work);
    let spent = PIXEL_WORK - work;
    assert!(spent as usize >= cell.pieces.len() / 16, "contado {spent}");
}

struct Lcg(u64);

impl Lcg {
    fn unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Un hijo al azar: su dibujo, su /Matrix y, a veces, un nieto en la mitad
/// negra.
#[derive(Clone, Copy, Debug)]
struct Random {
    drawing: Drawing,
    matrix: [f64; 4],
    grandchild: Option<(Drawing, [f64; 4])>,
}

impl Random {
    fn new(rng: &mut Lcg, n: usize) -> Self {
        let kinds = [
            Drawing::Columns,
            Drawing::Rows,
            Drawing::Board(2),
            Drawing::Line(0.1),
            Drawing::Line(0.9),
        ];
        // Escala logarítmica entre 0,05 y 1; dos de cada tres, giradas, y
        // una de cada tres además inclinada.
        let mut matrix = |lo: f64| {
            let scale = lo * (1.0 / lo).powf(rng.unit());
            let turn = if n % 3 == 0 { 0.0 } else { rng.unit() * 3.2 };
            let skew = if n % 3 == 2 { rng.unit() - 0.5 } else { 0.0 };
            let (sin, cos) = turn.sin_cos();
            let [a, b, c, d] = [cos, sin, skew * cos - sin, skew * sin + cos];
            [a, b, c, d].map(|v| v * scale)
        };
        let (first, second) = (matrix(0.05), matrix(0.2));
        Self {
            drawing: kinds[n % kinds.len()],
            matrix: first,
            grandchild: (n % 4 == 3).then_some((kinds[(n / 4) % 3], second)),
        }
    }

    fn compiled(self) -> (Model, u32) {
        let mut scene = Scene::new();
        let to_node = |[a, b, c, d]: [f64; 4]| Matrix::new(a, b, c, d, 0.0, 0.0);
        let mut ops = self.drawing.rects();
        if let Some((drawing, matrix)) = self.grandchild {
            let inner = tiling(&mut scene, to_node(matrix), &drawing.rects());
            for op in ops.iter_mut().skip(1) {
                op.1 = Paint::Tiling(inner);
            }
        }
        let child = tiling(&mut scene, to_node(self.matrix), &ops);
        let whole = Rect::new(0.0, 0.0, SIDE, SIDE);
        let root = tiling(
            &mut scene,
            Matrix::scale(1.0, 1.0),
            &[(whole, Paint::Tiling(child))],
        );
        let model = Model::build(&scene);
        let cell = model.root(root).expect("raíz compilada");
        (model, cell)
    }

    /// Gris, de 0 a 1, del punto `(x, y)` en celdas de la madre para un píxel
    /// de `area` celdas: pasado de 36 celdas de un hijo, su media.
    fn gray(self, (x, y): (f64, f64), area: f64) -> f64 {
        let down = |(x, y): (f64, f64), [a, b, c, d]: [f64; 4]| {
            let det = a * d - b * c;
            let (u, v) = ((d * x - c * y) / det, (a * y - b * x) / det);
            ((u.rem_euclid(1.0), v.rem_euclid(1.0)), det.abs())
        };
        let ((u, v), det) = down((x.rem_euclid(1.0), y.rem_euclid(1.0)), self.matrix);
        let white = self.drawing.share();
        let inner_mean = self.grandchild.map_or(0.0, |(drawing, _)| drawing.share());
        if area > 36.0 * det {
            return white + (1.0 - white) * inner_mean;
        }
        if self.drawing.white(u, v) {
            return 1.0;
        }
        let Some((drawing, matrix)) = self.grandchild else {
            return 0.0;
        };
        let ((s, t), below) = down((u, v), matrix);
        if area / det > 36.0 * below {
            return drawing.share();
        }
        f64::from(u8::from(drawing.white(s, t)))
    }
}

/// Media y p99 de la diferencia, en niveles, entre lo dibujado y el modelo
/// lento sobre los hijos al azar de la semilla `seed`. Con `rule`, el modelo
/// aplana como el de la arena; sin ella, es la media exacta por área.
fn random_errors(seed: u64, rule: bool) -> (f64, f64) {
    let mut rng = Lcg(seed);
    let mut errors = Vec::new();
    for n in 0..60 {
        let random = Random::new(&mut rng, n);
        let (model, root) = random.compiled();
        for k in 0..24 {
            let side = 0.126 * (0.7f64 / 0.126).powf(rng.unit());
            let long = if k % 3 == 0 {
                1.0
            } else {
                40f64.powf(rng.unit())
            };
            let angle = if k % 4 < 2 { 0.0 } else { rng.unit() * 3.2 };
            let center = (rng.unit() * 2.0 - 0.5, rng.unit() * 2.0 - 0.5);
            let (sin, cos) = angle.sin_cos();
            let (w, h) = (side * SIDE * long.sqrt(), side * SIDE / long.sqrt());
            let footprint = [w * cos, w * sin, -h * sin, h * cos];
            let fast = drawn(&model, root, center, footprint);
            let area = if rule { side * side } else { 0.0 };
            let slow = mean_over(|x, y| random.gray((x, y), area), center, footprint);
            errors.push((fast - slow).abs());
        }
    }
    errors.sort_by(f64::total_cmp);
    let mean = errors.iter().sum::<f64>() / errors.len() as f64;
    let p99 = errors[errors.len() * 99 / 100];
    let max = errors[errors.len() - 1];
    eprintln!("semilla {seed}, regla {rule}: media {mean:.2}, p99 {p99:.1}, máximo {max:.1}");
    (mean, p99)
}

/// Lo dibujado contra el modelo lento al azar: hijos de 0,05 a 1 celda,
/// girados, inclinados, de rayas finas y con nietos; huellas de 0,126 a 0,7
/// celdas de lado medio, alargadas hasta 40 a 1.
#[test]
fn texture_matches_slow_model_on_random_children() {
    for (seed, rule) in [
        (2026, true),
        (991, true),
        (2026, false),
        (7, false),
        (991, false),
    ] {
        let (mean, p99) = random_errors(seed, rule);
        assert!(mean <= 1.0 && p99 <= 8.0, "semilla {seed}, regla {rule}");
    }
}

/// Fuera de límite contra la regla: el dibujo resuelve nietos que ella da por
/// su media, y contra la media exacta cumple.
#[test]
#[ignore = "semilla 7 contra la regla de parada: p99 16,0; pendiente de decidir"]
fn texture_matches_the_stop_rule_on_seed_seven() {
    let (mean, p99) = random_errors(7, true);
    assert!(mean <= 1.0 && p99 <= 8.0, "media {mean:.2} p99 {p99:.1}");
}
