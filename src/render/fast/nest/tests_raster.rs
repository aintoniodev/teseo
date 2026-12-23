//! Las piezas de una celda, su textura y el recorrido por filas.

use super::Model;
use super::area::{Coverage, Polygon};
use super::eval::{Block, Instance};
use super::raster::TEXTURED_CELLS;
use super::tests::{nest_case, push_fill, rect_path};
use crate::geom::{Matrix, Rect};
use crate::scene::{FillRule, Node, Paint, Scene, State, Tiling, TilingId};

fn compiled(root: Matrix) -> (Model, u32) {
    let (scene, tiling) = nest_case(root);
    let model = Model::build(&scene);
    let cell = model.root(tiling).expect("raíz compilada");
    (model, cell)
}

#[test]
fn pieces_cover_each_cell_once() {
    let (model, _) = compiled(Matrix::scale(1.0, 1.0));
    for cell in &model.cells {
        let area = |r: [f64; 4]| (r[2] - r[0]) * (r[3] - r[1]);
        let total: f64 = cell.pieces.iter().map(|p| area(p.rect)).sum();
        assert!((total - cell.area).abs() < 1e-9 * cell.area, "{total}");
        for (i, a) in cell.pieces.iter().enumerate() {
            for b in &cell.pieces[i + 1..] {
                let w = a.rect[2].min(b.rect[2]) - a.rect[0].max(b.rect[0]);
                let h = a.rect[3].min(b.rect[3]) - a.rect[1].max(b.rect[1]);
                assert!(w <= 0.0 || h <= 0.0, "{:?} y {:?}", a.rect, b.rect);
            }
        }
    }
}

/// La textura da lo mismo que recortar la huella contra las piezas, también
/// girada y a caballo de varias baldosas.
#[test]
fn raster_matches_clipped_area() {
    let (model, root) = compiled(Matrix::scale(1.0, 1.0));
    let cell = &model.cells[root as usize];
    let side = cell.step_x;
    // Píxel mayor que el umbral de todos los hijos menos el primero.
    let mut checked = 0;
    for (span, angle) in [(0.3f64, 0.4f64), (0.6, 0.0), (1.7, -0.9)] {
        let (sin, cos) = angle.sin_cos();
        let edge = span * side;
        let footprint = [edge * cos, edge * sin, -edge * sin, edge * cos];
        for k in 0..6 {
            let center = (
                side * 0.37 * f64::from(k),
                side * 0.61 * f64::from(k) - side,
            );
            let polygon = Polygon::parallelogram(center, footprint);
            let area = edge * edge;
            let raster = cell.rasters.get(&model.cells, cell, area).expect("textura");
            let fast = raster.color(cell, &polygon, span).expect("con área");
            // Sin textura: un modelo con las mismas celdas y huellas pequeñas.
            let exact = sampled(&model, root, center, footprint);
            for (a, b) in fast.iter().zip(exact) {
                assert!(
                    (a - b).abs() < 0.03,
                    "{span} {angle} {k}: {fast:?} {exact:?}"
                );
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 54);
}

/// Media de `24 × 24` huellas diminutas repartidas por la grande, cada una por
/// recorte exacto.
fn sampled(model: &Model, root: u32, (x, y): (f64, f64), [a, b, c, d]: [f64; 4]) -> [f64; 3] {
    const N: usize = 24;
    let cell = &model.cells[root as usize];
    let small = [a, b, c, d].map(|v| v / N as f64);
    let area = (a * d - b * c).abs();
    let mut sum = [0.0; 3];
    for i in 0..N * N {
        let s = ((i % N) as f64 + 0.5) / N as f64 - 0.5;
        let t = ((i / N) as f64 + 0.5) / N as f64 - 0.5;
        let at = (x + a * s + c * t, y + b * s + d * t);
        let polygon = Polygon::parallelogram(at, small);
        assert!(area / (N * N) as f64 <= cell.area / 64.0);
        let color = Coverage::mean(&model.cells, root, area, &polygon, &mut { u32::MAX });
        for (total, value) in sum.iter_mut().zip(color) {
            *total += value / (N * N) as f64;
        }
    }
    sum
}

/// Con mucho aumento el bloque baja varios niveles de una vez y las filas
/// avanzan de golpe: sale lo mismo que píxel a píxel.
#[test]
fn deep_zoom_rows_match_single_pixels() {
    for scale in [40.0, 900.0, 2500.0] {
        let m = Matrix::new(scale, 0.0, 0.0, scale, -scale * 21.3, -scale * 17.9);
        let (model, root) = compiled(Matrix::scale(1.0, 1.0));
        let instance = Instance::new(&model, root, &m).expect("instancia");
        let mut out = vec![0u8; 48 * 48 * 3];
        instance.render_block(&mut Block::new(&mut out, 48, 0, 0), 0, 0, 48, 48);
        for (i, rgb) in out.as_chunks::<3>().0.iter().enumerate() {
            let (x, y) = ((i % 48) as i32, (i / 48) as i32);
            assert_eq!(*rgb, instance.pixel(x, y), "escala {scale}, píxel {x},{y}");
        }
    }
}

/// Un vértice justo en el borde de una baldosa deja una franja reducida a un
/// punto: no debe contar como una baldosa entera. El color es el de la huella
/// movida una nada, que no toca el borde.
#[test]
fn vertex_on_a_tile_edge_adds_nothing() {
    let (model, root) = compiled(Matrix::scale(1.0, 1.0));
    let side = model.cells[root as usize].step_x;
    let diamond = [1.5, 1.5, -1.5, 1.5];
    let color = |x: f64, y: f64| {
        let polygon = Polygon::parallelogram((x, y), diamond);
        Coverage::mean(&model.cells, root, side * side, &polygon, &mut { u32::MAX })
    };
    // La punta de arriba cae en el borde entre dos filas de baldosas.
    for x in [1.0, 17.0, -40.0] {
        let got = color(x, -side - 1.5);
        let want = color(x, -side - 1.5 - 1e-7);
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 1e-3, "x={x}: {got:?} frente a {want:?}");
        }
    }
}

