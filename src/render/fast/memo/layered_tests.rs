//! Pruebas de la página por tramos: pirámides y elementos corrientes.

use super::tests::{fixed_placement, image_diff, page_view, pyramid_scene, radial_mask_node};
use super::{compile, recognize};
use crate::geom::{Matrix, Rect};
use crate::image::Image;
use crate::render::{self, Mode, Options};
use crate::scene::{
    Blend, FillRule, Group, Node, NodeId, Op, Paint, PathBuilder, Scene, SoftMask, State,
};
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

/// Como `layered`, sin pasar por el análisis de la ruta por nodos.
fn layered_stack(scene: &Scene, view: &View) -> bool {
    super::layered::compile(scene, view).is_some()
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

#[test]
fn elements_with_alpha_and_soft_mask_above_a_pyramid() {
    let view = page_view(128);
    let mut scene = base();
    let mask = radial_mask_node(&mut scene);
    let half = scene.add_state(State {
        fill_alpha: 0.4,
        ..State::default()
    });
    let masked = scene.add_state(State {
        soft_mask: Some(SoftMask {
            node: mask,
            to_node: Matrix::identity(),
            params: None,
        }),
        ..State::default()
    });
    for (tx, state) in [(350.0, half), (650.0, masked)] {
        let matrix = fixed_placement(tx, tx, 0.5, 0.0);
        let op = form(&mut scene, matrix, [0.1, 0.6, 0.3]);
        let Op::Child { node, .. } = op else {
            panic!("es una Form");
        };
        let Op::Fill { state: slot, .. } = &mut scene.nodes[node.index()].ops[0] else {
            panic!("la Form rellena");
        };
        *slot = state;
        root_ops(&mut scene).push(op);
    }
    assert_matches_exact(&scene, &view);
}

/// Sin partir la página la cadena iría por otra ruta, y los píxeles que el
/// elemento no toca no saldrían iguales.
#[test]
fn an_element_above_leaves_the_rest_of_the_pyramid_as_it_was() {
    let view = page_view(128);
    let mut scene = base();
    let alone = draw(&scene, &view, Mode::Fast);
    let leaf = form(
        &mut scene,
        fixed_placement(100.0, 100.0, 0.1, 0.0),
        [0.0; 3],
    );
    root_ops(&mut scene).push(leaf);
    let with = draw(&scene, &view, Mode::Fast);
    // La mitad de arriba queda lejos del elemento.
    let half = alone.rgb.len() / 2;
    assert!(with.rgb[..half] == alone.rgb[..half]);
    assert!(with.rgb != alone.rgb);
}

#[test]
fn textures_that_do_not_fit_leave_the_page_to_the_previous_path() {
    let view = page_view(64);
    let mut scene = base();
    let zoom = scene.add_matrix(Matrix::new(400.0, 0.0, 0.0, 400.0, -199_500.0, -199_500.0));
    let Op::Child { to_node, .. } = &mut root_ops(&mut scene)[0] else {
        panic!("la raíz coloca la cadena");
    };
    *to_node = zoom;
    let square = rect_fill(
        &mut scene,
        Rect::new(0.0, 0.0, 400.0, 400.0),
        [1.0; 3],
        Blend::Normal,
    );
    let leaf = form(&mut scene, Matrix::identity(), [0.2; 3]);
    root_ops(&mut scene).extend([square, leaf]);
    assert!(!layered(&scene, &view));
    let exact = draw(
        &scene,
        &view,
        Mode::Exact {
            samples: 64,
            seed: 7,
        },
    );
    let (mean, _) = image_diff(&exact, &draw(&scene, &view, Mode::Fast));
    assert!(mean <= 2.1, "media {mean:.3}");
}

/// 100 000 `Do` en la raíz de un grupo de 100 000 hijos que no forma cadena,
/// y detrás la pirámide: se mira una sola vez. Sin recordarlo se agotarían los
/// intentos antes de llegar a ella.
#[test]
fn a_rejected_form_is_examined_once() {
    const MANY: usize = 100_000;
    let mut scene = base();
    let pyramid = root_ops(&mut scene)[0];
    let state = scene.add_state(State::default());
    let to_node = scene.add_matrix(Matrix::identity());
    let child = |node: NodeId| Op::Child {
        node,
        to_node,
        state,
    };
    let bbox = Some(Rect::new(0.0, 0.0, 10.0, 10.0));
    let isolated = Some(Group {
        isolated: true,
        knockout: false,
    });
    let empty = |scene: &mut Scene, group, ops| scene.add_node(Node { bbox, group, ops });
    let leaf = empty(&mut scene, None, Vec::new());
    let below = empty(&mut scene, isolated, vec![child(leaf)]);
    let mut ops = vec![child(below); MANY];
    ops.push(child(leaf));
    let wide = empty(&mut scene, isolated, ops);
    let mut root = vec![child(wide); MANY];
    root.push(pyramid);
    *root_ops(&mut scene) = root;
    let start = std::time::Instant::now();
    assert!(layered_stack(&scene, &page_view(64)));
    assert!(start.elapsed().as_secs() < 20);
}

/// Lo que la pirámide pinta ella misma sobre la cadena (aquí, con mezcla, que
/// no se puede partir en tramos) sale suavizado: el píxel que corta un borde
/// no es ni el de dentro ni el de fuera.
#[test]
fn a_root_fill_painted_by_the_pyramid_is_antialiased() {
    let view = page_view(128);
    let mut scene = base();
    // El borde derecho cae en la columna 51, a tres cuartos de su ancho.
    let square = rect_fill(
        &mut scene,
        Rect::new(0.0, 0.0, 404.296875, 1000.0),
        [0.0; 3],
        Blend::Multiply,
    );
    root_ops(&mut scene).push(square);
    assert!(recognize(&scene, &view).is_some_and(|memo| memo.plan.stack.is_none()));
    let exact = draw(
        &scene,
        &view,
        Mode::Exact {
            samples: 256,
            seed: 7,
        },
    );
    let fast = draw(&scene, &view, Mode::Fast);
    let column = |image: &Image| {
        let red = |y: usize| f64::from(image.rgb[(y * 128 + 51) * 3]);
        (0..128).map(red).sum::<f64>() / 128.0
    };
    let (expected, got) = (column(&exact), column(&fast));
    assert!(expected > 20.0, "el borde no pesa: {expected:.1}");
    assert!(
        (expected - got).abs() < 12.0,
        "{expected:.1} frente a {got:.1}"
    );
}

/// Un `Do` con alfa no descarta la Form: el siguiente va por la pirámide.
#[test]
fn a_state_that_rules_out_one_placement_does_not_rule_out_the_form() {
    let view = page_view(128);
    let mut scene = base();
    let mut faded = root_ops(&mut scene)[0];
    let half = scene.add_state(State {
        fill_alpha: 0.5,
        ..State::default()
    });
    let Op::Child { state, .. } = &mut faded else {
        panic!("la raíz coloca la cadena");
    };
    *state = half;
    root_ops(&mut scene).insert(0, faded);
    assert_matches_exact(&scene, &view);
}
