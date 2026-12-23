//! Hijos con una /Matrix muy anisótropa: conservan el área del píxel y alargan
//! su huella sin límite.

use super::tests::{push_fill, rect_path};
use crate::geom::{Matrix, Rect};
use crate::render::{Mode, Options, render};
use crate::scene::{FillRule, Node, NodeId, Paint, Scene, State, Tiling, TilingId};
use crate::view::View;
use std::sync::mpsc;
use std::time::Duration;

const ROOT: f64 = 20.3;
const CHILD: f64 = 0.5;
const SIZE: u32 = 700;

fn fill(scene: &mut Scene, node: NodeId, rect: Rect, paint: Paint) {
    let path = rect_path(scene, rect);
    let rule = FillRule::NonZero;
    push_fill(scene, node, path, rule, paint, State::default());
}

fn tiling(scene: &mut Scene, side: f64, to_node: Matrix, ops: &[(Rect, Paint)]) -> TilingId {
    let bbox = Rect::new(0.0, 0.0, side, side);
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
        x_step: side,
        y_step: side,
    })
}

/// Página de 100 × 100 con un mosaico cuyo cuadrado central es un hijo
/// estirado por `k` a lo ancho y encogido por `k` a lo alto.
fn page(k: f64) -> Scene {
    let mut scene = Scene::new();
    let half = Rect::new(0.0, 0.0, CHILD / 2.0, CHILD);
    let child = tiling(
        &mut scene,
        CHILD,
        Matrix::new(k, 0.0, 0.0, 1.0 / k, 0.0, 0.0),
        &[
            (Rect::new(0.0, 0.0, CHILD, CHILD), Paint::Rgb([1.0; 3])),
            (half, Paint::Rgb([0.0; 3])),
        ],
    );
    let whole = Rect::new(0.0, 0.0, ROOT, ROOT);
    let middle = Rect::new(ROOT * 0.25, ROOT * 0.25, ROOT * 0.75, ROOT * 0.75);
    let root = tiling(
        &mut scene,
        ROOT,
        Matrix::scale(1.0, 1.0),
        &[
            (whole, Paint::Rgb([0.5; 3])),
            (middle, Paint::Tiling(child)),
        ],
    );
    let page = Rect::new(0.0, 0.0, 100.0, 100.0);
    fill(&mut scene, NodeId::from(0), page, Paint::Tiling(root));
    scene
}

#[test]
fn anisotropic_children_finish_in_time() {
    let (done, wait) = mpsc::channel();
    let drawing = std::thread::spawn(move || {
        for k in [30.0, 3000.0, 1e4, 1e5, 1e8] {
            for k in [k, 1.0 / k] {
                let view = View {
                    width: SIZE,
                    height: SIZE,
                    page_to_pixel: Matrix::new(7.0, 0.0, 0.0, -7.0, 0.0, f64::from(SIZE)),
                };
                let options = Options { mode: Mode::Fast };
                let image = render(&page(k), &view, &options).expect("dibujo");
                // Con el hijo tan estirado, el cuadrado central es negro. El
                // píxel (70, 593) está a caballo de su borde de arriba: ha de
                // ver ese negro y no la media del hijo.
                if k >= 3000.0 {
                    let at = 3 * (593 * SIZE as usize + 70);
                    assert!(image.rgb[at] < 100, "k = {k}: {}", image.rgb[at]);
                }
            }
        }
        done.send(()).expect("aviso");
    });
    wait.recv_timeout(Duration::from_secs(60))
        .expect("más de 60 s");
    drawing.join().expect("hilo");
}
