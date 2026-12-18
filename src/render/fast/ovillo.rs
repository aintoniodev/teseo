//! Aceleración para rellenos no nulos formados por muchas agujas finas.
//!
//! Reconoce un `Fill` no nulo cuyos subtrazados son triángulos muy delgados
//! con el mismo sentido. Agrupa las agujas por dirección, reparte cada una
//! por píxeles con un DDA y estima la unión combinando las familias por
//! dirección con `1 - prod(1 - c_b)`.

use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, FillRule, Op, Paint, Scene};
use crate::view::View;
use std::time::{Duration, Instant};

/// Número de familias de dirección.
const DIRECTION_BINS: usize = 16;
/// Mínimo de agujas para activar la aceleración.
const MIN_NEEDLES: usize = 64;
/// Exclusión de píxeles ocupados: las agujas más cortas no aportan área.
const MIN_LENGTH: f64 = 0.05;
/// Una aguja es delgada si su ancho efectivo no pasa de esta fracción del largo.
const MAX_WIDTH_RATIO: f64 = 0.1;
/// Tope de la cobertura de una familia antes de combinarla.
const FAMILY_CAP: f64 = 0.999_999;

/// Tiempos de las dos fases del dibujo de la aceleración.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderTimes {
    pub accumulate: Duration,
    pub combine: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Needle {
    base_x: f64,
    base_y: f64,
    apex_x: f64,
    apex_y: f64,
    half_width: f64,
    length: f64,
    bin: usize,
}

/// Escena reconocida como unión de agujas finas.
pub struct Ovillo {
    width: u32,
    height: u32,
    needles: Vec<Vec<Needle>>,
    color: [f32; 3],
}

#[derive(Default)]
struct PathScan {
    current: Vec<Point>,
    needles: Vec<Needle>,
    sign: i8,
    has_sign: bool,
}

/// Reconoce la forma de la escena. Devuelve `None` para el camino general.
pub fn recognize(scene: &Scene, view: &View) -> Option<Ovillo> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if root.ops.len() != 1 || root.bbox.is_some() || root.group.is_some() {
        return None;
    }
    let Op::Fill {
        path,
        to_node,
        rule,
        paint,
        state,
    } = root.ops[0]
    else {
        return None;
    };
    if rule != FillRule::NonZero {
        return None;
    }
    let state_ref = scene.states.get(state.index())?;
    if state_ref.blend != Blend::Normal
        || state_ref.fill_alpha != 1.0
        || state_ref.clip.is_some()
        || state_ref.soft_mask.is_some()
    {
        return None;
    }
    let Paint::Rgb(rgb) = *scene.paints.get(paint.index())? else {
        return None;
    };
    let color = parse_color(rgb)?;
    let matrix = scene
        .matrices
        .get(to_node.index())?
        .then(view.page_to_pixel);
    matrix.invert()?;
    let path_ref = scene.paths.get(path)?;
    let mut scan = PathScan::default();
    for segment in path_ref.segments() {
        match segment {
            crate::scene::Segment::Move(p) => {
                scan.flush(&matrix)?;
                scan.current.clear();
                scan.current.push(p);
            }
            crate::scene::Segment::Line(p) => {
                if scan.current.is_empty() {
                    return None;
                }
                scan.current.push(p);
            }
            crate::scene::Segment::Close => {
                scan.flush(&matrix)?;
                scan.current.clear();
            }
            crate::scene::Segment::Cubic(..) => return None,
        }
    }
    scan.flush(&matrix)?;
    if scan.needles.len() < MIN_NEEDLES {
        return None;
    }
    let mut groups: Vec<Vec<Needle>> = vec![Vec::new(); DIRECTION_BINS];
    for needle in scan.needles {
        groups[needle.bin].push(needle);
    }
    Some(Ovillo {
        width: view.width,
        height: view.height,
        needles: groups,
        color,
    })
}

fn parse_color(rgb: [f32; 3]) -> Option<[f32; 3]> {
    let mut out = [0.0; 3];
    for (slot, value) in out.iter_mut().zip(rgb) {
        if !value.is_finite() {
            return None;
        }
        *slot = value.clamp(0.0, 1.0);
    }
    Some(out)
}

