//! Trazo por guiones cortados: cada guion se corta del trazado y se traza como
//! un subtrazado abierto con los extremos y uniones del estilo.
//!
//! Es la definición de la norma (ISO 32000-1, 8.4.3.6) tomada al pie de la
//! letra. Sirve para lo que la construcción por tramos no cubre: el trazo de
//! ancho cero, que mide un píxel de dispositivo aunque el trazado se deforme, y
//! los guiones de longitud cero con extremo redondo o cuadrado.

use super::{
    DashPattern, Geometry, LineCap, Primitive, RawPiece, RawSubpath, add_cap, index_primitives,
    solid_primitives, zero_dot,
};
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::scene::StrokeStyle;

/// Tope de guiones y puntos que se construyen para un trazo.
pub(super) const MAX_CUT: u128 = 4_000_000;

/// Dirección unitaria de un vector, o `None` si es nulo o no finito.
fn unit(v: Point) -> Option<Point> {
    let len = v.x.hypot(v.y);
    (len > 0.0 && len.is_finite()).then(|| Point::new(v.x / len, v.y / len))
}

/// Lleva un tramo al espacio del trazo; `None` si se aplasta en un punto.
fn map_piece(piece: &RawPiece, map: &Matrix) -> Option<RawPiece> {
    let a = map.apply(piece.a);
    let b = map.apply(piece.b);
    if a == b {
        return None;
    }
    Some(RawPiece {
        a,
        b,
        dir: unit(map.apply_vector(piece.dir))?,
        len: (b.x - a.x).hypot(b.y - a.y),
        same_curve_next: piece.same_curve_next,
    })
}

fn map_subpath(subpath: &RawSubpath, map: &Matrix) -> RawSubpath {
    RawSubpath {
        start: map.apply(subpath.start),
        pieces: subpath
            .pieces
            .iter()
            .filter_map(|piece| map_piece(piece, map))
            .collect(),
        closed: subpath.closed,
        drawn: subpath.drawn,
    }
}

/// Trazos ya cortados: subtrazados abiertos o cerrados y primitivas sueltas.
struct Cut {
    subpaths: Vec<RawSubpath>,
    dots: Vec<Primitive>,
}

/// Construye la geometría sólida de un trazo con guiones cortados.
/// Sin patrón, traza los subtrazados enteros.
pub(super) fn build(
    subpaths: &[RawSubpath],
    pattern: Option<&DashPattern>,
    r: f64,
    style: &StrokeStyle,
    map: &Matrix,
    mut budget: u128,
) -> Result<Geometry, Error> {
    let mut cut = Cut {
        subpaths: Vec::new(),
        dots: Vec::new(),
    };
    for subpath in subpaths {
        match pattern {
            Some(pattern) => cut_subpath(subpath, pattern, r, style, map, &mut budget, &mut cut)?,
            None => cut.subpaths.push(map_subpath(subpath, map)),
        }
    }
    let mut primitives =
        solid_primitives(&cut.subpaths, r, style.cap, style.join, style.miter_limit);
    primitives.append(&mut cut.dots);
    let (primitives, index) = index_primitives(primitives);
    Ok(Geometry::Solid { primitives, index })
}

fn too_fine() -> Error {
    Error::Unsupported("guiones más finos que el píxel".into())
}

/// Trozos de arco `[s0, s1]` encendidos dentro de `[0, total]`, ordenados.
fn dash_ranges(
    pattern: &DashPattern,
    total: f64,
    budget: &mut u128,
) -> Result<Vec<(f64, f64)>, Error> {
    let period = pattern.period;
    let k_max = ((total + pattern.offset) / period).ceil() + 1.0;
    let periods = (k_max + 2.0).max(0.0) as u128;
    let count = periods.saturating_mul(pattern.on.len() as u128);
    if count > *budget {
        return Err(too_fine());
    }
    *budget -= count;
    let mut ranges = Vec::new();
    let mut k = -1.0;
    while k <= k_max {
        for &(a, b) in &pattern.on {
            let s0 = a - pattern.offset + k * period;
            let s1 = b - pattern.offset + k * period;
            let (c0, c1) = (s0.max(0.0), s1.min(total));
            if c1 > c0 {
                ranges.push((c0, c1));
            }
        }
        k += 1.0;
    }
    ranges.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.total_cmp(&y.1)));
    ranges.dedup();
    Ok(ranges)
}

/// Posiciones de arco de los guiones de longitud cero.
fn dot_arcs(
    pattern: &DashPattern,
    total: f64,
    closed: bool,
    budget: &mut u128,
) -> Result<Vec<f64>, Error> {
    let period = pattern.period;
    let k_max = ((total + pattern.offset) / period).ceil() + 1.0;
    let count = ((k_max + 2.0).max(0.0) as u128).saturating_mul(pattern.dots.len() as u128);
    if count > *budget {
        return Err(too_fine());
    }
    *budget -= count;
    let mut arcs = Vec::new();
    let mut k = -1.0;
    while k <= k_max {
        for &p in &pattern.dots {
            let s = p - pattern.offset + k * period;
            if s >= 0.0 && (s < total || (!closed && s == total)) {
                arcs.push(s);
            }
        }
        k += 1.0;
    }
    arcs.sort_by(f64::total_cmp);
    arcs.dedup();
    Ok(arcs)
}

