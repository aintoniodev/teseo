//! Banco del núcleo de cobertura y trazos del camino rápido.
//!
//! Uso: `cargo run --release --example coverage_bench`.

use std::hint::black_box;
use std::time::Instant;
use teseo::font::{advance, glyph_for_code, outline};
use teseo::geom::{Matrix, Point};
use teseo::render::fast::coverage::{Coverage, Rasterizer};
use teseo::render::fast::flatten::{Line, Region, flatten};
use teseo::scene::{FillRule, PathBuilder, PathStore};

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }
}

fn main() {
    let filter = std::env::args().nth(1);
    let wanted = |name: &str| filter.as_deref().is_none_or(|f| name.contains(f));
    if wanted("rect") {
        bench_rectangles();
    }
    if wanted("oct") {
        bench_octagons();
    }
    if wanted("glyph") {
        bench_glyphs();
    }
    if wanted("short") {
        bench_short_edges();
    }
    if wanted("poly") {
        bench_large_polygon();
    }
    if wanted("scale") {
        bench_scale();
    }
    if wanted("circle") {
        bench_circles();
    }
    if wanted("glyph12") {
        bench_glyphs12();
    }
    if wanted("stroke") {
        bench_strokes();
    }
}

fn scale_lines(count: usize, rng: &mut XorShift) -> Vec<Line> {
    let mut lines = Vec::with_capacity(count);
    let pairs = count / 2;
    for i in 0..pairs {
        let x0 = 4.0 + (i % 990) as f64 + rng.range(0.0, 0.8);
        let x1 = x0 + rng.range(0.02, 2.0);
        let top = rng.range(2.0, 998.0);
        let bottom = rng.range(2.0, 998.0);
        // Dos lados de una figura fina que cruza la fila entera.
        lines.push(Line {
            x0: x0 as f32,
            y0: 0.0,
            x1: top as f32,
            y1: 1.0,
        });
        lines.push(Line {
            x0: x1 as f32,
            y0: 1.0,
            x1: (bottom + 0.01) as f32,
            y1: 0.0,
        });
    }
    while lines.len() < count {
        let x = rng.range(1.0, 999.0);
        lines.push(Line {
            x0: x as f32,
            y0: 0.0,
            x1: (x + 0.5) as f32,
            y1: 1.0,
        });
    }
    lines
}

fn bench_scale() {
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1,
    };
    println!("Escala en la misma fila (región 1000x1):");
    for &count in &[10usize, 100, 1_000, 10_000, 100_000] {
        let mut rng = XorShift(0x2468_ace0_1357_9bdf ^ count as u64);
        let lines = scale_lines(count, &mut rng);
        let mut rasterizer = Rasterizer::new();
        let mut cov = Coverage::new();
        let mut best = f64::INFINITY;
        let reps = if count <= 1_000 { 5 } else { 3 };
        for _ in 0..reps {
            let start = Instant::now();
            rasterizer.fill(&lines, FillRule::NonZero, &region, &mut cov);
            let elapsed = start.elapsed().as_secs_f64() * 1e6;
            if elapsed < best {
                best = elapsed;
            }
            black_box(&cov);
        }
        println!(
            "  {:>6} bordes: {:>8.1} µs, {:>6.1} ns por borde-fila",
            count,
            best,
            best * 1000.0 / count as f64
        );
    }
}

fn bench_circles() {
    const COUNT: usize = 200_000;
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1000,
    };
    let mut rng = XorShift(0x7777_8888_9999_aaaa);
    let mut all: Vec<Vec<Line>> = Vec::with_capacity(COUNT);
    for _ in 0..COUNT {
        let cx = rng.range(2.0, 998.0);
        let cy = rng.range(2.0, 998.0);
        let radius = rng.range(1.5, 4.0);
        let sides = 16usize;
        let mut points = [(0.0f64, 0.0f64); 16];
        for (k, slot) in points.iter_mut().enumerate() {
            let angle = k as f64 * std::f64::consts::TAU / sides as f64;
            *slot = (cx + radius * angle.cos(), cy + radius * angle.sin());
        }
        let mut lines = Vec::with_capacity(sides);
        for k in 0..sides {
            let a = points[k];
            let b = points[(k + 1) % sides];
            lines.push(Line {
                x0: a.0 as f32,
                y0: a.1 as f32,
                x1: b.0 as f32,
                y1: b.1 as f32,
            });
        }
        all.push(lines);
    }
    let mut rasterizer = Rasterizer::new();
    let mut cov = Coverage::new();
    let start = Instant::now();
    for lines in &all {
        rasterizer.fill(lines, FillRule::NonZero, &region, &mut cov);
        black_box(&cov);
    }
    println!(
        "200 mil círculos de 16 lados (radio 1.5-4 px): {:.2} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
}

