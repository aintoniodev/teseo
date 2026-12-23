//! Sombreados axiales y radiales con tabla de color, contra la media de las
//! 8 × 8 muestras evaluadas aquí una a una.

use super::render_with_band_height;
use crate::function::Function;
use crate::geom::{Matrix, Point};
use crate::scene::{MatrixId, Op, Scene, State};
use crate::shading::{Shading, ShadingKind};
use crate::view::View;

const SIDE: u32 = 60;

fn check(program: &[u8], radial: bool) {
    let function = Function::from_type4(program, &[[0.0, 1.0]], &[[0.0, 1.0]])
        .expect("programa válido")
        .gray_to_rgb()
        .expect("una salida");
    let function = std::sync::Arc::new(function);
    let side = f64::from(SIDE);
    let kind = if radial {
        ShadingKind::Radial {
            coords: [23.0, 31.0, 0.0, 30.0, 30.0, 40.0],
            domain: [0.0, 1.0],
            function: function.clone(),
            extend: [true, true],
        }
    } else {
        ShadingKind::Axial {
            coords: [3.0, 5.0, 55.0, 41.0],
            domain: [0.0, 1.0],
            function: function.clone(),
            extend: [true, true],
        }
    };
    let shade = Shading {
        kind,
        background: None,
        bbox: None,
    };
    // El mismo sombreado dibujado y muestreado punto a punto.
    let reference = shade.clone();
    let mut scene = Scene::new();
    let shading = scene.add_shading(shade);
    let state = scene.add_state(State::default());
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Shade {
        shading,
        to_node: MatrixId(0),
        state,
    });
    let view = View {
        width: SIDE,
        height: SIDE,
        page_to_pixel: Matrix::identity(),
    };
    let image = render_with_band_height(&scene, &view, 7).expect("dibujo");
    let other = render_with_band_height(&scene, &view, side as usize).expect("dibujo");
    assert!(image.rgb == other.rgb, "franjas");
    for (index, pixel) in image.rgb.chunks(3).enumerate() {
        let col = (index % SIDE as usize) as f64;
        let row = (index / SIDE as usize) as f64;
        let mut sum = 0.0;
        for k in 0..64 {
            let at = |i: u32| (f64::from(i) + 0.5) / 8.0;
            let point = Point::new(col + at(k % 8), row + at(k / 8));
            sum += f64::from(reference.color_at(point).expect("color")[0]);
        }
        let expected = (sum / 64.0 * 255.0).round() as i32;
        let got = i32::from(pixel[0]);
        assert!(
            (got - expected).abs() <= 1,
            "píxel {col},{row}: {got} en vez de {expected}"
        );
    }
}

#[test]
fn jumps_are_evaluated_and_not_interpolated() {
    let program =
        b"{ dup 0.4137 lt { pop 0.1 } { dup 0.5 mul exch 0.73 gt { 0.5 add } if } ifelse }";
    check(program, false);
    check(program, true);
}

#[test]
fn smooth_waves_match() {
    check(b"{ 700 mul sin 0.45 mul 0.5 add }", false);
    check(b"{ 700 mul sin 0.45 mul 0.5 add }", true);
}

#[test]
fn waves_finer_than_the_table_match() {
    check(b"{ 250000 mul sin 0.45 mul 0.5 add }", false);
    check(b"{ sqrt }", true);
}
