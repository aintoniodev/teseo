//! AES (FIPS 197) con claves de 128 y 256 bits, y el modo CBC (SP 800-38A).
//!
//! Con tablas de 32 bits, calculadas al compilar: descifrar una imagen de
//! cientos de megas byte a byte sería inaceptable.

const fn xtime(a: u8) -> u8 {
    (a << 1) ^ (if a & 0x80 != 0 { 0x1b } else { 0 })
}

const fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0;
    while b != 0 {
        if b & 1 != 0 {
            product ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    product
}

/// Caja S: inverso en GF(2⁸) seguido de la transformación afín (5.1.1).
const SBOX: [u8; 256] = {
    let mut out = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        // `p` recorre las potencias de 3 y `q` sus inversos.
        p ^= xtime(p);
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        out[p as usize] =
            q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        if p == 1 {
            break;
        }
    }
    out[0] = 0x63;
    out
};

const INV_SBOX: [u8; 256] = {
    let mut out = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        out[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    out
};

/// Columna que aporta cada byte tras sustituir y mezclar.
const fn table(sbox: &[u8; 256], factors: [u8; 4]) -> [u32; 256] {
    let mut out = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let s = sbox[i];
        out[i] = u32::from_be_bytes([
            mul(s, factors[0]),
            mul(s, factors[1]),
            mul(s, factors[2]),
            mul(s, factors[3]),
        ]);
        i += 1;
    }
    out
}

const ENC: [u32; 256] = table(&SBOX, [2, 1, 1, 3]);
const DEC: [u32; 256] = table(&INV_SBOX, [14, 9, 13, 11]);

fn substitute(word: u32, sbox: &[u8; 256]) -> u32 {
    u32::from_be_bytes(word.to_be_bytes().map(|b| sbox[usize::from(b)]))
}

/// InvMixColumns de una palabra de clave: `DEC` ya deshace la caja S.
fn inv_mix(word: u32) -> u32 {
    let [a, b, c, d] = word
        .to_be_bytes()
        .map(|b| DEC[usize::from(SBOX[usize::from(b)])]);
    a ^ b.rotate_right(8) ^ c.rotate_right(16) ^ d.rotate_right(24)
}

/// Clave expandida para un sentido.
pub(super) struct Aes {
    keys: [[u32; 4]; 15],
    rounds: usize,
}

impl Aes {
    /// Expansión de una clave de 16 o 32 bytes para cifrar (5.2).
    pub(super) fn encryptor(key: &[u8]) -> Self {
        let nk = if key.len() >= 32 { 8 } else { 4 };
        let rounds = nk + 6;
        let mut words = [0u32; 60];
        for (word, bytes) in words.iter_mut().zip(key.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        let mut rcon = 1u8;
        for i in nk..4 * (rounds + 1) {
            let mut t = words[i - 1];
            if i % nk == 0 {
                t = substitute(t.rotate_left(8), &SBOX) ^ (u32::from(rcon) << 24);
                rcon = xtime(rcon);
            } else if nk == 8 && i % nk == 4 {
                t = substitute(t, &SBOX);
            }
            words[i] = words[i - nk] ^ t;
        }
        let mut keys = [[0u32; 4]; 15];
        for (round, chunk) in keys.iter_mut().zip(words.as_chunks::<4>().0) {
            *round = *chunk;
        }
        Self { keys, rounds }
    }

    /// Expansión para el cifrado inverso equivalente (5.3.5).
    pub(super) fn decryptor(key: &[u8]) -> Self {
        let mut out = Self::encryptor(key);
        out.keys[..=out.rounds].reverse();
        for round in &mut out.keys[1..out.rounds] {
            *round = round.map(inv_mix);
        }
        out
    }

    fn encrypt_block(&self, block: &mut [u8; 16]) {
        self.rounds_over(block, &ENC, &SBOX, 1);
    }

    fn decrypt_block(&self, block: &mut [u8; 16]) {
        self.rounds_over(block, &DEC, &INV_SBOX, 3);
    }

    /// Las rondas de un sentido: `step` es el desplazamiento de filas, 1 al
    /// cifrar y 3 (es decir, −1) al descifrar.
    #[inline]
    fn rounds_over(&self, block: &mut [u8; 16], t: &[u32; 256], sbox: &[u8; 256], step: usize) {
        let mut state = [0u32; 4];
        for (i, bytes) in block.as_chunks::<4>().0.iter().enumerate() {
            state[i] = u32::from_be_bytes(*bytes) ^ self.keys[0][i];
        }
        let byte = |word: u32, row: u32| ((word >> (24 - 8 * row)) & 0xff) as usize;
        for key in &self.keys[1..self.rounds] {
            state = std::array::from_fn(|c| {
                t[byte(state[c], 0)]
                    ^ t[byte(state[(c + step) % 4], 1)].rotate_right(8)
                    ^ t[byte(state[(c + 2) % 4], 2)].rotate_right(16)
                    ^ t[byte(state[(c + 3 * step) % 4], 3)].rotate_right(24)
                    ^ key[c]
            });
        }
        for (c, out) in block.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let word = u32::from_be_bytes([
                sbox[byte(state[c], 0)],
                sbox[byte(state[(c + step) % 4], 1)],
                sbox[byte(state[(c + 2) % 4], 2)],
                sbox[byte(state[(c + 3 * step) % 4], 3)],
            ]);
            *out = (word ^ self.keys[self.rounds][c]).to_be_bytes();
        }
    }

