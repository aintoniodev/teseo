//! Figuras de ZapfDingbats para las fuentes sin incrustar: las marcas de los
//! formularios. Son trazados propios, en milésimas de em, con los anchos de
//! `metrics::DINGBATS`.

use super::metrics::DINGBATS;
use crate::geom::Point;
use crate::scene::{PathBuilder, PathData};

type Points = &'static [(i16, i16)];

/// El contorno de cada fila de `DINGBATS`; el círculo va aparte.
const SHAPES: [Points; 13] = [
    // Espacio.
    &[],
    // Marca de verificación fina y gruesa.
    &[
        (34, 340),
        (110, 395),
        (255, 205),
        (365, 395),
        (520, 570),
        (690, 705),
        (721, 678),
        (560, 515),
        (420, 310),
        (295, -13),
        (230, -13),
    ],
    &[
        (36, 350),
        (170, 445),
        (290, 270),
        (440, 450),
        (610, 605),
        (780, 705),
        (811, 660),
        (640, 485),
        (480, 250),
        (365, -14),
        (245, -14),
    ],
    // Aspa fina y gruesa.
    &[
        (677, 692),
        (727, 642),
        (431, 346),
        (727, 50),
        (677, 0),
        (381, 296),
        (85, 0),
        (35, 50),
        (331, 346),
        (35, 642),
        (85, 692),
        (381, 396),
    ],
    &[
        (612, 692),
        (727, 577),
        (496, 346),
        (727, 115),
        (612, 0),
        (381, 231),
        (150, 0),
        (35, 115),
        (266, 346),
        (35, 577),
        (150, 692),
        (381, 461),
    ],
    // Aspa de papeleta, a pluma, fina y gruesa.
    &[
        (50, 575),
        (130, 600),
        (300, 385),
        (500, 661),
        (571, 630),
        (345, 310),
        (475, 60),
        (405, 20),
        (265, 210),
        (60, -68),
        (-1, -30),
        (225, 300),
    ],
    &[
        (40, 590),
        (190, 690),
        (345, 470),
        (545, 705),
        (642, 635),
        (435, 350),
        (620, 95),
        (485, -13),
        (330, 225),
        (140, -5),
        (36, 75),
        (240, 350),
    ],
    // Estrella de cinco puntas.
    &[
        (408, 705),
        (497, 433),
        (782, 433),
        (552, 265),
        (639, -7),
        (408, 161),
        (178, -7),
        (265, 265),
        (35, 433),
        (320, 433),
    ],
    // Círculo.
    &[],
    // Cuadrado, triángulos y rombo.
    &[(35, 0), (726, 0), (726, 692), (35, 692)],
    &[(35, 0), (858, 0), (446, 705)],
    &[(35, 692), (446, -14), (858, 692)],
    &[(394, -14), (754, 345), (394, 705), (35, 345)],
];

/// Centro y radio del círculo, y el brazo de sus curvas.
const CIRCLE: (f64, f64, f64) = (396.0, 345.5, 360.0);
const KAPPA: f64 = 0.5523;

/// Fila del glifo pedido por nombre o, sin él, por código.
pub(super) fn index(name: Option<&str>, code: u8) -> Option<usize> {
    DINGBATS.iter().position(|row| match name {
        Some(name) => row.1 == name,
        None => row.0 == code,
    })
}

pub(super) fn find(name: Option<&str>, code: u8) -> Option<(u8, &'static str, u16)> {
    index(name, code).map(|row| DINGBATS[row])
}

/// Avance en em.
pub(super) fn advance(row: usize) -> f64 {
    f64::from(DINGBATS[row].2) / 1000.0
}

/// El trazado en em.
pub(super) fn outline(row: usize) -> PathData {
    let mut path = PathBuilder::new();
    if DINGBATS[row].1 == "a71" {
        circle(&mut path);
    } else {
        for (i, &(x, y)) in SHAPES[row].iter().enumerate() {
            let p = em(f64::from(x), f64::from(y));
            if i == 0 {
                path.move_to(p);
            } else {
                path.line_to(p);
            }
        }
        path.close();
    }
    path.finish()
}

fn em(x: f64, y: f64) -> Point {
    Point::new(x / 1000.0, y / 1000.0)
}

/// Cuatro cúbicas, en sentido contrario a las agujas del reloj.
fn circle(path: &mut PathBuilder) {
    let (cx, cy, r) = CIRCLE;
    let k = r * KAPPA;
    let at = |x: f64, y: f64| em(cx + x, cy + y);
    path.move_to(at(r, 0.0));
    path.cubic_to(at(r, k), at(k, r), at(0.0, r));
    path.cubic_to(at(-k, r), at(-r, k), at(-r, 0.0));
    path.cubic_to(at(-r, -k), at(-k, -r), at(0.0, -r));
    path.cubic_to(at(k, -r), at(r, -k), at(r, 0.0));
    path.close();
}

/// Carácter Unicode de un código de la codificación propia de ZapfDingbats. El
/// bloque Dingbats sigue su orden salvo en los que ya existían.
pub fn unicode(code: u8) -> Option<u32> {
    let c = u32::from(code);
    Some(match code {
        0x20 => 0x20,
        0x25 => 0x260e,
        0x2a => 0x261b,
        0x2b => 0x261e,
        0x48 => 0x2605,
        0x6c => 0x25cf,
        0x6e => 0x25a0,
        0x73 => 0x25b2,
        0x74 => 0x25bc,
        0x75 => 0x25c6,
        0x77 => 0x25d7,
        0x21..=0x7e => 0x2700 + c - 0x20,
        0xa1..=0xa7 => 0x2761 + c - 0xa1,
        0xa8 => 0x2663,
        0xa9 => 0x2666,
        0xaa => 0x2665,
        0xab => 0x2660,
        0xac..=0xb5 => 0x2460 + c - 0xac,
        0xb6..=0xd4 => 0x2776 + c - 0xb6,
        0xd5 => 0x2192,
        0xd6 => 0x2194,
        0xd7 => 0x2195,
        0xd8..=0xef => 0x2798 + c - 0xd8,
        0xf1..=0xfe => 0x27b1 + c - 0xf1,
        _ => return None,
    })
}

/// Anchura de cada código en milésimas de em (0: sin glifo).
#[rustfmt::skip]
pub const WIDTHS: [u16; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    278, 974, 961, 974, 980, 719, 789, 790, 791, 690, 960, 939, 549, 855, 911, 933,
    911, 945, 974, 755, 846, 762, 761, 571, 677, 763, 760, 759, 754, 494, 552, 537,
    577, 692, 786, 788, 788, 790, 793, 794, 816, 823, 789, 841, 823, 833, 816, 831,
    923, 744, 723, 749, 790, 792, 695, 776, 768, 792, 759, 707, 708, 682, 701, 826,
    815, 789, 789, 707, 687, 696, 689, 786, 787, 713, 791, 785, 791, 873, 761, 762,
    762, 759, 759, 892, 892, 788, 784, 438, 138, 277, 415, 392, 392, 668, 668, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 732, 544, 544, 910, 667, 760, 760, 776, 595, 694, 626, 788, 788, 788, 788,
    788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788,
    788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788, 788,
    788, 788, 788, 788, 894, 838, 1016, 458, 748, 924, 748, 918, 927, 928, 928, 834,
    873, 828, 924, 924, 917, 930, 931, 463, 883, 836, 836, 867, 867, 696, 696, 874,
    0, 874, 760, 946, 771, 865, 771, 888, 967, 888, 831, 873, 927, 970, 918, 0,
];
