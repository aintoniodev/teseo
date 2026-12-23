//! Rellenos sueltos: `x y w h re f` y `x y m … x y l h f` con pocos
//! vértices (ISO 32000, 8.5.2 y 8.5.3.3). Los rectángulos rectos en el
//! espacio de usuario se guardan como caja; el resto, como polígono.

use super::parse::{Kind, Parsed, Runs, is_delimiter, is_white, number, skip_white};
use super::quick;

/// Vértices de un polígono suelto.
pub(super) const MAX_VERTICES: usize = 8;

/// El operador `op` en `pos`; devuelve dónde sigue el texto.
#[inline(always)]
fn word(data: &[u8], pos: usize, op: &[u8]) -> Option<usize> {
    let end = pos + op.len();
    (data.get(pos..end)? == op && data.get(end).is_none_or(|&c| is_delimiter(c)))
        .then(|| skip_white(data, end))
}

/// El operador de relleno: si es par-impar y dónde sigue el texto.
#[inline(always)]
fn paint(data: &[u8], pos: usize) -> Option<(bool, usize)> {
    match data.get(pos)? {
        b'f' => word(data, pos, b"f")
            .map(|end| (false, end))
            .or_else(|| word(data, pos, b"f*").map(|end| (true, end))),
        b'F' => word(data, pos, b"F").map(|end| (false, end)),
        _ => None,
    }
}

/// La caja de cuatro vértices si forman un rectángulo de lados rectos.
pub(super) fn as_box(points: &[[f64; 2]]) -> Option<[f64; 4]> {
    let &[a, b, c, d] = points else {
        return None;
    };
    let upright = a[0] == b[0] && b[1] == c[1] && c[0] == d[0] && d[1] == a[1];
    let flat = a[1] == b[1] && b[0] == c[0] && c[1] == d[1] && d[0] == a[0];
    (upright || flat).then_some([a[0], a[1], c[0], c[1]])
}

/// Un relleno desde `pos` con el lector de números `num`, que deja atrás los
/// blancos que siguen. Lo apunta en `out` y devuelve dónde sigue el texto.
#[inline(always)]
fn shape(
    data: &[u8],
    pos: usize,
    out: &mut Parsed,
    runs: &mut Runs,
    num: impl Fn(&[u8], usize) -> Option<(f64, usize)>,
) -> Option<usize> {
    let (x, i) = num(data, pos)?;
    let (y, mut i) = num(data, i)?;
    if data.get(i) != Some(&b'm') {
        let (w, i) = num(data, i)?;
        let (h, i) = num(data, i)?;
        let (_, end) = paint(data, word(data, i, b"re")?)?;
        runs.switch(out, Kind::Box);
        out.boxes.push([x, y, x + w, y + h]);
        return Some(end);
    }
    i = word(data, i, b"m")?;
    let mut points = [[x, y]; MAX_VERTICES];
    let mut len = 1;
    while let Some((x, j)) = num(data, i) {
        let (y, j) = num(data, j)?;
        i = word(data, j, b"l")?;
        *points.get_mut(len)? = [x, y];
        len += 1;
    }
    if len < 3 {
        return None;
    }
    let (even_odd, end) = paint(data, word(data, i, b"h").unwrap_or(i))?;
    if let Some(found) = as_box(&points[..len]) {
        runs.switch(out, Kind::Box);
        out.boxes.push(found);
    } else {
        runs.switch(out, Kind::Polygon);
        out.vertices.extend_from_slice(&points[..len]);
        out.polygons.push((out.vertices.len(), even_odd));
    }
    Some(end)
}

/// Número seguido de blancos, con cualquier escritura.
fn spaced(data: &[u8], pos: usize) -> Option<(f64, usize)> {
    let (value, end) = number(data, pos)?;
    data.get(end)
        .is_some_and(|&c| is_white(c))
        .then(|| (value, skip_white(data, end)))
}

/// Un relleno suelto escrito con un blanco entre piezas.
#[inline(always)]
pub(super) fn quick_fill(
    data: &[u8],
    pos: usize,
    out: &mut Parsed,
    runs: &mut Runs,
) -> Option<usize> {
    shape(data, pos, out, runs, quick::value)
}

/// Un relleno suelto con cualquier escritura.
pub(super) fn any_fill(
    data: &[u8],
    pos: usize,
    out: &mut Parsed,
    runs: &mut Runs,
) -> Option<usize> {
    shape(data, pos, out, runs, spaced)
}

#[cfg(test)]
mod tests {
    use super::super::parse::{Item, Kind, parse};

    #[test]
    fn rectangles_and_polygons_are_read_in_any_spelling() {
        let text = b"1 2 3 4 re f 0 0 m 0 5 l 7 5 l 7 0 l h f\n+1. 1 m\n9 2 l 4 8. l f*";
        let parsed = parse(text).unwrap();
        assert_eq!(
            parsed.boxes,
            vec![[1.0, 2.0, 4.0, 6.0], [0.0, 0.0, 7.0, 5.0]]
        );
        assert_eq!(parsed.vertices, vec![[1.0, 1.0], [9.0, 2.0], [4.0, 8.0]]);
        assert_eq!(parsed.polygons, vec![(3, true)]);
        assert!(matches!(
            parsed.items[..],
            [Item::Run(Kind::Box, 0, 2), Item::Run(Kind::Polygon, 0, 1)]
        ));
    }

    #[test]
    fn a_path_that_is_not_a_loose_fill_is_left_to_the_operators() {
        for text in [&b"1 1 m 2 2 l h f"[..], b"0 0 m 1 0 l 1 1 l h S"] {
            let parsed = parse(text).unwrap();
            assert!(parsed.boxes.is_empty() && parsed.polygons.is_empty());
        }
    }
}
