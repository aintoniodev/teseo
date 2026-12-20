use super::*;

fn approx(a: f32, b: f32) {
    assert!(
        (a - b).abs() <= 1e-5 * (1.0 + a.abs() + b.abs()),
        "{a} != {b}"
    );
}

fn linear_rgb() -> Arc<Function> {
    let f = Function::from_type2([-10.0, 10.0], &[0.0], &[1.0], 1.0, None)
        .unwrap()
        .gray_to_rgb()
        .unwrap();
    Arc::new(f)
}

fn radial(coords: [f64; 6], domain: [f64; 2], extend: [bool; 2]) -> Shading {
    Shading {
        kind: ShadingKind::Radial {
            coords,
            domain,
            function: linear_rgb(),
            extend,
        },
        background: None,
        bbox: None,
    }
}

fn check_gray(shading: &Shading, x: f64, y: f64, expected: Option<f32>) {
    match (shading.color_at(Point::new(x, y)), expected) {
        (None, None) => {}
        (Some(c), Some(e)) => {
            for v in c {
                approx(v, e);
            }
        }
        (got, exp) => panic!("en ({x},{y}): {got:?} != {exp:?}"),
    }
}

#[test]
fn radial_growing_and_clamp() {
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.0, 1.0], [false, false]);
    check_gray(&s, 0.0, 0.0, Some(0.0));
    check_gray(&s, 0.25, 0.0, Some(0.25));
    check_gray(&s, 0.0, 0.5, Some(0.5));
    check_gray(&s, -0.5, 0.0, Some(0.5));
    check_gray(&s, 1.0, 0.0, Some(1.0));
    check_gray(&s, 1.1, 0.0, None);
    check_gray(&s, 0.0, -2.0, None);

    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.0, 1.0], [true, true]);
    check_gray(&s, 2.0, 0.0, Some(1.0));
    check_gray(&s, 0.5, 0.0, Some(0.5));

    // Radio interior 0 y radio exterior 2.
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 2.0], [0.0, 1.0], [false, true]);
    check_gray(&s, 0.0, 0.0, Some(0.0));
    check_gray(&s, 1.0, 0.0, Some(0.5));
    check_gray(&s, 2.0, 0.0, Some(1.0));
    check_gray(&s, 3.0, 0.0, Some(1.0));
    check_gray(&s, 0.5, 0.0, Some(0.25));
}

#[test]
fn radial_shrinking_and_partial_domain() {
    let s = radial([0.0, 0.0, 2.0, 0.0, 0.0, 0.0], [0.0, 1.0], [true, false]);
    check_gray(&s, 1.0, 0.0, Some(0.5));
    check_gray(&s, 2.5, 0.0, Some(0.0));
    check_gray(&s, 0.0, 0.0, Some(1.0));
    check_gray(&s, 1.5, 0.0, Some(0.25));

    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.2, 0.8], [false, true]);
    check_gray(&s, 0.5, 0.0, Some(0.5));
    check_gray(&s, 0.1, 0.0, Some(0.26));
    check_gray(&s, 0.9, 0.0, Some(0.74));
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.2, 0.8], [false, false]);
    check_gray(&s, 0.9, 0.0, Some(0.74));
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.2, 0.8], [true, false]);
    check_gray(&s, 0.1, 0.0, Some(0.26));
}

#[test]
fn radial_concentric_and_linear() {
    // Dos círculos idénticos no pintan nada: ningún círculo de la familia cruza el punto.
    let s = radial([0.0, 0.0, 1.0, 0.0, 0.0, 1.0], [0.0, 1.0], [false, false]);
    check_gray(&s, 1.0, 0.0, None);
    check_gray(&s, 0.0, 0.0, None);
    let s = radial([0.0, 0.0, 1.0, 0.0, 0.0, 1.0], [0.0, 1.0], [true, false]);
    check_gray(&s, 0.0, 0.0, None);
    let s = radial([0.0, 0.0, 1.0, 0.0, 0.0, 1.0], [0.0, 1.0], [false, true]);
    check_gray(&s, 0.0, 0.0, None);

    // Caso lineal: a = dx^2 + dy^2 - dr^2 = 0.
    let s = radial([0.0, 0.0, 0.0, 1.0, 0.0, 1.0], [0.0, 1.0], [false, true]);
    check_gray(&s, 0.5, 0.0, Some(0.25));
    check_gray(&s, 1.0, 0.0, Some(0.5));
    check_gray(&s, 0.0, 0.0, None);
    check_gray(&s, 0.5, 1.0, Some(1.0));
    check_gray(&s, -1.0, 0.0, None);
    let s = radial([0.0, 0.0, 0.0, 1.0, 0.0, 1.0], [0.0, 1.0], [false, false]);
    check_gray(&s, 0.5, 1.0, None);
}

