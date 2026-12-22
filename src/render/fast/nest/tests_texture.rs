//! La textura de una celda contra un modelo lento e independiente: el color de
//! un punto del hijo se calcula a mano y se muestrea la huella.

use super::Model;
use super::area::Polygon;
use super::tests::{push_fill, rect_path};
use crate::geom::{Matrix, Rect};
use crate::scene::{FillRule, Node, Paint, Scene, State, Tiling, TilingId};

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
}

impl Drawing {
    fn white(self, u: f64, v: f64) -> bool {
        match self {
            Drawing::Columns => u >= 0.5,
            Drawing::Rows => v >= 0.5,
            Drawing::Board(n) => ((u * n as f64) as usize + (v * n as f64) as usize) % 2 == 1,
        }
    }

    fn rects(self) -> Vec<(Rect, Paint)> {
        let whole = Rect::new(0.0, 0.0, SIDE, SIDE);
        let mut out = vec![(whole, Paint::Rgb([1.0; 3]))];
        let black = Paint::Rgb([0.0; 3]);
        match self {
            Drawing::Columns => out.push((Rect::new(0.0, 0.0, SIDE / 2.0, SIDE), black)),
            Drawing::Rows => out.push((Rect::new(0.0, 0.0, SIDE, SIDE / 2.0), black)),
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

/// Un hijo de 4.096 casillas no puede quedar plano dentro de la textura de su
/// madre: o sale bien o la madre no usa textura.
#[test]
fn a_child_with_thousands_of_pieces_is_not_flattened() {
    // Casillas de 1/8 de celda, del tamaño de la huella: se han de ver.
    let case = (Drawing::Board(64), 8.0);
    let model = compiled(case.0, case.1);
    for k in 0..8 {
        let center = (0.19 + 0.03 * f64::from(k), 0.31);
        if let Some((fast, slow)) = both(&model, case, center, (0.13, 0.0)) {
            assert!((fast - slow).abs() <= 8.0, "{k}: {fast:.0} {slow:.0}");
        }
    }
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

/// Textura contra modelo lento al azar, con semilla fija: hijos de 0,05 a 1
/// celda, contraste máximo, píxeles de todo el intervalo de cada nivel (0,125
/// a 0,25 celdas de lado y de 0,25 en adelante), con fases y giros.
#[test]
fn texture_matches_slow_model_on_random_children() {
    let mut rng = Lcg(2026);
    let mut errors = Vec::new();
    let mut asked = 0;
    for n in 0..48 {
        let drawing = [Drawing::Columns, Drawing::Rows, Drawing::Board(2)][n % 3];
        // Reparto logarítmico entre 0,05 y 1.
        let period = 0.05 * 20f64.powf(rng.unit());
        let model = compiled(drawing, period);
        for k in 0..24 {
            let side = if k % 2 == 0 {
                0.126 * 2f64.powf(rng.unit() * 0.98)
            } else {
                0.251 * 6f64.powf(rng.unit())
            };
            let angle = if k % 4 < 2 { 0.0 } else { rng.unit() * 3.2 };
            let center = (rng.unit() * 2.0 - 0.5, rng.unit() * 2.0 - 0.5);
            asked += 1;
            if let Some((fast, slow)) = both(&model, (drawing, period), center, (side, angle)) {
                errors.push((fast - slow).abs());
            }
        }
    }
    errors.sort_by(f64::total_cmp);
    assert!(errors.len() * 10 > asked * 9, "{} de {asked}", errors.len());
    let mean = errors.iter().sum::<f64>() / errors.len() as f64;
    let p99 = errors[errors.len() * 99 / 100];
    let max = errors[errors.len() - 1];
    eprintln!("textura: media {mean:.2}, p99 {p99:.1}, máximo {max:.1}");
    assert!(
        mean <= 1.0 && p99 <= 8.0,
        "media {mean:.2} p99 {p99:.1} máximo {max:.1}"
    );
}
