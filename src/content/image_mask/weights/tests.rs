use super::Weights;
use crate::content::image_budget::AreaReducer;

/// Cuánto de la celda `out` de `to` cubre el píxel `at` de `from`.
fn overlap(at: usize, from: usize, out: usize, to: usize) -> u64 {
    let low = (at * to).max(out * from);
    let high = ((at + 1) * to).min((out + 1) * from);
    high.saturating_sub(low) as u64
}

#[test]
fn weighted_reduction_matches_the_direct_average() {
    for (size, target) in [((37, 23), (11, 7)), ((16, 16), (16, 3)), ((50, 4), (1, 4))] {
        let samples: Vec<u8> = (0..size.0 * size.1 * 3)
            .map(|i| (i * 89 % 251) as u8)
            .collect();
        // Uno de cada tres píxeles no se ve, y una columna entera tampoco.
        let alpha: Vec<u8> = (0..size.0 * size.1)
            .map(|i| {
                if i % 3 == 0 || i % size.0 < 5 {
                    0
                } else {
                    (i * 41 % 256) as u8
                }
            })
            .collect();
        let side = |(a, b): (usize, usize)| (a as u32, b as u32);
        let mut weights = Weights::new(side(size)).unwrap();
        alpha.chunks(size.0).for_each(|row| weights.push(row));
        let mut reducer = AreaReducer::new(side(size), side(target), 3).weighted(Some(weights));
        samples.chunks(size.0 * 3).for_each(|row| reducer.push(row));
        let mut expected = Vec::new();
        for (v, u) in (0..target.1).flat_map(|v| (0..target.0).map(move |u| (v, u))) {
            let (mut weight, mut weighted, mut plain) = (0, [0u64; 3], [0u64; 3]);
            for (y, x) in (0..size.1).flat_map(|y| (0..size.0).map(move |x| (y, x))) {
                let area = overlap(x, size.0, u, target.0) * overlap(y, size.1, v, target.1);
                let a = alpha[y * size.0 + x];
                let w = if a == 0 {
                    0
                } else {
                    u64::from((a >> 4).max(1))
                };
                weight += area * w;
                for c in 0..3 {
                    let value = u64::from(samples[(y * size.0 + x) * 3 + c]);
                    weighted[c] += area * w * value;
                    plain[c] += area * value;
                }
            }
            let area = (size.0 * size.1) as u64;
            expected.extend((0..3).map(|c| match weight {
                0 => ((plain[c] + area / 2) / area) as u8,
                _ => ((weighted[c] + weight / 2) / weight) as u8,
            }));
        }
        assert_eq!(reducer.finish()[..], expected[..], "{size:?} a {target:?}");
    }
}
