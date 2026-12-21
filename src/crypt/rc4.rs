//! RC4, el cifrado de flujo de las revisiones 2 a 4.

/// Cifra o descifra `data` en su sitio: es la misma operación. La clave no
/// puede estar vacía.
pub(super) fn apply(key: &[u8], data: &mut [u8]) {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, usize::from(j));
    }
    let (mut i, mut j) = (0u8, 0u8);
    for byte in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[usize::from(i)]);
        s.swap(usize::from(i), usize::from(j));
        *byte ^= s[usize::from(s[usize::from(i)].wrapping_add(s[usize::from(j)]))];
    }
}

#[cfg(test)]
mod tests {
    use crate::crypt::tests::hex;

    /// Los tres ejemplos clásicos y el primer bloque de la RFC 6229 (40 bits).
    #[test]
    fn known_vectors() {
        for (key, plain, cipher) in [
            ("Key", "Plaintext", "bbf316e8d940af0ad3"),
            ("Wiki", "pedia", "1021bf0420"),
            ("Secret", "Attack at dawn", "45a01f645fc35b383552544b9bf5"),
        ] {
            let mut data = plain.as_bytes().to_vec();
            super::apply(key.as_bytes(), &mut data);
            assert_eq!(data, hex(cipher), "{key}");
        }
        let mut stream = [0u8; 16];
        super::apply(&[1, 2, 3, 4, 5], &mut stream);
        assert_eq!(stream.to_vec(), hex("b2396305f03dc027ccc3524a0a1118a8"));
    }
}