/// Tramos de `pieces` entre los arcos `s0` y `s1`, en el espacio del trazado.
fn slice(pieces: &[RawPiece], cumulative: &[f64], s0: f64, s1: f64, out: &mut Vec<RawPiece>) {
    for (i, piece) in pieces.iter().enumerate() {
        let (start, end) = (cumulative[i], cumulative[i + 1]);
        if end <= s0 {
            continue;
        }
        if start >= s1 {
            break;
        }
        let t0 = ((s0 - start).max(0.0) / piece.len).min(1.0);
        let t1 = ((s1 - start).min(piece.len) / piece.len).min(1.0);
        if t1 <= t0 {
            continue;
        }
        let at = |t: f64| {
            if t <= 0.0 {
                piece.a
            } else if t >= 1.0 {
                piece.b
            } else {
                Point::new(
                    piece.a.x + (piece.b.x - piece.a.x) * t,
                    piece.a.y + (piece.b.y - piece.a.y) * t,
                )
            }
        };
        out.push(RawPiece {
            a: at(t0),
            b: at(t1),
            dir: piece.dir,
            len: (t1 - t0) * piece.len,
            same_curve_next: piece.same_curve_next && t1 >= 1.0,
        });
    }
}

fn open_subpath(pieces: Vec<RawPiece>, map: &Matrix) -> Option<RawSubpath> {
    let first = pieces.first()?.a;
    let raw = RawSubpath {
        start: first,
        pieces,
        closed: false,
        drawn: true,
    };
    let mapped = map_subpath(&raw, map);
    (!mapped.pieces.is_empty()).then_some(mapped)
}

fn cut_subpath(
    subpath: &RawSubpath,
    pattern: &DashPattern,
    r: f64,
    style: &StrokeStyle,
    map: &Matrix,
    budget: &mut u128,
    cut: &mut Cut,
) -> Result<(), Error> {
    if subpath.pieces.is_empty() {
        if subpath.drawn
            && pattern.on_arc(0.0)
            && let Some(prim) = zero_dot(map.apply(subpath.start), r, style.cap)
        {
            cut.dots.push(prim);
        }
        return Ok(());
    }
    let mut cumulative = vec![0.0];
    for piece in &subpath.pieces {
        cumulative.push(cumulative[cumulative.len() - 1] + piece.len);
    }
    let total = cumulative[cumulative.len() - 1];
    if total <= 0.0 {
        return Ok(());
    }
    let ranges = dash_ranges(pattern, total, budget)?;
    let wraps = subpath.closed && pattern.on_arc(0.0) && pattern.state_left_arc(total);
    if wraps && ranges.len() == 1 && ranges[0] == (0.0, total) {
        cut.subpaths.push(map_subpath(subpath, map));
        return Ok(());
    }
    let joined =
        wraps && ranges.len() >= 2 && ranges[0].0 == 0.0 && ranges[ranges.len() - 1].1 == total;
    let last = ranges.len();
    for (i, &(s0, s1)) in ranges.iter().enumerate() {
        if joined && (i == 0 || i + 1 == last) {
            continue;
        }
        let mut pieces = Vec::new();
        slice(&subpath.pieces, &cumulative, s0, s1, &mut pieces);
        cut.subpaths.extend(open_subpath(pieces, map));
    }
    if joined {
        let mut pieces = Vec::new();
        let (tail, head) = (ranges[last - 1], ranges[0]);
        slice(&subpath.pieces, &cumulative, tail.0, tail.1, &mut pieces);
        slice(&subpath.pieces, &cumulative, head.0, head.1, &mut pieces);
        cut.subpaths.extend(open_subpath(pieces, map));
    }
    if style.cap != LineCap::Butt {
        for s in dot_arcs(pattern, total, subpath.closed, budget)? {
            push_dot(subpath, &cumulative, s, r, style.cap, map, &mut cut.dots);
        }
    }
    Ok(())
}

/// Guion de longitud cero en el arco `s`: un círculo, o un cuadrado orientado
/// por la dirección del tramo (que, en un vértice, es el saliente).
fn push_dot(
    subpath: &RawSubpath,
    cumulative: &[f64],
    s: f64,
    r: f64,
    cap: LineCap,
    map: &Matrix,
    out: &mut Vec<Primitive>,
) {
    let index = cumulative
        .partition_point(|&c| c <= s)
        .saturating_sub(1)
        .min(subpath.pieces.len() - 1);
    let piece = &subpath.pieces[index];
    let t = ((s - cumulative[index]) / piece.len).clamp(0.0, 1.0);
    let center = map.apply(Point::new(
        piece.a.x + (piece.b.x - piece.a.x) * t,
        piece.a.y + (piece.b.y - piece.a.y) * t,
    ));
    match cap {
        LineCap::Round => out.push(Primitive::Circle { center, radius: r }),
        LineCap::Square => {
            if let Some(dir) = unit(map.apply_vector(piece.dir)) {
                add_cap(out, center, dir, r, LineCap::Square);
                add_cap(out, center, Point::new(-dir.x, -dir.y), r, LineCap::Square);
            }
        }
        LineCap::Butt => {}
    }
}
