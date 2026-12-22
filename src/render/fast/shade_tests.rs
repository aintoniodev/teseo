//! Sombreados de función con detalle más fino que el píxel, contra la media de
//! las 10 × 10 muestras calculada aquí.

use super::render_with_band_height;
use crate::function::Function;
use crate::geom::Matrix;
use crate::scene::{MatrixId, Op, Scene, State};
use crate::shading::{Shading, ShadingKind};
use crate::view::View;

const WIDTH: u32 = 200;
const HEIGHT: u32 = 40;

fn check(program: &[u8]) {
    let (x1, y1) = (f64::from(WIDTH), f64::from(HEIGHT));
    let function = Function::from_type4(program, &[[0.0, x1], [0.0, y1]], &[[0.0, 1.0]])
        .expect("programa válido")
        .gray_to_rgb()
        .expect("una salida");
    let mut scene = Scene::new();
    let shading = scene.add_shading(Shading {
        kind: ShadingKind::FunctionBased {
            domain: [0.0, x1, 0.0, y1],
            matrix: Matrix::identity(),
            function: std::sync::Arc::new(function.clone()),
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
    let view = View {
        width: WIDTH,
        height: HEIGHT,
        page_to_pixel: Matrix::identity(),
    };
    let image = render_with_band_height(&scene, &view, 4).expect("dibujo");
    // La altura de franja es lo que cambia con el reparto entre hilos.
    for band in [16, 128] {
        let other = render_with_band_height(&scene, &view, band).expect("dibujo");
        assert!(image.rgb == other.rgb, "franjas de {band}");
    }
    let mut rgb = [0.0; 3];
    for (index, pixel) in image.rgb.chunks(3).enumerate() {
        let col = (index % WIDTH as usize) as f64;
        let row = (index / WIDTH as usize) as f64;
        let mut sum = 0.0;
        for k in 0..100 {
            let at = |i: u32| (f64::from(i) + 0.5) / 10.0;
            let point = [col + at(k % 10), row + at(k / 10)];
            function.eval(&point, &mut rgb).expect("evaluación");
            sum += rgb[0];
        }
        let expected = (sum / 100.0 * 255.0).round() as i32;
        let got = i32::from(pixel[0]);
        assert!(
            (got - expected).abs() <= 1,
            "píxel {col},{row}: {got} en vez de {expected}"
        );
    }
}

#[test]
fn lines_thinner_than_a_quarter_of_a_pixel_stay() {
    check(b"{ pop dup dup 8 div floor 8 mul sub dup 0.4 ge exch 0.6 lt and { pop 0 } { 20 mul sin 0.4 mul 0.5 add } ifelse }");
}

#[test]
fn four_cycles_per_pixel_average_out() {
    check(b"{ pop 1440 mul cos 0.4 mul 0.5 add }");
}