#[test]
fn radial_two_roots_and_extend() {
    // Círculos de radio 1 desplazados: el punto de intersección está en s=0 y s=1.
    let s = radial([0.0, 0.0, 1.0, 1.0, 0.0, 1.0], [0.0, 1.0], [false, false]);
    check_gray(&s, 0.5, 3.0f64.sqrt() / 2.0, Some(1.0));
    // Fuera del círculo final: solo con Extend[1].
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.0, 1.0], [false, false]);
    check_gray(&s, 3.0, 0.0, None);
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.0, 1.0], [false, true]);
    check_gray(&s, 3.0, 0.0, Some(1.0));
}

#[test]
fn radial_domain_maps_circle_parameter() {
    // Con Domain [2 5], la función se evalúa en t = 2 + 3s.
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [2.0, 5.0], [true, true]);
    check_gray(&s, 0.0, 0.0, Some(2.0));
    check_gray(&s, 0.25, 0.0, Some(2.75));
    check_gray(&s, 0.5, 0.0, Some(3.5));
    check_gray(&s, 1.0, 0.0, Some(5.0));
    check_gray(&s, 2.0, 0.0, Some(5.0));

    // Extensión por debajo de s = 0 con un círculo que se encoge: r(s) = 2 - s.
    let s = radial([0.0, 0.0, 2.0, 0.0, 0.0, 1.0], [2.0, 5.0], [true, true]);
    check_gray(&s, 1.5, 0.0, Some(3.5));
    check_gray(&s, 2.5, 0.0, Some(2.0));
    let s = radial([0.0, 0.0, 2.0, 0.0, 0.0, 1.0], [2.0, 5.0], [false, false]);
    check_gray(&s, 2.5, 0.0, None);
}

#[test]
fn radial_two_roots_filters_each_root() {
    // Círculos no anidados de radio 1 con centros (0,0) y (1,0).
    // El punto (1, sqrt(3)/2) está en las familias s = 0,5 y s = 1,5.
    // La raíz mayor queda fuera de [0,1] y Extend[1] es falso; la menor vale.
    let s = radial([0.0, 0.0, 1.0, 1.0, 0.0, 1.0], [0.0, 1.0], [false, false]);
    check_gray(&s, 1.0, 3.0f64.sqrt() / 2.0, Some(0.5));
    // Con Extend[1] verdadero gana la mayor y se usa t1.
    let s = radial([0.0, 0.0, 1.0, 1.0, 0.0, 1.0], [0.0, 1.0], [false, true]);
    check_gray(&s, 1.0, 3.0f64.sqrt() / 2.0, Some(1.0));
}

