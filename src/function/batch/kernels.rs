//! Núcleos vectoriales del evaluador por lotes.
//!
//! Cada valor es un vector de `BLOCK` carriles (puntos) de un mismo tipo. Las
//! funciones de este módulo recorren siempre `0..BLOCK`, con un cuerpo simple
//! por operador para que LLVM lo convierta a NEON sin reasociar ni usar
//! `mul_add`. Las fórmulas son las de `function::exec_op`, escritas una a una,
//! para que el resultado sea idéntico bit a bit.

use crate::function::Op;

/// Puntos por bloque vectorial.
pub(crate) const BLOCK: usize = 128;

pub(crate) type ArrI32 = [i32; BLOCK];
pub(crate) type ArrF64 = [f64; BLOCK];
pub(crate) type ArrBool = [bool; BLOCK];

/// Referencia inmutable a los carriles de un operando.
#[derive(Clone, Copy)]
pub(crate) enum Src<'a> {
    I32(&'a ArrI32),
    F64(&'a ArrF64),
    Bool(&'a ArrBool),
}

/// Referencia mutable a los carriles del destino.
pub(crate) enum Dst<'a> {
    I32(&'a mut ArrI32),
    F64(&'a mut ArrF64),
    Bool(&'a mut ArrBool),
}

#[cold]
fn type_mismatch() -> ! {
    unreachable!("tipos incoherentes en el programa por lotes")
}

/// Marca carriles inválidos y, si la hay, solo bajo la guarda.
macro_rules! mark_bad {
    ($bad:expr, $guard:expr, |$i:ident| $invalid:expr) => {
        if let Some(bad) = $bad {
            match $guard {
                Some(g) => {
                    for $i in 0..BLOCK {
                        bad[$i] |= ($invalid) & g[$i];
                    }
                }
                None => {
                    for $i in 0..BLOCK {
                        bad[$i] |= $invalid;
                    }
                }
            }
        }
    };
}

/// Resultado `f64` a partir de dos operandos numéricos cualesquiera, con la
/// marca de error fundida en el mismo recorrido.
macro_rules! bin_f64 {
    ($a:expr, $b:expr, $o:expr, $bad:expr, $guard:expr, |$x:ident, $y:ident| $expr:expr) => {{
        let mut dummy = [false; BLOCK];
        let bad: &mut ArrBool = match $bad {
            Some(b) => b,
            None => &mut dummy,
        };
        match $guard {
            Some(g) => match ($a, $b, $o) {
                (Src::F64(a), Src::F64(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i];
                        let $y = b[i];
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= (!v.is_finite()) & g[i];
                    }
                }
                (Src::I32(a), Src::F64(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i] as f64;
                        let $y = b[i];
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= (!v.is_finite()) & g[i];
                    }
                }
                (Src::F64(a), Src::I32(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i];
                        let $y = b[i] as f64;
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= (!v.is_finite()) & g[i];
                    }
                }
                (Src::I32(a), Src::I32(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i] as f64;
                        let $y = b[i] as f64;
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= (!v.is_finite()) & g[i];
                    }
                }
                _ => type_mismatch(),
            },
            None => match ($a, $b, $o) {
                (Src::F64(a), Src::F64(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i];
                        let $y = b[i];
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= !v.is_finite();
                    }
                }
                (Src::I32(a), Src::F64(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i] as f64;
                        let $y = b[i];
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= !v.is_finite();
                    }
                }
                (Src::F64(a), Src::I32(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i];
                        let $y = b[i] as f64;
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= !v.is_finite();
                    }
                }
                (Src::I32(a), Src::I32(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i] as f64;
                        let $y = b[i] as f64;
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= !v.is_finite();
                    }
                }
                _ => type_mismatch(),
            },
        }
    }};
}

