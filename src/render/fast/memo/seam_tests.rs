//! Copias pegadas de un mismo grupo: sin junta entre ellas, nivel tras nivel,
//! contra el modo exacto.

use super::tests::{fixed_placement, image_diff, page_view};
use crate::geom::{Matrix, Rect};
use crate::render::{self, Mode, Options};
use crate::scene::{
    Blend, FillRule, Group, MatrixId, Node, NodeId, Op, Paint, PathBuilder, Scene, State, StateId,
};

const ISOLATED: Option<Group> = Some(Group {
    isolated: true,
    knockout: false,
});

fn node(scene: &mut Scene, group: Option<Group>, ops: Vec<Op>) -> NodeId {
    scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group,
        ops,
    })
}

fn place(scene: &mut Scene, child: NodeId, matrix: Matrix, state: StateId) -> Op {
    Op::Child {
        node: child,
        to_node: scene.add_matrix(matrix),
        state,
    }
}

/// Las `n × n` colocaciones que teselan el `BBox`; en `turned` cada una va
/// girada un múltiplo de 90° sobre su centro.
fn tiles(n: u32, turned: bool) -> Vec<Matrix> {
    let side = 1000.0 / f64::from(n);
    (0..n * n)
        .map(|k| {
            let (i, j) = (k % n, k / n);
            let turn = if turned {
                90.0 * f64::from((i + 2 * j) % 4)
            } else {
                0.0
            };
            fixed_placement(
                (f64::from(i) + 0.5) * side,
                (f64::from(j) + 0.5) * side,
                1.0 / f64::from(n),
                turn,
            )
        })
        .collect()
}

/// Un cuadrado negro opaco repetido en mosaico `levels` veces. Las copias de
/// arriba del todo van con `blend`.
fn mosaic(n: u32, levels: usize, turned: bool, blend: Blend) -> Scene {
    let mut scene = Scene::new();
    let normal = scene.add_state(State::default());
    let mixed = scene.add_state(State {
        blend,
        ..State::default()
    });
    let mut square = PathBuilder::new();
    square.rect(Rect::new(0.0, 0.0, 1000.0, 1000.0));
    let path = scene.add_path(square.finish());
    let paint = scene.add_paint(Paint::Rgb([0.0; 3]));
    let fill = Op::Fill {
        path,
        rule: FillRule::NonZero,
        paint,
        to_node: MatrixId(0),
        state: normal,
    };
    let mut below = node(&mut scene, None, vec![fill]);
    for level in 0..levels {
        let state = if level == 0 { normal } else { mixed };
        let ops = tiles(n, turned)
            .into_iter()
            .map(|m| place(&mut scene, below, m, state))
            .collect();
        below = node(&mut scene, ISOLATED, ops);
    }
    let root = scene.root.index();
    let top = place(&mut scene, below, Matrix::identity(), normal);
    scene.nodes[root].ops.push(top);
    scene
}

fn assert_seamless(scene: &Scene, side: u32, what: &str) {
    let view = page_view(side);
    let draw = |mode| render::render(scene, &view, &Options { mode }).expect("dibujo");
    let exact = draw(Mode::Exact {
        samples: 64,
        seed: 7,
    });
    let fast = draw(Mode::Fast);
    let (mean, p99) = image_diff(&exact, &fast);
    assert!(
        mean <= 1.0 && p99 <= 8,
        "{what} a {side}: media {mean:.3}, p99 {p99}"
    );
}

#[test]
fn adjacent_copies_leave_no_seam_between_levels() {
    // Sin las páginas diminutas, que toman más muestras y rozan el borde.
    for side in [131, 257, 351] {
        for (levels, turned) in [(4, false), (6, false), (6, true)] {
            let scene = mosaic(2, levels, turned, Blend::Normal);
            assert_seamless(&scene, side, &format!("{levels} niveles, giro {turned}"));
        }
        assert_seamless(&mosaic(2, 6, false, Blend::Multiply), side, "multiplicadas");
    }
    // Con un píxel de página por muestra, las divisiones de arriba del todo
    // cuentan en el percentil si la página es pequeña.
    assert_seamless(&mosaic(3, 4, false, Blend::Normal), 501, "de tres en tres");
}