fn brute_radial_parameter(
    p: Point,
    coords: [f64; 6],
    domain: [f64; 2],
    extend: [bool; 2],
    tangent_margin: f64,
) -> (Option<f64>, bool) {
    let [x0, y0, r0, x1, y1, r1] = coords;
    let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
    let g = |s: f64| -> f64 {
        let cx = x0 + s * dx;
        let cy = y0 + s * dy;
        ((p.x - cx).powi(2) + (p.y - cy).powi(2)).sqrt() - (r0 + s * dr)
    };
    let g_and_derivative = |s: f64| -> (f64, f64) {
        let cx = x0 + s * dx;
        let cy = y0 + s * dy;
        let dist = ((p.x - cx).powi(2) + (p.y - cy).powi(2)).sqrt();
        let value = dist - (r0 + s * dr);
        let derivative = if dist == 0.0 {
            f64::NAN
        } else {
            ((cx - p.x) * dx + (cy - p.y) * dy) / dist - dr
        };
        (value, derivative)
    };

    const GRID_MIN: f64 = -6.0;
    const GRID_MAX: f64 = 7.0;
    const GRID_STEPS: usize = 13_000;
    let step = (GRID_MAX - GRID_MIN) / GRID_STEPS as f64;
    let mut values = Vec::with_capacity(GRID_STEPS + 1);
    let mut near_tangent = false;
    for i in 0..=GRID_STEPS {
        let s = GRID_MIN + i as f64 * step;
        let (value, derivative) = g_and_derivative(s);
        values.push(value);
        if value.abs() < tangent_margin && derivative.abs() < tangent_margin {
            near_tangent = true;
        }
    }

    let mut roots = Vec::new();
    for (i, &v) in values.iter().enumerate() {
        if v == 0.0 {
            roots.push(GRID_MIN + i as f64 * step);
        }
    }
    for i in 0..GRID_STEPS {
        let a = values[i];
        let b = values[i + 1];
        if (a < 0.0 && b > 0.0) || (a > 0.0 && b < 0.0) {
            let mut lo = GRID_MIN + i as f64 * step;
            let mut hi = GRID_MIN + (i + 1) as f64 * step;
            let mut flo = a;
            for _ in 0..80 {
                let mid = 0.5 * (lo + hi);
                let fm = g(mid);
                if fm == 0.0 {
                    lo = mid;
                    hi = mid;
                    break;
                }
                if (flo < 0.0 && fm < 0.0) || (flo > 0.0 && fm > 0.0) {
                    lo = mid;
                    flo = fm;
                } else {
                    hi = mid;
                }
            }
            roots.push(0.5 * (lo + hi));
        }
    }

    let valid = |s: f64| -> bool {
        if !s.is_finite() {
            return false;
        }
        let radius = r0 + s * dr;
        if !radius.is_finite() || radius < 0.0 {
            return false;
        }
        if s < 0.0 {
            extend[0]
        } else if s > 1.0 {
            extend[1]
        } else {
            true
        }
    };
    let best = roots
        .into_iter()
        .filter(|&s| valid(s))
        .fold(None::<f64>, |acc, s| {
            Some(acc.map_or(s, |best| best.max(s)))
        });
    let parameter = best.map(|s| {
        if s < 0.0 {
            domain[0]
        } else if s > 1.0 {
            domain[1]
        } else {
            domain[0] + s * (domain[1] - domain[0])
        }
    });
    (parameter, near_tangent)
}

fn unit(st: &mut u64) -> f64 {
    rng(st) as f64 / (1u64 << 53) as f64
}

#[test]
fn radial_matches_brute_force() {
    // Margen para descartar puntos casi tangentes en la búsqueda por rejilla.
    const TANGENT_MARGIN: f64 = 0.002;
    let mut st = 0x5eed_1234_9abc_def0u64;
    let mut configs = 0usize;
    let mut checked = 0usize;
    let mut discarded = 0usize;
    let mut total = 0usize;
    while configs < 240 {
        let x0 = -0.8 + 1.6 * unit(&mut st);
        let y0 = -0.8 + 1.6 * unit(&mut st);
        let x1 = -0.8 + 1.6 * unit(&mut st);
        let y1 = -0.8 + 1.6 * unit(&mut st);
        let r0 = 0.2 + 1.0 * unit(&mut st);
        let r1 = 0.2 + 1.0 * unit(&mut st);
        let coords = [x0, y0, r0, x1, y1, r1];
        let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
        let a = dx * dx + dy * dy - dr * dr;
        if a.abs() < 0.3 {
            continue;
        }
        let t0 = -2.0 + 4.0 * unit(&mut st);
        let t1 = t0 + 0.25 + 3.0 * unit(&mut st);
        let domain = [t0, t1];
        let extend = [(rng(&mut st) & 1) == 0, (rng(&mut st) & 1) == 0];
        configs += 1;

        for kind in 0..2 {
            let p = if kind == 0 {
                let mut s_ref = -0.5 + 2.0 * unit(&mut st);
                let mut radius = r0 + s_ref * dr;
                let mut tries = 0;
                while radius <= 0.05 && tries < 20 {
                    s_ref = -0.5 + 2.0 * unit(&mut st);
                    radius = r0 + s_ref * dr;
                    tries += 1;
                }
                if radius <= 0.05 {
                    continue;
                }
                let angle = std::f64::consts::TAU * unit(&mut st);
                let cx = x0 + s_ref * dx;
                let cy = y0 + s_ref * dy;
                Point::new(cx + radius * angle.cos(), cy + radius * angle.sin())
            } else {
                Point::new(-2.0 + 4.0 * unit(&mut st), -2.0 + 4.0 * unit(&mut st))
            };
            let (expected, near_tangent) =
                brute_radial_parameter(p, coords, domain, extend, TANGENT_MARGIN);
            total += 1;
            if near_tangent {
                discarded += 1;
                continue;
            }
            let got = radial_parameter(p, coords, domain, extend);
            match (got, expected) {
                (None, None) => {}
                (Some(g), Some(e)) => assert!(
                    (g - e).abs() <= 1e-6 * (1.0 + g.abs() + e.abs()),
                    "en ({}, {}): {g} != {e}",
                    p.x,
                    p.y
                ),
                (got, expected) => {
                    panic!("en ({}, {}): {got:?} != {expected:?}", p.x, p.y)
                }
            }
            checked += 1;
        }
    }
    assert!(configs >= 200);
    assert!(checked >= 200);
    assert!(
        discarded * 20 <= total,
        "se descartaron {discarded} de {total} puntos, más del 5 %"
    );
    eprintln!(
        "fuerza bruta radial: {configs} configuraciones, {checked} puntos comprobados, {discarded} descartados de {total}"
    );
}

