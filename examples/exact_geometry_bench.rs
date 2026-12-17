//! Banco del modo exacto en release: relleno, índice de cajas y malla plegada.
//!
//! Uso: `cargo run --release --example exact_geometry_bench`.

use std::hint::black_box;
use std::time::Instant;
use teseo::geom::{Point, Rect};
use teseo::render::exact::geometry::{BoxIndex, FillShape, MeshShape, Run, Scratch};
use teseo::scene::{FillRule, Segment};
use teseo::shading::MeshVertex;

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
        (self.next() >> 11) as f64 / (1u64 << 52) as f64
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }
}

fn main() {
    bench_fill();
    bench_box_index();
    bench_mesh();
}

/// (a) Trazado de 333.334 triángulos finos que cruzan un cuadrado de área 14400
/// (lado 120), con series de 1000 muestras.
fn bench_fill() {
    const TRIANGLES: usize = 333_334;
    const SAMPLES: usize = 1000;
    const SERIES: usize = 8;
    const SIDE: f64 = 120.0;
    let mut rng = XorShift(0x1234_5678_9abc_def1);
    let mut segments: Vec<Segment> = Vec::with_capacity(TRIANGLES * 4);
    for _ in 0..TRIANGLES {
        let cx = rng.range(-SIDE / 2.0, SIDE / 2.0);
        let cy = rng.range(-SIDE / 2.0, SIDE / 2.0);
        let angle = rng.range(0.0, std::f64::consts::TAU);
        let dir_x = angle.cos();
        let dir_y = angle.sin();
        let normal_x = -dir_y;
        let normal_y = dir_x;
        let half_len = SIDE * 0.7;
        let half_width = 0.025;
        let ax = cx - dir_x * half_len;
        let ay = cy - dir_y * half_len;
        let bx = cx + dir_x * half_len + normal_x * half_width;
        let by = cy + dir_y * half_len + normal_y * half_width;
        let dx = cx + dir_x * half_len - normal_x * half_width;
        let dy = cy + dir_y * half_len - normal_y * half_width;
        segments.push(Segment::Move(Point::new(ax, ay)));
        segments.push(Segment::Line(Point::new(bx, by)));
        segments.push(Segment::Line(Point::new(dx, dy)));
        segments.push(Segment::Close);
    }
    let start = Instant::now();
    let shape = FillShape::new(segments.into_iter()).expect("trazado");
    let build = start.elapsed();

    let mut scratch = Scratch::default();
    let mut ranges = Vec::new();
    let mut total_series = 0.0f64;
    let mut covered_total = 0usize;
    for series in 0..SERIES {
        let angle = (series as f64 + 0.37) * std::f64::consts::TAU / SERIES as f64;
        let dir = Point::new(angle.cos(), angle.sin());
        let half = SIDE / 2.0 / dir.x.abs().max(dir.y.abs());
        let t: Vec<f64> = (0..SAMPLES)
            .map(|i| -half + (2.0 * half) * (i as f64) / (SAMPLES - 1) as f64)
            .collect();
        let run = Run {
            origin: Point::new(0.0, 0.0),
            dir,
            t: &t,
        };
        let series_start = Instant::now();
        shape.cover(&run, FillRule::NonZero, &mut scratch, &mut ranges);
        let elapsed = series_start.elapsed().as_secs_f64() * 1000.0;
        total_series += elapsed;
        covered_total += ranges.iter().map(|r| r.end - r.start).sum::<usize>();
        black_box(&ranges);
    }
    println!("(a) relleno: 333334 triángulos finos, cuadrado 120x120");
    println!(
        "    construir índice: {:.2} ms",
        build.as_secs_f64() * 1000.0
    );
    println!(
        "    por serie (1000 muestras): {:.2} ms de media; meta <= 10 ms; muestras cubiertas {}",
        total_series / SERIES as f64,
        covered_total
    );
}