/// Como `bin_f64`, pero marca también el cero negativo: en un carril `Num`
/// puede venir de dos enteros, cuyo producto en `eval` es `0` y no `-0.0`.
macro_rules! bin_f64_mul_num {
    ($a:expr, $b:expr, $o:expr, $bad:expr, $guard:expr) => {{
        let mut dummy = [false; BLOCK];
        let bad: &mut ArrBool = match $bad {
            Some(b) => b,
            None => &mut dummy,
        };
        match $guard {
            Some(g) => match ($a, $b, $o) {
                (Src::F64(a), Src::F64(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let v = a[i] * b[i];
                        o[i] = v;
                        bad[i] |= (!v.is_finite() | (v.to_bits() == 0x8000_0000_0000_0000)) & g[i];
                    }
                }
                (Src::I32(a), Src::F64(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let v = a[i] as f64 * b[i];
                        o[i] = v;
                        bad[i] |= (!v.is_finite() | (v.to_bits() == 0x8000_0000_0000_0000)) & g[i];
                    }
                }
                (Src::F64(a), Src::I32(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let v = a[i] * b[i] as f64;
                        o[i] = v;
                        bad[i] |= (!v.is_finite() | (v.to_bits() == 0x8000_0000_0000_0000)) & g[i];
                    }
                }
                (Src::I32(a), Src::I32(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let v = a[i] as f64 * b[i] as f64;
                        o[i] = v;
                        bad[i] |= (!v.is_finite() | (v.to_bits() == 0x8000_0000_0000_0000)) & g[i];
                    }
                }
                _ => type_mismatch(),
            },
            None => match ($a, $b, $o) {
                (Src::F64(a), Src::F64(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let v = a[i] * b[i];
                        o[i] = v;
                        bad[i] |= !v.is_finite() | (v.to_bits() == 0x8000_0000_0000_0000);
                    }
                }
                (Src::I32(a), Src::F64(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let v = a[i] as f64 * b[i];
                        o[i] = v;
                        bad[i] |= !v.is_finite() | (v.to_bits() == 0x8000_0000_0000_0000);
                    }
                }
                (Src::F64(a), Src::I32(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let v = a[i] * b[i] as f64;
                        o[i] = v;
                        bad[i] |= !v.is_finite() | (v.to_bits() == 0x8000_0000_0000_0000);
                    }
                }
                (Src::I32(a), Src::I32(b), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let v = a[i] as f64 * b[i] as f64;
                        o[i] = v;
                        bad[i] |= !v.is_finite() | (v.to_bits() == 0x8000_0000_0000_0000);
                    }
                }
                _ => type_mismatch(),
            },
        }
    }};
}

/// Resultado booleano de comparar dos operandos numéricos como f64.
macro_rules! bin_cmp {
    ($a:expr, $b:expr, $o:expr, |$x:ident, $y:ident| $expr:expr) => {
        match ($a, $b, $o) {
            (Src::F64(a), Src::F64(b), Dst::Bool(o)) => {
                for i in 0..BLOCK {
                    let $x = a[i];
                    let $y = b[i];
                    o[i] = $expr;
                }
            }
            (Src::I32(a), Src::F64(b), Dst::Bool(o)) => {
                for i in 0..BLOCK {
                    let $x = a[i] as f64;
                    let $y = b[i];
                    o[i] = $expr;
                }
            }
            (Src::F64(a), Src::I32(b), Dst::Bool(o)) => {
                for i in 0..BLOCK {
                    let $x = a[i];
                    let $y = b[i] as f64;
                    o[i] = $expr;
                }
            }
            (Src::I32(a), Src::I32(b), Dst::Bool(o)) => {
                for i in 0..BLOCK {
                    let $x = a[i] as f64;
                    let $y = b[i] as f64;
                    o[i] = $expr;
                }
            }
            _ => type_mismatch(),
        }
    };
}

/// Resultado f64 a partir de un operando numérico.
macro_rules! un_f64 {
    ($a:expr, $o:expr, $bad:expr, $guard:expr, |$x:ident| $expr:expr) => {{
        let mut dummy = [false; BLOCK];
        let bad: &mut ArrBool = match $bad {
            Some(b) => b,
            None => &mut dummy,
        };
        match $guard {
            Some(g) => match ($a, $o) {
                (Src::F64(a), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i];
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= (!v.is_finite()) & g[i];
                    }
                }
                (Src::I32(a), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i] as f64;
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= (!v.is_finite()) & g[i];
                    }
                }
                _ => type_mismatch(),
            },
            None => match ($a, $o) {
                (Src::F64(a), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i];
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= !v.is_finite();
                    }
                }
                (Src::I32(a), Dst::F64(o)) => {
                    for i in 0..BLOCK {
                        let $x = a[i] as f64;
                        let v = $expr;
                        o[i] = v;
                        bad[i] |= !v.is_finite();
                    }
                }
                _ => type_mismatch(),
            },
        }
    }};
}

