use super::decode;

fn unhex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| {
            let digit = |b: u8| (b as char).to_digit(16).unwrap() as u8;
            digit(pair[0]) * 16 + digit(pair[1])
        })
        .collect()
}

/// Comprimidos con la herramienta `brotli -q 11`.
const SENTENCE: &str = "The quick brown fox is not here. However, the information about the government \
     and the development of the international community was considered.";
const SENTENCE_PACKED: &str = "1f9000d09c0976ac93c92c1313afa9cadee6b4195a9a9b0691a3c393202e65e0900387a02dd1c81e\
     b8051b708cc9f240f376518826f4a0b58bba82ede01c17e454b7032109";
const REPEATED_PACKED: &str = "1f0707f825c3c4c6c2b320e0570d";

fn repeated() -> Vec<u8> {
    b"abc".repeat(600)
}

#[test]
fn decodes_dictionary_words_and_overlapping_copies() {
    let text = decode(&unhex(SENTENCE_PACKED), 1 << 20).unwrap();
    assert_eq!(text, SENTENCE.as_bytes());
    assert_eq!(
        decode(&unhex(REPEATED_PACKED), 1 << 20).unwrap(),
        repeated()
    );
    assert_eq!(decode(&[0x3f], 10).unwrap(), b"");
}

#[test]
fn stops_one_byte_past_the_limit() {
    let out = decode(&unhex(REPEATED_PACKED), 100).unwrap();
    assert_eq!(out, repeated()[..101]);
}

#[test]
fn keeps_what_a_cut_stream_gave_and_rejects_nothing_at_all() {
    let packed = unhex(SENTENCE_PACKED);
    let cut = decode(&packed[..packed.len() / 2], 1 << 20).unwrap();
    assert!(!cut.is_empty() && SENTENCE.as_bytes().starts_with(&cut));
    assert!(decode(&[], 10).is_err());
    assert!(decode(&[0x1f], 10).is_err());
}

#[test]
fn noise_never_panics() {
    let mut state = 7u32;
    for round in 0..3000 {
        let noise: Vec<u8> = (0..round % 97)
            .map(|_| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (state >> 16) as u8
            })
            .collect();
        drop(decode(&noise, 4096));
        let mut broken = unhex(SENTENCE_PACKED);
        let at = state as usize % broken.len();
        broken[at] ^= (state >> 8) as u8;
        drop(decode(&broken, 4096));
    }
}
