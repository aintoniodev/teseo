//! Cifras decimales leídas de ocho en ocho bytes dentro de un `u64`, para los
//! lectores que pasan la mayor parte del tiempo en ellas: el índice de páginas,
//! el intérprete directo del contenido y los trazos sueltos.

/// Lee de una vez los dígitos iniciales de 8 bytes. Devuelve el valor y
/// cuántos dígitos hay (de 0 a 7), o `None` si los 8 son dígitos y el número
/// puede seguir. El primer byte no dígito es el más bajo con el bit alto en
/// `b - '0'` o en `b + 0x46`: los acarreos solo suben hacia bytes posteriores.
#[inline(always)]
pub(crate) fn swar_digits(bytes: &[u8]) -> Option<(u64, usize)> {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let word = u64::from_le_bytes(bytes.try_into().ok()?);
    let values = word.wrapping_sub(0x3030_3030_3030_3030);
    let non_digit = (values | word.wrapping_add(0x4646_4646_4646_4646)) & HIGH;
    if non_digit == 0 {
        return None;
    }
    let len = (non_digit.trailing_zeros() / 8) as usize;
    if len == 0 {
        return Some((0, 0));
    }
    // Los dígitos pasan a los bytes altos; los bajos quedan como ceros a la
    // izquierda. Después se suman por parejas, cuartetos y octetos.
    let mut v = values << (8 * (8 - len));
    v = (v.wrapping_mul(10) + (v >> 8)) & 0x00ff_00ff_00ff_00ff;
    v = (v.wrapping_mul(100) + (v >> 16)) & 0x0000_ffff_0000_ffff;
    v = (v.wrapping_mul(10_000) + (v >> 32)) & 0x0000_0000_ffff_ffff;
    Some((v, len))
}
