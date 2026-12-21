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
const MIN_STRIP_WIDTH: f64 = 1.0;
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
                    strip.hi - strip.lo >= MIN_STRIP_WIDTH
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
    pub(super) fn render_row(&self, row: usize, out: &mut [u8]) {
        let width = self.width;
        let y = row as f64 + 0.5;
        let mut cursors = [Cursor::default(); super::MAX_FAMILIES];
        for (lane, cursor) in self.lanes.iter().zip(&mut cursors) {
            *cursor = Cursor::start(lane, 0.5 * lane.nx + y * lane.ny);
        }
        for pixel in out.as_chunks_mut::<3>().0.iter_mut().take(width) {
            let mut color = [1.0f32; 3];
            for (lane, cursor) in self.lanes.iter().zip(&mut cursors) {
                if let Some(band) = cursor.active(lane) {
                    for (channel, base) in color.iter_mut().enumerate() {
                        *base = *base * (1.0 - band.ink) + band.ink * band.color[channel];
                    }
                }
                cursor.step(lane);
            }
            for (byte, value) in pixel.iter_mut().zip(color) {
                *byte = (value * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Posición del centro del píxel sobre la normal y primera franja que acaba
/// después de ella.
#[derive(Clone, Copy, Default)]
struct Cursor {
    w: f64,
    index: usize,
}

impl Cursor {
    fn start(lane: &Lane, w: f64) -> Self {
        Cursor {
            w,
            index: lane.bands.partition_point(|band| band.hi <= w),
        }
    }

    fn active(&self, lane: &Lane) -> Option<Band> {
        lane.bands
            .get(self.index)
            .filter(|band| band.lo <= self.w)
            .copied()
    }

    /// Pasa al píxel siguiente de la fila.
    fn step(&mut self, lane: &Lane) {
        self.w += lane.nx;
        if lane.nx > 0.0 {
            while self.index < lane.bands.len() && lane.bands[self.index].hi <= self.w {
                self.index += 1;
            }
        } else if lane.nx < 0.0 {
            while self.index > 0 && lane.bands[self.index - 1].hi > self.w {
                self.index -= 1;
            }
        }
    }
}
