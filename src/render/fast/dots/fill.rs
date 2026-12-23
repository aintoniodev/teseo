//! Cobertura de las figuras rellenas sueltas, con el mismo criterio que los
//! discos: una muestra es de la figura si su centro cae dentro, y la que no
//! cubre ningún centro por pequeña deja apuntado su píxel.

use super::paint::{Canvas, Layer, MIN_RADIUS, SampleRect, Writer, end_sample, first_sample};
use super::shapes::MAX_VERTICES;

/// Largo máximo de una figura, en muestras (32 píxeles).
const MAX_EXTENT: f64 = 256.0;
/// Hasta aquí una figura es un punto: se admite aunque no llegue a la rejilla.
const TINY: f64 = 2.0;

/// Apunta la muestra que contiene `c`, si el recorte la deja. Se compara en
/// `f64`: un centro que no es un número no cae dentro.
pub(super) fn dust(canvas: &Canvas, layer: &Layer, clip: SampleRect, c: [f64; 2]) {
    if (clip.x0 as f64..clip.x1 as f64).contains(&c[0])
        && (clip.y0 as f64..clip.y1 as f64).contains(&c[1])
    {
        layer.touch(canvas, c[0] as i64, c[1] as i64);
    }
}

/// Rectángulo recto en la imagen, de `lo` a `hi` en muestras. `false` si no se
/// sabe dibujar: enorme, o tan fino y largo que saldría a trozos.
#[inline(always)]
pub(super) fn rect(
    canvas: &Canvas,
    layer: &Layer,
    clip: SampleRect,
    lo: [f64; 2],
    hi: [f64; 2],
) -> bool {
    let (w, h) = (hi[0] - lo[0], hi[1] - lo[1]);
    let long = w.max(h);
    if !(long <= MAX_EXTENT) || (long > TINY && w.min(h) < 1.0) {
        return false;
    }
    let area = SampleRect {
        x0: first_sample(lo[0]),
        y0: first_sample(lo[1]),
        x1: end_sample(hi[0]),
        y1: end_sample(hi[1]),
    };
    // Sin ningún centro dentro, tampoco fuera del recorte: solo polvo.
    if area.x0 >= area.x1 || area.y0 >= area.y1 {
        dust(
            canvas,
            layer,
            clip,
            [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5],
        );
        return true;
    }
    let area = area.intersect(clip);
    if area.x0 < area.x1 && area.y0 < area.y1 && !layer.holds(area) {
        let mut writer = Writer::new(canvas, layer);
        for j in area.y0..area.y1 {
            writer.span(j, area.x0, area.x1);
        }
        writer.flush();
    }
    true
}

/// Área con signo por la fórmula de los trapecios.
fn area(points: &[[f64; 2]]) -> f64 {
    let mut twice = 0.0;
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        twice += (a[0] - points[0][0]) * (b[1] - points[0][1])
            - (b[0] - points[0][0]) * (a[1] - points[0][1]);
    }
    twice * 0.5
}

/// Cortes de la horizontal `y` con los lados, ordenados, y su sentido.
fn crossings(points: &[[f64; 2]], y: f64, out: &mut [(f64, i32); MAX_VERTICES]) -> usize {
    let mut count = 0;
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        if (a[1] <= y) != (b[1] <= y) {
            let x = a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            out[count] = (x, if a[1] <= y { 1 } else { -1 });
            count += 1;
        }
    }
    out[..count].sort_unstable_by(|p, q| p.0.total_cmp(&q.0));
    count
}

/// Polígono de hasta `MAX_VERTICES` puntos, en muestras, por la regla del
/// número de vueltas o la de paridad. `false` si no se sabe dibujar.
pub(super) fn polygon(
    canvas: &Canvas,
    layer: &Layer,
    clip: SampleRect,
    points: &[[f64; 2]],
    even_odd: bool,
) -> bool {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for p in points {
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    let long = (hi[0] - lo[0]).max(hi[1] - lo[1]);
    if points.len() > MAX_VERTICES
        || !(long <= MAX_EXTENT)
        || (long > TINY && area(points).abs() < long * 2.0 * MIN_RADIUS)
    {
        return false;
    }
    let rows = first_sample(lo[1]).max(clip.y0)..end_sample(hi[1]).min(clip.y1);
    let mut writer = Writer::new(canvas, layer);
    let mut hit = false;
    let mut cuts = [(0.0, 0); MAX_VERTICES];
    for j in rows {
        let count = crossings(points, j as f64 + 0.5, &mut cuts);
        let (mut winding, mut from) = (0, 0.0);
        for &(x, way) in &cuts[..count] {
            let inside = |w: i32| if even_odd { w & 1 != 0 } else { w != 0 };
            let before = inside(winding);
            winding += way;
            match (before, inside(winding)) {
                (false, true) => from = x,
                (true, false) => {
                    let i0 = first_sample(from).max(clip.x0);
                    let i1 = end_sample(x).min(clip.x1);
                    if i0 < i1 {
                        hit = true;
                        writer.span(j, i0, i1);
                    }
                }
                _ => {}
            }
        }
    }
    writer.flush();
    if !hit && long <= TINY {
        dust(
            canvas,
            layer,
            clip,
            [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5],
        );
    }
    true
}
