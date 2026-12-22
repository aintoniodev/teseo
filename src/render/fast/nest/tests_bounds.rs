//! Coste por píxel acotado y reparto exacto en los casos que lo engañan.

use super::Model;
use super::eval::Instance;
use super::tests::{push_fill, rect_path};
use crate::geom::{Matrix, Rect};
use crate::scene::{FillRule, Node, NodeId, Paint, Scene, State, Tiling, TilingId};
use std::sync::mpsc;
use std::time::Duration;

const SIDE: f64 = 10.0;

fn fill(scene: &mut Scene, node: NodeId, rect: Rect, paint: Paint) {
    let path = rect_path(scene, rect);
    let rule = FillRule::NonZero;
    push_fill(scene, node, path, rule, paint, State::default());
}

fn gray(value: f32) -> Paint {
    Paint::Rgb([value; 3])
}

/// Mosaico de lado `SIDE` con esos rellenos.
fn tiling(scene: &mut Scene, to_node: Matrix, ops: &[(Rect, Paint)]) -> TilingId {
    let bbox = Rect::new(0.0, 0.0, SIDE, SIDE);
    let cell = scene.add_node(Node {
        bbox: Some(bbox),
        group: None,
        ops: Vec::new(),
    });
    for (rect, paint) in ops {
        fill(scene, cell, *rect, paint.clone());
    }
    scene.add_tiling(Tiling {
        cell,
        to_node,
        bbox,
        x_step: SIDE,
        y_step: SIDE,
    })
}

/// Los cuatro cuadrantes, con la columna y la fila de cada uno.
fn quadrants() -> [(usize, usize, Rect); 4] {
    let half = SIDE / 2.0;
    [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| {
        let (x, y) = (i as f64 * half, j as f64 * half);
        (i, j, Rect::new(x, y, x + half, y + half))
    })
}

/// Ajedrez liso de 2 × 2: negro abajo a la izquierda y arriba a la derecha.
fn board(scene: &mut Scene) -> TilingId {
    let ops = quadrants().map(|(i, j, r)| (r, gray(((i + j) % 2) as f32)));
    tiling(scene, Matrix::scale(1.0, 1.0), &ops)
}

/// Matriz patrón → píxeles con la que el píxel `(10, 10)` cae centrado en
/// `center` y sus lados son `(a, b)` y `(c, d)` en el patrón.
fn placed([a, b, c, d]: [f64; 4], (x, y): (f64, f64)) -> Matrix {
    let (tx, ty) = (x - 10.5 * (a + c), y - 10.5 * (b + d));
    Matrix::new(a, b, c, d, tx, ty)
        .invert()
        .expect("invertible")
}

/// Gris del píxel `(10, 10)`, con un límite de tiempo.
fn pixel(scene: Scene, root: TilingId, to_device: Matrix) -> u8 {
    let (done, wait) = mpsc::channel();
    std::thread::spawn(move || {
        let model = Model::build(&scene);
        let cell = model.root(root).expect("raíz compilada");
        let instance = Instance::new(&model, cell, &to_device).expect("instancia");
        done.send(instance.pixel(10, 10)[0]).expect("aviso");
    });
    wait.recv_timeout(Duration::from_secs(20))
        .expect("el píxel no acaba en 20 s")
}

/// `levels` patrones, cada uno con sus cuatro cuadrantes pintados con el
/// siguiente: sin tope, el píxel del cruce costaría `4^levels`.
fn chain(levels: usize) {
    let mut scene = Scene::new();
    let mut next = board(&mut scene);
    for _ in 1..levels {
        let ops = quadrants().map(|(_, _, r)| (r, Paint::Tiling(next)));
        next = tiling(&mut scene, Matrix::scale(1.0, 1.0), &ops);
    }
    let to_device = placed([0.3, 0.0, 0.0, 0.3], (5.0, 5.0));
    let value = pixel(scene, next, to_device);
    assert!((100..=155).contains(&value), "{value}");
}

#[test]
fn chain_of_sixteen_patterns_finishes() {
    chain(16);
}

#[test]
fn chain_of_a_hundred_and_twenty_eight_patterns_finishes() {
    chain(128);
}

/// Cuatro patrones por nivel, desplazados para que sus cortes crucen siempre
/// el centro de cada trozo del píxel: el recorte se parte en cuatro a cada
/// nivel.
#[test]
fn clipping_that_splits_at_every_level_finishes() {
    let (mut scene, side, levels) = (Scene::new(), 0.5, 20);
    let mut next = [board(&mut scene); 4];
    for level in (1..levels).rev() {
        // Ancho del trozo del píxel en el nivel anterior.
        let width = side / f64::from(1 << level);
        next = quadrants().map(|(i, j, _)| {
            let shift = |k: usize| (k as f64 - 0.5) * 0.5 * width;
            let to_node = Matrix::new(1.0, 0.0, 0.0, 1.0, shift(i), shift(j));
            let ops = quadrants().map(|(x, y, r)| (r, Paint::Tiling(next[2 * y + x])));
            tiling(&mut scene, to_node, &ops)
        });
    }
    let ops = quadrants().map(|(x, y, r)| (r, Paint::Tiling(next[2 * y + x])));
    let root = tiling(&mut scene, Matrix::scale(1.0, 1.0), &ops);
    let to_device = placed([side, 0.0, 0.0, side], (5.0, 5.0));
    pixel(scene, root, to_device);
}

/// Ajedrez cuyos cuadros negros son un patrón hijo, para que sea anidado.
fn nested_board() -> (Scene, TilingId) {
    let mut scene = Scene::new();
    let whole = Rect::new(0.0, 0.0, SIDE, SIDE);
    let black = tiling(&mut scene, Matrix::scale(1.0, 1.0), &[(whole, gray(0.0))]);
    let ops = quadrants().map(|(i, j, r)| {
        let paint = if i == j {
            Paint::Tiling(black)
        } else {
            gray(1.0)
        };
        (r, paint)
    });
    let root = tiling(&mut scene, Matrix::scale(1.0, 1.0), &ops);
    (scene, root)
}

/// Una huella fina en diagonal sobre la esquina solo pisa un color.
#[test]
fn thin_diagonal_footprint_on_a_corner_sees_one_color() {
    for (turn, expected) in [(1.0, 0), (-1.0, 255)] {
        let (scene, root) = nested_board();
        let footprint = [0.4, 0.4 * turn, -0.002 * turn, 0.002];
        let value = pixel(scene, root, placed(footprint, (5.0, 5.0)));
        assert!(value.abs_diff(expected) <= 8, "{turn}: {value}");
    }
}

/// El hijo es negro dentro de su casilla y blanco justo fuera de ella, en el
/// otro lado de su baldosa: el borde no puede tomar ese blanco.
#[test]
fn edge_pixel_colors_the_child_by_its_own_part() {
    let mut scene = Scene::new();
    let half = SIDE / 2.0;
    let left = Rect::new(0.0, 0.0, half, SIDE);
    let right = Rect::new(half, 0.0, SIDE, SIDE);
    let ops = [(left, gray(1.0)), (right, gray(0.0))];
    let child = tiling(&mut scene, Matrix::scale(1.0, 1.0), &ops);
    let ops = [(left, gray(1.0)), (right, Paint::Tiling(child))];
    let root = tiling(&mut scene, Matrix::scale(1.0, 1.0), &ops);
    let value = pixel(scene, root, placed([0.47, 0.0, 0.0, 0.47], (half, 3.0)));
    assert!(value.abs_diff(128) <= 8, "{value}");
}
