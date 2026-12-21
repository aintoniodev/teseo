//! Cada reconocedor como núcleo, con piezas debajo y encima, frente al camino
//! general.

use super::pieces::open;
use super::*;
use crate::function::Function;
use crate::geom::Point;
use crate::scene::{LineCap, LineJoin, MatrixId, StrokeStyle};
use crate::shading::{MeshVertex, Shading, ShadingKind};
use std::sync::Arc;

const ORACLE_STEP: &str = "2 copy dup mul exch dup mul add 4 lt {2 copy mul 2 mul 3 1 roll dup mul exch dup mul exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll} if";

/// Lo que hay bajo el núcleo.
#[derive(Clone, Copy, Debug)]
enum Below {
    /// Un relleno de color liso que cubre la página.
    Background,
    /// Un rectángulo que deja ver el papel a su alrededor.
    Partial,
}

/// El núcleo entre piezas de debajo y de encima: las capas lo dibujan y
/// coincide con el camino general.
fn between(build: impl Fn(&mut Scene), below: Below) {
    let mut scene = Scene::new();
    match below {
        Below::Background => piece(&mut scene, (0.0, 0.0, 64.0, 64.0), [0.9, 0.8, 0.3]),
        Below::Partial => piece(&mut scene, (4.5, 6.25, 40.0, 30.0), [0.2, 0.6, 0.3]),
    }
    build(&mut scene);
    piece(&mut scene, (30.0, 30.5, 61.2, 61.7), [0.9, 0.1, 0.6]);
    assert!(never_wrong(&scene), "{below:?}: las capas no dibujaron");
}

fn check(build: impl Fn(&mut Scene)) {
    between(&build, Below::Background);
    between(&build, Below::Partial);
}

fn oracle(scene: &mut Scene) {
    let steps = 20;
    let mut text = String::from("{ 0 0 0\n");
    for _ in 0..steps {
        text.push_str(ORACLE_STEP);
        text.push('\n');
    }
    text.push_str(&format!(
        "pop pop 3 1 roll pop pop dup {steps} ge {{pop 0 0 0}} {{sqrt 40 mul dup sin 1 add 2 div exch dup 50 add sin 1 add 2 div exch 110 add sin 1 add 2 div}} ifelse }}"
    ));
    let function = Function::from_type4(
        text.as_bytes(),
        &[[-2.1, 0.7], [-1.4, 1.4]],
        &[[0.0, 1.0]; 3],
    )
    .expect("función");
    let scale = 64.0 / 2.8;
    let shading = scene.add_shading(Shading {
        kind: ShadingKind::FunctionBased {
            domain: [-2.1, 0.7, -1.4, 1.4],
            matrix: Matrix::new(scale, 0.0, 0.0, -scale, 2.1 * scale, 1.4 * scale),
            function: Arc::new(function),
        },
        background: None,
        bbox: None,
    });
    let state = scene.add_state(State::default());
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Shade {
        shading,
        to_node: MatrixId(0),
        state,
    });
}

fn hatch(scene: &mut Scene) {
    let mut path = PathBuilder::new();
    path.move_to(Point::new(-100.0, 10.0));
    path.line_to(Point::new(100.0, 10.0));
    let path = scene.add_path(path.finish());
    let style = scene.add_stroke(StrokeStyle {
        width: 2.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 10.0,
        dash: vec![0.0005, 0.0005],
        dash_phase: 0.0,
    });
    let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
    let state = scene.add_state(State::default());
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Stroke {
        path,
        to_node: MatrixId(0),
        style,
        paint,
        state,
    });
}

fn needles(scene: &mut Scene) {
    let mut builder = PathBuilder::new();
    for i in 0..5000 {
        let (sin, cos) = (i as f64 * 2.399_963).sin_cos();
        let cx = 32.0 + 16.0 * (i as f64 * 0.7548).fract() - 8.0;
        let cy = 32.0 + 16.0 * (i as f64 * 0.5698).fract() - 8.0;
        let (nx, ny) = (-sin * 0.025, cos * 0.025);
        let (ax, ay) = (cx - cos * 100.0, cy - sin * 100.0);
        builder.move_to(Point::new(ax + nx, ay + ny));
        builder.line_to(Point::new(cx + cos * 100.0, cy + sin * 100.0));
        builder.line_to(Point::new(ax - nx, ay - ny));
        builder.close();
    }
    let path = scene.add_path(builder.finish());
    fill(scene, path, MatrixId(0), State::default(), [0.1, 0.1, 0.35]);
}