#[test]
fn color_at_type1() {
    let f = Function::from_type4(
        b"{ 0.5 }",
        &[[0.0, 1.0], [0.0, 1.0]],
        &[[0.0, 1.0], [0.0, 1.0], [0.0, 1.0]],
    )
    .unwrap();
    let s = Shading {
        kind: ShadingKind::FunctionBased {
            domain: [0.0, 1.0, 0.0, 1.0],
            matrix: Matrix::identity(),
            function: Arc::new(f),
        },
        background: Some([0.1, 0.2, 0.3]),
        bbox: Some(Rect::new(0.0, 0.0, 1.0, 1.0)),
    };
    let c = s.color_at(Point::new(0.25, 0.75)).unwrap();
    approx(c[0], 0.25);
    approx(c[1], 0.75);
    approx(c[2], 0.5);
    assert!(s.color_at(Point::new(-0.01, 0.5)).is_none());
    assert!(s.color_at(Point::new(0.5, 1.01)).is_none());
    assert!(s.color_at(Point::new(0.0, 0.0)).is_some());
    assert!(s.color_at(Point::new(1.0, 1.0)).is_some());
}

struct BitWriter {
    bytes: Vec<u8>,
    current: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            current: 0,
            bits: 0,
        }
    }

    fn write(&mut self, value: u64, bits: u32) {
        for i in (0..bits).rev() {
            let bit = ((value >> i) & 1) as u8;
            self.current = (self.current << 1) | bit;
            self.bits += 1;
            if self.bits == 8 {
                self.bytes.push(self.current);
                self.current = 0;
                self.bits = 0;
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.current <<= 8 - self.bits;
            self.bytes.push(self.current);
        }
        self.bytes
    }
}

#[test]
fn handmade_3x3_mesh() {
    let x_raw = [0u8, 32, 64, 96, 128, 160, 192, 224, 255];
    let y_raw = [0u8, 64, 128, 16, 80, 144, 32, 96, 160];
    let r_raw = [0u8, 17, 34, 51, 68, 85, 102, 119, 136];
    let g_raw = [255u8, 240, 210, 180, 150, 120, 90, 60, 30];
    let b_raw = [10u8, 20, 30, 40, 50, 60, 70, 80, 90];
    let mut bytes = Vec::new();
    for i in 0..9 {
        bytes.push(x_raw[i]);
        bytes.push(y_raw[i]);
        bytes.push(r_raw[i]);
        bytes.push(g_raw[i]);
        bytes.push(b_raw[i]);
    }
    let params = MeshParams {
        bits_per_coordinate: 8,
        bits_per_component: 8,
        components: 3,
        decode: vec![(0.0, 10.0), (0.0, 20.0), (0.0, 1.0), (0.0, 1.0), (0.0, 1.0)],
        vertices_per_row: 3,
    };
    let mesh = LatticeMesh::decode(&bytes, &params).unwrap();
    assert_eq!(mesh.columns, 3);
    assert_eq!(mesh.rows, 3);
    assert_eq!(mesh.vertices.len(), 9);
    for i in 0..9 {
        let v = mesh.vertices.get(i);
        let ex = (x_raw[i] as f64 * 10.0 / 255.0) as f32;
        let ey = (y_raw[i] as f64 * 20.0 / 255.0) as f32;
        assert_eq!(v.x, ex);
        assert_eq!(v.y, ey);
        assert_eq!(v.color, [r_raw[i], g_raw[i], b_raw[i]]);
    }
}

fn rng(st: &mut u64) -> u64 {
    *st = st
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *st >> 11
}