impl PathScan {
    fn flush(&mut self, matrix: &Matrix) -> Option<()> {
        if self.current.is_empty() {
            return Some(());
        }
        let points = std::mem::take(&mut self.current);
        self.push_triangle(&points, matrix)
    }

    fn push_triangle(&mut self, points: &[Point], matrix: &Matrix) -> Option<()> {
        let mut vertices = [Point::default(); 3];
        let count = normalized_vertices(points, &mut vertices);
        if count == 0 {
            return Some(());
        }
        if count != 3 {
            return None;
        }
        let p = vertices.map(|q| matrix.apply(q));
        if p.iter().any(|q| !q.x.is_finite() || !q.y.is_finite()) {
            return None;
        }
        let cross = (p[1].x - p[0].x) * (p[2].y - p[0].y) - (p[1].y - p[0].y) * (p[2].x - p[0].x);
        if cross == 0.0 || !cross.is_finite() {
            return None;
        }
        let sign = if cross > 0.0 { 1 } else { -1 };
        if self.has_sign && self.sign != sign {
            return None;
        }
        self.has_sign = true;
        self.sign = sign;
        let needle = build_needle(p, cross.abs() * 0.5)?;
        if let Some(needle) = needle {
            self.needles.push(needle);
        }
        Some(())
    }
}

/// Quita el vértice de cierre repetido y devuelve los vértices únicos.
fn normalized_vertices(points: &[Point], out: &mut [Point; 3]) -> usize {
    let mut list: Vec<Point> = points.to_vec();
    if list.len() > 1 && list.last() == list.first() {
        list.pop();
    }
    if list.len() != 3 {
        return 0;
    }
    for (slot, point) in out.iter_mut().zip(&list) {
        *slot = *point;
    }
    3
}

fn build_needle(p: [Point; 3], area: f64) -> Option<Option<Needle>> {
    let d01 = distance(p[0], p[1]);
    let d12 = distance(p[1], p[2]);
    let d20 = distance(p[2], p[0]);
    let (base_a, base_b, apex) = if d20 <= d01 && d20 <= d12 {
        (p[2], p[0], p[1])
    } else if d01 <= d12 {
        (p[0], p[1], p[2])
    } else {
        (p[1], p[2], p[0])
    };
    let base_x = 0.5 * (base_a.x + base_b.x);
    let base_y = 0.5 * (base_a.y + base_b.y);
    let dx = apex.x - base_x;
    let dy = apex.y - base_y;
    let length = dx.hypot(dy);
    if !length.is_finite() || length <= 0.0 || !area.is_finite() {
        return None;
    }
    if length < MIN_LENGTH {
        return Some(None);
    }
    let half_width = area / length;
    if half_width <= 0.0 || half_width * 2.0 > length * MAX_WIDTH_RATIO {
        return None;
    }
    let angle = dy.atan2(dx).rem_euclid(std::f64::consts::TAU);
    let mut bin = (angle / std::f64::consts::TAU * DIRECTION_BINS as f64).floor() as usize;
    if bin >= DIRECTION_BINS {
        bin = DIRECTION_BINS - 1;
    }
    Some(Some(Needle {
        base_x,
        base_y,
        apex_x: apex.x,
        apex_y: apex.y,
        half_width,
        length,
        bin,
    }))
}

fn distance(a: Point, b: Point) -> f64 {
    (b.x - a.x).hypot(b.y - a.y)
}

impl Ovillo {
    /// Dibuja la escena reconocida.
    pub fn render(&self) -> Image {
        self.render_timed().0
    }

    /// Dibuja y devuelve los tiempos de acumulación y combinación.
    pub fn render_timed(&self) -> (Image, RenderTimes) {
        let start = Instant::now();
        let buffers = self.accumulate();
        let accumulate = start.elapsed();
        let start = Instant::now();
        let image = self.combine(&buffers);
        let combine = start.elapsed();
        (
            image,
            RenderTimes {
                accumulate,
                combine,
            },
        )
    }

