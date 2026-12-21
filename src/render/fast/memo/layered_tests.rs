//! Pruebas de la página por tramos: pirámides y elementos corrientes.

use super::tests::{fixed_placement, image_diff, page_view, pyramid_scene};
use super::{compile, recognize};
use crate::geom::{Matrix, Rect};
use crate::image::Image;
use crate::render::{self, Mode, Options};
use crate::scene::{Blend, FillRule, Node, Op, Paint, PathBuilder, Scene, State};
use crate::view::View;

/// Niveles de la cadena de prueba: 2^7 colocaciones por 2 hojas.
const DEPTH: usize = 7;

fn rect_fill(scene: &mut Scene, rect: Rect, color: [f32; 3], blend: Blend) -> Op {
    let mut builder = PathBuilder::new();
    builder.rect(rect);
    let path = scene.add_path(builder.finish());
    let paint = scene.add_paint(Paint::Rgb(color));
    let to_node = scene.add_matrix(Matrix::identity());
    let state = scene.add_state(State {
        blend,
        ..State::default()
    });
    Op::Fill {
        path,
        to_node,
        rule: FillRule::NonZero,
        paint,
        state,
    }
}

/// Una Form sin grupo colocada una vez, como la hoja dibujada en grande.
fn form(scene: &mut Scene, matrix: Matrix, color: [f32; 3]) -> Op {
    let fill = rect_fill(
        scene,
        Rect::new(100.0, 100.0, 900.0, 600.0),
        color,
        Blend::Normal,
    );
    let node = scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group: None,
        ops: vec![fill],
    });
    let to_node = scene.add_matrix(matrix);
    let state = scene.add_state(State::default());
    Op::Child {
        node,
        to_node,
        state,
    }
}

fn base() -> Scene {
    pyramid_scene(Blend::Multiply, false, DEPTH)
}

fn root_ops(scene: &mut Scene) -> &mut Vec<Op> {
    let root = scene.root.index();
    &mut scene.nodes[root].ops
}

fn layered(scene: &Scene, view: &View) -> bool {
    compile::compile(scene, view).is_some_and(|plan| plan.stack.is_some())
}

fn draw(scene: &Scene, view: &View, mode: Mode) -> Image {
    render::render(scene, view, &Options { mode }).expect("dibujo")
}

fn assert_matches_exact(scene: &Scene, view: &View) {
    assert!(layered(scene, view), "no se partió en tramos");
    let exact = draw(
        scene,
        view,
        Mode::Exact {
            samples: 256,
            seed: 7,
        },
    );
    let fast = draw(scene, view, Mode::Fast);
    let (mean, p99) = image_diff(&exact, &fast);
    assert!(mean <= 2.1 && p99 <= 8, "media {mean:.3}, p99 {p99}");
}

#[test]
fn elements_above_a_pyramid_are_painted_over_it() {
    let view = page_view(128);
    let mut scene = base();
    let alone = draw(&scene, &view, Mode::Fast);
    let square = rect_fill(
        &mut scene,
        Rect::new(0.0, 0.0, 400.0, 400.0),
        [1.0; 3],
        Blend::Normal,
    );
    let leaf = form(
        &mut scene,
        fixed_placement(200.0, 200.0, 0.3, 30.0),
        [0.0, 0.5, 0.0],
    );
    root_ops(&mut scene).extend([square, leaf]);
    assert_matches_exact(&scene, &view);
    let with = draw(&scene, &view, Mode::Fast);
    let changed = with
        .rgb
        .chunks(3)
        .zip(alone.rgb.chunks(3))
        .enumerate()
        .filter(|(_, (a, b))| a != b);
    for (index, _) in changed {
        let (x, y) = (index % 128, index / 128);
        assert!(x <= 52 && y >= 75, "cambia fuera del cuadro: {x},{y}");
    }
}

#[test]
fn elements_below_a_pyramid_stay_below() {
    let view = page_view(128);
    let mut scene = base();
    let below = form(&mut scene, Matrix::identity(), [0.9, 0.2, 0.2]);
    root_ops(&mut scene).insert(0, below);
    assert_matches_exact(&scene, &view);
}

#[test]
fn two_pyramids_compose_in_order() {
    let view = page_view(128);
    let mut scene = base();
    let mut second = root_ops(&mut scene)[0];
    let moved = scene.add_matrix(fixed_placement(650.0, 650.0, 0.5, 40.0));
    let Op::Child { to_node, .. } = &mut second else {
        panic!("la raíz coloca la cadena");
    };
    *to_node = moved;
    let between = form(
        &mut scene,
        fixed_placement(600.0, 600.0, 0.4, 0.0),
        [0.1; 3],
    );
    root_ops(&mut scene).extend([between, second]);
    assert_matches_exact(&scene, &view);
}

#[test]
fn a_blend_above_a_pyramid_is_not_split() {
    let view = page_view(128);
    let mut scene = base();
    let square = rect_fill(
        &mut scene,
        Rect::new(0.0, 0.0, 400.0, 400.0),
        [0.5; 3],
        Blend::Multiply,
    );
    let leaf = form(&mut scene, Matrix::identity(), [0.2; 3]);
    root_ops(&mut scene).extend([square, leaf]);
    assert!(!layered(&scene, &view));
    assert!(recognize(&scene, &view).is_none_or(|memo| memo.plan.stack.is_none()));
}
