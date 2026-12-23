use super::BitReducer;
use crate::content::image_budget::AreaReducer;

/// Byte a byte, lo mismo que reducir las muestras expandidas.
#[test]
fn counts_the_same_as_averaging_bytes() {
    let mut seed = 1u32;
    for (source, target, levels) in [
        ((640, 480), (123, 77), (0, 255)),
        ((1001, 7), (1001, 7), (255, 0)),
        ((5000, 33), (7, 33), (10, 200)),
        ((97, 300), (96, 1), (0, 255)),
    ] {
        let row_bytes = (source.0 as usize).div_ceil(8);
        let mut bits = BitReducer::new(source, target, levels, 1);
        let mut bytes = AreaReducer::new(source, target, 1);
        for _ in 0..source.1 {
            let packed: Vec<u8> = (0..row_bytes)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (seed >> 16) as u8
                })
                .collect();
            let line: Vec<u8> = (0..source.0 as usize)
                .map(|x| match packed[x / 8] & (0x80 >> (x % 8)) {
                    0 => levels.0,
                    _ => levels.1,
                })
                .collect();
            bits.push(&packed);
            bytes.push(&line);
        }
        assert_eq!(bits.finish(), bytes.finish(), "{source:?} {target:?}");
    }
}