pub(crate) fn unary<const RISKY: bool>(
    op: Op,
    a: Src<'_>,
    out: Dst<'_>,
    bad: Option<&mut ArrBool>,
    guard: Option<&ArrBool>,
) {
    match op {
        Op::Neg => match (a, out) {
            (Src::I32(a), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i].wrapping_neg();
                }
                mark_bad!(bad, guard, |i| a[i] == i32::MIN);
            }
            (Src::F64(a), Dst::F64(o)) => {
                if RISKY {
                    for i in 0..BLOCK {
                        o[i] = -a[i];
                    }
                    mark_bad!(bad, guard, |i| !o[i].is_finite() || a[i] == 0.0);
                } else {
                    for i in 0..BLOCK {
                        o[i] = -a[i];
                    }
                    mark_bad!(bad, guard, |i| !o[i].is_finite());
                }
            }
            _ => type_mismatch(),
        },
        Op::Abs => match (a, out) {
            (Src::I32(a), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i].wrapping_abs();
                }
                mark_bad!(bad, guard, |i| a[i] == i32::MIN);
            }
            (Src::F64(a), Dst::F64(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i].abs();
                }
                mark_bad!(bad, guard, |i| !o[i].is_finite());
            }
            _ => type_mismatch(),
        },
        Op::Ceiling => match (a, out) {
            (Src::I32(a), Dst::I32(o)) => {
                o.copy_from_slice(a);
            }
            (Src::F64(a), Dst::F64(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i].ceil();
                }
                mark_bad!(bad, guard, |i| !o[i].is_finite());
            }
            _ => type_mismatch(),
        },
        Op::Floor => match (a, out) {
            (Src::I32(a), Dst::I32(o)) => {
                o.copy_from_slice(a);
            }
            (Src::F64(a), Dst::F64(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i].floor();
                }
                mark_bad!(bad, guard, |i| !o[i].is_finite());
            }
            _ => type_mismatch(),
        },
        Op::Round => match (a, out) {
            (Src::I32(a), Dst::I32(o)) => {
                o.copy_from_slice(a);
            }
            (Src::F64(a), Dst::F64(o)) => {
                for i in 0..BLOCK {
                    let x = a[i];
                    let fl = x.floor();
                    o[i] = if x - fl < 0.5 { fl } else { fl + 1.0 };
                }
                mark_bad!(bad, guard, |i| !o[i].is_finite());
            }
            _ => type_mismatch(),
        },
        Op::Truncate => match (a, out) {
            (Src::I32(a), Dst::I32(o)) => {
                o.copy_from_slice(a);
            }
            (Src::F64(a), Dst::F64(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i].trunc();
                }
                mark_bad!(bad, guard, |i| !o[i].is_finite());
            }
            _ => type_mismatch(),
        },
        Op::Sqrt => un_f64!(a, out, bad, guard, |x| x.sqrt()),
        Op::Sin => un_f64!(a, out, bad, guard, |x| x.to_radians().sin()),
        Op::Cos => un_f64!(a, out, bad, guard, |x| x.to_radians().cos()),
        Op::Ln => un_f64!(a, out, bad, guard, |x| x.ln()),
        Op::Log => un_f64!(a, out, bad, guard, |x| x.log10()),
        Op::Cvi => match (a, out) {
            (Src::I32(a), Dst::I32(o)) => {
                o.copy_from_slice(a);
            }
            (Src::F64(a), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    let t = a[i].trunc();
                    let bad_i = !t.is_finite() || t < i32::MIN as f64 || t > i32::MAX as f64;
                    o[i] = if bad_i { 0 } else { t as i32 };
                }
                mark_bad!(bad, guard, |i| {
                    let t = a[i].trunc();
                    !t.is_finite() || t < i32::MIN as f64 || t > i32::MAX as f64
                });
            }
            _ => type_mismatch(),
        },
        Op::Cvr => match (a, out) {
            (Src::I32(a), Dst::F64(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i] as f64;
                }
            }
            (Src::F64(a), Dst::F64(o)) => {
                o.copy_from_slice(a);
            }
            _ => type_mismatch(),
        },
        Op::Not => match (a, out) {
            (Src::Bool(a), Dst::Bool(o)) => {
                for i in 0..BLOCK {
                    o[i] = !a[i];
                }
            }
            (Src::I32(a), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    o[i] = !a[i];
                }
            }
            _ => type_mismatch(),
        },
        _ => type_mismatch(),
    }
}

