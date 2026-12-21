//! SHA-256, SHA-384 y SHA-512 (FIPS 180-4), los resúmenes de las
//! revisiones 5 y 6. Las constantes son las partes fraccionarias de las
//! raíces de los primeros primos.

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

const K512: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

const H256: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const H512: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

const H384: [u64; 8] = [
    0xcbbb9d5dc1059ed8,
    0x629a292a367cd507,
    0x9159015a3070dd17,
    0x152fecd8f70e5939,
    0x67332667ffc00b31,
    0x8eb44a8768581511,
    0xdb0c2e0d64f98fa7,
    0x47b5481dbefa4fa4,
];

/// Las dos familias solo difieren en el tamaño de palabra y en los giros.
macro_rules! sha2 {
    ($name:ident, $word:ty, $block:literal, $k:ident, $big0:expr, $big1:expr, $small0:expr, $small1:expr) => {
        fn $name(mut state: [$word; 8], data: &[u8]) -> [$word; 8] {
            const SIZE: usize = size_of::<$word>();
            // Mensaje, un bit a uno, ceros y la longitud en bits en dos palabras.
            let blocks = (data.len() + 2 * SIZE + 1).div_ceil($block);
            let whole = data.len() / $block;
            let mut tail = [0u8; 2 * $block];
            let rest = &data[whole * $block..];
            tail[..rest.len()].copy_from_slice(rest);
            tail[rest.len()] = 0x80;
            let end = (blocks - whole) * $block;
            let bits = (data.len() as u128) * 8;
            tail[end - 2 * SIZE..end].copy_from_slice(&bits.to_be_bytes()[16 - 2 * SIZE..]);
            let all = data[..whole * $block].chunks_exact($block);
            for block in all.chain(tail[..end].chunks_exact($block)) {
                let mut w = [0; $k.len()];
                for (word, bytes) in w.iter_mut().zip(block.as_chunks::<SIZE>().0) {
                    *word = <$word>::from_be_bytes(*bytes);
                }
                for i in 16..$k.len() {
                    let (x, y) = (w[i - 15], w[i - 2]);
                    w[i] = w[i - 16]
                        .wrapping_add($small0(x))
                        .wrapping_add(w[i - 7])
                        .wrapping_add($small1(y));
                }
                let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
                for (&k, &word) in $k.iter().zip(&w) {
                    let t1 = h
                        .wrapping_add($big1(e))
                        .wrapping_add((e & f) ^ (!e & g))
                        .wrapping_add(k)
                        .wrapping_add(word);
                    let t2 = $big0(a).wrapping_add((a & b) ^ (a & c) ^ (b & c));
                    (h, g, f, e) = (g, f, e, d.wrapping_add(t1));
                    (d, c, b, a) = (c, b, a, t1.wrapping_add(t2));
                }
                for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
                    *slot = slot.wrapping_add(value);
                }
            }
            state
        }
    };
}

sha2!(
    run256,
    u32,
    64,
    K256,
    |a: u32| a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22),
    |e: u32| e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25),
    |x: u32| x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3),
    |y: u32| y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10)
);
sha2!(
    run512,
    u64,
    128,
    K512,
    |a: u64| a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39),
    |e: u64| e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41),
    |x: u64| x.rotate_right(1) ^ x.rotate_right(8) ^ (x >> 7),
    |y: u64| y.rotate_right(19) ^ y.rotate_right(61) ^ (y >> 6)
);

pub(super) fn sha256(data: &[u8]) -> Vec<u8> {
    run256(H256, data)
        .iter()
        .flat_map(|w| w.to_be_bytes())
        .collect()
}

pub(super) fn sha384(data: &[u8]) -> Vec<u8> {
    let words = run512(H384, data);
    words[..6].iter().flat_map(|w| w.to_be_bytes()).collect()
}

pub(super) fn sha512(data: &[u8]) -> Vec<u8> {
    run512(H512, data)
        .iter()
        .flat_map(|w| w.to_be_bytes())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{sha256, sha384, sha512};
    use crate::crypt::tests::hex;

    /// Los ejemplos de FIPS 180-4: «abc» y los mensajes de dos bloques.
    #[test]
    fn fips_180_vectors() {
        assert_eq!(
            sha256(b"abc"),
            hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(
            sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            hex("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1")
        );
        assert_eq!(
            sha384(b"abc"),
            hex(
                "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
            )
        );
        assert_eq!(
            sha384(b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"),
            hex("09330c33f71147e83d192fc782cd1b4753111b173b3b05d22fa08086e3b0f712fcc7c71a557e2db966c3e9fa91746039")
        );
        assert_eq!(
            sha512(b"abc"),
            hex(
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
            )
        );
        assert_eq!(
            sha512(b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"),
            hex("8e959b75dae313da8cf4f72814fc143f8f7779c6eb9f7fa17299aeadb6889018501d289e4900f7e4331b99dec4b5433ac7d329eeb6dd26545e96e55b874be909")
        );
    }
}
