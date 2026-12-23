//! Huellas alargadas, hostiles y abundantes: la media exacta se conoce porque
//! la celda son dos franjas, una blanca y otra negra (un hijo), a medias.

use super::Model;
use super::area::affordable;
use super::eval::Instance;
use super::tests::{push_fill, rect_path};
use crate::geom::{Matrix, Rect};
use crate::scene::{FillRule, Node, NodeId, Paint, Scene, State, Tiling, TilingId};

const SIDE: f64 = 16.0;
const BLACK: [f32; 3] = [0.0; 3];
const WHITE: [f32; 3] = [1.0; 3];

fn solid_cell(scene: &mut Scene, color: [f32; 3]) -> NodeId {
    let bbox = Rect::new(0.0, 0.0, SIDE, SIDE);
    let node = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    fill(scene, node, bbox, Paint::Rgb(color));
    node
}

fn fill(scene: &mut Scene, node: NodeId, rect: Rect, paint: Paint) {
    let path = rect_path(scene, rect);
    let rule = FillRule::NonZero;
    push_fill(scene, node, path, rule, paint, State::default());
}

fn tiling(scene: &mut Scene, cell: NodeId) -> TilingId {
    scene.add_tiling(Tiling {
        cell,
        to_node: Matrix::scale(1.0, 1.0),
        bbox: Rect::new(0.0, 0.0, SIDE, SIDE),
        x_step: SIDE,
        y_step: SIDE,
    })
}

/// Franjas blancas en `[0, 8)` y negras en `[8, 16)`, a lo largo de `x` si
/// `horizontal` (es decir, cambian con `y`).
fn stripes(horizontal: bool) -> (Scene, TilingId) {
    let mut scene = Scene::new();
    let black = solid_cell(&mut scene, BLACK);
    let child = tiling(&mut scene, black);
    let cell = solid_cell(&mut scene, WHITE);
    let half = if horizontal {
        Rect::new(0.0, 8.0, SIDE, SIDE)
    } else {
        Rect::new(8.0, 0.0, SIDE, SIDE)
    };
    fill(&mut scene, cell, half, Paint::Tiling(child));
    let root = tiling(&mut scene, cell);
    (scene, root)
}

fn instance<'a>(model: &'a Model, root: TilingId, to_device: &Matrix) -> Instance<'a> {
    let cell = model.root(root).expect("raíz compilada");
    Instance::new(model, cell, to_device).expect("instancia")
}

/// Matriz con la que un píxel mide `w × h` unidades del patrón.
fn pixel_of(w: f64, h: f64) -> Matrix {
    Matrix::new(1.0 / w, 0.0, 0.0, 1.0 / h, 0.0, 0.0)
}

#[test]
fn footprint_long_across_the_lines_averages_the_stripes() {
    for (horizontal, w, h) in [(true, 1.0, 256.0), (false, 256.0, 1.0)] {
        let (scene, root) = stripes(horizontal);
        let model = Model::build(&scene);
        let instance = instance(&model, root, &pixel_of(w, h));
        for y in 0..4 {
            for x in 0..8 {
                let got = instance.pixel(x, y)[0];
                assert!(got.abs_diff(128) <= 1, "{w}×{h} píxel {x},{y}: {got}");
            }
        }
    }
}

#[test]
fn narrow_footprint_keeps_the_stripe_edge_sharp() {
    for (horizontal, w, h) in [(true, 256.0, 1.0 / 32.0), (false, 1.0 / 32.0, 256.0)] {
        let (scene, root) = stripes(horizontal);
        let model = Model::build(&scene);
        let instance = instance(&model, root, &pixel_of(w, h));
        // La franja cambia en 8 unidades: el píxel 256.
        for at in 240..272 {
            let (x, y) = if horizontal { (3, at) } else { (at, 3) };
            let want = if at < 256 { 255 } else { 0 };
            let got = instance.pixel(x, y)[0];
            assert!(got.abs_diff(want) <= 1, "{w}×{h} píxel {at}: {got}");
        }
    }
}

