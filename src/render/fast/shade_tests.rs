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

/// Rayas a un tercio de píxel sobre un degradado: unas sondas a tercios caen
/// siempre en el mismo punto de la raya y la creen lisa.
#[test]
fn stripes_at_a_third_of_a_pixel_stay() {
    check(b"{ pop dup 10 div dup floor sub 2 mul 1 sub abs 0.5 mul exch 3 mul dup floor sub dup 0.4 gt exch 0.6 lt and { 0.5 add } if }");
}

/// Una zona rayada pequeña dentro de un degradado: el resto de la página no
/// dice nada de ella.
#[test]
fn a_small_striped_zone_in_a_gradient_stays() {
    check(b"{ pop dup dup 55 gt exch 105 lt and { dup floor sub dup 0.3 gt exch 0.4 lt and { 0 } { 1 } ifelse } { dup 10 div dup floor sub 2 mul 1 sub abs 0.8 mul exch pop } ifelse }");
}

/// Una función que cifra las coordenadas enteras, dibujada a una escala en la
/// que ni las cuentas ni las celdas casan con los píxeles: cada píxel es la
/// celda de su centro en toda la página, sea cual sea el reparto en franjas.
#[test]
fn ciphered_cells_take_the_pixel_center_in_every_band() {
    const SIDE: u32 = 124;
    const PAGE: f64 = 125.0;
    let rounds: String = (0..80)
        .map(|i| format!("dup dup mul 3 -1 roll add {} add 4093 mod ", 17 + i * 31))
        .collect();
    let program = format!("{{ cvi exch cvi exch {rounds} 4092 div exch 4092 div exch dup }}");
    let function = Function::from_type4(
        program.as_bytes(),
        &[[0.0, PAGE], [0.0, PAGE]],
        &[[0.0, 1.0]; 3],
    )
    .expect("programa válido");
    assert!(function.batch().is_cell_cipher());
    let mut scene = Scene::new();
    let shading = scene.add_shading(Shading {
        kind: ShadingKind::FunctionBased {
            domain: [0.0, PAGE, 0.0, PAGE],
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
    let scale = f64::from(SIDE) / PAGE;
    let view = View {
        width: SIDE,
        height: SIDE,
        page_to_pixel: Matrix::new(scale, 0.0, 0.0, scale, 0.0, 0.0),
    };
    for band in [4, 16, 128] {
        let image = render_with_band_height(&scene, &view, band).expect("dibujo");
        let mut rgb = [0.0; 3];
        for (index, pixel) in image.rgb.chunks(3).enumerate() {
            let center = |i: usize| (i as f64 + 0.5) / scale;
            let (col, row) = (index % SIDE as usize, index / SIDE as usize);
            function
                .eval(&[center(col), center(row)], &mut rgb)
                .expect("evaluación");
            for (got, want) in pixel.iter().zip(rgb) {
                let off = (f64::from(*got) - want * 255.0).abs();
                assert!(off <= 1.0, "franjas de {band}, píxel ({col}, {row})");
            }
        }
    }
}

#[test]
fn a_costly_loop_keeps_the_bands_of_a_probed_shading() {
    use super::plan;
    let loop_program = format!(
        "{{ pop {}dup dup }}",
        "dup 0.5 lt {0.01 add} if ".repeat(80)
    );
    let height = |programs: &[&str]| {
        let mut scene = Scene::new();
        for program in programs {
            let domain = [[0.0, 1.0], [0.0, 1.0]];
            let function = Function::from_type4(program.as_bytes(), &domain, &[[0.0, 1.0]; 3]);
            scene.add_shading(Shading {
                kind: ShadingKind::FunctionBased {
                    domain: [0.0, 1.0, 0.0, 1.0],
                    matrix: Matrix::identity(),
                    function: std::sync::Arc::new(function.expect("programa válido")),
                },
                background: None,
                bbox: None,
            });
        }
        let view = View {
            width: WIDTH,
            height: HEIGHT,
            page_to_pixel: Matrix::identity(),
        };
        let plan = plan::prepare(&scene, &view, plan::BAND_HEIGHT).expect("plan");
        plan.band_height
    };
    assert!(height(&[&loop_program]) < plan::BAND_HEIGHT);
    assert_eq!(
        height(&[&loop_program, "{ pop dup dup }"]),
        plan::BAND_HEIGHT
    );
}