pub(crate) fn binary<const RISKY: bool>(
    op: Op,
    a: Src<'_>,
    b: Src<'_>,
    out: Dst<'_>,
    bad: Option<&mut ArrBool>,
    guard: Option<&ArrBool>,
) {
    match op {
        Op::Add => match (a, b, out) {
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                let mut dummy = [false; BLOCK];
                let bad: &mut ArrBool = match bad {
                    Some(b) => b,
                    None => &mut dummy,
                };
                match guard {
                    Some(g) => {
                        for i in 0..BLOCK {
                            let v = a[i] as i64 + b[i] as i64;
                            o[i] = a[i].wrapping_add(b[i]);
                            bad[i] |= (v < i32::MIN as i64 || v > i32::MAX as i64) & g[i];
                        }
                    }
                    None => {
                        for i in 0..BLOCK {
                            let v = a[i] as i64 + b[i] as i64;
                            o[i] = a[i].wrapping_add(b[i]);
                            bad[i] |= v < i32::MIN as i64 || v > i32::MAX as i64;
                        }
                    }
                }
            }
            (a, b, out) => bin_f64!(a, b, out, bad, guard, |x, y| x + y),
        },
        Op::Sub => match (a, b, out) {
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                let mut dummy = [false; BLOCK];
                let bad: &mut ArrBool = match bad {
                    Some(b) => b,
                    None => &mut dummy,
                };
                match guard {
                    Some(g) => {
                        for i in 0..BLOCK {
                            let v = a[i] as i64 - b[i] as i64;
                            o[i] = a[i].wrapping_sub(b[i]);
                            bad[i] |= (v < i32::MIN as i64 || v > i32::MAX as i64) & g[i];
                        }
                    }
                    None => {
                        for i in 0..BLOCK {
                            let v = a[i] as i64 - b[i] as i64;
                            o[i] = a[i].wrapping_sub(b[i]);
                            bad[i] |= v < i32::MIN as i64 || v > i32::MAX as i64;
                        }
                    }
                }
            }
            (a, b, out) => bin_f64!(a, b, out, bad, guard, |x, y| x - y),
        },
        Op::Mul => match (a, b, out) {
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                let mut dummy = [false; BLOCK];
                let bad: &mut ArrBool = match bad {
                    Some(b) => b,
                    None => &mut dummy,
                };
                match guard {
                    Some(g) => {
                        for i in 0..BLOCK {
                            let v = a[i] as i64 * b[i] as i64;
                            o[i] = a[i].wrapping_mul(b[i]);
                            bad[i] |= (v < i32::MIN as i64 || v > i32::MAX as i64) & g[i];
                        }
                    }
                    None => {
                        for i in 0..BLOCK {
                            let v = a[i] as i64 * b[i] as i64;
                            o[i] = a[i].wrapping_mul(b[i]);
                            bad[i] |= v < i32::MIN as i64 || v > i32::MAX as i64;
                        }
                    }
                }
            }
            (a, b, out) => {
                if RISKY {
                    bin_f64_mul_num!(a, b, out, bad, guard)
                } else {
                    bin_f64!(a, b, out, bad, guard, |x, y| x * y)
                }
            }
        },
        Op::Div => bin_f64!(a, b, out, bad, guard, |x, y| x / y),
        Op::Idiv => match (a, b, out) {
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    let x = a[i];
                    let y = b[i];
                    o[i] = if y == 0 || (x == i32::MIN && y == -1) {
                        0
                    } else {
                        x / y
                    };
                }
                mark_bad!(bad, guard, |i| {
                    b[i] == 0 || (a[i] == i32::MIN && b[i] == -1)
                });
            }
            _ => type_mismatch(),
        },
        Op::Mod => match (a, b, out) {
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    let x = a[i];
                    let y = b[i];
                    o[i] = if y == 0 || (x == i32::MIN && y == -1) {
                        0
                    } else {
                        x % y
                    };
                }
                mark_bad!(bad, guard, |i| b[i] == 0);
            }
            _ => type_mismatch(),
        },
        Op::Atan => bin_f64!(a, b, out, bad, guard, |y, x| atan_deg(x, y)),
        Op::Exp => bin_f64!(a, b, out, bad, guard, |x, y| x.powf(y)),
        Op::Gt => bin_cmp!(a, b, out, |x, y| x > y),
        Op::Ge => bin_cmp!(a, b, out, |x, y| x >= y),
        Op::Lt => bin_cmp!(a, b, out, |x, y| x < y),
        Op::Le => bin_cmp!(a, b, out, |x, y| x <= y),
        Op::Eq | Op::Ne => {
            let want_eq = op == Op::Eq;
            match (a, b, out) {
                (Src::Bool(a), Src::Bool(b), Dst::Bool(o)) => {
                    if want_eq {
                        for i in 0..BLOCK {
                            o[i] = a[i] == b[i];
                        }
                    } else {
                        for i in 0..BLOCK {
                            o[i] = a[i] != b[i];
                        }
                    }
                }
                (Src::I32(a), Src::I32(b), Dst::Bool(o)) => {
                    if want_eq {
                        for i in 0..BLOCK {
                            o[i] = a[i] == b[i];
                        }
                    } else {
                        for i in 0..BLOCK {
                            o[i] = a[i] != b[i];
                        }
                    }
                }
                (a, b, out) => {
                    if want_eq {
                        bin_cmp!(a, b, out, |x, y| x == y);
                    } else {
                        bin_cmp!(a, b, out, |x, y| x != y);
                    }
                }
            }
        }
        Op::And => match (a, b, out) {
            (Src::Bool(a), Src::Bool(b), Dst::Bool(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i] & b[i];
                }
            }
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i] & b[i];
                }
            }
            _ => type_mismatch(),
        },
        Op::Or => match (a, b, out) {
            (Src::Bool(a), Src::Bool(b), Dst::Bool(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i] | b[i];
                }
            }
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i] | b[i];
                }
            }
            _ => type_mismatch(),
        },
        Op::Xor => match (a, b, out) {
            (Src::Bool(a), Src::Bool(b), Dst::Bool(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i] ^ b[i];
                }
            }
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    o[i] = a[i] ^ b[i];
                }
            }
            _ => type_mismatch(),
        },
        Op::Bitshift => match (a, b, out) {
            (Src::I32(a), Src::I32(b), Dst::I32(o)) => {
                for i in 0..BLOCK {
                    let x = a[i];
                    let s = b[i];
                    o[i] = if s == 0 {
                        x
                    } else if s >= 32 || s <= -32 {
                        0
                    } else if s > 0 {
                        ((x as u32) << (s as u32)) as i32
                    } else {
                        ((x as u32) >> ((-s) as u32)) as i32
                    };
                }
            }
            _ => type_mismatch(),
        },
        _ => type_mismatch(),
    }
}

