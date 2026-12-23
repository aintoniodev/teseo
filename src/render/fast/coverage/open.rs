//! Filas que siguen abiertas a la derecha.
//!
//! El recorte descarta las aristas que quedan más allá del borde derecho. Si a
//! alguna altura de la fila las que quedan no suman cero vueltas, el relleno
//! llega hasta el borde, más allá de la última arista.

/// `spans` son los `(ya, yb, dir)` de las aristas de una fila.
pub(super) fn right_open(
    events: &mut Vec<(f64, i32)>,
    spans: impl Iterator<Item = (f64, f64, i32)>,
) -> bool {
    events.clear();
    for (ya, yb, dir) in spans {
        events.push((ya, dir));
        events.push((yb, -dir));
    }
    events.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut winding = 0;
    for pair in events.windows(2) {
        winding += pair[0].1;
        // Un hueco menor que esto es redondeo entre tramos seguidos.
        if winding != 0 && pair[1].0 - pair[0].0 > 1e-6 {
            return true;
        }
    }
    false
}
