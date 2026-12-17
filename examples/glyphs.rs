//! Pinta una muestra de glifos en un PPM con relleno por puntos.

use teseo::font::{advance, glyph_for_code, outline};
use teseo::scene::{PathData, Segment};
use teseo::{Point, Rect};

const TEXT: &str = "Z0-0-0 Pagina 1 de 1000000 áéñ";
const EM: f64 = 40.0;
const MARGIN: f64 = 24.0;
const BASELINE: f64 = 86.0;
const WIDTH: usize = 900;
const HEIGHT: usize = 120;
const SAMPLES: usize = 4;

fn main() {
    let output = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "glyphs.ppm".to_string());
    let mut canvas = vec![255u8; WIDTH * HEIGHT * 3];
    let mut pen = MARGIN;
    for ch in TEXT.chars() {
        let code = match ch {
            'á' => 0xe1,
            'é' => 0xe9,
            'ñ' => 0xf1,
            c if c.is_ascii() => c as u8,
            _ => b'?',
        };
        let glyph = glyph_for_code(code);
        let path = outline(glyph).expect("glifo de la fuente incluida");
        paint(&mut canvas, &path, pen, BASELINE, EM);
        pen += advance(glyph) / 1000.0 * EM;
    }
    let mut ppm = format!("P6\n{WIDTH} {HEIGHT}\n255\n").into_bytes();
    ppm.extend_from_slice(&canvas);
    std::fs::write(&output, ppm).expect("no se puede escribir el PPM");
}

fn to_pixels(path: &PathData, origin_x: f64, baseline: f64, em: f64) -> Vec<Vec<(f64, f64)>> {
    let map = |p: Point| (origin_x + p.x * em, baseline - p.y * em);
    let mut contours: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut current: Vec<(f64, f64)> = Vec::new();
    let mut last = Point::new(0.0, 0.0);
    for segment in path.segments() {
        match segment {
            Segment::Move(p) => {
                if !current.is_empty() {
                    contours.push(std::mem::take(&mut current));
                }
                current.push(map(p));
                last = p;
            }
            Segment::Line(p) => {
                current.push(map(p));
                last = p;
            }
            Segment::Cubic(c1, c2, p) => {
                let steps = 12;
                for i in 1..=steps {
                    let t = i as f64 / f64::from(steps);
                    let u = 1.0 - t;
                    let x = u * u * u * last.x
                        + 3.0 * u * u * t * c1.x
                        + 3.0 * u * t * t * c2.x
                        + t * t * t * p.x;
                    let y = u * u * u * last.y
                        + 3.0 * u * u * t * c1.y
                        + 3.0 * u * t * t * c2.y
                        + t * t * t * p.y;
                    current.push(map(Point::new(x, y)));
                }
                last = p;
            }
            Segment::Close => {
                if !current.is_empty() {
                    let first = current[0];
                    current.push(first);
                    contours.push(std::mem::take(&mut current));
                }
            }
        }
    }
    if !current.is_empty() {
        let first = current[0];
        current.push(first);
        contours.push(current);
    }
    contours
}

fn winding(contours: &[Vec<(f64, f64)>], x: f64, y: f64) -> i32 {
    let mut turns = 0;
    for contour in contours {
        for pair in contour.windows(2) {
            let (x0, y0) = pair[0];
            let (x1, y1) = pair[1];
            let cross = (x1 - x0) * (y - y0) - (x - x0) * (y1 - y0);
            if y0 <= y {
                if y1 > y && cross > 0.0 {
                    turns += 1;
                }
            } else if y1 <= y && cross < 0.0 {
                turns -= 1;
            }
        }
    }
    turns
}

fn paint(canvas: &mut [u8], path: &PathData, origin_x: f64, baseline: f64, em: f64) {
    let contours = to_pixels(path, origin_x, baseline, em);
    let mut bounds: Option<Rect> = None;
    for contour in &contours {
        for &(x, y) in contour {
            let p = Rect::new(x, y, x, y);
            bounds = Some(match bounds {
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
    let Some(bounds) = bounds else {
        return;
    };
    let x0 = (bounds.x0().floor() as isize).clamp(0, WIDTH as isize - 1) as usize;
    let x1 = (bounds.x1().ceil() as isize).clamp(0, WIDTH as isize - 1) as usize;
    let y0 = (bounds.y0().floor() as isize).clamp(0, HEIGHT as isize - 1) as usize;
    let y1 = (bounds.y1().ceil() as isize).clamp(0, HEIGHT as isize - 1) as usize;
    for py in y0..=y1 {
        for px in x0..=x1 {
            let mut inside = 0usize;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let mx = px as f64 + (sx as f64 + 0.5) / SAMPLES as f64;
                    let my = py as f64 + (sy as f64 + 0.5) / SAMPLES as f64;
                    if winding(&contours, mx, my) != 0 {
                        inside += 1;
                    }
                }
            }
            if inside > 0 {
                let coverage = inside as f64 / (SAMPLES * SAMPLES) as f64;
                let tone = (255.0 * (1.0 - coverage)).round() as u8;
                let offset = (py * WIDTH + px) * 3;
                for channel in 0..3 {
                    canvas[offset + channel] = canvas[offset + channel].min(tone);
                }
            }
        }
    }
}