#[test]
fn random_general_and_fast_mesh() {
    let mut st = 0xfeed_beef_cafe_1234u64;
    let cols = 7u32;
    let rows = 5u32;

    // 12 + 12 + 5·3 = 39 bits por vértice: no es múltiplo de 8.
    let bits_c = 12u32;
    let bits_k = 5u32;
    let mut w = BitWriter::new();
    for _ in 0..(cols * rows) {
        w.write(rng(&mut st) & ((1 << bits_c) - 1), bits_c);
        w.write(rng(&mut st) & ((1 << bits_c) - 1), bits_c);
        for _ in 0..3 {
            w.write(rng(&mut st) & ((1 << bits_k) - 1), bits_k);
        }
    }
    let bytes = w.finish();
    let params = MeshParams {
        bits_per_coordinate: bits_c,
        bits_per_component: bits_k,
        components: 3,
        decode: vec![(0.0, 1.0); 5],
        vertices_per_row: cols,
    };
    match LatticeMesh::decode(&bytes, &params) {
        Err(Error::Unsupported(message)) => {
            assert!(message.contains("39"), "{message}");
            assert!(message.contains("múltiplos de 8"), "{message}");
        }
        other => panic!(
            "se esperaba Error::Unsupported, llegó {:?}",
            other.map(|mesh| (mesh.columns, mesh.rows, mesh.vertices.len()))
        ),
    }
    assert!(matches!(
        decode_mesh(&bytes, &params, true),
        Err(Error::Unsupported(_))
    ));

    // General byte-alineado: 12 + 12 + 8·3 = 48 bits = 6 bytes por vértice.
    let bits_c = 12u32;
    let bits_k = 8u32;
    let mut w = BitWriter::new();
    let mut raw = Vec::new();
    for _ in 0..(cols * rows) {
        let x = rng(&mut st) & ((1 << bits_c) - 1);
        let y = rng(&mut st) & ((1 << bits_c) - 1);
        let r = rng(&mut st) & ((1 << bits_k) - 1);
        let g = rng(&mut st) & ((1 << bits_k) - 1);
        let b = rng(&mut st) & ((1 << bits_k) - 1);
        w.write(x, bits_c);
        w.write(y, bits_c);
        w.write(r, bits_k);
        w.write(g, bits_k);
        w.write(b, bits_k);
        raw.push((x, y, r, g, b));
    }
    let bytes = w.finish();
    assert_eq!(bytes.len(), cols as usize * rows as usize * 6);
    let params = MeshParams {
        bits_per_coordinate: bits_c,
        bits_per_component: bits_k,
        components: 3,
        decode: vec![
            (-2.0, 3.0),
            (0.0, 100.0),
            (0.0, 1.0),
            (0.0, 1.0),
            (0.0, 1.0),
        ],
        vertices_per_row: cols,
    };
    let mesh = LatticeMesh::decode(&bytes, &params).unwrap();
    assert_eq!((mesh.columns, mesh.rows, mesh.vertices.len()), (7, 5, 35));
    for (i, &(x, y, r, g, b)) in raw.iter().enumerate() {
        let v = mesh.vertices.get(i);
        let ex = (-2.0 + x as f64 * 5.0 / 4095.0) as f32;
        let ey = (y as f64 * 100.0 / 4095.0) as f32;
        assert_eq!(v.x, ex);
        assert_eq!(v.y, ey);
        let max = 255.0;
        assert_eq!(v.color[0], ((r as f64 / max) * 255.0 + 0.5).floor() as u8);
        assert_eq!(v.color[1], ((g as f64 / max) * 255.0 + 0.5).floor() as u8);
        assert_eq!(v.color[2], ((b as f64 / max) * 255.0 + 0.5).floor() as u8);
    }
    assert_eq!(
        mesh.vertices.to_vec(),
        decode_mesh(&bytes, &params, true)
            .unwrap()
            .vertices
            .to_vec()
    );

    // Camino rápido: 16/8/RGB y el general dan exactamente lo mismo.
    let cols = 11u32;
    let rows = 7u32;
    let mut bytes = Vec::new();
    for _ in 0..(cols * rows * 7) {
        bytes.push((rng(&mut st) & 0xff) as u8);
    }
    let params = MeshParams {
        bits_per_coordinate: 16,
        bits_per_component: 8,
        components: 3,
        decode: vec![(-1.0, 1.0), (0.0, 50.0), (0.0, 1.0), (0.0, 1.0), (0.0, 1.0)],
        vertices_per_row: cols,
    };
    let fast = LatticeMesh::decode(&bytes, &params).unwrap();
    let general = decode_mesh(&bytes, &params, true).unwrap();
    assert_eq!(fast.columns, 11);
    assert_eq!(fast.rows, 7);
    assert!(matches!(fast.vertices, MeshVertices::Packed(_)));
    assert_eq!(fast.vertices.to_vec(), general.vertices.to_vec());
    assert_eq!(fast.vertices.len(), 77);
}