/// Qué celdas tienen textura no depende del orden en que se piden, que cambia
/// con el número de hilos, y son las más cercanas a la raíz.
#[test]
fn textures_do_not_depend_on_the_request_order() {
    let mut scene = Scene::new();
    // Dos cadenas de cien: ocho celdas más que el tope.
    let tops = [
        chain_of_cells(&mut scene, 100),
        chain_of_cells(&mut scene, 100),
    ];
    for reverse in [false, true] {
        let model = Model::build(&scene);
        assert!(tops.iter().all(|&top| model.root(top).is_some()));
        assert_eq!(model.cells.len(), TEXTURED_CELLS + 8);
        // Las cuatro de abajo de cada cadena y las cuatro de arriba.
        let mut asked: Vec<usize> = [0, 1, 2, 3, 96, 97, 98, 99]
            .into_iter()
            .flat_map(|i| [i, 100 + i])
            .collect();
        if reverse {
            asked.reverse();
        }
        for index in asked {
            let cell = &model.cells[index];
            let raster = cell.rasters.get(&model.cells, cell, 0.5 * cell.area);
            assert_eq!(raster.is_some(), index % 100 >= 4, "celda {index}");
        }
    }
}

/// Una cadena definida de abajo arriba no esquiva el límite de niveles: cada
/// hijo ya está compilado cuando llega su madre.
#[test]
fn chains_deeper_than_the_limit_are_left_out() {
    let mut scene = Scene::new();
    let deep = chain_of_cells(&mut scene, 129);
    let mut other = Scene::new();
    let allowed = chain_of_cells(&mut other, 128);
    assert!(Model::build(&other).root(allowed).is_some());
    assert!(Model::build(&scene).root(deep).is_none());
}

/// Los mosaicos sin hijos no son anidados: no gastan puestos de textura.
#[test]
fn plain_tilings_do_not_take_texture_places() {
    let mut scene = Scene::new();
    for _ in 0..TEXTURED_CELLS {
        chain_of_cells(&mut scene, 1);
    }
    let top = chain_of_cells(&mut scene, 3);
    let model = Model::build(&scene);
    let root = model.root(top).expect("raíz compilada");
    assert!(model.cells[root as usize].rasters.enabled);
}

/// `levels` mosaicos, cada uno con media celda pintada con el anterior.
fn chain_of_cells(scene: &mut Scene, levels: usize) -> TilingId {
    let bbox = Rect::new(0.0, 0.0, 8.0, 8.0);
    let mut paint = Paint::Rgb([0.0; 3]);
    let mut last = None;
    for _ in 0..levels {
        let cell = scene.add_node(Node {
            bbox: Some(bbox),
            group: None,
            ops: Vec::new(),
        });
        for (rect, fill) in [
            (bbox, Paint::Rgb([1.0; 3])),
            (Rect::new(0.0, 0.0, 4.0, 8.0), paint.clone()),
        ] {
            let path = rect_path(scene, rect);
            push_fill(scene, cell, path, FillRule::NonZero, fill, State::default());
        }
        let tiling = scene.add_tiling(Tiling {
            cell,
            // Reducido: la textura de cada celda no baja toda la cadena.
            to_node: Matrix::scale(0.25, 0.25),
            bbox,
            x_step: 8.0,
            y_step: 8.0,
        });
        paint = Paint::Tiling(tiling);
        last = Some(tiling);
    }
    last.expect("al menos un nivel")
}
