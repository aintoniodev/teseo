//! La región de refinamiento (6.3): un mapa decodificado mirando a otro.

use super::bitmap::{Bitmap, Budget};
use super::mq::{Context, Mq};
use crate::error::Error;

/// Contextos que necesita el refinamiento.
pub(super) const CONTEXTS: usize = 1 << 13;

#[derive(Debug, Clone, Copy)]
pub(super) struct Params {
    pub width: u64,
    pub height: u64,
    pub template: u8,
    pub typical: bool,
    /// Los dos adaptativos de la plantilla 0: en el mapa nuevo y en el de
    /// referencia.
    pub adaptive: [(i16, i16); 2],
    /// Desplazamiento de la referencia respecto al mapa nuevo.
    pub dx: i64,
    pub dy: i64,
}

pub(super) fn decode(
    mq: &mut Mq<'_>,
    contexts: &mut [Context],
    reference: &Bitmap,
    params: &Params,
    budget: &mut Budget,
) -> Result<Bitmap, Error> {
    let mut out = Bitmap::new(params.width, params.height, 0, budget)?;
    // Cada píxel mira trece: cuesta varias veces lo que uno genérico.
    budget.spend(3 * out.data.len() as u64)?;
    // El pseudocontexto es el que solo tiene el píxel central de la referencia.
    let pseudo = if params.template == 0 { 1 << 4 } else { 1 << 3 };
    let mut typical = 0;
    for y in 0..out.height as i64 {
        if params.typical {
            typical ^= mq.bit(&mut contexts[pseudo]);
        }
        for x in 0..out.width as i64 {
            let (rx, ry) = (x - params.dx, y - params.dy);
            let bit = match (typical != 0).then(|| uniform(reference, rx, ry)).flatten() {
                Some(value) => value,
                None => {
                    let context = if params.template == 0 {
                        context0(&out, reference, (x, y), (rx, ry), params)
                    } else {
                        context1(&out, reference, (x, y), (rx, ry))
                    };
                    mq.bit(&mut contexts[context])
                }
            };
            out.data[y as usize * out.width + x as usize] = bit;
        }
    }
    Ok(out)
}

/// El valor común de los 3×3 píxeles de la referencia, si lo hay.
fn uniform(reference: &Bitmap, x: i64, y: i64) -> Option<u8> {
    let first = reference.get(x, y);
    let same = (-1..=1).all(|dy| (-1..=1).all(|dx| reference.get(x + dx, y + dy) == first));
    same.then_some(first)
}

fn gather(map: &Bitmap, (x, y): (i64, i64), at: &[(i64, i64)]) -> usize {
    at.iter().fold(0, |bits, &(dx, dy)| {
        (bits << 1) | usize::from(map.get(x + dx, y + dy))
    })
}

fn context0(
    out: &Bitmap,
    reference: &Bitmap,
    here: (i64, i64),
    there: (i64, i64),
    params: &Params,
) -> usize {
    let [a, b] = params.adaptive.map(|(x, y)| (i64::from(x), i64::from(y)));
    let new = gather(out, here, &[a, (0, -1), (1, -1), (-1, 0)]);
    let old = gather(
        reference,
        there,
        &[b, (0, -1), (1, -1), (-1, 0), (0, 0), (1, 0)],
    );
    let below = gather(reference, there, &[(-1, 1), (0, 1), (1, 1)]);
    (new << 9) | (old << 3) | below
}

fn context1(out: &Bitmap, reference: &Bitmap, here: (i64, i64), there: (i64, i64)) -> usize {
    let new = gather(out, here, &[(-1, -1), (0, -1), (1, -1), (-1, 0)]);
    let old = gather(reference, there, &[(0, -1), (-1, 0), (0, 0), (1, 0)]);
    let below = gather(reference, there, &[(0, 1), (1, 1)]);
    (new << 6) | (old << 2) | below
}