/// (b) Un millón de rectángulos en rejilla de 1024x1024 para `BoxIndex`.
fn bench_box_index() {
    const SIDE: usize = 1024;
    let mut boxes: Vec<Rect> = Vec::with_capacity(SIDE * SIDE);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let fx = x as f64;
            let fy = y as f64;
            boxes.push(Rect::new(fx, fy, fx + 1.0, fy + 1.0));
        }
    }
    let start = Instant::now();
    let index = BoxIndex::new(&boxes);
    let build = start.elapsed();

    let queries = 64usize;
    let center = Point::new(SIDE as f64 * 0.5, SIDE as f64 * 0.5);
    let mut visited = 0usize;
    let start = Instant::now();
    for q in 0..queries {
        let angle = (q as f64 + 0.5) * std::f64::consts::PI / queries as f64;
        let dir = Point::new(angle.cos(), angle.sin());
        index.query(center, dir, -2000.0, 2000.0, |_| {
            visited += 1;
        });
    }
    let elapsed = start.elapsed();
    black_box(visited);
    println!("(b) BoxIndex: 1048576 rectángulos en rejilla 1024x1024");
    println!(
        "    construir índice: {:.2} ms",
        build.as_secs_f64() * 1000.0
    );
    println!(
        "    por serie (consulta de recta): {:.3} ms de media; meta <= 0.2 ms; visitados {}",
        elapsed.as_secs_f64() * 1000.0 / queries as f64,
        visited
    );
}

/// (c) Malla plegada de 3000x3000 vértices con series de 1000 muestras.
fn bench_mesh() {
    const COLUMNS: u32 = 3000;
    const ROWS: u32 = 3000;
    const SAMPLES: usize = 1000;
    const SERIES: usize = 8;
    let mut vertices: Vec<MeshVertex> = Vec::with_capacity(COLUMNS as usize * ROWS as usize);
    // Plegado en acordeón: la retícula se pliega seis veces en cada eje
    // sobre el cuadrado [10, 110]^2, así que muchas celdas se superponen.
    let fold_x = 500.0f64;
    let fold_y = 500.0f64;
    for row in 0..ROWS {
        let ty = (row as f64) / fold_y;
        let folded_y = 1.0 - (ty.fract() * 2.0 - 1.0).abs();
        let y = 10.0 + 100.0 * folded_y;
        for col in 0..COLUMNS {
            let tx = (col as f64) / fold_x;
            let folded_x = 1.0 - (tx.fract() * 2.0 - 1.0).abs();
            let x = 10.0 + 100.0 * folded_x;
            vertices.push(MeshVertex {
                x: x as f32,
                y: y as f32,
                color: [
                    ((col * 255 / COLUMNS) % 256) as u8,
                    ((row * 255 / ROWS) % 256) as u8,
                    128,
                ],
            });
        }
    }
    let start = Instant::now();
    let shape = MeshShape::new(COLUMNS, ROWS, &vertices).expect("malla");
    let build = start.elapsed();

    let mut scratch = Scratch::default();
    let mut out: Vec<Option<[f32; 3]>> = vec![None; SAMPLES];
    let mut total_series = 0.0f64;
    let mut painted = 0usize;
    for series in 0..SERIES {
        let y = 10.0 + 100.0 * (series as f64 + 0.5) / SERIES as f64;
        let t: Vec<f64> = (0..SAMPLES)
            .map(|i| 10.0 + 100.0 * (i as f64) / (SAMPLES - 1) as f64)
            .collect();
        let run = Run {
            origin: Point::new(0.0, y),
            dir: Point::new(1.0, 0.0),
            t: &t,
        };
        let series_start = Instant::now();
        shape.color(&vertices, &run, &mut scratch, &mut out);
        let elapsed = series_start.elapsed().as_secs_f64() * 1000.0;
        total_series += elapsed;
        painted += out.iter().filter(|slot| slot.is_some()).count();
        black_box(&out);
    }
    println!("(c) malla plegada: 3000x3000 vértices, series de 1000 muestras");
    println!(
        "    construir índice: {:.2} ms",
        build.as_secs_f64() * 1000.0
    );
    println!(
        "    por serie: {:.2} ms de media; meta <= 2 ms; muestras pintadas {}",
        total_series / SERIES as f64,
        painted
    );
}