/// Una malla de 3 × 3 vértices con color en `area`, con la mezcla dada.
fn mesh_with(scene: &mut Scene, blend: Blend, alpha: f32) {
    let mut vertices = Vec::new();
    for j in 0..3 {
        for i in 0..3 {
            let (u, v) = (f64::from(i) / 2.0, f64::from(j) / 2.0);
            let color = [
                (255.0 * u) as u8,
                (255.0 * v) as u8,
                (255.0 * (1.0 - u * v)) as u8,
            ];
            vertices.push(MeshVertex {
                x: (8.0 + 48.0 * u + 3.0 * (v * 5.0).sin()) as f32,
                y: (8.0 + 48.0 * v + 3.0 * (u * 4.0).cos()) as f32,
                color,
            });
        }
    }
    let shading = scene.add_shading(Shading {
        kind: ShadingKind::LatticeMesh {
            columns: 3,
            rows: 3,
            vertices: vertices.into(),
        },
        background: None,
        bbox: None,
    });
    let state = scene.add_state(State {
        blend,
        fill_alpha: alpha,
        ..State::default()
    });
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Shade {
        shading,
        to_node: MatrixId(0),
        state,
    });
}

#[test]
fn oracle_between_pieces() {
    check(oracle);
}

#[test]
fn hatch_between_pieces() {
    check(hatch);
}

/// Media y p99 de la diferencia entre dos dibujos.
fn spread(a: &Image, b: &Image) -> (f64, u8) {
    let mut diffs: Vec<u8> = a
        .rgb
        .iter()
        .zip(&b.rgb)
        .map(|(x, y)| x.abs_diff(*y))
        .collect();
    diffs.sort_unstable();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    (mean, diffs[diffs.len() * 99 / 100])
}

/// Las agujas son una aproximación por densidad: lo que se pide a las capas es
/// no sumar error al de la ruta sola.
#[test]
fn needles_between_pieces() {
    let mut alone = Scene::new();
    needles(&mut alone);
    let route = crate::render::fast::render(
        &alone,
        &view(),
        &crate::render::Options {
            mode: crate::render::Mode::Fast,
        },
    )
    .expect("sin error");
    let (route_mean, route_p99) = spread(&route, &general(&alone));
    for below in [Below::Background, Below::Partial] {
        let mut scene = Scene::new();
        match below {
            Below::Background => piece(&mut scene, (0.0, 0.0, 64.0, 64.0), [0.9, 0.8, 0.3]),
            Below::Partial => piece(&mut scene, (4.5, 6.25, 40.0, 30.0), [0.2, 0.6, 0.3]),
        }
        needles(&mut scene);
        piece(&mut scene, (30.0, 30.5, 61.2, 61.7), [0.9, 0.1, 0.6]);
        let image = render(&scene, &view())
            .expect("sin error")
            .expect("por capas");
        let (mean, p99) = spread(&image, &general(&scene));
        assert!(
            mean <= route_mean + 1.0 && p99 <= route_p99.max(8),
            "{below:?}: media {mean} (ruta sola {route_mean}), p99 {p99} ({route_p99})"
        );
    }
}

#[test]
fn mesh_between_pieces() {
    check(|scene| mesh_with(scene, Blend::Normal, 1.0));
    check(|scene| mesh_with(scene, Blend::Normal, 0.6));
}

/// Una pieza lisa debajo de la malla, con la mezcla y la opacidad dadas.
/// Caja, color y opacidad de una pieza lisa.
type Tile = (f64, f64, f64, f64, [f32; 3], f32);

fn mesh_over(below: &[Tile], blend: Blend) -> Scene {
    let mut scene = Scene::new();
    for &(x0, y0, x1, y1, color, alpha) in below {
        let state = State {
            fill_alpha: alpha,
            ..State::default()
        };
        piece_with(&mut scene, (x0, y0, x1, y1), color, state);
    }
    mesh_with(&mut scene, blend, 1.0);
    scene
}

const PAGE: (f64, f64, f64, f64) = (0.0, 0.0, 64.0, 64.0);

#[test]
fn white_background_under_a_blending_mesh_stays_white() {
    for blend in [Blend::Hue, Blend::Screen, Blend::Lighten, Blend::Difference] {
        let scene = mesh_over(&[(PAGE.0, PAGE.1, PAGE.2, PAGE.3, [1.0; 3], 1.0)], blend);
        assert!(never_wrong(&scene), "{blend:?}");
    }
}

#[test]
fn translucent_background_under_a_blending_mesh_is_not_an_opaque_tint() {
    for blend in [Blend::Hue, Blend::Multiply, Blend::Normal] {
        let scene = mesh_over(
            &[(PAGE.0, PAGE.1, PAGE.2, PAGE.3, [0.9, 0.1, 0.1], 0.5)],
            blend,
        );
        let drawn = never_wrong(&scene);
        assert!(drawn || blend != Blend::Normal, "sin capas sobre un dibujo");
    }
}

#[test]
fn lighter_tint_beside_a_tint_is_not_a_blend_weight() {
    let red = (0.0, 0.0, 32.0, 64.0, [0.9, 0.1, 0.1], 1.0);
    let pink = (32.0, 0.0, 64.0, 64.0, [1.0, 0.7, 0.7], 1.0);
    for blend in [Blend::Hue, Blend::Normal, Blend::Screen] {
        let drawn = never_wrong(&mesh_over(&[red, pink], blend));
        assert!(drawn || blend != Blend::Normal, "sin capas sobre un dibujo");
    }
}

