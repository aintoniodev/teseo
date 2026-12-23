//! Cobertura de las figuras rellenas sueltas, con el mismo criterio que los
//! discos: una muestra es de la figura si su centro cae dentro, y la que no
//! cubre ningún centro por pequeña deja apuntado su píxel.

use super::paint::{Canvas, Layer, SAMPLES, SampleRect, Writer, end_sample, first_sample};
use super::shapes::MAX_VERTICES;
use std::sync::Arc;

/// Hasta aquí una figura es un punto: se admite aunque no llegue a la rejilla.
const TINY: f64 = 2.0;
/// Largo, en muestras (medio píxel), hasta el que una figura no cuenta sus
/// lados: su área es tan poca que el error de borde casi no se ve.
const DOT: f64 = 4.0;

/// Más fina que una muestra y larga: saldría a trozos.
#[inline(always)]
fn broken(long: f64, short: f64) -> bool {
    short < 1.0 && long > TINY
}

/// Parte visible de un lado casi recto que no cae en el borde de un píxel.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Rough {
    /// Eje a lo largo del que va: 0 horizontal, 1 vertical.
    axis: usize,
    /// En el otro eje, y tramo que ocupa en el suyo, en muestras.
    at: f64,
    from: f64,
    to: f64,
}

/// El lado de `a` a `b`, si es casi horizontal o vertical (hasta una subida de
/// uno en ocho), se ve y no va por el borde de un píxel. Ahí 8×8 muestras
/// yerran hasta 16 niveles en tramos largos; más inclinado, se promedia.
pub(super) fn rough(clip: SampleRect, a: [f64; 2], b: [f64; 2]) -> Option<Rough> {
    let d = [(b[0] - a[0]).abs(), (b[1] - a[1]).abs()];
    let axis = if d[1] <= (d[0] / 8.0).max(1.0) {
        0
    } else if d[0] <= (d[1] / 8.0).max(1.0) {
        1
    } else {
        return None;
    };
    let other = 1 - axis;
    let lo = [clip.x0 as f64, clip.y0 as f64];
    let hi = [clip.x1 as f64, clip.y1 as f64];
    let pixel = SAMPLES as f64;
    let on_grid = |v: f64| (v - (v / pixel).round() * pixel).abs() < 0.5;
    // Los dos extremos en el mismo borde: un lado inclinado no se libra.
    let aligned = on_grid(a[other]) && on_grid(b[other]) && d[other] < 1.0;
    let outside = a[other].max(b[other]) <= lo[other] || a[other].min(b[other]) >= hi[other];
    let from = a[axis].min(b[axis]).max(lo[axis]);
    let to = a[axis].max(b[axis]).min(hi[axis]);
    (!aligned && !outside && from < to).then_some(Rough {
        axis,
        at: (a[other] + b[other]) * 0.5,
        from,
        to,
    })
}

impl Rough {
    /// Píxeles del lado donde quedó algo a medio pintar: en los demás el
    /// error no se ve. Se mira con todo pintado.
    pub(super) fn seen(&self, canvas: &Canvas, layers: &[Arc<Layer>]) -> usize {
        let pixel = SAMPLES as f64;
        let size = [canvas.width, canvas.height];
        let row = ((self.at / pixel).max(0.0) as usize).min(size[1 - self.axis] - 1);
        let first = (self.from / pixel).max(0.0) as usize;
        let end = ((self.to / pixel).ceil() as usize).min(size[self.axis]);
        (first..end)
            .filter(|&i| {
                let (x, y) = if self.axis == 0 { (i, row) } else { (row, i) };
                let union = layers.iter().fold(0, |all, l| all | l.coverage(x, y));
                union != 0 && union != u64::MAX
            })
            .count()
    }
}

/// Apunta los lados casi rectos de una figura que no es un punto; `false` si
/// la página ya tiene demasiados para la tolerancia.
#[inline(always)]
fn edges_fit(canvas: &Canvas, clip: SampleRect, points: &[[f64; 2]], long: f64) -> bool {
    if long <= DOT {
        return true;
    }
    let sum: f64 = (0..points.len())
        .filter_map(|i| rough(clip, points[i], points[(i + 1) % points.len()]))
        .map(|side| (side.to - side.from) / SAMPLES as f64)
        .sum();
    canvas.charge_edges(sum)
}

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
/// sabe dibujar: sin medidas, sobre algún presupuesto, o a trozos.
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
    if !long.is_finite() || broken(long, w.min(h)) {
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
    let corners = [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]];
    if !edges_fit(canvas, clip, &corners, long) {
        return false;
    }
    let area = area.intersect(clip);
    if area.x0 >= area.x1 || area.y0 >= area.y1 {
        return true;
    }
    if !canvas.charge_area(area) {
        return false;
    }
    if !layer.holds(area) {
        layer.block(canvas, area);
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

/// Caja que envuelve los puntos, o `None` si alguno no es un número finito.
fn bounds(points: &[[f64; 2]]) -> Option<([f64; 2], [f64; 2])> {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for p in points {
        if !(p[0].is_finite() && p[1].is_finite()) {
            return None;
        }
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    Some((lo, hi))
}

/// Relleno poligonal de hasta `MAX_VERTICES` puntos, en muestras. `false` si
/// no se sabe dibujar.
pub(super) fn polygon(
    canvas: &Canvas,
    layer: &Layer,
    clip: SampleRect,
    points: &[[f64; 2]],
    even_odd: bool,
) -> bool {
    let Some((lo, hi)) = bounds(points) else {
        return false;
    };
    let long = (hi[0] - lo[0]).max(hi[1] - lo[1]);
    // Área entre largo es el grueso de un cuadrilátero; el de un triángulo,
    // su altura, es el doble.
    let sides = if points.len() == 3 { 2.0 } else { 1.0 };
    if points.len() > MAX_VERTICES || broken(long, sides * area(points).abs() / long) {
        return false;
    }
    cover(canvas, layer, clip, points, even_odd, long <= TINY)
}

/// Pinta las muestras con el centro dentro, por la regla del número de vueltas
/// o la de paridad. Si no hay ninguna y `keep`, la figura deja polvo. `false`
/// si pasa de algún presupuesto o algún punto no es finito.
pub(super) fn cover(
    canvas: &Canvas,
    layer: &Layer,
    clip: SampleRect,
    points: &[[f64; 2]],
    even_odd: bool,
    keep: bool,
) -> bool {
    let Some((lo, hi)) = bounds(points) else {
        return false;
    };
    let within = SampleRect {
        x0: first_sample(lo[0]),
        y0: first_sample(lo[1]),
        x1: end_sample(hi[0]),
        y1: end_sample(hi[1]),
    }
    .intersect(clip);
    let long = (hi[0] - lo[0]).max(hi[1] - lo[1]);
    if !edges_fit(canvas, clip, points, long) {
        return false;
    }
    if within.x0 < within.x1 && within.y0 < within.y1 && !canvas.charge_area(within) {
        return false;
    }
    let mut writer = Writer::new(canvas, layer);
    let mut hit = false;
    let mut cuts = [(0.0, 0); MAX_VERTICES];
    // Una figura a un lado del lienzo no tiene filas que recorrer, por altas
    // que sean: no cobran área y no tendrían tope.
    let rows = if within.x0 < within.x1 {
        within.y0..within.y1
    } else {
        0..0
    };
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
    if !hit && keep {
        dust(
            canvas,
            layer,
            clip,
            [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5],
        );
    }
    true
}