    fn accumulate(&self) -> Vec<Vec<f32>> {
        let width = self.width as usize;
        let height = self.height as usize;
        let total = width * height;
        let mut buffers: Vec<Vec<f32>> = (0..DIRECTION_BINS).map(|_| vec![0.0f32; total]).collect();
        let threads = pool::thread_count().clamp(1, DIRECTION_BINS);
        let chunk = DIRECTION_BINS.div_ceil(threads).max(1);
        let width_f = width as f64;
        let height_f = height as f64;
        std::thread::scope(|scope| {
            for (chunk_index, slice) in buffers.chunks_mut(chunk).enumerate() {
                let first_bin = chunk_index * chunk;
                let groups = &self.needles;
                let handle = std::thread::Builder::new()
                    .stack_size(64 * 1024 * 1024)
                    .spawn_scoped(scope, move || {
                        for (offset, buffer) in slice.iter_mut().enumerate() {
                            let bin = first_bin + offset;
                            for needle in &groups[bin] {
                                rasterize_needle(needle, buffer, width, height, width_f, height_f);
                            }
                        }
                    });
                if let Err(error) = handle {
                    panic!("no se pudo crear el hilo de ovillo: {error}");
                }
            }
        });
        buffers
    }

    fn combine(&self, buffers: &[Vec<f32>]) -> Image {
        let width = self.width as usize;
        let height = self.height as usize;
        let mut rgb = vec![0u8; width * height * 3];
        let color = self.color.map(f64::from);
        for row in 0..height {
            for col in 0..width {
                let index = row * width + col;
                let mut clear = 1.0f64;
                for buffer in buffers {
                    let value = f64::from(buffer[index]);
                    if value > 0.0 {
                        clear *= 1.0 - value.min(FAMILY_CAP);
                    }
                }
                let coverage = 1.0 - clear;
                let base = index * 3;
                for channel in 0..3 {
                    let value = (1.0 - coverage + coverage * color[channel]) * 255.0;
                    rgb[base + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        Image {
            width: self.width,
            height: self.height,
            rgb,
        }
    }
}

/// Reparte el área de una aguja por los píxeles que cruza su eje.
fn rasterize_needle(
    needle: &Needle,
    buffer: &mut [f32],
    width: usize,
    height: usize,
    width_f: f64,
    height_f: f64,
) {
    let dx = needle.apex_x - needle.base_x;
    let dy = needle.apex_y - needle.base_y;
    let length = needle.length;
    if length <= 0.0 || needle.half_width <= 0.0 {
        return;
    }
    let ux = dx / length;
    let uy = dy / length;
    let margin = 2.0 + needle.half_width;
    let Some((t0, t1)) = clip_to_view(
        needle.base_x,
        needle.base_y,
        ux,
        uy,
        length,
        -margin,
        width_f + margin,
        -margin,
        height_f + margin,
    ) else {
        return;
    };
    let mut t = t0;
    let x = needle.base_x + ux * t0;
    let y = needle.base_y + uy * t0;
    let mut ix = x.floor() as i64;
    let mut iy = y.floor() as i64;
    let step_x: i64 = if ux > 0.0 {
        1
    } else if ux < 0.0 {
        -1
    } else {
        0
    };
    let step_y: i64 = if uy > 0.0 {
        1
    } else if uy < 0.0 {
        -1
    } else {
        0
    };
    let delta_x = if step_x != 0 {
        (1.0 / ux).abs()
    } else {
        f64::INFINITY
    };
    let delta_y = if step_y != 0 {
        (1.0 / uy).abs()
    } else {
        f64::INFINITY
    };
    let mut max_x = if step_x > 0 {
        (ix as f64 + 1.0 - x) / ux + t0
    } else if step_x < 0 {
        (ix as f64 - x) / ux + t0
    } else {
        f64::INFINITY
    };
    let mut max_y = if step_y > 0 {
        (iy as f64 + 1.0 - y) / uy + t0
    } else if step_y < 0 {
        (iy as f64 - y) / uy + t0
    } else {
        f64::INFINITY
    };
    let half_width = needle.half_width;
    let base_step = 2.0 * half_width / length;
    while t < t1 {
        let next = max_x.min(max_y).min(t1);
        let ds = next - t;
        if ix >= 0 && ix < width as i64 && iy >= 0 && iy < height as i64 {
            let mid = 0.5 * (t + next);
            let width_here = (2.0 * half_width - base_step * mid).max(0.0);
            buffer[iy as usize * width + ix as usize] += (width_here * ds) as f32;
        }
        if next >= t1 {
            break;
        }
        if max_x < max_y {
            t = max_x;
            max_x += delta_x;
            ix += step_x;
        } else {
            t = max_y;
            max_y += delta_y;
            iy += step_y;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn clip_to_view(
    ax: f64,
    ay: f64,
    ux: f64,
    uy: f64,
    length: f64,
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
) -> Option<(f64, f64)> {
    let mut start = 0.0f64;
    let mut end = length;
    for (origin, direction, lo, hi) in [(ax, ux, min_x, max_x), (ay, uy, min_y, max_y)] {
        if direction == 0.0 {
            if origin < lo || origin > hi {
                return None;
            }
            continue;
        }
        let t_a = (lo - origin) / direction;
        let t_b = (hi - origin) / direction;
        let (low, high) = if t_a <= t_b { (t_a, t_b) } else { (t_b, t_a) };
        start = start.max(low);
        end = end.min(high);
        if start >= end {
            return None;
        }
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{self, Mode, Options};
    use crate::scene::{PathBuilder, State};

    fn needle_scene(count: usize, reverse_one: bool) -> Scene {
        let mut scene = Scene::new();
        let mut builder = PathBuilder::new();
        for i in 0..count {
            let angle = i as f64 * 0.313;
            let cx = 200.0 + 180.0 * (i as f64 * 0.173).cos();
            let cy = 200.0 + 180.0 * (i as f64 * 0.291).sin();
            let ux = angle.cos();
            let uy = angle.sin();
            let nx = -uy * 0.06;
            let ny = ux * 0.06;
            let ax = cx - ux * 140.0;
            let ay = cy - uy * 140.0;
            let bx = cx + ux * 140.0;
            let by = cy + uy * 140.0;
            let mut points = [
                Point::new(ax + nx, ay + ny),
                Point::new(bx, by),
                Point::new(ax - nx, ay - ny),
            ];
            if reverse_one && i == count / 2 {
                points.swap(0, 2);
            }
            builder.move_to(points[0]);
            builder.line_to(points[1]);
            builder.line_to(points[2]);
            builder.close();
        }
        let path = scene.add_path(builder.finish());
        let state = scene.add_state(State::default());
        let paint = scene.add_paint(Paint::Rgb([0.1, 0.1, 0.35]));
        scene.nodes[scene.root.index()].ops.push(Op::Fill {
            path,
            to_node: crate::scene::MatrixId(0),
            rule: FillRule::NonZero,
            paint,
            state,
        });
        scene
    }

    fn test_view() -> View {
        View {
            width: 400,
            height: 400,
            page_to_pixel: Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
        }
    }

    #[test]
    fn recognizes_uniform_needle_union() {
        let scene = needle_scene(120, false);
        let view = test_view();
        assert!(recognize(&scene, &view).is_some());
        let image = render::render(&scene, &view, &Options { mode: Mode::Fast }).unwrap();
        assert_eq!((image.width, image.height), (400, 400));
        assert!(image.rgb.chunks(3).any(|p| p[0] < 250));
    }

    #[test]
    fn rejects_mixed_orientation() {
        let scene = needle_scene(120, true);
        let view = test_view();
        assert!(recognize(&scene, &view).is_none());
        let image = render::render(&scene, &view, &Options { mode: Mode::Fast }).unwrap();
        assert_eq!(image.rgb.len(), 400 * 400 * 3);
    }

    #[test]
    fn odd_fill_rule_uses_general_path() {
        let mut scene = needle_scene(120, false);
        if let Op::Fill { rule, .. } = &mut scene.nodes[0].ops[0] {
            *rule = FillRule::EvenOdd;
        }
        assert!(recognize(&scene, &test_view()).is_none());
    }

    #[test]
    fn render_timed_matches_render() {
        let scene = needle_scene(120, false);
        let view = test_view();
        let ovillo = recognize(&scene, &view).unwrap();
        let plain = ovillo.render();
        let (timed, _) = ovillo.render_timed();
        assert_eq!(plain.rgb, timed.rgb);
    }
}