#[test]
fn gray_mesh_and_invalid_params() {
    let mut bytes = Vec::new();
    for i in 0..8u8 {
        bytes.push(i * 20);
        bytes.push(i * 10);
        bytes.push(i * 30);
    }
    let params = MeshParams {
        bits_per_coordinate: 8,
        bits_per_component: 8,
        components: 1,
        decode: vec![(0.0, 1.0), (0.0, 1.0), (0.0, 1.0)],
        vertices_per_row: 4,
    };
    let mesh = LatticeMesh::decode(&bytes, &params).unwrap();
    assert_eq!((mesh.columns, mesh.rows, mesh.vertices.len()), (4, 2, 8));
    for i in 0..8u8 {
        assert_eq!(
            mesh.vertices.get(i as usize).color,
            [i * 30, i * 30, i * 30]
        );
    }

    let bad = |bits_c: u32, bits_k: u32, comp: usize, dec: usize, vpr: u32| {
        decode_mesh(
            &bytes,
            &MeshParams {
                bits_per_coordinate: bits_c,
                bits_per_component: bits_k,
                components: comp,
                decode: vec![(0.0, 1.0); dec],
                vertices_per_row: vpr,
            },
            true,
        )
        .is_err()
    };
    assert!(bad(0, 8, 3, 5, 4));
    assert!(bad(33, 8, 3, 5, 4));
    assert!(bad(8, 0, 3, 5, 4));
    assert!(bad(8, 17, 3, 5, 4));
    assert!(bad(8, 8, 2, 4, 4));
    assert!(bad(8, 8, 3, 4, 4));
    assert!(bad(8, 8, 3, 5, 0));
    assert!(bad(8, 8, 3, 5, 1));
    assert!(bad(8, 8, 3, 5, 5));

    let empty = MeshParams {
        bits_per_coordinate: 8,
        bits_per_component: 8,
        components: 3,
        decode: vec![(0.0, 1.0); 5],
        vertices_per_row: 2,
    };
    assert!(LatticeMesh::decode(&[], &empty).is_err());
    assert!(LatticeMesh::decode(&[0, 1, 2], &empty).is_err());
}

#[test]
fn hostile_mesh_no_panic_or_huge_alloc() {
    let mut st = 0x0123_4567_89ab_cdefu64;
    let bits_c = [0u32, 1, 7, 16, 31, 32, 33];
    let bits_k = [0u32, 1, 8, 15, 16, 17];
    let comps = [0usize, 1, 2, 3];
    let vprs = [0u32, 1, 2, 3, 7, 1000, u32::MAX];
    for _ in 0..1200 {
        let len = (rng(&mut st) % 120) as usize;
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            bytes.push((rng(&mut st) & 0xff) as u8);
        }
        let bc = bits_c[(rng(&mut st) as usize) % bits_c.len()];
        let bk = bits_k[(rng(&mut st) as usize) % bits_k.len()];
        let comp = comps[(rng(&mut st) as usize) % comps.len()];
        let vpr = vprs[(rng(&mut st) as usize) % vprs.len()];
        let dec_len = if rng(&mut st) & 1 == 0 {
            2 + comp
        } else {
            (rng(&mut st) as usize) % 8
        };
        let params = MeshParams {
            bits_per_coordinate: bc,
            bits_per_component: bk,
            components: comp,
            decode: vec![(-10.0, 10.0); dec_len],
            vertices_per_row: vpr,
        };
        if let Ok(mesh) = LatticeMesh::decode(&bytes, &params) {
            assert_eq!(mesh.columns, vpr);
            assert_eq!(
                mesh.vertices.len(),
                mesh.columns as usize * mesh.rows as usize
            );
            // Ninguna reserva puede crecer más que los bits de entrada.
            assert!(mesh.vertices.len() <= bytes.len() * 8 / 3 + 1);
        }
    }
}

