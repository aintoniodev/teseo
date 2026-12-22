//! Qué colocaciones se suman y por qué hace falta.

use super::super::super::plan::{PyState, TemplateOp};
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
