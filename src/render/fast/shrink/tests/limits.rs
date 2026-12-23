//! Fallos que encontró la revisión: vueltas a la izquierda de la caja viva,
//! curvas cerradas sobre sí mismas y topes de memoria y de coste.

use super::*;
use std::time::{Duration, Instant};

/// Recorta a `window`, luego a `shape`, y pinta la página entera.
fn window_then(window: (f64, f64, f64, f64), points: &[(f64, f64)], rule: FillRule) {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let (x0, y0, x1, y1) = window;
    let narrow = rect(&mut scene, x0, y0, x1, y1);
    let shape = polygon(&mut scene, points);
    let a = clip(&mut scene, None, narrow, FillRule::NonZero);
    let b = clip(&mut scene, Some(a), shape, rule);
    fill(&mut scene, page, Some(b), [0.1, 0.3, 0.8], 1.0);
    check(&scene);
}

// La muesca, en y = 37: en 32 caería en el borde de una banda.
#[test]
fn sides_left_of_the_live_box_that_stop_halfway() {
    let narrow = (20.0, 0.0, 40.0, 64.0);
    let notch = [
        (0.0, 0.0),
        (50.0, 0.0),
        (50.0, 37.0),
        (10.0, 37.0),
        (10.0, 64.0),
        (0.0, 64.0),
    ];
    let step = [
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 37.0),
        (50.0, 37.0),
        (50.0, 64.0),
        (0.0, 64.0),
    ];
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        window_then(narrow, &notch, rule);
        window_then(narrow, &step, rule);
    }
}

/// Generador congruente: las pruebas no dependen de nada de fuera.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) % n
    }
}

/// Polígono de lados horizontales y verticales en orden cualquiera: eles,
/// escaleras y peines, a veces cruzados.
fn rectilinear(dice: &mut Dice) -> Vec<(f64, f64)> {
    let corners = 3 + dice.below(6) as usize;
    let xs: Vec<f64> = (0..corners).map(|_| dice.below(68) as f64 - 2.0).collect();
    let ys: Vec<f64> = (0..corners).map(|_| dice.below(68) as f64 - 2.0).collect();
    (0..corners)
        .flat_map(|i| [(xs[i], ys[i]), (xs[(i + 1) % corners], ys[i])])
        .collect()
}

#[test]
fn random_rectilinear_polygons_under_narrow_boxes() {
    let mut dice = Dice(7);
    for round in 0..120 {
        let x = dice.below(56) as f64;
        let y = dice.below(32) as f64;
        let window = (x, y, x + 4.0 + dice.below(8) as f64, y + 32.0);
        let shape = rectilinear(&mut dice);
        let rule = [FillRule::NonZero, FillRule::EvenOdd][round % 2];
        window_then(window, &shape, rule);
    }
}

/// Una sola curva cerrada como recorte.
fn curve_clip(start: (f64, f64), c1: (f64, f64), c2: (f64, f64), end: (f64, f64)) {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let at = |p: (f64, f64)| Point::new(p.0, p.1);
    let mut builder = PathBuilder::new();
    builder.move_to(at(start));
    builder.cubic_to(at(c1), at(c2), at(end));
    builder.line_to(Point::new(4.0, 60.0));
    builder.close();
    let drop = scene.add_path(builder.finish());
    let a = clip(&mut scene, None, drop, FillRule::NonZero);
    fill(&mut scene, page, Some(a), [0.8, 0.3, 0.1], 1.0);
    check_at(&scene, 2);
}

#[test]
fn a_curve_that_ends_where_it_starts_is_not_a_line() {
    curve_clip((32.0, 32.0), (0.0, -10.0), (64.0, -10.0), (32.0, 32.0));
}

/// Controles alineados con la cuerda pero fuera de ella: la curva sale y
/// vuelve, y junto al otro lado encierra lo mismo que sus tramos.
#[test]
fn a_curve_that_overshoots_its_chord_and_comes_back() {
    curve_clip((20.0, 20.0), (80.0, 80.0), (-20.0, -20.0), (40.0, 40.0));
    curve_clip((10.0, 10.0), (-30.0, -30.0), (90.0, 90.0), (50.0, 50.0));
}

/// Un peine vertical de `teeth` púas entre `x0` y `x0 + 60`.
fn comb(scene: &mut Scene, x0: f64, teeth: usize) -> PathId {
    let pitch = 60.0 / teeth as f64;
    let mut points = vec![(x0, 62.0)];
    for i in 0..teeth {
        let x = x0 + i as f64 * pitch;
        points.extend([
            (x, 2.0),
            (x + pitch * 0.5, 2.0),
            (x + pitch * 0.5, 60.0),
            (x + pitch, 60.0),
        ]);
    }
    points.push((x0 + 60.0, 62.0));
    polygon(scene, &points)
}

/// Lados por tramos vivos no puede crecer sin tope: dos peines de 10.000
/// púas serían unas 10¹⁰ operaciones por banda.
#[test]
fn two_fine_combs_do_not_cost_edges_times_spans() {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let first = comb(&mut scene, 2.0, 10_000);
    let second = comb(&mut scene, 2.0013, 10_000);
    let a = clip(&mut scene, None, first, FillRule::NonZero);
    let b = clip(&mut scene, Some(a), second, FillRule::NonZero);
    fill(&mut scene, page, Some(b), [0.2, 0.5, 0.2], 1.0);
    // Solo el modo rápido: el exacto con el que se compara tarda mucho más.
    let start = Instant::now();
    let image = recognize_with(&scene, &view_at(1), 1)
        .expect("reconocida")
        .render();
    let spent = start.elapsed();
    assert!(image.is_some());
    assert!(spent < Duration::from_secs(20), "tardó {spent:?}");
    check(&scene);
}

/// El tope de lados es de la página entera: si no caben, no se guarda ninguno
/// y todas las figuras se aplanan por banda, con los hilos que sean.
#[test]
fn polygon_edges_are_capped_for_the_whole_page() {
    let mut scene = Scene::new();
    let page = rect(&mut scene, 0.0, 0.0, 64.0, 64.0);
    let points: Vec<(f64, f64)> = (0..1000)
        .map(|i| {
            let a = f64::from(i) * std::f64::consts::TAU / 1000.0;
            let r = if i % 2 == 0 { 30.0 } else { 29.0 };
            (32.0 + r * a.cos(), 32.0 + r * a.sin())
        })
        .collect();
    let mut parent = None;
    for _ in 0..4600 {
        let path = polygon(&mut scene, &points);
        parent = Some(clip(&mut scene, parent, path, FillRule::NonZero));
    }
    fill(&mut scene, page, parent, [0.5, 0.5, 0.5], 1.0);
    let shrink = recognize_with(&scene, &view_at(1), 1).expect("reconocida");
    assert!(
        shrink.program.edges.is_empty(),
        "{}",
        shrink.program.edges.len()
    );
}