fn pdf_with_objects(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut all = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 10] >>".to_vec(),
    ];
    all.extend_from_slice(objects);
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in all.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref_off = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", all.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n",
            all.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn reference(num: u32) -> Obj {
    Obj::Ref(crate::syntax::ObjRef { num, r#gen: 0 })
}

fn check_rgb(shading: &Shading, x: f64, y: f64, expected: [f32; 3]) {
    let got = shading
        .color_at(Point::new(x, y))
        .expect("color en el punto");
    for (g, e) in got.into_iter().zip(expected) {
        approx(g, e);
    }
}

#[test]
fn parse_type1_default_domain_and_matrix() {
    let program = b"{ pop 0.25 0.5 0.75 }";
    let mut function_body = format!(
        "<< /FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1] /Length {} >>\nstream\n",
        program.len()
    )
    .into_bytes();
    function_body.extend_from_slice(program);
    function_body.extend_from_slice(b"\nendstream");
    let objects = vec![
        b"<< /ShadingType 1 /ColorSpace /DeviceRGB /Matrix [2 0 0 3 10 20] /Function 5 0 R >>"
            .to_vec(),
        function_body,
    ];
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&objects)).unwrap();
    let shading = Shading::parse(&doc, &reference(4)).unwrap();
    let ShadingKind::FunctionBased {
        domain,
        matrix,
        function,
    } = &shading.kind
    else {
        panic!("se esperaba sombreado FunctionBased");
    };
    assert_eq!(*domain, [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(*matrix, Matrix::new(2.0, 0.0, 0.0, 3.0, 10.0, 20.0));
    assert_eq!(function.inputs(), 2);
    assert_eq!(function.outputs(), 3);
    check_rgb(&shading, 0.5, 0.5, [0.25, 0.5, 0.75]);
    assert!(shading.color_at(Point::new(-0.1, 0.5)).is_none());
}

#[test]
fn parse_type3_gray_extend_and_referenced_function() {
    let objects = vec![
        b"<< /ShadingType 3 /ColorSpace /DeviceGray /Coords [0 0 0 0 0 1] /Function 5 0 R /Extend [true false] >>".to_vec(),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >>".to_vec(),
    ];
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&objects)).unwrap();
    let shading = Shading::parse(&doc, &reference(4)).unwrap();
    let ShadingKind::Radial {
        coords,
        domain,
        function,
        extend,
    } = &shading.kind
    else {
        panic!("se esperaba sombreado Radial");
    };
    assert_eq!(*coords, [0.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
    assert_eq!(*domain, [0.0, 1.0]);
    assert_eq!(*extend, [true, false]);
    assert_eq!(function.inputs(), 1);
    assert_eq!(function.outputs(), 3);
    check_rgb(&shading, 0.5, 0.0, [0.5, 0.5, 0.5]);
    check_rgb(&shading, 0.0, 0.0, [0.0, 0.0, 0.0]);
    assert!(shading.color_at(Point::new(2.0, 0.0)).is_none());
}

#[test]
fn parse_type3_array_of_three_functions() {
    let objects = vec![
        b"<< /ShadingType 3 /ColorSpace /DeviceRGB /Coords [0 0 0 0 0 1] /Function [5 0 R 6 0 R 7 0 R] >>".to_vec(),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [0.5] /N 1 >>".to_vec(),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >>".to_vec(),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [0.5] /C1 [1] /N 1 >>".to_vec(),
    ];
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&objects)).unwrap();
    let shading = Shading::parse(&doc, &reference(4)).unwrap();
    let ShadingKind::Radial { function, .. } = &shading.kind else {
        panic!("se esperaba sombreado Radial");
    };
    assert_eq!(function.inputs(), 1);
    assert_eq!(function.outputs(), 3);
    check_rgb(&shading, 0.5, 0.0, [0.25, 0.5, 0.75]);
    check_rgb(&shading, 0.0, 0.0, [0.0, 0.0, 0.5]);
}

