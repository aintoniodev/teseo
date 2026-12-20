//! IDCT de 8x8 (T.81 §A.3.3) en coma flotante, por filas y columnas.

use std::sync::LazyLock;

/// `BASIS[x][u] = C(u) / 2 * cos((2x + 1) u π / 16)`.
static BASIS: LazyLock<[[f32; 8]; 8]> = LazyLock::new(|| {
    std::array::from_fn(|x| {
        std::array::from_fn(|u| {
            let scale = if u == 0 {
                0.5 / std::f64::consts::SQRT_2
            } else {
                0.5
            };
            let angle = ((2 * x + 1) * u) as f64 * std::f64::consts::PI / 16.0;
            (scale * angle.cos()) as f32
        })
    })
});

/// Muestra de 8 bits: deshace el desplazamiento de nivel, redondea y satura.
fn sample(value: f32) -> u8 {
    (value + 128.5).floor() as u8
}

pub(super) fn transform(block: &[i32; 64]) -> [u8; 64] {
    // Un bloque solo con DC es liso y sale exacto: DC / 8.
    if block[1..].iter().all(|&c| c == 0) {
        return [sample(block[0] as f32 / 8.0); 64];
    }
    let basis = &*BASIS;
    let mut columns = [[0.0f32; 8]; 8];
    for (u, column) in columns.iter_mut().enumerate() {
        for (y, slot) in column.iter_mut().enumerate() {
            *slot = (0..8).map(|v| basis[y][v] * block[v * 8 + u] as f32).sum();
        }
    }
    std::array::from_fn(|i| {
        let (y, x) = (i / 8, i % 8);
        sample((0..8).map(|u| basis[x][u] * columns[u][y]).sum())
    })
}
