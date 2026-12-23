//! Qué sombreados de celdas enteras calculan sus colores de antemano. Las
//! tablas de una página comparten un presupuesto; se reparte en el orden de los
//! sombreados, sin depender de los hilos, y los que no caben se calculan por
//! bloques según se pintan.

use super::plan::{Plan, Step};
use crate::function::batch::BatchFunction;
use crate::geom::Rect;
use crate::scene::{Op, Scene};
use crate::shading::ShadingKind;

/// Celdas que suman como mucho las tablas de una página (64 MB de colores).
const PAGE_CELLS: usize = 1 << 22;
/// Muestras que puede pedir un píxel que no se muestrea una sola vez: medido,
/// unas 100.
const SAMPLES: usize = 100;

pub(super) fn precompute(plan: &mut Plan, scene: &Scene) {
    let samples = samples(plan, scene);
    let pixels = plan.width as usize * plan.height as usize;
    let threads = crate::pool::thread_count();
    allot(&mut plan.batches, &samples, pixels, PAGE_CELLS, threads);
}

/// Puntos que pedirá cada sombreado de tipo 1: los píxeles de cada vez que se
/// pinta, dentro de su dominio, por las muestras de cada uno.
fn samples(plan: &Plan, scene: &Scene) -> Vec<usize> {
    let mut out = vec![0usize; plan.batches.len()];
    for (step, region) in plan.steps.iter().zip(&plan.boxes) {
        let Step::Draw {
            op: Op::Shade {
                shading, to_node, ..
            },
            ctx,
            ..
        } = *step
        else {
            continue;
        };
        let Some(ShadingKind::FunctionBased { domain, matrix, .. }) =
            scene.shadings.get(shading.index()).map(|s| &s.kind)
        else {
            continue;
        };
        let to_device =
            scene.matrices[to_node.index()].then(plan.contexts[ctx as usize].node_to_device);
        let (Some(from_device), Some(from_matrix)) = (to_device.invert(), matrix.invert()) else {
            continue;
        };
        let once = plan.samples_once(shading, &from_device.then(from_matrix));
        let [x0, x1, y0, y1] = *domain;
        let painted = Rect::new(x0, y0, x1, y1).transform_bbox(&matrix.then(to_device));
        let side = |lo: i32, hi: i32, from: f64, to: f64| {
            (to.min(f64::from(hi)).ceil() - from.max(f64::from(lo)).floor()).max(0.0) as usize
        };
        let area = side(region.x0, region.x1, painted.x0(), painted.x1()).saturating_mul(side(
            region.y0,
            region.y1,
            painted.y0(),
            painted.y1(),
        ));
        let count = area.saturating_mul(if once { 1 } else { SAMPLES });
        out[shading.index()] = out[shading.index()].saturating_add(count);
    }
    out
}

/// Junta los sombreados que calculan lo mismo y da tabla, por orden, a los que
/// la quieren y caben en `budget`.
fn allot(
    batches: &mut [Option<BatchFunction>],
    samples: &[usize],
    pixels: usize,
    mut budget: usize,
    threads: usize,
) {
    // El primero de cada función y lo que piden entre todos los suyos.
    let mut firsts: Vec<(usize, usize)> = Vec::new();
    for (i, &count) in samples.iter().enumerate() {
        let (before, rest) = batches.split_at_mut(i);
        let Some(batch) = rest[0].as_mut().filter(|b| b.is_cell_cipher()) else {
            continue;
        };
        let twin = firsts.iter_mut().find(|(j, _)| {
            before[*j]
                .as_ref()
                .is_some_and(|first| batch.share_table(first))
        });
        match twin {
            Some((_, total)) => *total = total.saturating_add(count),
            None => firsts.push((i, count)),
        }
    }
    for (i, count) in firsts {
        let Some(batch) = &batches[i] else {
            continue;
        };
        if let Some(cells) = batch.table_cells(count, pixels)
            && cells <= budget
        {
            budget -= cells;
            batch.fill_table(pixels, threads);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::function::Function;

    /// Una función larga de enteros con dominio de 101 × 101 celdas.
    fn batch(key: u32) -> Option<BatchFunction> {
        let body = "dup pop ".repeat(1200);
        let source = format!("{{ cvi exch cvi {body} add {key} add 4095 and 4095 div dup dup }}");
        let domain = [[0.0, 100.0]; 2];
        let range = [[0.0, 1.0]; 3];
        Some(
            Function::from_type4(source.as_bytes(), &domain, &range)
                .unwrap()
                .batch(),
        )
    }

    fn filled(batch: &Option<BatchFunction>) -> bool {
        batch.as_ref().is_some_and(BatchFunction::has_table)
    }

    #[test]
    fn the_page_budget_is_shared_in_order() {
        let cells = 101 * 101;
        let mut batches: Vec<_> = [1, 2, 1, 3].map(batch).into_iter().collect();
        allot(&mut batches, &[cells; 4], cells, 2 * cells, 4);
        // El tercero usa la del primero; para el cuarto no queda.
        let got: Vec<bool> = batches.iter().map(filled).collect();
        assert_eq!(got, [true, true, true, false]);
    }

    /// Con pocos puntos que pintar no sale a cuenta calcular todas las celdas,
    /// salvo que entre varios sombreados de la misma función las pidan.
    #[test]
    fn a_table_needs_enough_points_to_pay_for_itself() {
        let cells = 101 * 101;
        let mut one = vec![batch(1)];
        allot(&mut one, &[1], cells, PAGE_CELLS, 4);
        assert!(!filled(&one[0]));
        let mut two = vec![batch(1), batch(1)];
        allot(&mut two, &[cells / 2 + 1; 2], cells, PAGE_CELLS, 4);
        assert!(filled(&two[0]) && filled(&two[1]));
    }
}