#[inline(always)]
fn atan_deg(x: f64, y: f64) -> f64 {
    if x == 0.0 && y == 0.0 {
        0.0
    } else {
        let mut d = y.atan2(x).to_degrees();
        if d < 0.0 {
            d += 360.0;
        }
        if d >= 360.0 || d == 0.0 {
            d = 0.0;
        }
        d
    }
}

pub(crate) fn select(cond: Src<'_>, a: Src<'_>, b: Src<'_>, out: Dst<'_>) {
    match (cond, a, b, out) {
        (Src::Bool(c), Src::F64(a), Src::F64(b), Dst::F64(o)) => {
            for i in 0..BLOCK {
                o[i] = if c[i] { a[i] } else { b[i] };
            }
        }
        (Src::Bool(c), Src::I32(a), Src::F64(b), Dst::F64(o)) => {
            for i in 0..BLOCK {
                o[i] = if c[i] { a[i] as f64 } else { b[i] };
            }
        }
        (Src::Bool(c), Src::F64(a), Src::I32(b), Dst::F64(o)) => {
            for i in 0..BLOCK {
                o[i] = if c[i] { a[i] } else { b[i] as f64 };
            }
        }
        (Src::Bool(c), Src::I32(a), Src::I32(b), Dst::F64(o)) => {
            for i in 0..BLOCK {
                o[i] = if c[i] { a[i] as f64 } else { b[i] as f64 };
            }
        }
        (Src::Bool(c), Src::I32(a), Src::I32(b), Dst::I32(o)) => {
            for i in 0..BLOCK {
                o[i] = if c[i] { a[i] } else { b[i] };
            }
        }
        (Src::Bool(c), Src::Bool(a), Src::Bool(b), Dst::Bool(o)) => {
            for i in 0..BLOCK {
                o[i] = if c[i] { a[i] } else { b[i] };
            }
        }
        _ => type_mismatch(),
    }
}