#[test]
fn several_tones_under_a_blending_mesh_stay_correct() {
    let a = (0.0, 0.0, 40.0, 64.0, [0.9, 0.1, 0.1], 1.0);
    let b = (20.0, 10.0, 64.0, 50.0, [0.1, 0.2, 0.9], 1.0);
    for blend in [Blend::Hue, Blend::Multiply, Blend::Normal] {
        let drawn = never_wrong(&mesh_over(&[a, b], blend));
        assert!(drawn || blend != Blend::Normal, "sin capas sobre un dibujo");
    }
}

#[test]
fn mesh_over_a_solid_background_and_over_nothing_is_drawn_by_layers() {
    for blend in [Blend::Hue, Blend::Screen, Blend::Difference, Blend::Normal] {
        let page = (PAGE.0, PAGE.1, PAGE.2, PAGE.3, [0.9, 0.3, 0.2], 1.0);
        assert!(
            never_wrong(&mesh_over(&[page], blend)),
            "{blend:?} con fondo"
        );
    }
    let mut scene = Scene::new();
    mesh_with(&mut scene, Blend::Hue, 1.0);
    piece(&mut scene, (30.0, 30.5, 61.2, 61.7), [0.9, 0.1, 0.6]);
    assert!(never_wrong(&scene));
}

#[test]
fn single_tone_partially_under_a_blending_mesh_is_layered() {
    let tile = (7.3, 11.6, 41.2, 52.9, [0.2, 0.6, 0.3], 1.0);
    let second = (30.0, 5.0, 58.4, 20.5, [0.2, 0.6, 0.3], 1.0);
    for blend in [Blend::Hue, Blend::Screen, Blend::Difference, Blend::Normal] {
        for below in [&[tile][..], &[tile, second][..]] {
            let scene = mesh_over(below, blend);
            layered(&scene);
        }
    }
}

#[test]
fn two_tones_under_a_blending_mesh_are_not_layered_as_one() {
    let a = (0.0, 0.0, 40.0, 64.0, [0.9, 0.1, 0.1], 1.0);
    let b = (20.0, 10.0, 64.0, 50.0, [0.1, 0.2, 0.9], 1.0);
    assert!(!never_wrong(&mesh_over(&[a, b], Blend::Hue)));
}

#[test]
fn stacked_blends_over_a_half_covered_tone_are_not_interpolated() {
    // Con dos mezclas seguidas el color deja de ser afín en la cobertura.
    let scene_over = |tile| {
        let mut scene = mesh_over(&[tile], Blend::Difference);
        mesh_with(&mut scene, Blend::Difference, 1.0);
        scene
    };
    let half = scene_over((10.5, 10.5, 40.5, 40.5, [0.9, 0.1, 0.1], 1.0));
    let drawn = render(&half, &view()).expect("sin error");
    assert!(drawn.is_none(), "bordes a medias: camino general");
    let whole = scene_over((10.0, 10.0, 40.0, 40.0, [0.9, 0.1, 0.1], 1.0));
    let drawn = render(&whole, &view()).expect("sin error");
    // Frente al modo exacto: en el borde de la malla el camino general mezcla
    // por cobertura del píxel, y dos mezclas seguidas ahí no son exactas.
    let mode = crate::render::Mode::Exact {
        samples: 256,
        seed: 1,
    };
    let exact = crate::render::render(&whole, &view(), &crate::render::Options { mode });
    close(
        &drawn.expect("bordes enteros: por capas"),
        &exact.expect("exacto"),
    );
}

#[test]
fn bow_tie_clip_over_a_mesh_is_not_a_rectangle() {
    for (corners, rectangle) in [
        ([(4.0, 4.0), (60.0, 4.0), (4.0, 60.0), (60.0, 60.0)], false),
        ([(4.0, 4.0), (60.0, 4.0), (60.0, 60.0), (4.0, 60.0)], true),
    ] {
        let mut scene = Scene::new();
        mesh_with(&mut scene, Blend::Normal, 1.0);
        let path = open(&mut scene, &corners, true);
        let clip = scene.add_clip(crate::scene::Clip {
            parent: None,
            path,
            to_node: Matrix::identity(),
            rule: crate::scene::FillRule::NonZero,
        });
        let state = scene.add_state(plain(Some(clip)));
        let root = scene.root.index();
        let Some(Op::Shade { state: slot, .. }) = scene.nodes[root].ops.last_mut() else {
            panic!("falta la malla");
        };
        *slot = state;
        // Sola, por la ruta de mallas, y con una pieza encima, por capas.
        let mesh =
            crate::render::fast::mesh::recognize_ops(&scene, &scene.nodes[root].ops, &view());
        assert_eq!(mesh.expect("sin error").is_some(), rectangle);
        piece(&mut scene, (30.0, 30.5, 61.2, 61.7), [0.9, 0.1, 0.6]);
        assert_eq!(never_wrong(&scene), rectangle);
    }
}
