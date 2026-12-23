//! Sombreados axiales y radiales con tabla de color, contra la media de las
//! 8 × 8 muestras evaluadas aquí una a una.

use super::render_with_band_height;
use crate::function::{EVALUATED, Function};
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
    render(function, radial, None);
}

/// Dibuja y compara; devuelve los puntos que evaluó el dibujo en un hilo.
/// `long` es la mitad de la longitud de un axial horizontal con `t = 0,5` en
/// `x = 0`.
fn render(function: Function, radial: bool, long: Option<f64>) -> usize {
    let function = std::sync::Arc::new(function);
    let side = f64::from(SIDE);
    let kind = if let Some(half) = long {
        ShadingKind::Axial {
            coords: [-half, 0.0, half, 0.0],
            domain: [0.0, 1.0],
            function: function.clone(),
            extend: [true, true],
        }
    } else if radial {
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
    let before = EVALUATED.get();
    let image = render_with_band_height(&scene, &view, 7).expect("dibujo");
    let evaluated = EVALUATED.get() - before;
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
    evaluated
}

fn gray(level: f64) -> Function {
    let ends = [level];
    Function::from_type2([0.0, 1.0], &ends, &ends, 1.0, None).expect("función")
}

/// Una franja de 20 unidades en un eje de 100 000: medio tramo de la tabla
/// son 49, así que no toca ningún punto donde se muestrea.
#[test]
fn a_thin_stripe_of_a_long_axis_stays() {
    let parts = vec![gray(0.9), gray(0.1), gray(0.9)];
    let function = Function::stitched_for_test(parts, vec![0.500_25, 0.500_45])
        .gray_to_rgb()
        .expect("una salida");
    render(function, false, Some(50_000.0));
}

/// Gris 0,9 con una franja de 0,1 entre `from` y `from + width` unidades de un
/// eje de `2 * half`.
fn program_stripe(half: f64, from: f64, width: f64) {
    let (low, high) = (
        0.5 + from / (2.0 * half),
        0.5 + (from + width) / (2.0 * half),
    );
    let program = format!("{{ dup {low} ge exch {high} lt and {{ 0.1 }} {{ 0.9 }} ifelse }}");
    let function = Function::from_type4(program.as_bytes(), &[[0.0, 1.0]], &[[0.0, 1.0]])
        .expect("programa válido")
        .gray_to_rgb()
        .expect("una salida");
    render(function, false, Some(half));
}

/// Lo mismo con un programa, del que no se conocen los cortes.
#[test]
fn a_thin_stripe_of_a_long_program_stays() {
    program_stripe(50_000.0, 25.0, 20.0);
}

/// Franjas de 3 píxeles en ejes donde un tramo de 1024 mide 4 y 8 píxeles:
/// en el segundo cabe entre dos muestras.
#[test]
fn a_three_pixel_stripe_of_a_program_stays() {
    program_stripe(2000.0, 2.3, 3.0);
    program_stripe(4000.0, 0.4, 3.0);
}

/// La tabla evalúa la función unos miles de veces, no 64 por píxel.
#[test]
fn the_table_saves_the_evaluations() {
    let function = Function::from_type4(b"{ 700 mul sin }", &[[0.0, 1.0]], &[[0.0, 1.0]])
        .expect("programa válido")
        .gray_to_rgb()
        .expect("una salida");
    let evaluated = render(function, false, None);
    let pixels = (SIDE * SIDE) as usize;
    assert!(
        evaluated < pixels * 8,
        "{evaluated} puntos para {pixels} píxeles"
    );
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