    /// Cifra en CBC, en su sitio, los bloques enteros de `data`.
    pub(super) fn cbc_encrypt(&self, iv: &[u8; 16], data: &mut [u8]) {
        let mut previous = *iv;
        for block in data.as_chunks_mut::<16>().0 {
            for (b, p) in block.iter_mut().zip(previous) {
                *b ^= p;
            }
            self.encrypt_block(block);
            previous = *block;
        }
    }

    /// Descifra en CBC, en su sitio, los bloques enteros de `data`. Necesita
    /// una clave de `decryptor`.
    pub(super) fn cbc_decrypt(&self, iv: &[u8; 16], data: &mut [u8]) {
        let mut previous = *iv;
        for block in data.as_chunks_mut::<16>().0 {
            let cipher = *block;
            self.decrypt_block(block);
            for (b, p) in block.iter_mut().zip(previous) {
                *b ^= p;
            }
            previous = cipher;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Aes;
    use crate::crypt::tests::hex;

    fn iv(text: &str) -> [u8; 16] {
        hex(text).try_into().unwrap()
    }

    /// Apéndice C de FIPS 197: un bloque con IV nulo es el cifrado puro.
    #[test]
    fn fips_197_vectors() {
        let plain = hex("00112233445566778899aabbccddeeff");
        for (key, cipher) in [
            (
                "000102030405060708090a0b0c0d0e0f",
                "69c4e0d86a7b0430d8cdb78070b4c55a",
            ),
            (
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                "8ea2b7ca516745bfeafc49904b496089",
            ),
        ] {
            let mut data = plain.clone();
            Aes::encryptor(&hex(key)).cbc_encrypt(&[0; 16], &mut data);
            assert_eq!(data, hex(cipher));
            Aes::decryptor(&hex(key)).cbc_decrypt(&[0; 16], &mut data);
            assert_eq!(data, plain);
        }
    }

    /// F.2.1/F.2.2 y F.2.5/F.2.6 de SP 800-38A: el encadenado CBC.
    #[test]
    fn sp_800_38a_cbc_vectors() {
        let plain = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let start = iv("000102030405060708090a0b0c0d0e0f");
        for (key, cipher) in [
            (
                "2b7e151628aed2a6abf7158809cf4f3c",
                "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2",
            ),
            (
                "603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4",
                "f58c4c04d6e5f1ba779eabfb5f7bfbd69cfc4e967edb808d679f777bc6702c7d",
            ),
        ] {
            let mut data = plain.clone();
            Aes::encryptor(&hex(key)).cbc_encrypt(&start, &mut data);
            assert_eq!(data, hex(cipher));
            Aes::decryptor(&hex(key)).cbc_decrypt(&start, &mut data);
            assert_eq!(data, plain);
        }
    }
}