#[test]
fn hostile_matrices_finish_with_the_mean() {
    let pixels = [(1e6, 1e-6), (1e-6, 1e6), (1e18, 1e-18), (1e-18, 1e18)];
    for horizontal in [true, false] {
        let (scene, root) = stripes(horizontal);
        let model = Model::build(&scene);
        for (w, h) in pixels {
            let instance = instance(&model, root, &pixel_of(w, h));
            let long_across = if horizontal { h } else { w };
            if long_across > 1e3 {
                assert_eq!(instance.pixel(1, 1)[0], 128, "{w}×{h}");
            } else {
                instance.pixel(1, 1);
            }
        }
        // Tan lejos del origen, sumar un paso ya no cambia la coordenada.
        let far = Matrix::new(1.0 / 32.0, 0.0, 0.0, 1.0 / 32.0, 1e20, 1e20);
        instance(&model, root, &far).pixel(0, 0);
    }
}

#[test]
fn skewed_footprints_are_not_walked() {
    let (scene, root) = stripes(true);
    let model = Model::build(&scene);
    let cell = &model.cells[model.root(root).expect("raíz compilada") as usize];
    let sides = |w: f64, h: f64, skew: f64| {
        let one = (w * SIDE, 0.0);
        affordable(cell, one, (skew * SIDE, h * SIDE))
    };
    // Un cuadrado del tamaño del umbral, girado o no, y una huella larga.
    assert!(sides(6.0, 6.0, 0.0) && sides(5.0, 5.0, 5.0) && sides(60.0, 1.0, 0.0));
    // Área de 6 celdas con los dos lados de 60: miles de casillas.
    assert!(!sides(60.0, 0.1, 60.0));
    assert!(!sides(f64::NAN, 1.0, 0.0));
}

/// Matriz girada cuyo píxel crece con `index`: cada una pide su tabla.
fn turned(index: usize) -> Matrix {
    let scale = 1.0 / (2.0 + index as f64 * 0.01);
    let (sin, cos) = 0.3f64.sin_cos();
    let (a, b) = (scale * cos, scale * sin);
    Matrix::new(a, b, -b, a, 0.0, 0.0)
}

fn colors(model: &Model, root: TilingId, index: usize) -> Vec<[u8; 3]> {
    let instance = instance(model, root, &turned(index));
    (0..64).map(|i| instance.pixel(i % 16, i / 16)).collect()
}

#[test]
fn more_keys_than_tables_give_the_same_bytes_in_any_order() {
    const KEYS: usize = 300;
    const THREADS: usize = 4;
    let (scene, root) = stripes(true);
    let alone: Vec<_> = (0..KEYS)
        .map(|i| colors(&Model::build(&scene), root, i))
        .collect();
    let backwards = Model::build(&scene);
    for i in (0..KEYS).rev() {
        assert_eq!(colors(&backwards, root, i), alone[i], "clave {i}");
    }
    let shared = Model::build(&scene);
    std::thread::scope(|scope| {
        for start in 0..THREADS {
            let (shared, alone) = (&shared, &alone);
            scope.spawn(move || {
                for i in (start..KEYS).step_by(THREADS) {
                    assert_eq!(colors(shared, root, i), alone[i], "clave {i}");
                }
            });
        }
    });
}

/// Fija el umbral de parada en (35, 37) veces el área de la celda: por encima
/// todo es el color medio; justo por debajo aún se ven las franjas.
#[test]
fn stop_threshold_is_pinned_on_both_sides() {
    let (scene, root) = stripes(true);
    let model = Model::build(&scene);
    let spread = |ratio: f64| {
        let side = ratio.sqrt() * SIDE;
        let instance = instance(&model, root, &pixel_of(side, side));
        (0..64)
            .map(|y| instance.pixel(0, y)[0].abs_diff(128))
            .max()
            .expect("píxeles")
    };
    assert!(spread(35.0) >= 1, "a 35 se baja: {}", spread(35.0));
    assert!(spread(37.0) == 0, "a 37 se para: {}", spread(37.0));
}
