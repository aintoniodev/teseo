//! La imagen que pasa del límite, con fondo debajo y una pieza encima, contra
//! el cálculo directo por áreas.

use super::super::materialize_within;
use crate::geom::{Matrix, Rect};
use crate::render::{self, Mode, Options};
use crate::scene::{FillRule, ImageData, ImageSource, Op, Paint, PathBuilder, Scene, State};
use crate::source::Source;
use crate::view::View;

const SRC_W: usize = 131;
const SRC_H: usize = 89;
const PAGE: usize = 47;
const BACK: [u8; 3] = [30, 90, 200];
const FRONT: [u8; 3] = [250, 240, 10];
/// Pieza de encima, en píxeles de la página, con bordes fraccionarios.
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

fn fill(scene: &mut Scene, rect: Rect, color: [u8; 3]) {
    let mut builder = PathBuilder::new();
    builder.rect(rect);
    let path = scene.add_path(builder.finish());
    let state = scene.add_state(State::default());
    let paint = scene.add_paint(Paint::Rgb(color.map(|v| f32::from(v) / 255.0)));
    let to_node = scene.add_matrix(Matrix::identity());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Fill {
        path,
        to_node,
        rule: FillRule::NonZero,
        paint,
        state,
    });
}

/// Fondo, la imagen con la matriz `to_device` y la pieza.
fn scene(to_device: Matrix) -> Scene {
    let mut scene = Scene::new();
    fill(
        &mut scene,
        Rect::new(0.0, 0.0, PAGE as f64, PAGE as f64),
        BACK,
    );
    let data = zlib(&pixels());
    let image = scene.add_image(ImageSource {
        width: SRC_W as u32,
        height: SRC_H as u32,
        interpolate: true,
        data: ImageData::Flate {
            range: 0..data.len(),
            source: Source::from(data),
        },
    });
    let state = scene.add_state(State::default());
    let to_node = scene.add_matrix(to_device);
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

fn overlap(a: f64, b: f64, lo: f64, hi: f64) -> f64 {
    (a.max(b).min(hi) - a.min(b).max(lo)).max(0.0)
}

/// Cada píxel, a mano: la suma de lo que cae en él de cada muestra.
fn expected(to_device: Matrix) -> Vec<u8> {
    let source = pixels();
    let mut out = Vec::with_capacity(PAGE * PAGE * 3);
    for py in 0..PAGE {
        for px in 0..PAGE {
            let (mut area, mut sum) = (0.0f64, [0.0f64; 3]);
            for sy in 0..SRC_H {
                for sx in 0..SRC_W {
                    let corner = |u: usize, v: usize| {
                        to_device.apply(crate::geom::Point::new(
                            u as f64 / SRC_W as f64,
                            1.0 - v as f64 / SRC_H as f64,
                        ))
                    };
                    let (a, b) = (corner(sx, sy), corner(sx + 1, sy + 1));
                    let w = overlap(a.x, b.x, px as f64, (px + 1) as f64)
                        * overlap(a.y, b.y, py as f64, (py + 1) as f64);
                    area += w;
                    for (ch, sum) in sum.iter_mut().enumerate() {
                        *sum += w * f64::from(source[(sy * SRC_W + sx) * 3 + ch]);
                    }
                }
            }
            let [x0, y0, x1, y1] = PIECE;
            let top = overlap(x0, x1, px as f64, (px + 1) as f64)
                * overlap(y0, y1, py as f64, (py + 1) as f64);
            for ch in 0..3 {
                let under = sum[ch] + (1.0 - area) * f64::from(BACK[ch]);
                let value = under * (1.0 - top) + top * f64::from(FRONT[ch]);
                out.push(value.round() as u8);
            }
        }
    }
    out
}

fn view() -> View {
    View {
        width: PAGE as u32,
        height: PAGE as u32,
        page_to_pixel: Matrix::identity(),
    }
}

fn check(name: &str, to_device: Matrix) {
    let scene = materialize_within(&scene(to_device), &view(), 1000)
        .unwrap()
        .unwrap();
    let got = render::render(&scene, &view(), &Options { mode: Mode::Fast }).unwrap();
    let want = expected(to_device);
    let (at, diff) = got
        .rgb
        .iter()
        .zip(&want)
        .map(|(&a, &b)| a.abs_diff(b))
        .enumerate()
        .max_by_key(|&(_, d)| d)
        .unwrap();
    let (x, y) = (at / 3 % PAGE, at / 3 / PAGE);
    assert!(diff <= 2, "{name}: difiere {diff} en ({x}, {y})");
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

/// Con dos usos no hay un solo recuadro: se reduce como antes, entera.
#[test]
fn image_used_twice_keeps_the_general_reduction() {
    let mut twice = scene(Matrix::new(38.6, 0.0, 0.0, -33.3, 3.7, 40.9));
    let root = twice.root.index();
    let again = twice.nodes[root].ops[1];
    twice.nodes[root].ops.push(again);
    let got = materialize_within(&twice, &view(), 1000).unwrap().unwrap();
    assert_eq!((got.images[0].width, got.images[0].height), (47, 31));
}
