//! `ASCIIHexDecode` y `ASCII85Decode` (ISO 32000-1, 7.4.2 y 7.4.3).

use crate::error::Error;

fn is_white(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

/// Pares hexadecimales hasta `>`; un dígito suelto al final vale por su par
/// con un cero.
pub(super) fn hex(input: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity((input.len() / 2).min(limit));
    let mut high = None;
    for &b in input {
        let digit = match b {
            b'>' => break,
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ if is_white(b) => continue,
            // Dañado: vale lo anterior.
            _ if !out.is_empty() => {
                super::note_partial();
                break;
            }
            _ => return Err(Error::Invalid("ASCIIHexDecode: dígito no válido".into())),
        };
        match high.take() {
            Some(h) => out.push((h << 4) | digit),
            None => high = Some(digit),
        }
        if out.len() > limit {
            return Ok(out);
        }
    }
    if let Some(h) = high {
        out.push(h << 4);
    }
    Ok(out)
}

/// Grupos de cinco cifras en base 85 hasta `~>`; `z` son cuatro ceros.
pub(super) fn base85(input: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let bad = |what: &str| Error::Invalid(format!("ASCII85Decode: {what}"));
    let start = input.iter().position(|&b| !is_white(b)).unwrap_or(0);
    // Algunos productores conservan el `<~` de PostScript.
    let input = &input[start..];
    let input = input.strip_prefix(b"<~").unwrap_or(input);
    let mut out = Vec::with_capacity((input.len() / 5 * 4).min(limit));
    let mut group = 0u64;
    let mut count = 0usize;
    for &b in input {
        match b {
            b'~' => break,
            b'z' if count == 0 => out.extend_from_slice(&[0; 4]),
            b'!'..=b'u' => {
                group = group * 85 + u64::from(b - b'!');
                count += 1;
                if count == 5 {
                    let word = u32::try_from(group).map_err(|_| bad("grupo fuera de rango"))?;
                    out.extend_from_slice(&word.to_be_bytes());
                    (group, count) = (0, 0);
                }
            }
            _ if is_white(b) => {}
            _ if !out.is_empty() => {
                super::note_partial();
                return Ok(out);
            }
            _ => return Err(bad("carácter no válido")),
        }
        if out.len() > limit {
            return Ok(out);
        }
    }
    if count == 1 {
        return Err(bad("grupo final de una cifra"));
    }
    if count > 1 {
        for _ in count..5 {
            group = group * 85 + 84;
        }
        let word = u32::try_from(group).map_err(|_| bad("grupo fuera de rango"))?;
        out.extend_from_slice(&word.to_be_bytes()[..count - 1]);
    }
    Ok(out)
}
