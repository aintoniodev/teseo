//! La cota de la segunda derivada: acota lo suave y renuncia ante lo que no
//! sabe asegurar.

use super::Axis;
use crate::function::Function;

/// Cota de `program` sobre el píxel de la caja `[x, x + 1] × [0, 1]`.
fn bound(program: &[u8], x: f64) -> Option<f64> {
    let function =
        Function::from_type4(program, &[[0.0, 100.0]; 2], &[[0.0, 1.0]]).expect("programa válido");
    let axis = |lo: f64| Axis {
        lo,
        hi: lo + 1.0,
        slope: 1.0,
    };
    function.bend_bound(&[axis(x), axis(0.0)])
}

#[test]
fn a_ramp_has_no_curvature() {
    assert_eq!(bound(b"{ pop 100 div }", 5.0), Some(0.0));
}

#[test]
fn a_wave_is_bounded_by_its_frequency() {
    let bend = bound(b"{ pop 90 mul sin 0.5 mul 0.5 add }", 5.0).expect("cota");
    let exact = std::f64::consts::FRAC_PI_2.powi(2) / 2.0;
    assert!((bend - exact).abs() < 1e-12, "{bend}");
}

#[test]
fn a_jump_inside_the_box_gives_no_bound() {
    let stripes = b"{ pop 5.5 gt { 1 } { 0 } ifelse }";
    assert_eq!(bound(stripes, 5.0), None);
    assert_eq!(bound(stripes, 7.0), Some(0.0));
    assert_eq!(bound(b"{ pop 3 mul dup floor sub }", 5.0), None);
}

#[test]
fn kinks_clips_and_unknown_operators_give_no_bound() {
    assert_eq!(bound(b"{ pop 5.5 sub abs 10 div }", 5.0), None);
    assert_eq!(bound(b"{ pop 5.5 div }", 5.0), None);
    assert_eq!(bound(b"{ pop 0 exch atan 360 div }", 5.0), None);
}

/// La cota recorre el programa en cada bloque: uno enorme de constantes no se
/// interpreta.
#[test]
fn a_huge_program_is_not_interpreted() {
    let ramp = |pushes: usize| {
        let program = format!("{{ pop {} 100 div }}", "1 pop ".repeat(pushes));
        bound(program.as_bytes(), 5.0)
    };
    assert_eq!(ramp(1000), Some(0.0));
    assert_eq!(ramp(10_000), None);
}