fn bench_glyphs12() {
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1000,
    };
    let text: Vec<u8> = (32u8..=126).chain([0xe1, 0xe9, 0xf1]).collect();
    let mut store = PathStore::new();
    let mut entries = Vec::new();
    for &code in &text {
        let glyph = glyph_for_code(code);
        let Ok(data) = outline(glyph) else {
            continue;
        };
        let id = store.add(data);
        let adv = advance(glyph) / 1000.0 * 12.0;
        entries.push((id, adv));
    }
    let mut rasterizer = Rasterizer::new();
    let mut cov = Coverage::new();
    let mut lines = Vec::new();
    let count = 100_000usize;
    let mut pen_x = 4.0f64;
    let mut pen_y = 20.0f64;
    let mut fill_time = std::time::Duration::ZERO;
    for i in 0..count {
        let (id, adv) = entries[i % entries.len()];
        let path = store.get(id).expect("glifo");
        let matrix = Matrix::new(12.0, 0.0, 0.0, -12.0, pen_x, pen_y);
        flatten(path, &matrix, &region, &mut lines);
        let t0 = Instant::now();
        rasterizer.fill(&lines, FillRule::NonZero, &region, &mut cov);
        fill_time += t0.elapsed();
        black_box(&cov);
        pen_x += adv;
        if i % 60 == 59 {
            pen_x = 4.0;
            pen_y += 14.0;
            if pen_y > 990.0 {
                pen_y = 20.0;
            }
        }
    }
    println!(
        "100 mil letras de Liberation Sans a 12 px: rellenar {:.2} ms",
        fill_time.as_secs_f64() * 1000.0
    );
}

fn bench_strokes() {
    use teseo::render::fast::stroke::stroke;
    use teseo::scene::StrokeStyle;
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1000,
    };
    let mut rng = XorShift(0x1234_9876_5432_10fe);
    let mut store = PathStore::new();
    let mut ids = Vec::new();
    for _ in 0..256 {
        let x0 = rng.range(1.0, 999.0);
        let y0 = rng.range(1.0, 999.0);
        let x1 = x0 + rng.range(-8.0, 8.0);
        let y1 = y0 + rng.range(-8.0, 8.0);
        let x2 = x1 + rng.range(-8.0, 8.0);
        let y2 = y1 + rng.range(-8.0, 8.0);
        let mut b = PathBuilder::new();
        b.move_to(Point::new(x0, y0));
        b.line_to(Point::new(x1, y1));
        b.line_to(Point::new(x2, y2));
        ids.push(store.add(b.finish()));
    }
    let style = StrokeStyle {
        width: 1.5,
        cap: teseo::scene::LineCap::Round,
        join: teseo::scene::LineJoin::Round,
        miter_limit: 4.0,
        dash: Vec::new(),
        dash_phase: 0.0,
    };
    let matrix = Matrix::identity();
    let mut rasterizer = Rasterizer::new();
    let mut cov = Coverage::new();
    let mut lines = Vec::new();
    let count = 20_000usize;
    let start = Instant::now();
    for i in 0..count {
        let id = ids[i % ids.len()];
        let path = store.get(id).expect("trazado");
        let _ = stroke(path, &style, &matrix, &region, &mut lines);
        rasterizer.fill(&lines, FillRule::NonZero, &region, &mut cov);
        black_box(&cov);
    }
    println!(
        "20 mil trazos de 2 segmentos (ancho 1.5, extremos redondos), trazar+rellenar: {:.2} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
}

fn rect_lines(x0: f32, y0: f32, x1: f32, y1: f32) -> [Line; 4] {
    [
        Line { x0, y0, x1, y1: y0 },
        Line { x0: x1, y0, x1, y1 },
        Line {
            x0: x1,
            y0: y1,
            x1: x0,
            y1,
        },
        Line {
            x0,
            y0: y1,
            x1: x0,
            y1: y0,
        },
    ]
}

