//! El filtro PNG de una fila, con el paso de píxel fijo al compilar para que
//! el píxel de la izquierda viva en registros.

/// Deshace el filtro `tag` sobre `row`; `above` es la fila anterior ya
/// deshecha y `pixel` los bytes de un píxel. Falso si el filtro no existe.
pub(super) fn row(tag: u8, row: &mut [u8], above: Option<&[u8]>, pixel: usize) -> bool {
    match pixel {
        1 => fixed::<1>(tag, row, above),
        2 => fixed::<2>(tag, row, above),
        3 => fixed::<3>(tag, row, above),
        4 => fixed::<4>(tag, row, above),
        6 => fixed::<6>(tag, row, above),
        8 => fixed::<8>(tag, row, above),
        _ => super::super::unfilter(tag, row, above, pixel).is_ok(),
    }
}

fn fixed<const N: usize>(tag: u8, row: &mut [u8], above: Option<&[u8]>) -> bool {
    match (tag, above) {
        (0, _) | (2, None) => {}
        (1, _) | (4, None) => sub::<N>(row),
        (2, Some(above)) => {
            for (byte, &up) in row.iter_mut().zip(above) {
                *byte = byte.wrapping_add(up);
            }
        }
        (3, Some(above)) => walk::<N>(row, above, average),
        (3, None) => walk_alone::<N>(row),
        (4, Some(above)) => walk::<N>(row, above, paeth),
        _ => return false,
    }
    true
}

fn sub<const N: usize>(row: &mut [u8]) {
    let mut left = [0u8; N];
    let (pixels, rest) = row.as_chunks_mut::<N>();
    for pixel in pixels {
        for (byte, left) in pixel.iter_mut().zip(&mut left) {
            *left = left.wrapping_add(*byte);
            *byte = *left;
        }
    }
    for (byte, left) in rest.iter_mut().zip(left) {
        *byte = byte.wrapping_add(left);
    }
}

/// `Average` sin fila de arriba: la mitad del píxel de la izquierda.
fn walk_alone<const N: usize>(row: &mut [u8]) {
    for i in N..row.len() {
        row[i] = row[i].wrapping_add(row[i - N] / 2);
    }
}

/// Un filtro que mira izquierda, arriba y esquina.
#[inline(always)]
fn walk<const N: usize>(row: &mut [u8], above: &[u8], guess: impl Fn(u8, u8, u8) -> u8) {
    let above = &above[..row.len()];
    let mut left = [0u8; N];
    let mut corner = [0u8; N];
    let (pixels, rest) = row.as_chunks_mut::<N>();
    let (ups, ups_rest) = above.as_chunks::<N>();
    for (pixel, up) in pixels.iter_mut().zip(ups) {
        for i in 0..N {
            left[i] = pixel[i].wrapping_add(guess(left[i], up[i], corner[i]));
            pixel[i] = left[i];
        }
        corner = *up;
    }
    for (i, (byte, &up)) in rest.iter_mut().zip(ups_rest).enumerate() {
        *byte = byte.wrapping_add(guess(left[i], up, corner[i]));
    }
}

#[inline(always)]
fn average(left: u8, up: u8, _corner: u8) -> u8 {
    ((u16::from(left) + u16::from(up)) >> 1) as u8
}

/// El de `super::super::paeth`, sin saltos.
#[inline(always)]
fn paeth(left: u8, up: u8, corner: u8) -> u8 {
    let (a, b, c) = (i16::from(left), i16::from(up), i16::from(corner));
    let (pa, pb, pc) = ((b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs());
    let other = if pb <= pc { up } else { corner };
    if pa <= pb.min(pc) { left } else { other }
}
