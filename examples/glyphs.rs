//! Pinta una muestra de glifos en un PPM con relleno por puntos.

use teseo::font::{advance, glyph_for_code, outline};
use teseo::scene::{PathData, Segment};
use teseo::{Point, Rect};

const TEXTO: &str = "Z0-0-0 Pagina 1 de 1000000 áéñ";
const EM: f64 = 40.0;
const MARGEN: f64 = 24.0;
const LINEA_BASE: f64 = 86.0;
const ANCHO: usize = 900;
const ALTO: usize = 120;
const MUESTRAS: usize = 4;

fn main() {
    let salida = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "glyphs.ppm".to_string());
    let mut lienzo = vec![255u8; ANCHO * ALTO * 3];
    let mut pluma = MARGEN;
    for ch in TEXTO.chars() {
        let codigo = match ch {
            'á' => 0xe1,
            'é' => 0xe9,
            'ñ' => 0xf1,
            c if c.is_ascii() => c as u8,
            _ => b'?',
        };
        let glifo = glyph_for_code(codigo);
        let trazado = outline(glifo).expect("glifo de la fuente incluida");
        pintar(&mut lienzo, &trazado, pluma, LINEA_BASE, EM);
        pluma += advance(glifo) / 1000.0 * EM;
    }
    let mut ppm = format!("P6\n{ANCHO} {ALTO}\n255\n").into_bytes();
    ppm.extend_from_slice(&lienzo);
    std::fs::write(&salida, ppm).expect("no se puede escribir el PPM");
}

fn a_pixeles(path: &PathData, origen_x: f64, linea_base: f64, em: f64) -> Vec<Vec<(f64, f64)>> {
    let mapa = |p: Point| (origen_x + p.x * em, linea_base - p.y * em);
    let mut contornos: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut actual: Vec<(f64, f64)> = Vec::new();
    let mut ultimo = Point::new(0.0, 0.0);
    for segmento in path.segments() {
        match segmento {
            Segment::Move(p) => {
                if !actual.is_empty() {
                    contornos.push(std::mem::take(&mut actual));
                }
                actual.push(mapa(p));
                ultimo = p;
            }
            Segment::Line(p) => {
                actual.push(mapa(p));
                ultimo = p;
            }
            Segment::Cubic(c1, c2, p) => {
                let pasos = 12;
                for i in 1..=pasos {
                    let t = i as f64 / f64::from(pasos);
                    let u = 1.0 - t;
                    let x = u * u * u * ultimo.x
                        + 3.0 * u * u * t * c1.x
                        + 3.0 * u * t * t * c2.x
                        + t * t * t * p.x;
                    let y = u * u * u * ultimo.y
                        + 3.0 * u * u * t * c1.y
                        + 3.0 * u * t * t * c2.y
                        + t * t * t * p.y;
                    actual.push(mapa(Point::new(x, y)));
                }
                ultimo = p;
            }
            Segment::Close => {
                if !actual.is_empty() {
                    let primero = actual[0];
                    actual.push(primero);
                    contornos.push(std::mem::take(&mut actual));
                }
            }
        }
    }
    if !actual.is_empty() {
        let primero = actual[0];
        actual.push(primero);
        contornos.push(actual);
    }
    contornos
}

fn bobinado(contornos: &[Vec<(f64, f64)>], x: f64, y: f64) -> i32 {
    let mut vueltas = 0;
    for contorno in contornos {
        for par in contorno.windows(2) {
            let (x0, y0) = par[0];
            let (x1, y1) = par[1];
            let cruz = (x1 - x0) * (y - y0) - (x - x0) * (y1 - y0);
            if y0 <= y {
                if y1 > y && cruz > 0.0 {
                    vueltas += 1;
                }
            } else if y1 <= y && cruz < 0.0 {
                vueltas -= 1;
            }
        }
    }
    vueltas
}

fn pintar(lienzo: &mut [u8], path: &PathData, origen_x: f64, linea_base: f64, em: f64) {
    let contornos = a_pixeles(path, origen_x, linea_base, em);
    let mut caja: Option<Rect> = None;
    for contorno in &contornos {
        for &(x, y) in contorno {
            let p = Rect::new(x, y, x, y);
            caja = Some(match caja {
                Some(r) => Rect::new(
                    r.x0().min(p.x0()),
                    r.y0().min(p.y0()),
                    r.x1().max(p.x1()),
                    r.y1().max(p.y1()),
                ),
                None => p,
            });
        }
    }
    let Some(caja) = caja else {
        return;
    };
    let x0 = (caja.x0().floor() as isize).clamp(0, ANCHO as isize - 1) as usize;
    let x1 = (caja.x1().ceil() as isize).clamp(0, ANCHO as isize - 1) as usize;
    let y0 = (caja.y0().floor() as isize).clamp(0, ALTO as isize - 1) as usize;
    let y1 = (caja.y1().ceil() as isize).clamp(0, ALTO as isize - 1) as usize;
    for py in y0..=y1 {
        for px in x0..=x1 {
            let mut dentro = 0usize;
            for sy in 0..MUESTRAS {
                for sx in 0..MUESTRAS {
                    let mx = px as f64 + (sx as f64 + 0.5) / MUESTRAS as f64;
                    let my = py as f64 + (sy as f64 + 0.5) / MUESTRAS as f64;
                    if bobinado(&contornos, mx, my) != 0 {
                        dentro += 1;
                    }
                }
            }
            if dentro > 0 {
                let cobertura = dentro as f64 / (MUESTRAS * MUESTRAS) as f64;
                let tono = (255.0 * (1.0 - cobertura)).round() as u8;
                let base = (py * ANCHO + px) * 3;
                for canal in 0..3 {
                    lienzo[base + canal] = lienzo[base + canal].min(tono);
                }
            }
        }
    }
}
