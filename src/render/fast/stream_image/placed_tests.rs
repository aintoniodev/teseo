//! La imagen que pasa del límite, con fondo debajo y una pieza encima, contra
//! el cálculo directo por áreas.

use super::super::materialize_within;
use crate::geom::{Matrix, Point, Rect};
use crate::render::{self, Mode, Options};
use crate::scene::{
    Blend, Clip, FillRule, Group, ImageData, ImageSource, Node, NodeId, Op, Paint, PathBuilder,
    Scene, SoftMask, State,
};
use crate::source::Source;
use crate::view::View;

const SRC_W: usize = 131;
const SRC_H: usize = 89;
const PAGE: usize = 47;
const BACK: [u8; 3] = [30, 90, 200];
const FRONT: [u8; 3] = [250, 240, 10];
/// Pieza de encima, en coordenadas de la página, con bordes fraccionarios.
const PIECE: [f64; 4] = [11.25, 20.5, 19.75, 27.0];

fn pixels() -> Vec<u8> {
    (0..SRC_W * SRC_H * 3)
        .map(|i| {
            let (x, y) = (i / 3 % SRC_W, i / 3 / SRC_W);
            (((x * 7 + y * 13 + i % 3 * 5) % 4) * 85) as u8
        })
        .collect()
}

/// Un zlib de bloques sin comprimir.
fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(65535).peekable();
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        out.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(chunk.len() as u16)).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

fn rect_op(scene: &mut Scene, rect: Rect, color: [u8; 3]) -> Op {
    let mut builder = PathBuilder::new();
    builder.rect(rect);
    let path = scene.add_path(builder.finish());
    let state = scene.add_state(State::default());
    let paint = scene.add_paint(Paint::Rgb(color.map(|v| f32::from(v) / 255.0)));
    let to_node = scene.add_matrix(Matrix::identity());
    Op::Fill {
        path,
        to_node,
        rule: FillRule::NonZero,
        paint,
        state,
    }
}

fn fill(scene: &mut Scene, rect: Rect, color: [u8; 3]) {
    let op = rect_op(scene, rect, color);
    let root = scene.root;
    scene.nodes[root.index()].ops.push(op);
}

/// Fondo, la imagen con la matriz `to_page` y el estado de `state`, y la pieza.
fn scene_with(to_page: Matrix, state: impl FnOnce(&mut Scene) -> State) -> Scene {
    let mut scene = Scene::new();
    fill(&mut scene, Rect::new(-500.0, -500.0, 500.0, 500.0), BACK);
    let data = zlib(&pixels());
    let image = scene.add_image(ImageSource {
        width: SRC_W as u32,
        height: SRC_H as u32,
        interpolate: true,
        data: ImageData::Flate {
            range: 0..data.len(),
            source: Source::from(data),
            predictor: None,
            cut: Default::default(),
        },
    });
    let state = state(&mut scene);
    let state = scene.add_state(state);
    let to_node = scene.add_matrix(to_page);
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Image {
        image,
        to_node,
        state,
    });
    let [x0, y0, x1, y1] = PIECE;
    fill(&mut scene, Rect::new(x0, y0, x1, y1), FRONT);
    scene
}

fn scene(to_page: Matrix) -> Scene {
    scene_with(to_page, |_| State::default())
}

fn overlap(a: f64, b: f64, lo: f64, hi: f64) -> f64 {
    (a.max(b).min(hi) - a.min(b).max(lo)).max(0.0)
}

/// Cuánto del píxel `(px, py)` cubre el rectángulo de la página `rect`, que la
/// vista deja alineado con los ejes.
fn covered(view: &View, [x0, y0, x1, y1]: [f64; 4], (px, py): (usize, usize)) -> f64 {
    let a = view.page_to_pixel.apply(Point::new(x0, y0));
    let b = view.page_to_pixel.apply(Point::new(x1, y1));
    overlap(a.x, b.x, px as f64, (px + 1) as f64) * overlap(a.y, b.y, py as f64, (py + 1) as f64)
}

/// Lo que el estado de la operación le hace a la imagen, para el cálculo a mano.
/// Los rectángulos van en coordenadas de la página.
#[derive(Clone, Copy)]
struct Effect {
    clip: Option<[f64; 4]>,
    /// Rectángulo y valor de la máscara del estado; fuera vale 0.
    mask: Option<([f64; 4], f64)>,
    alpha: f64,
    multiply: bool,
}

const PLAIN: Effect = Effect {
    clip: None,
    mask: None,
    alpha: 1.0,
    multiply: false,
};

