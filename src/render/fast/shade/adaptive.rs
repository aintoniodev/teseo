//! Supermuestreo por píxel de un sombreado de función que varía deprisa.
//!
//! Que el color cambie mucho dentro de un píxel no obliga a tomar 100 muestras:
//! donde es casi lineal, la media de 4 × 4 ya es la del píxel. Solo se repiten
//! a `FULL_GRID` los píxeles con saltos o curvatura, que lo delatan con
//! segundas diferencias grandes.

use super::{BandWorker, ShadePaint};
use crate::error::Error;
use crate::render::fast::clip::ClipMask;
use crate::render::fast::coverage::Region;
use crate::render::fast::mask::MaskData;
use std::sync::Arc;

/// Lado de la rejilla de un píxel cuando el sombreado varía deprisa.
pub(super) const FULL_GRID: usize = 10;
/// Lado de la primera rejilla.
const FIRST_GRID: usize = 4;
/// Segunda diferencia por canal entre muestras vecinas que aún se da por
/// lineal: el error de la media queda muy por debajo de un nivel de 255.
const SMOOTH: f32 = 0.012;

/// Las `side`² muestras de un píxel, por filas, no curvan ni saltan.
fn is_smooth(samples: &[Option<[f32; 3]>], side: usize) -> bool {
    if side < 3 || samples.len() != side * side {
        return false;
    }
    // Las segundas diferencias crecen con el cuadrado de la separación.
    let limit = SMOOTH * (FIRST_GRID * FIRST_GRID) as f32 / (side * side) as f32;
    let bends = |a: usize, step: usize| match (samples[a], samples[a + step], samples[a + 2 * step])
    {
        (Some(a), Some(b), Some(c)) => (0..3).any(|ch| (a[ch] - 2.0 * b[ch] + c[ch]).abs() > limit),
        _ => true,
    };
    !(0..side).any(|line| {
        (0..side - 2).any(|i| bends(line * side + i, 1) || bends(i * side + line, side))
    })
}

/// El sondeo (`side`² muestras en algunos píxeles) ve lisos al menos la mitad:
/// adaptar sale a cuenta. Si no, la primera rejilla solo se sumaría.
pub(super) fn worthwhile(
    results: &[Option<[f32; 3]>],
    groups: &[(i32, i32, u32, u32)],
    side: usize,
) -> bool {
    let smooth = groups
        .iter()
        .filter(|&&(_, _, start, count)| {
            is_smooth(&results[start as usize..(start + count) as usize], side)
        })
        .count();
    smooth * 2 >= groups.len()
}

impl BandWorker<'_> {
    /// Como `paint_shade_rows` a `FULL_GRID`, gastando esas muestras solo en
    /// los píxeles que las piden.
    pub(super) fn paint_adaptive_rows(
        &mut self,
        paint: &ShadePaint,
        rows: Region,
        clip: &ClipMask,
        mask: Option<&Arc<MaskData>>,
    ) -> Result<(), Error> {
        self.collect_shade_points(paint, rows, FIRST_GRID);
        self.eval_shade_points(paint)?;
        let mut rough = Vec::new();
        let st = &mut *self.st;
        let results = &st.batch_results;
        st.batch_groups.retain(|&(col, row, start, count)| {
            let samples = &results[start as usize..(start + count) as usize];
            let smooth = is_smooth(samples, FIRST_GRID);
            if !smooth {
                rough.push((col, row));
            }
            smooth
        });
        self.composite_shade_groups(paint, FIRST_GRID, clip, mask);
        if rough.is_empty() {
            return Ok(());
        }
        self.st.batch_points.clear();
        self.st.batch_groups.clear();
        for (col, row) in rough {
            self.push_pixel_samples(paint, col, row, FULL_GRID);
        }
        self.eval_shade_points(paint)?;
        self.composite_shade_groups(paint, FULL_GRID, clip, mask);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(color: impl Fn(f32, f32) -> f32) -> Vec<Option<[f32; 3]>> {
        let at = |k: usize| (k as f32 + 0.5) / FIRST_GRID as f32;
        (0..FIRST_GRID * FIRST_GRID)
            .map(|k| Some([color(at(k % FIRST_GRID), at(k / FIRST_GRID)); 3]))
            .collect()
    }

    fn smooth(samples: &[Option<[f32; 3]>]) -> bool {
        is_smooth(samples, FIRST_GRID)
    }

    #[test]
    fn only_pixels_without_jumps_or_bends_skip_the_full_grid() {
        // Cambia mucho dentro del píxel, pero en línea recta.
        assert!(smooth(&pixel(|x, y| 0.5 * x + 0.4 * y)));
        assert!(!smooth(&pixel(|x, _| f32::from(u8::from(x > 0.5)))));
        assert!(!smooth(&pixel(|_, y| (7.0 * y).sin())));
        let mut cut = pixel(|_, _| 0.5);
        cut[5] = None;
        assert!(!smooth(&cut));
    }
}