fn bench_rectangles() {
    const COUNT: usize = 1_000_000;
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1000,
    };
    let mut rng = XorShift(0x1111_2222_3333_4444);
    let mut all = Vec::with_capacity(COUNT * 4);
    for i in 0..COUNT {
        let x = 1.0 + (i % 990) as f64 + rng.range(0.1, 0.9);
        let y = 1.0 + ((i / 990) % 990) as f64 + rng.range(0.1, 0.9);
        all.extend_from_slice(&rect_lines(
            x as f32,
            y as f32,
            (x + 3.0) as f32,
            (y + 3.0) as f32,
        ));
    }
    let mut rasterizer = Rasterizer::new();
    let mut cov = Coverage::new();
    let start = Instant::now();
    for chunk in all.as_chunks::<4>().0 {
        rasterizer.fill(chunk, FillRule::NonZero, &region, &mut cov);
        black_box(&cov);
    }
    let elapsed = start.elapsed();
    println!(
        "1M rectángulos 3x3 sin alinear: {:.2} ms (meta <= 60 ms)",
        elapsed.as_secs_f64() * 1000.0
    );
}

fn bench_octagons() {
    const COUNT: usize = 1_000_000;
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1000,
    };
    let mut rng = XorShift(0x5555_6666_7777_8888);
    let mut all: Vec<[Line; 8]> = Vec::with_capacity(COUNT);
    let angle_offset = std::f64::consts::PI / 8.0;
    for _ in 0..COUNT {
        let cx = rng.range(2.0, 998.0);
        let cy = rng.range(2.0, 998.0);
        let radius = 1.0;
        let mut points = [(0.0f32, 0.0f32); 8];
        for (k, slot) in points.iter_mut().enumerate() {
            let angle = angle_offset + k as f64 * std::f64::consts::TAU / 8.0;
            *slot = (
                (cx + radius * angle.cos()) as f32,
                (cy + radius * angle.sin()) as f32,
            );
        }
        let mut lines = [Line::default(); 8];
        for k in 0..8 {
            let a = points[k];
            let b = points[(k + 1) % 8];
            lines[k] = Line {
                x0: a.0,
                y0: a.1,
                x1: b.0,
                y1: b.1,
            };
        }
        all.push(lines);
    }
    let mut rasterizer = Rasterizer::new();
    let mut cov = Coverage::new();
    let start = Instant::now();
    for lines in &all {
        rasterizer.fill(lines, FillRule::NonZero, &region, &mut cov);
        black_box(&cov);
    }
    let elapsed = start.elapsed();
    println!(
        "1M octógonos de 2 px: {:.2} ms (meta <= 250 ms)",
        elapsed.as_secs_f64() * 1000.0
    );
}

fn bench_glyphs() {
    const COUNT: usize = 1_000_000;
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1000,
    };
    let text: Vec<u8> = (32u8..=126).chain([0xe1, 0xe9, 0xf1]).collect();
    let mut store = PathStore::new();
    let mut entries = Vec::new();
    for &code in &text {
        let glyph = glyph_for_code(code);
        let Ok(data) = outline(glyph) else {
            continue;
        };
        let id = store.add(data);
        let adv = advance(glyph) / 1000.0 * 8.0;
        entries.push((id, adv));
    }
    let mut rasters = Rasterizer::new();
    let mut cov = Coverage::new();
    let mut lines = Vec::new();
    let mut pen_x = 4.0f64;
    let mut pen_y = 20.0f64;
    let mut flatten_time = std::time::Duration::ZERO;
    let mut fill_time = std::time::Duration::ZERO;
    let mut line_count = 0usize;
    let start = Instant::now();
    for i in 0..COUNT {
        let (id, adv) = entries[i % entries.len()];
        let path = store.get(id).expect("glifo");
        let matrix = Matrix::new(8.0, 0.0, 0.0, -8.0, pen_x, pen_y);
        let t0 = Instant::now();
        flatten(path, &matrix, &region, &mut lines);
        let t1 = Instant::now();
        black_box(&lines);
        rasters.fill(&lines, FillRule::NonZero, &region, &mut cov);
        let t2 = Instant::now();
        flatten_time += t1 - t0;
        fill_time += t2 - t1;
        line_count += lines.len();
        black_box(&cov);
        pen_x += adv;
        if i % 100 == 99 {
            pen_x = 4.0;
            pen_y += 10.0;
            if pen_y > 990.0 {
                pen_y = 20.0;
            }
        }
    }
    let elapsed = start.elapsed();
    println!(
        "1M letras de Liberation Sans a 8 px: {:.2} ms (meta <= 2000 ms); aplanar {:.2} ms, rellenar {:.2} ms, {:.1} líneas/glifo",
        elapsed.as_secs_f64() * 1000.0,
        flatten_time.as_secs_f64() * 1000.0,
        fill_time.as_secs_f64() * 1000.0,
        line_count as f64 / COUNT as f64,
    );
}