macro_rules! fused_arith_loop {
    ($ia:ident, $ib:ident, $z:ident, $o:ident, $bad:ident, $guard:expr, $left:expr, $cz:expr, $inner:tt, $outer:tt) => {{
        let check_zero = $cz;
        if check_zero {
            match $guard {
                Some(g) => {
                    for i in 0..BLOCK {
                        let a = $ia[i];
                        let b = $ib[i];
                        let z = $z[i];
                        let iv = a $inner b;
                        let v = if $left { iv $outer z } else { z $outer iv };
                        $o[i] = v;
                        $bad[i] |= (!iv.is_finite() || !v.is_finite() || v == 0.0) & g[i];
                    }
                }
                None => {
                    for i in 0..BLOCK {
                        let a = $ia[i];
                        let b = $ib[i];
                        let z = $z[i];
                        let iv = a $inner b;
                        let v = if $left { iv $outer z } else { z $outer iv };
                        $o[i] = v;
                        $bad[i] |= !iv.is_finite() || !v.is_finite() || v == 0.0;
                    }
                }
            }
        } else {
            match $guard {
                Some(g) => {
                    for i in 0..BLOCK {
                        let a = $ia[i];
                        let b = $ib[i];
                        let z = $z[i];
                        let iv = a $inner b;
                        let v = if $left { iv $outer z } else { z $outer iv };
                        $o[i] = v;
                        $bad[i] |= (!iv.is_finite() || !v.is_finite()) & g[i];
                    }
                }
                None => {
                    for i in 0..BLOCK {
                        let a = $ia[i];
                        let b = $ib[i];
                        let z = $z[i];
                        let iv = a $inner b;
                        let v = if $left { iv $outer z } else { z $outer iv };
                        $o[i] = v;
                        $bad[i] |= !iv.is_finite() || !v.is_finite();
                    }
                }
            }
        }
    }};
}

macro_rules! fused_cmp_loop {
    ($ia:ident, $ib:ident, $z:ident, $o:ident, $bad:ident, $guard:expr, $left:expr, $inner:tt, $cmp:tt) => {
        match $guard {
            Some(g) => {
                for i in 0..BLOCK {
                    let a = $ia[i];
                    let b = $ib[i];
                    let z = $z[i];
                    let iv = a $inner b;
                    let v = if $left { iv $cmp z } else { z $cmp iv };
                    $o[i] = v;
                    $bad[i] |= (!iv.is_finite()) & g[i];
                }
            }
            None => {
                for i in 0..BLOCK {
                    let a = $ia[i];
                    let b = $ib[i];
                    let z = $z[i];
                    let iv = a $inner b;
                    let v = if $left { iv $cmp z } else { z $cmp iv };
                    $o[i] = v;
                    $bad[i] |= !iv.is_finite();
                }
            }
        }
    };
}

