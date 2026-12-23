//! Topes de las formas de las celdas con figuras.

use super::super::model::{Load, Slot};
use super::{Layouts, MAX_LAYERS, Outline, Span, scatter};
use crate::geom::{Point, Rect};
use crate::scene::FillRule;

/// Un fondo de lado `side` y un triángulo encima.
fn shapes(side: f64) -> Vec<Outline> {
    let layer = |points: &[(f64, f64)]| Outline {
        contours: vec![points.iter().map(|&(x, y)| Point::new(x, y)).collect()],
        rule: FillRule::NonZero,
    };
    vec![
        layer(&[(0.0, 0.0), (side, 0.0), (side, side), (0.0, side)]),
        layer(&[(10.0, 10.0), (190.0, 20.0), (30.0, 170.0)]),
    ]
}

/// Miles de celdas casi iguales: la caché no crece con las que no caben, y
/// agotado el presupuesto no se calcula ninguna más.
#[test]
fn distinct_shapes_stop_at_the_byte_budget() {
    let mut layouts = Layouts::new(1 << 30);
    layouts.room = 1 << 20;
    let paint = [Slot::Solid([1.0; 3]), Slot::Solid([0.0; 3])];
    let grid = |i: u32, layouts: &mut Layouts| {
        let side = 200.0 + f64::from(i) * 1e-6;
        let bbox = Rect::new(0.0, 0.0, side, side);
        layouts.grid(bbox, shapes(side), &paint, |_| [0.0; 3])
    };
    let compiled = (0..5000)
        .filter(|&i| grid(i, &mut layouts).is_some())
        .count();
    assert!((1..200).contains(&compiled), "{compiled} celdas en 1 MiB");
    assert!(layouts.seen.len() <= compiled + 1);
    assert!(layouts.exhausted());
    let work = layouts.work;
    assert!(grid(9999, &mut layouts).is_none());
    assert_eq!(layouts.work, work, "agotado, no se calcula nada");
}

/// El tope de trapecios corta dentro del reparto, no al final.
#[test]
fn scatter_stops_as_soon_as_there_is_no_room() {
    let span = Span {
        left: [0.0, 0.0],
        right: [8.0, 0.0],
        width: 8.0,
        slot: Slot::Child(0),
    };
    let xs: Vec<f64> = (0..=8).map(f64::from).collect();
    let mut row = vec![Vec::new(); 8];
    let (mut work, mut room) = (1000, 3);
    let done = scatter(
        &span,
        (0.0, 1.0),
        &xs,
        &mut row,
        1e-9,
        (&mut work, &mut room),
    );
    assert!(done.is_none());
    assert_eq!(row.iter().map(Vec::len).sum::<usize>(), 3);
}

/// Una celda con figuras para en la primera capa que pasa de los topes; una de
/// solo rectángulos no los tiene.
#[test]
fn a_cell_with_shapes_stops_at_its_first_layer_over_the_caps() {
    let mut rects = Load::default();
    assert!((0..100_000).all(|_| rects.add(1, 0).is_some()));
    let mut curves = Load::default();
    let added = (0..100_000).take_while(|_| curves.add(0, 3).is_some());
    assert_eq!(added.count(), MAX_LAYERS);
}