#[test]
fn parse_type5_mesh_16_8_rgb() {
    let vertices: [(u16, u16, u8, u8, u8); 6] = [
        (0x0000, 0x0000, 0, 0, 0),
        (0xffff, 0xffff, 255, 0, 128),
        (0x8000, 0x4000, 255, 255, 255),
        (0x4000, 0xc000, 10, 20, 30),
        (0xc000, 0x2000, 40, 50, 60),
        (0x2000, 0x8000, 70, 80, 90),
    ];
    let mut data = Vec::new();
    for (x, y, r, g, b) in vertices {
        data.extend_from_slice(&x.to_be_bytes());
        data.extend_from_slice(&y.to_be_bytes());
        data.push(r);
        data.push(g);
        data.push(b);
    }
    let mut body = format!(
        "<< /ShadingType 5 /ColorSpace /DeviceRGB /BitsPerCoordinate 16 /BitsPerComponent 8 /VerticesPerRow 3 /Decode [0 10 0 20 0 1 0 1 0 1] /Length {} >>\nstream\n",
        data.len()
    )
    .into_bytes();
    body.extend_from_slice(&data);
    body.extend_from_slice(b"\nendstream");
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&[body])).unwrap();
    let shading = Shading::parse(&doc, &reference(4)).unwrap();
    let ShadingKind::LatticeMesh {
        columns,
        rows,
        vertices,
    } = &shading.kind
    else {
        panic!("se esperaba sombreado LatticeMesh");
    };
    assert_eq!((*columns, *rows), (3, 2));
    assert_eq!(vertices.len(), 6);
    assert_eq!(
        vertices.get(0),
        MeshVertex {
            x: 0.0,
            y: 0.0,
            color: [0, 0, 0],
        }
    );
    assert_eq!(
        vertices.get(1),
        MeshVertex {
            x: 10.0,
            y: 20.0,
            color: [255, 0, 128],
        }
    );
    let decode =
        |raw: u16, lo: f64, hi: f64| -> f32 { (lo + raw as f64 * (hi - lo) / 65535.0) as f32 };
    assert_eq!(vertices.get(2).color, [255, 255, 255]);
    assert_eq!(vertices.get(2).x, decode(0x8000, 0.0, 10.0));
    assert_eq!(vertices.get(2).y, decode(0x4000, 0.0, 20.0));
    assert_eq!(
        vertices.get(3),
        MeshVertex {
            x: decode(0x4000, 0.0, 10.0),
            y: decode(0xc000, 0.0, 20.0),
            color: [10, 20, 30],
        }
    );
}

#[test]
fn reject_unsupported_shading_type_and_color_space() {
    let objects = vec![
        b"<< /ShadingType 8 >>".to_vec(),
        b"<< /ShadingType 1 /ColorSpace /DeviceCMYK >>".to_vec(),
    ];
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&objects)).unwrap();
    assert!(matches!(
        Shading::parse(&doc, &reference(4)),
        Err(Error::Unsupported(ref m)) if m.contains("ShadingType 8")
    ));
    assert!(matches!(
        Shading::parse(&doc, &reference(5)),
        Err(Error::Unsupported(ref m)) if m.contains("ColorSpace")
    ));
}

#[test]
fn shading_null_values_are_treated_as_missing() {
    let program = b"{ pop 0.1 0.2 0.3 }";
    let mut function_body = format!(
        "<< /FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1] /Length {} >>\nstream\n",
        program.len()
    )
    .into_bytes();
    function_body.extend_from_slice(program);
    function_body.extend_from_slice(b"\nendstream");
    let objects = vec![
        b"<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain null /Matrix null /Function 5 0 R >>"
            .to_vec(),
        function_body,
        b"<< /ShadingType 1 /ColorSpace /DeviceRGB /Function null >>".to_vec(),
        b"<< /ShadingType 1 /ColorSpace /DeviceRGB /Function 99 0 R >>".to_vec(),
        b"<< /ShadingType null >>".to_vec(),
    ];
    let doc = crate::document::Document::from_bytes(pdf_with_objects(&objects)).unwrap();
    let shading = Shading::parse(&doc, &reference(4)).unwrap();
    let ShadingKind::FunctionBased { domain, matrix, .. } = &shading.kind else {
        panic!("se esperaba sombreado FunctionBased");
    };
    assert_eq!(*domain, [0.0, 1.0, 0.0, 1.0]);
    assert_eq!(*matrix, Matrix::identity());
    check_rgb(&shading, 0.5, 0.5, [0.1, 0.2, 0.3]);
    assert!(matches!(
        Shading::parse(&doc, &reference(6)),
        Err(Error::Missing("Function"))
    ));
    assert!(matches!(
        Shading::parse(&doc, &reference(7)),
        Err(Error::Missing("Function"))
    ));
    assert!(matches!(
        Shading::parse(&doc, &reference(8)),
        Err(Error::Missing("ShadingType"))
    ));
}