/// Cada píxel, a mano: la suma de lo que cae en él de cada muestra.
fn expected(to_page: Matrix, view: &View, effect: Effect) -> Vec<u8> {
    let source = pixels();
    let to_device = to_page.then(view.page_to_pixel);
    let corner = |u: usize, v: usize| {
        to_device.apply(Point::new(
            u as f64 / SRC_W as f64,
            1.0 - v as f64 / SRC_H as f64,
        ))
    };
    let mut out = Vec::new();
    for py in 0..view.height as usize {
        for px in 0..view.width as usize {
            let (mut area, mut sum) = (0.0f64, [0.0f64; 3]);
            for sy in 0..SRC_H {
                for sx in 0..SRC_W {
                    let (a, b) = (corner(sx, sy), corner(sx + 1, sy + 1));
                    let w = overlap(a.x, b.x, px as f64, (px + 1) as f64)
                        * overlap(a.y, b.y, py as f64, (py + 1) as f64);
                    area += w;
                    for (ch, sum) in sum.iter_mut().enumerate() {
                        *sum += w * f64::from(source[(sy * SRC_W + sx) * 3 + ch]);
                    }
                }
            }
            let at = (px, py);
            let clip = effect.clip.map_or(1.0, |r| covered(view, r, at));
            let mask = effect.mask.map_or(1.0, |(r, v)| v * covered(view, r, at));
            let alpha = area * effect.alpha * clip * mask;
            let top = covered(view, PIECE, at);
            for ch in 0..3 {
                let back = f64::from(BACK[ch]);
                let mut color = if area > 0.0 { sum[ch] / area } else { 0.0 };
                if effect.multiply {
                    color *= back / 255.0;
                }
                let under = back * (1.0 - alpha) + color * alpha;
                let value = under * (1.0 - top) + top * f64::from(FRONT[ch]);
                out.push(value.round() as u8);
            }
        }
    }
    out
}

fn view_of(width: u32, height: u32, page_to_pixel: Matrix) -> View {
    View {
        width,
        height,
        page_to_pixel,
    }
}

fn view() -> View {
    view_of(PAGE as u32, PAGE as u32, Matrix::identity())
}

/// Los píxeles enteros de la vista que toca la imagen.
fn footprint_size(to_page: Matrix, view: &View) -> (u32, u32) {
    let to_device = to_page.then(view.page_to_pixel);
    let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
        .map(|(x, y)| to_device.apply(Point::new(x, y)));
    let span = |values: [f64; 4], limit: u32| {
        let low = values.into_iter().fold(f64::INFINITY, f64::min);
        let high = values.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let limit = f64::from(limit);
        (high.ceil().clamp(0.0, limit) - low.floor().clamp(0.0, limit)) as u32
    };
    (
        span(corners.map(|p| p.x), view.width),
        span(corners.map(|p| p.y), view.height),
    )
}

/// Coloca la imagen de `scene`, comprueba que ocupa su recuadro y compara el
/// dibujo con el cálculo a mano.
fn check_scene(name: &str, scene: &Scene, to_page: Matrix, view: &View, effect: Effect) {
    let placed = materialize_within(scene, view, 1000).unwrap().unwrap();
    let image = &placed.images[0];
    assert_eq!(
        (image.width, image.height),
        footprint_size(to_page, view),
        "{name}: la imagen no se ha colocado"
    );
    let got = render::render(&placed, view, &Options { mode: Mode::Fast }).unwrap();
    let want = expected(to_page, view, effect);
    assert_eq!(got.rgb.len(), want.len());
    let (at, diff) = got
        .rgb
        .iter()
        .zip(&want)
        .map(|(&a, &b)| a.abs_diff(b))
        .enumerate()
        .max_by_key(|&(_, d)| d)
        .unwrap();
    let width = view.width as usize;
    let (x, y) = (at / 3 % width, at / 3 / width);
    assert!(diff <= 2, "{name}: difiere {diff} en ({x}, {y})");
}

fn check(name: &str, to_page: Matrix) {
    check_scene(name, &scene(to_page), to_page, &view(), PLAIN);
}

#[test]
fn fractional_margins_over_background() {
    check("derecha", Matrix::new(38.6, 0.0, 0.0, -33.3, 3.7, 40.9));
}

#[test]
fn mirrored_and_rotated() {
    check(
        "espejo en x",
        Matrix::new(-38.6, 0.0, 0.0, -33.3, 42.3, 40.9),
    );
    check("espejo en y", Matrix::new(38.6, 0.0, 0.0, 33.3, 3.7, 7.6));
    check("giro de 90", Matrix::new(0.0, 38.6, -33.3, 0.0, 40.9, 3.7));
    check(
        "trasposición",
        Matrix::new(0.0, -38.6, -33.3, 0.0, 40.9, 42.3),
    );
}

#[test]
fn partly_outside_the_page() {
    check("fuera", Matrix::new(70.2, 0.0, 0.0, -61.7, -13.4, 52.8));
}

