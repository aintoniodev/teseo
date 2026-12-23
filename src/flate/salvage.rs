//! Lo que se puede sacar de un flujo Flate dañado: los bytes anteriores al
//! fallo. Siempre en serie, para que el resultado no dependa de por qué camino
//! se llegó ni de cuántos hilos haya.

use super::{HUFFMAN_SLACK, InflateCore, parse_zlib_header};

/// Salida que se pide de golpe mientras se está lejos del fallo.
const STEP: usize = 32 << 10;

/// Descomprime pidiendo trozos grandes hasta `careful` y mínimos desde ahí,
/// porque el trozo en que falla se pierde. Para al pasar de `limit`.
fn decode(payload: &[u8], careful: usize, limit: usize) -> (Vec<u8>, bool) {
    let mut core = InflateCore::new(payload);
    let mut output = Vec::new();
    loop {
        let start = output.len();
        let step = careful.saturating_sub(start).min(STEP) + HUFFMAN_SLACK;
        if output.try_reserve(step).is_err() {
            return (output, false);
        }
        output.resize(start + step, 0);
        let Ok(chunk) = core.decode_chunk(&mut output, start) else {
            output.truncate(start);
            return (output, false);
        };
        output.truncate(chunk.end);
        if chunk.finished || chunk.end > limit || chunk.end == start {
            return (output, chunk.finished);
        }
    }
}

/// Si `input` tiene cabecera zlib y su primer bloque se puede empezar. No
/// descomprime nada.
pub(crate) fn starts_well(input: &[u8]) -> bool {
    let Ok(payload) = parse_zlib_header(input) else {
        return false;
    };
    match payload {
        [] => false,
        // Bloque almacenado: la longitud y su complemento.
        [head, a, b, c, d, ..] if head & 6 == 0 => [!*a, !*b] == [*c, *d],
        [head, ..] => head & 6 != 6,
    }
}

/// Lo que se entiende de `input`, hasta un byte más de `limit`. Vacío si no se
/// saca nada. El segundo valor dice si está entero: a veces solo falta o
/// falla la suma de comprobación.
pub(crate) fn salvage(input: &[u8], limit: usize) -> (Vec<u8>, bool) {
    let Ok(payload) = parse_zlib_header(input) else {
        return (Vec::new(), false);
    };
    let reached = decode(payload, usize::MAX, limit).0.len();
    decode(payload, reached, limit)
}

#[cfg(test)]
mod tests {
    use super::salvage;

    /// Un bloque almacenado y sin Adler-32.
    fn stored(data: &[u8]) -> Vec<u8> {
        let len = u16::try_from(data.len()).unwrap();
        let mut out = vec![0x78, 0x01, 1];
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn keeps_what_precedes_the_damage() {
        let data: Vec<u8> = (0..60_000u32).map(|i| (i % 251) as u8).collect();
        let whole = stored(&data);
        // Sin Adler-32 sale entero; truncado, casi todo lo que había.
        assert_eq!(salvage(&whole, usize::MAX), (data.clone(), true));
        let (cut, complete) = salvage(&whole[..whole.len() - 1000], usize::MAX);
        assert!(!complete);
        assert!(cut.len() > data.len() - 1700 && data.starts_with(&cut));
    }

    #[test]
    fn nothing_from_a_bad_header() {
        assert!(salvage(b"no es zlib", usize::MAX).0.is_empty());
    }

    #[test]
    fn stops_at_the_limit() {
        let whole = stored(&[7u8; 50_000]);
        assert!(salvage(&whole, 100).0.len() > 100);
    }
}
