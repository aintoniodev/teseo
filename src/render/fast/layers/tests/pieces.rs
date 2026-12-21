//! Las piezas de alrededor del núcleo: mezcla, rectángulos y cadenas de recortes.

use super::*;
use crate::geom::Point;
use crate::render::fast::layers::{compose, path_rect, piece_scene};
use crate::scene::{LineCap, LineJoin, StrokeStyle};
use std::time::{Duration, Instant};

/// Un trazo grueso que cubre toda la página: ninguna ruta de relleno lo toma.
fn stroke_piece(scene: &mut Scene, state: State, color: [f32; 3]) {
    let path = open(scene, &[(0.0, 32.0), (64.0, 32.0)], false);
    let style = scene.add_stroke(StrokeStyle {
        width: 64.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 10.0,
        dash: Vec::new(),
        dash_phase: 0.0,
    });
    let paint = scene.add_paint(Paint::Rgb(color));
    let state = scene.add_state(state);
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Stroke {
        path,
        to_node: MatrixId(0),
        style,
        paint,
        state,
    });
}

fn blending(blend: Blend, alpha: f32) -> State {
    State {
        blend,
        fill_alpha: alpha,
        ..State::default()
    }
}

#[test]
fn blend_piece_below_without_background_is_not_drawn_over_white() {
    // Sin fondo de página, una diferencia sobre el vacío da el color de la
    // pieza; sobre blanco opaco daría su complemento.
    for blend in [Blend::Difference, Blend::Screen, Blend::Hue, Blend::Overlay] {
        let mut scene = Scene::new();
        piece_with(
            &mut scene,
            (2.0, 2.0, 30.0, 30.0),
            [1.0, 0.0, 0.0],
            blending(blend, 1.0),
        );
        core(&mut scene, None, MatrixId(0), 0);
        never_wrong(&scene);
    }
}

#[test]
fn blend_piece_on_top_reads_what_is_below() {
    for blend in [
        Blend::Screen,
        Blend::Lighten,
        Blend::Overlay,
        Blend::ColorDodge,
        Blend::Difference,
        Blend::Exclusion,
        Blend::Hue,
        Blend::Saturation,
        Blend::Color,
        Blend::Luminosity,
        Blend::Multiply,
    ] {
        for alpha in [1.0, 0.5] {
            let mut scene = Scene::new();
            core(&mut scene, None, MatrixId(0), 0);
            // Sobre la parte de la página que el núcleo no cubre y sobre ella.
            piece_with(
                &mut scene,
                (2.0, 2.0, 40.0, 40.0),
                [0.5, 0.5, 0.5],
                blending(blend, alpha),
            );
            never_wrong(&scene);
        }
    }
}

#[test]
fn normal_piece_with_alpha_is_drawn_by_layers() {
    let mut scene = Scene::new();
    core(&mut scene, None, MatrixId(0), 0);
    piece_with(
        &mut scene,
        (2.0, 2.0, 40.0, 40.0),
        [0.9, 0.2, 0.2],
        blending(Blend::Normal, 0.5),
    );
    let path = rect(&mut scene, 0.0, 0.0, 30.0, 64.0);
    let state = blending(Blend::Normal, 0.5);
    fill(&mut scene, path, MatrixId(0), state, [0.1, 0.1, 0.9]);
    assert!(never_wrong(&scene));
}

pub(super) fn open(scene: &mut Scene, points: &[(f64, f64)], close: bool) -> PathId {
    let mut builder = PathBuilder::new();
    for (i, &(x, y)) in points.iter().enumerate() {
        let p = Point::new(x, y);
        if i == 0 {
            builder.move_to(p);
        } else {
            builder.line_to(p);
        }
    }
    if close {
        builder.close();
    }
    scene.add_path(builder.finish())
}

/// Tres formas que no son rectángulos y que tienen cuatro puntos en las
/// esquinas de la caja.
fn false_rects(scene: &mut Scene) -> Vec<PathId> {
    let triangle = open(
        scene,
        &[(0.0, 0.0), (64.0, 0.0), (64.0, 64.0), (64.0, 64.0)],
        true,
    );
    let bow_tie = open(
        scene,
        &[(0.0, 0.0), (64.0, 0.0), (0.0, 64.0), (64.0, 64.0)],
        true,
    );
    let mut builder = PathBuilder::new();
    builder.move_to(Point::new(0.0, 0.0));
    builder.line_to(Point::new(64.0, 0.0));
    builder.move_to(Point::new(0.0, 64.0));
    builder.line_to(Point::new(64.0, 64.0));
    let lines = scene.add_path(builder.finish());
    vec![triangle, bow_tie, lines]
}

#[test]
fn path_rect_only_accepts_rectangles() {
    let mut scene = Scene::new();
    for path in false_rects(&mut scene) {
        assert!(path_rect(&scene, path, Matrix::identity()).is_none());
    }
    let closed = open(
        &mut scene,
        &[(2.0, 3.0), (9.0, 3.0), (9.0, 8.0), (2.0, 8.0)],
        true,
    );
    let open_three = open(
        &mut scene,
        &[(2.0, 3.0), (9.0, 3.0), (9.0, 8.0), (2.0, 8.0)],
        false,
    );
    let back = open(
        &mut scene,
        &[(2.0, 3.0), (9.0, 3.0), (9.0, 8.0), (2.0, 8.0), (2.0, 3.0)],
        false,
    );
    let vertical = open(
        &mut scene,
        &[(2.0, 3.0), (2.0, 8.0), (9.0, 8.0), (9.0, 3.0)],
        true,
    );
    for path in [closed, open_three, back, vertical] {
        assert_eq!(
            path_rect(&scene, path, Matrix::identity()),
            Some((2.0, 3.0, 9.0, 8.0))
        );
    }
    let skewed = open(
        &mut scene,
        &[(2.0, 3.0), (9.0, 4.0), (9.0, 8.0), (2.0, 8.0)],
        true,
    );
    assert!(path_rect(&scene, skewed, Matrix::identity()).is_none());
}

