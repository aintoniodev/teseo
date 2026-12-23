//! La región genérica (6.2): aritmética con sus cuatro plantillas, o MMR.

use super::bad;
use super::bitmap::{Bitmap, Budget};
use super::mq::{Context, Mq};
use crate::error::Error;
use crate::filters::ccitt;

/// Posiciones de los píxeles adaptativos; las que la plantilla no usa no se
/// miran.
pub(super) type Adaptive = [(i8, i8); 4];

pub(super) struct Params<'a> {
    pub width: u64,
    pub height: u64,
    pub template: u8,
    pub typical: bool,
    pub adaptive: Adaptive,
    /// Píxeles que se dan por 0 sin decodificar (semitonos).
    pub skip: Option<&'a Bitmap>,
}

/// Contextos que necesita una plantilla genérica.
pub(super) const CONTEXTS: usize = 1 << 16;

pub(super) fn nominal(template: u8) -> Adaptive {
    let first = if template == 0 || template == 1 {
        (3, -1)
    } else {
        (2, -1)
    };
    [first, (-3, -1), (2, -2), (-2, -2)]
}

/// La forma de una plantilla: los tramos fijos de las dos filas anteriores y de
/// la actual, dónde caen en el contexto y los huecos de los adaptativos.
struct Shape {
    /// `(primera columna, última, desplazamiento)` de la fila `y - 2`.
    two_up: (i64, i64, u32),
    one_up: (i64, i64, u32),
    current: u32,
    slots: &'static [u32],
    /// El pseudocontexto de la predicción típica.
    typical: usize,
}

fn shape(template: u8) -> Shape {
    let (two_up, one_up, current, slots, typical): (_, _, _, &'static [u32], _) = match template {
        0 => ((-1, 1, 12), (-2, 2, 5), 4, &[4, 10, 11, 15], 0x9b25),
        1 => ((-1, 2, 9), (-2, 2, 4), 3, &[3], 0x0795),
        2 => ((-1, 1, 7), (-2, 1, 3), 2, &[2], 0x00e5),
        _ => ((1, 0, 0), (-3, 1, 5), 4, &[4], 0x0195),
    };
    Shape {
        two_up,
        one_up,
        current,
        slots,
        typical,
    }
}

/// Decodifica un mapa con contextos que el que llama conserva.
pub(super) fn decode(
    mq: &mut Mq<'_>,
    contexts: &mut [Context],
    params: &Params<'_>,
    budget: &mut Budget,
) -> Result<Bitmap, Error> {
    let mut out = Bitmap::new(params.width, params.height, 0, budget)?;
    let shape = shape(params.template);
    if params
        .adaptive
        .iter()
        .take(shape.slots.len())
        .any(|&(x, y)| y > 0 || (y == 0 && x >= 0))
    {
        return Err(bad("píxel adaptativo sin decodificar aún"));
    }
    let nominal = nominal(params.template);
    let plain = params.skip.is_none()
        && params.adaptive[..shape.slots.len()] == nominal[..shape.slots.len()];
    let mut typical = 0;
    for y in 0..out.height {
        if params.typical {
            typical ^= mq.bit(&mut contexts[shape.typical]);
            if typical != 0 {
                if y > 0 {
                    let width = out.width;
                    out.data.copy_within((y - 1) * width..y * width, y * width);
                }
                continue;
            }
        }
        if plain {
            match params.template {
                0 => row_plain::<5, 7, 4, 2, 3>(mq, contexts, &mut out, y),
                1 => row_plain::<4, 6, 3, 2, 3>(mq, contexts, &mut out, y),
                2 => row_plain::<3, 5, 2, 1, 2>(mq, contexts, &mut out, y),
                _ => row_plain::<0, 6, 4, 0, 2>(mq, contexts, &mut out, y),
            }
        } else {
            row_general(mq, contexts, &mut out, y, &shape, params);
        }
    }
    Ok(out)
}

/// Una fila con los adaptativos en su sitio: las tres filas son ventanas
/// seguidas de `W2`, `W1` y `W0` bits que llegan hasta `x + R2` y `x + R1`.
fn row_plain<const W2: u32, const W1: u32, const W0: u32, const R2: usize, const R1: usize>(
    mq: &mut Mq<'_>,
    contexts: &mut [Context],
    out: &mut Bitmap,
    y: usize,
) {
    let width = out.width;
    let (above, rest) = out.data.split_at_mut(y * width);
    let row = &mut rest[..width];
    let one_up: &[u8] = if y >= 1 {
        &above[(y - 1) * width..]
    } else {
        &[]
    };
    let two_up: &[u8] = if y >= 2 {
        &above[(y - 2) * width..(y - 1) * width]
    } else {
        &[]
    };
    let at = |line: &[u8], i: usize| u32::from(line.get(i).copied().unwrap_or(0));
    let mut w2 = 0u32;
    for i in 0..R2 {
        w2 = (w2 << 1) | at(two_up, i);
    }
    let mut w1 = 0u32;
    for i in 0..R1 {
        w1 = (w1 << 1) | at(one_up, i);
    }
    let mut w0 = 0u32;
    for (x, pixel) in row.iter_mut().enumerate() {
        if W2 > 0 {
            w2 = ((w2 << 1) | at(two_up, x + R2)) & ((1 << W2) - 1);
        }
        w1 = ((w1 << 1) | at(one_up, x + R1)) & ((1 << W1) - 1);
        let context = (w2 << (W1 + W0)) | (w1 << W0) | w0;
        let bit = mq.bit(&mut contexts[context as usize]);
        *pixel = bit;
        w0 = ((w0 << 1) | u32::from(bit)) & ((1 << W0) - 1);
    }
}

/// Una fila con adaptativos movidos o píxeles que saltar.
fn row_general(
    mq: &mut Mq<'_>,
    contexts: &mut [Context],
    out: &mut Bitmap,
    y: usize,
    shape: &Shape,
    params: &Params<'_>,
) {
    let y = y as i64;
    for x in 0..out.width as i64 {
        if params.skip.is_some_and(|skip| skip.get(x, y) != 0) {
            continue;
        }
        let span = |dy: i64, (from, to, shift): (i64, i64, u32)| {
            (from..=to).fold(0, |bits, dx| {
                (bits << 1) | usize::from(out.get(x + dx, y + dy))
            }) << shift
        };
        let mut context = span(-2, shape.two_up) | span(-1, shape.one_up);
        context |= span(0, (-i64::from(shape.current), -1, 0));
        for (&slot, &(dx, dy)) in shape.slots.iter().zip(&params.adaptive) {
            context |= usize::from(out.get(x + i64::from(dx), y + i64::from(dy))) << slot;
        }
        let bit = mq.bit(&mut contexts[context]);
        out.data[y as usize * out.width + x as usize] = bit;
    }
}

/// Un mapa en MMR (T.6); devuelve también los bytes gastados, con su fin de
/// bloque si lo lleva.
pub(super) fn mmr(
    data: &[u8],
    width: u64,
    height: u64,
    budget: &mut Budget,
) -> Result<(Bitmap, usize), Error> {
    if width == 0 || height == 0 {
        return Ok((Bitmap::new(width, height, 0, budget)?, 0));
    }
    // Antes de que el decodificador reserve nada.
    let mut probe = Bitmap::new(width, height, 0, budget)?;
    let (packed, used) = ccitt::decode_mmr(data, probe.width, probe.height)?;
    probe = Bitmap::from_packed(&packed, probe.width, probe.height, budget)?;
    Ok((probe, used))
}