/// La vista lleva su propia escala, desplazamiento y giro: la matriz de la
/// imagen colocada tiene que deshacerlos.
#[test]
fn placed_under_a_page_view_that_is_not_identity() {
    let to_page = Matrix::new(38.6, 0.0, 0.0, 33.3, 3.7, 7.6);
    let flipped = view_of(67, 59, Matrix::new(1.5, 0.0, 0.0, -1.25, 4.3, 56.2));
    let turned = view_of(59, 67, Matrix::new(0.0, 1.5, 1.25, 0.0, 2.6, 3.4));
    for (name, view) in [("y invertida", flipped), ("girada 90", turned)] {
        check_scene(name, &scene(to_page), to_page, &view, PLAIN);
    }
}

const UPRIGHT: Matrix = Matrix {
    a: 38.6,
    b: 0.0,
    c: 0.0,
    d: -33.3,
    e: 3.7,
    f: 40.9,
};

fn check_state(name: &str, effect: Effect, state: impl FnOnce(&mut Scene) -> State) {
    let scene = scene_with(UPRIGHT, state);
    check_scene(name, &scene, UPRIGHT, &view(), effect);
}

#[test]
fn placed_image_keeps_its_clip_alpha_and_blend() {
    let clip = [8.5, 10.25, 33.75, 31.5];
    check_state(
        "recorte",
        Effect {
            clip: Some(clip),
            ..PLAIN
        },
        |scene| {
            let mut builder = PathBuilder::new();
            builder.rect(Rect::new(clip[0], clip[1], clip[2], clip[3]));
            let path = scene.add_path(builder.finish());
            let clip = scene.add_clip(Clip {
                parent: None,
                path,
                to_node: Matrix::identity(),
                rule: FillRule::NonZero,
            });
            State {
                clip: Some(clip),
                ..State::default()
            }
        },
    );
    check_state(
        "alfa",
        Effect {
            alpha: 0.375,
            ..PLAIN
        },
        |_| State {
            fill_alpha: 0.375,
            ..State::default()
        },
    );
    check_state(
        "multiplicar",
        Effect {
            multiply: true,
            ..PLAIN
        },
        |_| State {
            blend: Blend::Multiply,
            ..State::default()
        },
    );
}

#[test]
fn placed_image_keeps_the_soft_mask_of_its_state() {
    let rect = [6.0, 12.0, 30.0, 36.0];
    let effect = Effect {
        mask: Some((rect, 0.6)),
        ..PLAIN
    };
    check_state("máscara", effect, |scene| {
        let [x0, y0, x1, y1] = rect;
        let gray = rect_op(scene, Rect::new(x0, y0, x1, y1), [153; 3]);
        let node = scene.add_node(Node {
            bbox: None,
            group: Some(Group {
                isolated: true,
                knockout: false,
            }),
            ops: vec![gray],
        });
        State {
            soft_mask: Some(SoftMask {
                node,
                to_node: Matrix::identity(),
                params: None,
            }),
            ..State::default()
        }
    });
}

/// La imagen reducida como antes: entera, sin recuadro.
fn assert_not_placed(scene: &Scene, view: &View, size: (u32, u32)) {
    let got = materialize_within(scene, view, 1000).unwrap().unwrap();
    assert_eq!((got.images[0].width, got.images[0].height), size);
    assert_eq!(got.matrices, scene.matrices);
}

/// Con dos usos no hay un solo recuadro.
#[test]
fn image_used_twice_keeps_the_general_reduction() {
    let mut twice = scene(UPRIGHT);
    let root = twice.root.index();
    let again = twice.nodes[root].ops[1];
    twice.nodes[root].ops.push(again);
    assert_not_placed(&twice, &view(), (47, 31));
}

/// Dentro de un formulario la matriz hasta la página no se sabe al colocar.
#[test]
fn image_inside_a_form_keeps_the_general_reduction() {
    let mut scene = scene(UPRIGHT);
    let root = scene.root.index();
    let image_op = scene.nodes[root].ops[1];
    let node: NodeId = scene.add_node(Node {
        bbox: None,
        group: None,
        ops: vec![image_op],
    });
    let to_node = scene.add_matrix(Matrix::identity());
    let state = scene.add_state(State::default());
    scene.nodes[root].ops[1] = Op::Child {
        node,
        to_node,
        state,
    };
    assert_not_placed(&scene, &view(), (47, 31));
}

/// Un recuadro de 2100 x 2100 pasa de `FALLBACK_PIXELS`. La imagen es pequeña,
/// así que la vía antigua la deja a su tamaño sin gastar memoria.
#[test]
fn footprint_over_the_budget_keeps_the_general_reduction() {
    let big = view_of(3000, 3000, Matrix::identity());
    let scene = scene(Matrix::new(2100.0, 0.0, 0.0, -2100.0, 10.0, 2110.0));
    assert_not_placed(&scene, &big, (SRC_W as u32, SRC_H as u32));
}
