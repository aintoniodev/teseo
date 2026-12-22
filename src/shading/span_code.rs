//! Codificación de un tramo de vértices empaquetados, por canales y sin saltos
//! por vértice para que el compilador la vectorice.

use super::PACKED_VERTEX_BYTES;

/// Vértices de un tramo con sus dos extremos.
const POINTS: usize = 9;
/// Vértices que siguen al primero: los interiores y el extremo final.
const LANES: usize = POINTS - 1;
/// Por canal: desplazamiento del residuo, posición en la palabra y cuántos
/// valores caben.
const FIELDS: [(i32, u32, i32); 5] = [(16, 0, 32), (16, 5, 32), (2, 10, 4), (2, 12, 4), (2, 14, 4)];

/// Residuos de los vértices interiores respecto de la recta entre extremos y
/// caja cruda `[x mínima, y mínima, x máxima, y máxima]` del tramo entero.
/// Los residuos son `None` si alguno no cabe.
#[inline(always)]
pub(super) fn encode_span(
    src: &[u8; POINTS * PACKED_VERTEX_BYTES],
) -> (Option<[u16; LANES - 1]>, [u16; 4]) {
    let mut channels = [[0i32; POINTS]; 5];
    for (j, v) in src.as_chunks::<PACKED_VERTEX_BYTES>().0.iter().enumerate() {
        channels[0][j] = i32::from(u16::from_be_bytes([v[0], v[1]]));
        channels[1][j] = i32::from(u16::from_be_bytes([v[2], v[3]]));
        channels[2][j] = i32::from(v[4]);
        channels[3][j] = i32::from(v[5]);
        channels[4][j] = i32::from(v[6]);
    }
    let [x, y, ..] = &channels;
    let extent = [
        x.iter().fold(i32::MAX, |m, &v| m.min(v)),
        y.iter().fold(i32::MAX, |m, &v| m.min(v)),
        x.iter().fold(0, |m, &v| m.max(v)),
        y.iter().fold(0, |m, &v| m.max(v)),
    ]
    .map(|v| v as u16);
    let mut words = [0i32; LANES];
    let mut excess = 0i32;
    for (channel, (offset, shift, limit)) in channels.iter().zip(FIELDS) {
        let first = channel[0];
        let delta = channel[LANES] - first;
        for (k, word) in words.iter_mut().enumerate() {
            let line = first + (((k as i32 + 1) * delta) >> 3);
            let residual = channel[k + 1] - line + offset;
            excess |= residual & !(limit - 1);
            *word |= residual << shift;
        }
    }
    let residuals = (excess == 0).then(|| std::array::from_fn(|k| words[k] as u16));
    (residuals, extent)
}
