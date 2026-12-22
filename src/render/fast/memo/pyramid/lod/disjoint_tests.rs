//! Qué colocaciones se suman y por qué hace falta.

use super::super::super::plan::{PyState, TemplateOp};
use super::super::put;
use super::super::texel::{EMPTY, over};
use super::joins;
use crate::geom::{Matrix, Rect};
use crate::scene::Blend;

/// Colocaciones de un cuadrado de lado 10 a escala `scale`, giradas `degrees`
/// sobre su esquina y llevadas a `(x, y)`.
fn placed(list: &[(f64, f64, f64, f64, f32)]) -> Vec<TemplateOp> {
    list.iter()
        .map(|&(x, y, scale, degrees, alpha)| {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let matrix = Matrix::new(scale * cos, scale * sin, -scale * sin, scale * cos, x, y);
            TemplateOp {
                inv: matrix.invert().expect("invertible"),
                placed: Rect::new(0.0, 0.0, 10.0, 10.0),
                state: PyState {
                    clips: Vec::new(),
                    blend: Blend::Normal,
                    alpha,
                    mask: None,
                },
            }
        })
        .collect()
}

fn run(list: &[(f64, f64, f64, f64, f32)]) -> Vec<bool> {
    joins(&Rect::new(0.0, 0.0, 10.0, 10.0), &placed(list))
}

#[test]
fn touching_copies_add_up_and_overlapping_ones_do_not() {
    let half = |x, y| (x, y, 0.5, 0.0, 1.0);
    let quadrants = [
        half(0.0, 0.0),
        half(5.0, 0.0),
        half(0.0, 5.0),
        half(5.0, 5.0),
    ];
    assert_eq!(run(&quadrants), [false, true, true, true]);
    // La del centro pisa a las cuatro: empieza tanda, y la siguiente también.
    let mut crossed = quadrants.to_vec();
    crossed.insert(2, half(2.5, 2.5));
    assert_eq!(run(&crossed), [false, true, false, false, true]);
}

#[test]
fn turned_copies_are_told_apart_by_their_sides() {
    // Dos rombos pegados por un lado cuyas cajas se pisan y ellos no.
    let half = std::f64::consts::FRAC_1_SQRT_2 * 5.0;
    let apart = [
        (5.0, 0.0, 0.5, 45.0, 1.0),
        (5.0 + half, half, 0.5, 45.0, 1.0),
    ];
    assert_eq!(run(&apart), [false, true]);
    let across = [(5.0, 0.0, 0.5, 45.0, 1.0), (6.0, 2.0, 0.5, 45.0, 1.0)];
    assert_eq!(run(&across), [false, false]);
}

#[test]
fn a_transparent_copy_neither_joins_nor_breaks_a_run() {
    let list = [
        (0.0, 0.0, 0.5, 0.0, 1.0),
        (1.0, 1.0, 0.5, 0.0, 0.0),
        (5.0, 0.0, 0.5, 0.0, 1.0),
    ];
    assert_eq!(run(&list), [false, false, true]);
}

/// Separadas no hay junta que arreglar; si luego una las toca, la tanda suma.
#[test]
fn copies_apart_are_only_summed_with_one_that_touches() {
    let third = |x| (x, 0.0, 0.3, 0.0, 1.0);
    assert_eq!(run(&[third(0.0), third(6.0)]), [false, false]);
    assert_eq!(
        run(&[third(0.0), third(6.0), third(3.0)]),
        [false, true, true]
    );
}

/// La causa de la junta: dos mitades de píxel compuestas con `over` no llenan
/// el píxel.
#[test]
fn over_of_two_halves_leaves_a_quarter_uncovered() {
    let half = [0.0, 0.0, 0.0, 0.5];
    let mut pixel = EMPTY;
    over(&mut pixel, half, Blend::Normal);
    over(&mut pixel, half, Blend::Normal);
    assert_eq!(pixel[3], 0.75);
}

/// Cuadrados de lado 1000 a escala `scale` con la esquina en cada punto.
fn squares(scale: f64, corners: impl IntoIterator<Item = (f64, f64)>) -> Vec<bool> {
    let list: Vec<_> = corners
        .into_iter()
        .map(|(x, y)| (x, y, scale, 0.0, 0.5))
        .collect();
    joins(&Rect::new(0.0, 0.0, 1000.0, 1000.0), &placed(&list))
}

/// La holgura del contacto va con el tamaño de las copias, no con el del padre:
/// dos copias diminutas en el mismo sitio se pisan, no se tocan.
#[test]
fn tiny_copies_on_top_of_each_other_are_not_summed() {
    for scale in [1.0, 0.1, 0.01, 0.001, 0.0008, 0.0001] {
        let side = 1000.0 * scale;
        let at = |x: f64| [(10.0, 10.0), (10.0 + x * side, 10.0)];
        assert_eq!(squares(scale, at(0.0)), [false, false], "iguales, {scale}");
        assert_eq!(squares(scale, at(0.9)), [false, false], "pisadas, {scale}");
        assert_eq!(squares(scale, at(1.0)), [false, true], "pegadas, {scale}");
    }
}

/// Una rejilla de `n × n` copias pegadas.
fn grid(n: u32) -> Vec<bool> {
    let side = 1000.0 / f64::from(n);
    let corners = (0..n * n).map(|k| (f64::from(k % n) * side, f64::from(k / n) * side));
    squares(1.0 / f64::from(n), corners)
}

#[test]
fn a_hundred_thousand_copies_take_bounded_time() {
    let start = std::time::Instant::now();
    let many = grid(317);
    assert!(start.elapsed().as_secs_f64() < 2.0, "{:?}", start.elapsed());
    assert!(many.iter().all(|&joined| !joined), "pasan del tope");
    // Por debajo del tope se juntan, también en el peor caso de tandas.
    let start = std::time::Instant::now();
    let square = grid(64);
    assert!(start.elapsed().as_secs_f64() < 2.0, "{:?}", start.elapsed());
    assert!(square.iter().skip(1).all(|&joined| joined));
}

/// Dos coberturas de 0,6 en negro sobre blanco opaco: la suma de diferencias
/// se pasa y el color no puede quedar bajo cero.
#[test]
fn summed_colour_stays_between_zero_and_alpha() {
    let white = [1.0; 4];
    let black = [0.0, 0.0, 0.0, 0.6];
    let mut pixel = white;
    put::<true>(&mut pixel, &[white], 0, black, Blend::Normal);
    put::<true>(&mut pixel, &[white], 0, black, Blend::Normal);
    for channel in pixel {
        assert!((0.0..=pixel[3]).contains(&channel), "{pixel:?}");
    }
}
