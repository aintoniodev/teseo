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