/// Dos operadores binarios f64 fundidos en un solo recorrido de carriles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fused<const RISKY: bool>(
    outer: Op,
    inner: Op,
    ia: Src<'_>,
    ib: Src<'_>,
    other: Src<'_>,
    inner_left: bool,
    out: Dst<'_>,
    bad: Option<&mut ArrBool>,
    guard: Option<&ArrBool>,
) {
    let (Src::F64(ia), Src::F64(ib), Src::F64(other)) = (ia, ib, other) else {
        type_mismatch();
    };
    let mut dummy = [false; BLOCK];
    let bad: &mut ArrBool = match bad {
        Some(b) => b,
        None => &mut dummy,
    };
    match outer {
        Op::Add | Op::Sub | Op::Mul => {
            let Dst::F64(o) = out else {
                type_mismatch();
            };
            let check_zero = RISKY;
            match (outer, inner) {
                (Op::Add, Op::Add) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, +, +)
                }
                (Op::Add, Op::Sub) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, -, +)
                }
                (Op::Add, Op::Mul) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, *, +)
                }
                (Op::Sub, Op::Add) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, +, -)
                }
                (Op::Sub, Op::Sub) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, -, -)
                }
                (Op::Sub, Op::Mul) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, *, -)
                }
                (Op::Mul, Op::Add) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, +, *)
                }
                (Op::Mul, Op::Sub) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, -, *)
                }
                (Op::Mul, Op::Mul) => {
                    fused_arith_loop!(ia, ib, other, o, bad, guard, inner_left, check_zero, *, *)
                }
                _ => type_mismatch(),
            }
        }
        Op::Lt => {
            let Dst::Bool(o) = out else {
                type_mismatch();
            };
            match inner {
                Op::Add => fused_cmp_loop!(ia, ib, other, o, bad, guard, inner_left, +, <),
                Op::Sub => fused_cmp_loop!(ia, ib, other, o, bad, guard, inner_left, -, <),
                Op::Mul => fused_cmp_loop!(ia, ib, other, o, bad, guard, inner_left, *, <),
                _ => type_mismatch(),
            }
        }
        Op::Le => {
            let Dst::Bool(o) = out else {
                type_mismatch();
            };
            match inner {
                Op::Add => fused_cmp_loop!(ia, ib, other, o, bad, guard, inner_left, +, <=),
                Op::Sub => fused_cmp_loop!(ia, ib, other, o, bad, guard, inner_left, -, <=),
                Op::Mul => fused_cmp_loop!(ia, ib, other, o, bad, guard, inner_left, *, <=),
                _ => type_mismatch(),
            }
        }
        _ => type_mismatch(),
    }
}

macro_rules! fused3_loop {
    ($x:ident, $y:ident, $z:ident, $w:ident, $o:ident, $bad:ident, $guard:expr, $cz:expr, $inner:tt, $mid:tt, $outer:tt) => {{
        let check_zero = $cz;
        if check_zero {
            match $guard {
                Some(g) => {
                    for i in 0..BLOCK {
                        let xv = $x[i];
                        let yv = $y[i];
                        let zv = $z[i];
                        let wv = $w[i];
                        let v0 = xv $inner yv;
                        let v1 = v0 $mid zv;
                        let v2 = v1 $outer wv;
                        $o[i] = v2;
                        $bad[i] |= (!v0.is_finite() || !v1.is_finite() || !v2.is_finite() || v2 == 0.0) & g[i];
                    }
                }
                None => {
                    for i in 0..BLOCK {
                        let xv = $x[i];
                        let yv = $y[i];
                        let zv = $z[i];
                        let wv = $w[i];
                        let v0 = xv $inner yv;
                        let v1 = v0 $mid zv;
                        let v2 = v1 $outer wv;
                        $o[i] = v2;
                        $bad[i] |= !v0.is_finite() || !v1.is_finite() || !v2.is_finite() || v2 == 0.0;
                    }
                }
            }
        } else {
            match $guard {
                Some(g) => {
                    for i in 0..BLOCK {
                        let xv = $x[i];
                        let yv = $y[i];
                        let zv = $z[i];
                        let wv = $w[i];
                        let v0 = xv $inner yv;
                        let v1 = v0 $mid zv;
                        let v2 = v1 $outer wv;
                        $o[i] = v2;
                        $bad[i] |= (!v0.is_finite() || !v1.is_finite() || !v2.is_finite()) & g[i];
                    }
                }
                None => {
                    for i in 0..BLOCK {
                        let xv = $x[i];
                        let yv = $y[i];
                        let zv = $z[i];
                        let wv = $w[i];
                        let v0 = xv $inner yv;
                        let v1 = v0 $mid zv;
                        let v2 = v1 $outer wv;
                        $o[i] = v2;
                        $bad[i] |= !v0.is_finite() || !v1.is_finite() || !v2.is_finite();
                    }
                }
            }
        }
    }};
}

