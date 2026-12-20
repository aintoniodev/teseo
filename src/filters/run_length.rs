//! `RunLengthDecode` (ISO 32000-1, 7.4.5).

/// Un byte `n` < 128 copia los `n + 1` siguientes; `n` > 128 repite el
/// siguiente `257 - n` veces; 128 cierra. Un flujo cortado da lo que haya.
pub(super) fn decode(input: &[u8], limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = input;
    while let Some((&n, tail)) = rest.split_first() {
        rest = tail;
        match n {
            0..=127 => {
                let len = (usize::from(n) + 1).min(rest.len());
                out.extend_from_slice(&rest[..len]);
                rest = &rest[len..];
            }
            128 => break,
            129..=255 => {
                let Some((&b, tail)) = rest.split_first() else {
                    break;
                };
                rest = tail;
                out.resize(out.len() + 257 - usize::from(n), b);
            }
        }
        if out.len() > limit {
            break;
        }
    }
    out
}