#[test]
fn false_rectangles_are_not_painted_as_squares() {
    for index in 0..3 {
        // Encima del núcleo y como fondo de página; como recorte, `path_rect` ya
        // los rechaza (arriba).
        let mut scene = Scene::new();
        let path = false_rects(&mut scene)[index];
        core(&mut scene, None, MatrixId(0), 0);
        fill(&mut scene, path, MatrixId(0), plain(None), [0.9, 0.1, 0.1]);
        never_wrong(&scene);

        let mut scene = Scene::new();
        let path = false_rects(&mut scene)[index];
        fill(&mut scene, path, MatrixId(0), plain(None), [0.2, 0.7, 0.2]);
        core(&mut scene, None, MatrixId(0), 0);
        never_wrong(&scene);
    }
}

/// `count` recortes rectangulares encadenados; el primero es `first` y los
/// demás `rest`, cada uno con la traslación `shift` en su matriz.
fn rect_chain(
    scene: &mut Scene,
    first: (f64, f64, f64, f64),
    rest: (f64, f64, f64, f64),
    shift: f64,
    count: usize,
) -> ClipId {
    let path = rect(scene, first.0, first.1, first.2, first.3);
    let mut parent = scene.add_clip(Clip {
        parent: None,
        path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    for _ in 1..count {
        let path = rect(scene, rest.0 - shift, rest.1, rest.2 - shift, rest.3);
        parent = scene.add_clip(Clip {
            parent: Some(parent),
            path,
            to_node: Matrix::translate(shift, 0.0),
            rule: FillRule::NonZero,
        });
    }
    parent
}

/// Las operaciones de la escena, copiadas y dibujadas como una pieza sobre
/// papel blanco, frente al camino general.
fn composed_matches_general(scene: &Scene) {
    let ops = scene.nodes[scene.root.index()].ops.clone();
    let image = compose(scene, &view(), &ops, None)
        .expect("sin error")
        .expect("se copia");
    close(&image, &general(scene));
}

#[test]
fn empty_intersection_of_a_deep_chain_paints_nothing() {
    let mut scene = Scene::new();
    let chain = rect_chain(
        &mut scene,
        (0.0, 0.0, 20.0, 64.0),
        (40.0, 0.0, 60.0, 64.0),
        0.0,
        34,
    );
    stroke_piece(&mut scene, plain(Some(chain)), [0.9, 0.1, 0.1]);
    composed_matches_general(&scene);
}

#[test]
fn deep_chain_with_moved_clips_keeps_the_intersection() {
    let mut scene = Scene::new();
    // Cada recorte lleva su propia traslación: la caja efectiva es [10, 40].
    let chain = rect_chain(
        &mut scene,
        (10.0, 0.0, 50.0, 64.0),
        (0.0, 0.0, 40.0, 64.0),
        0.0,
        3,
    );
    let moved = rect_chain(
        &mut scene,
        (10.0, 0.0, 50.0, 64.0),
        (5.0, 0.0, 45.0, 64.0),
        5.0,
        40,
    );
    stroke_piece(&mut scene, plain(Some(chain)), [0.9, 0.1, 0.1]);
    stroke_piece(&mut scene, plain(Some(moved)), [0.1, 0.1, 0.9]);
    composed_matches_general(&scene);
}

/// Cadena de recortes en la que son rombos los que dice `is_diamond`.
fn long_chain_is_copied(is_diamond: impl Fn(usize) -> bool) {
    const LENGTH: usize = 100_000;
    let mut scene = Scene::new();
    let big = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let diamond = open(
        &mut scene,
        &[(32.0, -10.0), (80.0, 32.0), (32.0, 80.0), (-10.0, 32.0)],
        true,
    );
    let mut parent = None;
    for i in 0..LENGTH {
        let path = if is_diamond(i) { diamond } else { big };
        parent = Some(scene.add_clip(Clip {
            parent,
            path,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        }));
    }
    let line = open(&mut scene, &[(5.0, 5.0), (50.0, 50.0)], false);
    let style = scene.add_stroke(StrokeStyle {
        width: 3.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 10.0,
        dash: Vec::new(),
        dash_phase: 0.0,
    });
    let paint = scene.add_paint(Paint::Rgb([0.1, 0.2, 0.3]));
    let state = scene.add_state(plain(parent));
    let op = Op::Stroke {
        path: line,
        to_node: MatrixId(0),
        style,
        paint,
        state,
    };
    let started = Instant::now();
    let piece = piece_scene(&scene, &[op], Matrix::identity()).expect("se copia");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(piece.scene.clips.len(), LENGTH);
}

#[test]
fn very_long_mixed_chain_is_copied_without_recursion_and_in_linear_time() {
    long_chain_is_copied(|i| i % 7 == 3);
}

/// Solo el recorte de más afuera no es un rectángulo: buscar el siguiente
/// recorte no rectangular desde cada eslabón recorrería toda la cadena.
#[test]
fn very_long_rectangle_chain_under_a_diamond_is_copied_in_linear_time() {
    long_chain_is_copied(|i| i == 0);
}