/// Tres operadores binarios f64 en cadena, cada resultado a la izquierda del
/// siguiente, en un solo recorrido de carriles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fused3<const RISKY: bool>(
    outer: Op,
    mid: Op,
    inner: Op,
    x: Src<'_>,
    y: Src<'_>,
    z: Src<'_>,
    w: Src<'_>,
    out: Dst<'_>,
    bad: Option<&mut ArrBool>,
    guard: Option<&ArrBool>,
) {
    let (Src::F64(x), Src::F64(y), Src::F64(z), Src::F64(w)) = (x, y, z, w) else {
        type_mismatch();
    };
    let Dst::F64(o) = out else {
        type_mismatch();
    };
    let mut dummy = [false; BLOCK];
    let bad: &mut ArrBool = match bad {
        Some(b) => b,
        None => &mut dummy,
    };
    let check_zero = RISKY;
    match (outer, mid, inner) {
        (Op::Add, Op::Add, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, +, +)
        }
        (Op::Add, Op::Add, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, +, +)
        }
        (Op::Add, Op::Add, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, +, +)
        }
        (Op::Add, Op::Sub, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, -, +)
        }
        (Op::Add, Op::Sub, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, -, +)
        }
        (Op::Add, Op::Sub, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, -, +)
        }
        (Op::Add, Op::Mul, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, *, +)
        }
        (Op::Add, Op::Mul, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, *, +)
        }
        (Op::Add, Op::Mul, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, *, +)
        }
        (Op::Sub, Op::Add, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, +, -)
        }
        (Op::Sub, Op::Add, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, +, -)
        }
        (Op::Sub, Op::Add, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, +, -)
        }
        (Op::Sub, Op::Sub, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, -, -)
        }
        (Op::Sub, Op::Sub, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, -, -)
        }
        (Op::Sub, Op::Sub, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, -, -)
        }
        (Op::Sub, Op::Mul, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, *, -)
        }
        (Op::Sub, Op::Mul, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, *, -)
        }
        (Op::Sub, Op::Mul, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, *, -)
        }
        (Op::Mul, Op::Add, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, +, *)
        }
        (Op::Mul, Op::Add, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, +, *)
        }
        (Op::Mul, Op::Add, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, +, *)
        }
        (Op::Mul, Op::Sub, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, -, *)
        }
        (Op::Mul, Op::Sub, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, -, *)
        }
        (Op::Mul, Op::Sub, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, -, *)
        }
        (Op::Mul, Op::Mul, Op::Add) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, +, *, *)
        }
        (Op::Mul, Op::Mul, Op::Sub) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, -, *, *)
        }
        (Op::Mul, Op::Mul, Op::Mul) => {
            fused3_loop!(x, y, z, w, o, bad, guard, check_zero, *, *, *)
        }
        _ => type_mismatch(),
    }
}

/// Seno o coseno con reducción vectorial de dos carriles; el resultado difiere
/// como mucho unas unidades del último bit respecto de libm.
pub(crate) fn trig_fast(
    is_sin: bool,
    a: Src<'_>,
    o: Dst<'_>,
    bad: Option<&mut ArrBool>,
    guard: Option<&ArrBool>,
) {
    let (Src::F64(a), Dst::F64(o)) = (a, o) else {
        type_mismatch();
    };
    if is_sin {
        crate::sys::sin_block(a, o);
    } else {
        crate::sys::cos_block(a, o);
    }
    let mut dummy = [false; BLOCK];
    let bad: &mut ArrBool = match bad {
        Some(b) => b,
        None => &mut dummy,
    };
    match guard {
        Some(g) => {
            for i in 0..BLOCK {
                bad[i] |= (!o[i].is_finite()) & g[i];
            }
        }
        None => {
            for i in 0..BLOCK {
                bad[i] |= !o[i].is_finite();
            }
        }
    }
}
