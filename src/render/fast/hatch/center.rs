//! Modelo de franja por centro de píxel, el de `ref_guiones` en
//! `medir/referencia.py` de pdf-arena (líneas 214 a 226).
//!
//! Cada píxel toma el tono de la franja que contiene su centro, la
//! proporción de guion de esa línea, y las familias se componen en el orden
//! en que se pintan: `im = im·(1 − d) + d·color`. No se suaviza entre franjas
//! vecinas. Es propio el recorrido por filas con un cursor por familia.

use super::{Family, Hatch};

/// Ancho mínimo, en píxeles, de una franja para muestrearla por su centro.
/// Con un ancho de un píxel o más, toda fila de píxeles tiene un centro dentro
/// de la franja; con menos, una franja desaparecería.
pub(super) const MIN_STRIP_WIDTH: f64 = 1.0;
/// Separación máxima entre franjas que se da por nula (rebaja del
/// reconocimiento: las franjas contiguas comparten el borde).
const CONTIGUOUS: f64 = 1e-9;

/// Indica si la trama se puede dibujar muestreando el centro de cada píxel.
///
/// Todas las líneas llevan guiones (los de periodo muy por debajo del píxel
/// ya los exige `parse_line`; un trazo continuo necesita su borde suavizado),
/// cada franja mide al menos un píxel de ancho y los huecos entre franjas son
/// nulos o también de un píxel como mínimo: lo más fino que eso, el centro del
/// píxel lo pasaría por alto.
pub(super) fn eligible(families: &[Family]) -> bool {
    !families.is_empty()
        && families.iter().all(|family| {
            family.g.is_some()
                && !family.strips.is_empty()
                && family.strips.iter().all(|strip| {
                    strip.dashed
                        && strip.hi - strip.lo >= MIN_STRIP_WIDTH
                        && strip.ink.is_finite()
                        && (0.0..=1.0).contains(&strip.ink)
                        && strip.color.iter().all(|c| c.is_finite())
                })
                && family.strips.windows(2).all(|pair| {
                    let gap = pair[1].lo - pair[0].hi;
                    gap <= CONTIGUOUS || gap >= MIN_STRIP_WIDTH
                })
        })
}

/// Una franja de una familia: sus bordes sobre la normal y su tinta.
#[derive(Clone, Copy)]
struct Band {
    lo: f64,
    hi: f64,
    ink: f32,
    color: [f32; 3],
}

struct Lane {
    nx: f64,
    ny: f64,
    bands: Vec<Band>,
}

/// Datos para dibujar filas por centro de píxel.
pub(super) struct Center {
    width: usize,
    lanes: Vec<Lane>,
}

impl Center {
    pub(super) fn new(hatch: &Hatch) -> Self {
        let lanes = hatch
            .families
            .iter()
            .map(|family| Lane {
                nx: family.normal.x,
                ny: family.normal.y,
                bands: family
                    .strips
                    .iter()
                    .map(|strip| Band {
                        lo: strip.lo,
                        hi: strip.hi,
                        ink: strip.ink as f32,
                        color: strip.color.map(|c| c as f32),
                    })
                    .collect(),
            })
            .collect();
        Center {
            width: hatch.width as usize,
            lanes,
        }
    }

    /// Dibuja la fila `row` en `out` (tres bytes por píxel).
    ///
    /// El tono de una familia solo cambia al cruzar el borde de una franja:
    /// cada tramo hasta el siguiente cruce de cualquier familia se pinta de un
    /// solo color.
    pub(super) fn render_row(&self, row: usize, out: &mut [u8]) {
        let pixels = out.as_chunks_mut::<3>().0;
        let width = self.width.min(pixels.len());
        let y = row as f64 + 0.5;
        let mut cursors = [Cursor::default(); super::MAX_FAMILIES];
        let cursors = &mut cursors[..self.lanes.len()];
        for (lane, cursor) in self.lanes.iter().zip(cursors.iter_mut()) {
            cursor.w0 = 0.5 * lane.nx + y * lane.ny;
            lane.settle(cursor, 0, width);
        }
        let mut from = 0;
        while from < width {
            let to = cursors
                .iter()
                .map(|c| c.next)
                .min()
                .map_or(width, |n| n.min(width));
            let mut color = [1.0f32; 3];
            for (lane, cursor) in self.lanes.iter().zip(cursors.iter()) {
                if let Some(band) = lane.bands.get(cursor.index).filter(|_| cursor.active) {
                    for (channel, base) in color.iter_mut().enumerate() {
                        *base = *base * (1.0 - band.ink) + band.ink * band.color[channel];
                    }
                }
            }
            pixels[from..to].fill(color.map(|v| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8));
            for (lane, cursor) in self.lanes.iter().zip(cursors.iter_mut()) {
                if cursor.next <= to {
                    lane.settle(cursor, to, width);
                }
            }
            from = to;
        }
    }
}

/// Franja de una familia en el píxel actual y primer píxel donde cambia.
#[derive(Clone, Copy, Default)]
struct Cursor {
    w0: f64,
    index: usize,
    active: bool,
    next: usize,
}

impl Lane {
    /// Posición del centro del píxel `x` sobre la normal.
    fn at(&self, cursor: &Cursor, x: usize) -> f64 {
        cursor.w0 + x as f64 * self.nx
    }

    /// Coloca el cursor en el píxel `x` y busca el siguiente cruce de borde.
    fn settle(&self, cursor: &mut Cursor, x: usize, width: usize) {
        let w = self.at(cursor, x);
        let bands = &self.bands;
        let mut index = cursor.index.min(bands.len());
        while index > 0 && bands[index - 1].hi > w {
            index -= 1;
        }
        while index < bands.len() && bands[index].hi <= w {
            index += 1;
        }
        cursor.index = index;
        cursor.active = index < bands.len() && bands[index].lo <= w;
        cursor.next = width;
        if self.nx == 0.0 {
            return;
        }
        // Borde que se cruza primero y si el cruce se da con `>=` o con `<`.
        let edge = match (self.nx > 0.0, cursor.active) {
            (true, true) => bands.get(index).map(|b| b.hi),
            (true, false) => bands.get(index).map(|b| b.lo),
            (false, true) => bands.get(index).map(|b| b.lo),
            (false, false) => index.checked_sub(1).map(|i| bands[i].hi),
        };
        let Some(edge) = edge else {
            return;
        };
        let crossed = |x: usize| {
            let w = self.at(cursor, x);
            if self.nx > 0.0 { w >= edge } else { w < edge }
        };
        let guess = ((edge - cursor.w0) / self.nx).ceil().max(0.0);
        let mut next = (guess as usize).max(x + 1);
        if next < width {
            while next > x + 1 && crossed(next - 1) {
                next -= 1;
            }
            while next < width && !crossed(next) {
                next += 1;
            }
        }
        cursor.next = next.min(width);
    }
}
