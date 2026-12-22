//! Las piezas de una celda y cómo encontrar las que toca un rectángulo sin
//! mirarlas todas.

use super::model::{Cell, Slot};

/// Rectángulo `[x0, y0, x1, y1]` de una celda con un solo contenido.
#[derive(Clone, Copy)]
pub(super) struct Piece {
    pub rect: [f64; 4],
    pub slot: Slot,
}

/// Junta las casillas iguales en filas seguidas y las filas seguidas iguales.
/// Da también, por casilla, la pieza que la cubre.
pub(super) fn pieces(xs: &[f64], ys: &[f64], slots: &[Slot]) -> (Vec<Piece>, Vec<u32>) {
    let nx = xs.len() - 1;
    let mut out: Vec<Piece> = Vec::new();
    let mut owner: Vec<u32> = Vec::with_capacity(slots.len());
    for (iy, row) in slots.chunks(nx).enumerate() {
        let mut ix = 0;
        while ix < nx {
            let slot = row[ix];
            let end = ix + row[ix..].iter().take_while(|s| **s == slot).count();
            let rect = [xs[ix], ys[iy], xs[end], ys[iy + 1]];
            // La única pieza que puede seguir hacia abajo es la de encima.
            let above = (iy > 0).then(|| owner[(iy - 1) * nx + ix]).filter(|&k| {
                let p = &out[k as usize];
                p.slot == slot && p.rect[0] == rect[0] && p.rect[2] == rect[2]
            });
            let index = match above {
                Some(k) => {
                    out[k as usize].rect[3] = rect[3];
                    k
                }
                None => {
                    out.push(Piece { rect, slot });
                    (out.len() - 1) as u32
                }
            };
            owner.resize(owner.len() + end - ix, index);
            ix = end;
        }
    }
    (out, owner)
}

/// Hasta estas piezas, una celda se recorre entera.
const SCANNED: usize = 256;

impl Cell {
    /// Añade a `out`, en orden y sin repetir, las piezas de las casillas que
    /// toca la caja `[x0, y0, x1, y1]`. `false`, sin añadir nada, si sale más a
    /// cuenta mirar todas las piezas.
    pub(super) fn near(&self, [x0, y0, x1, y1]: [f64; 4], out: &mut Vec<u32>) -> bool {
        let count = self.pieces.len();
        if count <= SCANNED {
            return false;
        }
        let columns = self.axis_x.index(x0)..=self.axis_x.index(x1);
        let rows = self.axis_y.index(y0)..=self.axis_y.index(y1);
        if columns.clone().count() * rows.clone().count() > count / 16 {
            return false;
        }
        let nx = self.xs.len() - 1;
        let start = out.len();
        for iy in rows {
            out.extend(columns.clone().map(|ix| self.owner[iy * nx + ix]));
        }
        out[start..].sort_unstable();
        let mut end = start;
        for k in start..out.len() {
            if end == start || out[end - 1] != out[k] {
                out[end] = out[k];
                end += 1;
            }
        }
        out.truncate(end);
        true
    }
}