fn bench_short_edges() {
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1000,
    };
    let mut rng = XorShift(0x9999_aaaa_bbbb_cccc);
    let mut lines = Vec::with_capacity(1_000_002);
    for _ in 0..333_334 {
        let cx = rng.range(1.0, 999.0);
        let cy = rng.range(1.0, 999.0);
        let a = Point::new(cx + rng.range(-0.7, 0.7), cy + rng.range(-0.7, 0.7));
        let b = Point::new(cx + rng.range(-0.7, 0.7), cy + rng.range(-0.7, 0.7));
        let c = Point::new(cx + rng.range(-0.7, 0.7), cy + rng.range(-0.7, 0.7));
        lines.push(Line {
            x0: a.x as f32,
            y0: a.y as f32,
            x1: b.x as f32,
            y1: b.y as f32,
        });
        lines.push(Line {
            x0: b.x as f32,
            y0: b.y as f32,
            x1: c.x as f32,
            y1: c.y as f32,
        });
        lines.push(Line {
            x0: c.x as f32,
            y0: c.y as f32,
            x1: a.x as f32,
            y1: a.y as f32,
        });
    }
    let mut rasterizer = Rasterizer::new();
    let mut cov = Coverage::new();
    let start = Instant::now();
    rasterizer.fill(&lines, FillRule::NonZero, &region, &mut cov);
    let elapsed = start.elapsed();
    black_box(&cov);
    println!(
        "1M aristas cortas en 1000x1000: {:.2} ms (meta <= 60 ms)",
        elapsed.as_secs_f64() * 1000.0
    );
}

fn bench_large_polygon() {
    let region = Region {
        x0: 0,
        y0: 0,
        x1: 1000,
        y1: 1000,
    };
    let segments = 300usize;
    let center = Point::new(500.0, 500.0);
    let radius = 470.0;
    let mut builder = PathBuilder::new();
    let point_at = |angle: f64| {
        Point::new(
            center.x + radius * angle.cos(),
            center.y + radius * angle.sin(),
        )
    };
    builder.move_to(point_at(0.0));
    for i in 0..segments {
        let a0 = i as f64 * std::f64::consts::TAU / segments as f64;
        let a1 = (i + 1) as f64 * std::f64::consts::TAU / segments as f64;
        let delta = a1 - a0;
        let k = 4.0 / 3.0 * (delta / 4.0).tan() * radius;
        let p0 = point_at(a0);
        let p1 = point_at(a1);
        let c1 = Point::new(p0.x - a0.sin() * k, p0.y + a0.cos() * k);
        let c2 = Point::new(p1.x + a1.sin() * k, p1.y - a1.cos() * k);
        builder.cubic_to(c1, c2, p1);
    }
    builder.close();
    let mut store = PathStore::new();
    let id = store.add(builder.finish());
    let path = store.get(id).expect("trazado");
    let mut rasterizer = Rasterizer::new();
    let mut cov = Coverage::new();
    let mut lines = Vec::new();
    let repetitions = 20usize;
    let mut total_flatten = 0.0f64;
    let mut total_fill = 0.0f64;
    for _ in 0..repetitions {
        let start = Instant::now();
        flatten(path, &Matrix::identity(), &region, &mut lines);
        let t1 = Instant::now();
        rasterizer.fill(&lines, FillRule::NonZero, &region, &mut cov);
        let t2 = Instant::now();
        black_box(&cov);
        total_flatten += (t1 - start).as_secs_f64() * 1000.0;
        total_fill += (t2 - t1).as_secs_f64() * 1000.0;
    }
    println!(
        "Polígono de 300 curvas 1000x1000: aplanar {:.3} ms + rellenar {:.3} ms = {:.3} ms (meta <= 1 ms), {} líneas",
        total_flatten / repetitions as f64,
        total_fill / repetitions as f64,
        (total_flatten + total_fill) / repetitions as f64,
        lines.len()
    );
}
