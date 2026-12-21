//! Las capas frente al camino general, en una página pequeña.

use super::render;
use crate::geom::{Matrix, Rect};
use crate::image::Image;
use crate::render::fast::{band, plan};
use crate::scene::{
    Blend, Clip, ClipId, FillRule, MatrixId, Op, Paint, PathBuilder, PathId, Scene, State,
};
use crate::view::View;

const SIDE: u32 = 64;
/// Recortes del núcleo: por encima del mínimo de la ruta de recortes.
const CLIPS: usize = 300;

fn view() -> View {
    View {
        width: SIDE,
        height: SIDE,
        page_to_pixel: Matrix::identity(),
    }
}

fn rect(scene: &mut Scene, x0: f64, y0: f64, x1: f64, y1: f64) -> PathId {
    let mut builder = PathBuilder::new();
    builder.rect(Rect::new(x0, y0, x1, y1));
    scene.add_path(builder.finish())
}

fn fill(scene: &mut Scene, path: PathId, matrix: MatrixId, state: State, color: [f32; 3]) {
    let paint = scene.add_paint(Paint::Rgb(color));
    let state = scene.add_state(state);
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Fill {
        path,
        to_node: matrix,
        rule: FillRule::NonZero,
        paint,
        state,
    });
}

fn plain(clip: Option<ClipId>) -> State {
    State {
        clip,
        ..State::default()
    }
}

/// Un núcleo de recortes circulares que se van estrechando, con un relleno de
/// página entera en cada uno. `first` es el recorte del que cuelga la cadena.
fn core(scene: &mut Scene, first: Option<ClipId>, matrix: MatrixId, seed: usize) {
    let page = rect(scene, 0.0, 0.0, 64.0, 64.0);
    let mut parent = first;
    for i in 0..CLIPS {
        // Bordes de píxel enteros: la ruta de recortes y el camino general
        // dan lo mismo, y lo que difiera será de las capas.
        let inset = (6.0 + (i * 20 / CLIPS) as f64 + seed as f64).min(31.0);
        let path = rect(scene, inset, inset, 64.0 - inset, 64.0 - inset);
        parent = Some(scene.add_clip(Clip {
            parent,
            path,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        }));
        let v = (i % 40) as f32 / 40.0;
        fill(scene, page, matrix, plain(parent), [v, 1.0 - v, 0.5]);
    }
}

fn piece(scene: &mut Scene, area: (f64, f64, f64, f64), color: [f32; 3]) {
    piece_with(scene, area, color, State::default());
}

fn piece_with(
    scene: &mut Scene,
    (x0, y0, x1, y1): (f64, f64, f64, f64),
    color: [f32; 3],
    state: State,
) {
    let path = rect(scene, x0, y0, x1, y1);
    fill(scene, path, MatrixId(0), state, color);
}

/// Lo mismo que dibuja la escena sin ruta reconocida.
fn general(scene: &Scene) -> Image {
    let plan = plan::prepare(scene, &view(), plan::BAND_HEIGHT).expect("plan");
    band::render_bands(scene, &plan, &view(), None).expect("general")
}

/// Media ≤ 1 y p99 ≤ 8 sobre 255 frente al camino general.
fn close(fast: &Image, slow: &Image) {
    let mut diffs: Vec<u8> = fast
        .rgb
        .iter()
        .zip(&slow.rgb)
        .map(|(a, b)| a.abs_diff(*b))
        .collect();
    diffs.sort_unstable();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    let p99 = diffs[diffs.len() * 99 / 100];
    assert!(mean <= 1.0 && p99 <= 8, "media {mean}, p99 {p99}");
}

/// Las capas la dibujan y coincide con el camino general.
fn layered(scene: &Scene) {
    let image = render(scene, &view())
        .expect("sin error")
        .expect("por capas");
    close(&image, &general(scene));
}

/// Si las capas dibujan, coincide con el camino general; si no, se sigue por él.
fn never_wrong(scene: &Scene) -> bool {
    match render(scene, &view()).expect("sin error") {
        Some(image) => {
            close(&image, &general(scene));
            true
        }
        None => false,
    }
}

mod pieces;
mod recognizers;

#[test]
fn piece_on_top() {
    let mut scene = Scene::new();
    core(&mut scene, None, MatrixId(0), 0);
    piece(&mut scene, (10.3, 20.2, 50.6, 40.9), [0.9, 0.1, 0.6]);
    layered(&scene);
}

#[test]
fn solid_background_below() {
    let mut scene = Scene::new();
    piece(&mut scene, (0.0, 0.0, 64.0, 64.0), [0.2, 0.5, 0.8]);
    core(&mut scene, None, MatrixId(0), 0);
    layered(&scene);
}

#[test]
fn partial_piece_below_and_piece_on_top() {
    let mut scene = Scene::new();
    piece(&mut scene, (5.5, 8.25, 60.0, 30.0), [0.2, 0.6, 0.3]);
    core(&mut scene, None, MatrixId(0), 1);
    piece(&mut scene, (30.0, 30.5, 61.2, 61.7), [0.9, 0.1, 0.6]);
    layered(&scene);
}

#[test]
fn core_under_rect_clip() {
    let mut scene = Scene::new();
    let window = rect(&mut scene, 8.0, 6.0, 55.0, 58.0);
    let first = scene.add_clip(Clip {
        parent: None,
        path: window,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    core(&mut scene, Some(first), MatrixId(0), 2);
    piece(&mut scene, (0.0, 0.0, 20.0, 20.0), [0.1, 0.1, 0.9]);
    layered(&scene);
}

#[test]
fn core_with_split_matrix() {
    let mut scene = Scene::new();
    let shifted = scene.add_matrix(Matrix::translate(0.0, 0.0).then(Matrix::identity()));
    piece(&mut scene, (3.0, 3.0, 40.0, 40.0), [0.7, 0.7, 0.1]);
    core(&mut scene, None, shifted, 3);
    piece(&mut scene, (20.0, 3.0, 60.0, 12.0), [0.1, 0.7, 0.7]);
    layered(&scene);
}

#[test]
fn blend_op_on_top_stays_correct() {
    let mut scene = Scene::new();
    core(&mut scene, None, MatrixId(0), 4);
    let path = rect(&mut scene, 10.0, 10.0, 50.0, 50.0);
    let state = State {
        blend: Blend::Multiply,
        ..State::default()
    };
    fill(&mut scene, path, MatrixId(0), state, [0.9, 0.5, 0.2]);
    let image = render(&scene, &view()).expect("sin error");
    // Con una pieza que mezcla se puede ir por el camino general, pero nunca
    // dibujar distinto.
    if let Some(image) = image {
        close(&image, &general(&scene));
    }
}

#[test]
fn two_cores_on_one_page_stay_correct() {
    let mut scene = Scene::new();
    core(&mut scene, None, MatrixId(0), 5);
    core(&mut scene, None, MatrixId(0), 6);
    piece(&mut scene, (10.0, 10.0, 30.0, 30.0), [0.5, 0.5, 0.5]);
    if let Some(image) = render(&scene, &view()).expect("sin error") {
        close(&image, &general(&scene));
    }
}
