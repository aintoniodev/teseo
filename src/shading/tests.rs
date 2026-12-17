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
    check_gray(&s, 0.1, 0.0, None);
    check_gray(&s, 0.9, 0.0, Some(0.8));
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.2, 0.8], [false, false]);
    check_gray(&s, 0.9, 0.0, None);
    let s = radial([0.0, 0.0, 0.0, 0.0, 0.0, 1.0], [0.2, 0.8], [true, false]);
    check_gray(&s, 0.1, 0.0, Some(0.2));
}

#[test]
fn radial_concentric_and_linear() {
    // Círculos concéntricos iguales: un punto del borde pertenece a todos.
    let s = radial([0.0, 0.0, 1.0, 0.0, 0.0, 1.0], [0.0, 1.0], [false, false]);
    check_gray(&s, 1.0, 0.0, Some(1.0));
    check_gray(&s, 0.0, 0.0, None);
    let s = radial([0.0, 0.0, 1.0, 0.0, 0.0, 1.0], [0.0, 1.0], [true, false]);
    check_gray(&s, 0.0, 0.0, Some(0.0));
    let s = radial([0.0, 0.0, 1.0, 0.0, 0.0, 1.0], [0.0, 1.0], [false, true]);
    check_gray(&s, 0.0, 0.0, Some(1.0));

    // Caso lineal: a = dx^2 + dy^2 - dr^2 = 0.
    let s = radial([0.0, 0.0, 0.0, 1.0, 0.0, 1.0], [0.0, 1.0], [false, true]);
    check_gray(&s, 0.5, 0.0, Some(0.25));
    check_gray(&s, 1.0, 0.0, Some(0.5));
    check_gray(&s, 0.0, 0.0, Some(1.0));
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
        let v = mesh.vertices[i];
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
    // General: 12 bits de coordenada, 5 de componente, 7x5 vértices.
    let bits_c = 12u32;
    let bits_k = 5u32;
    let cols = 7u32;
    let rows = 5u32;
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
        let v = mesh.vertices[i];
        let ex = (-2.0 + x as f64 * 5.0 / 4095.0) as f32;
        let ey = (y as f64 * 100.0 / 4095.0) as f32;
        assert_eq!(v.x, ex);
        assert_eq!(v.y, ey);
        let max = 31.0;
        assert_eq!(v.color[0], ((r as f64 / max) * 255.0 + 0.5).floor() as u8);
        assert_eq!(v.color[1], ((g as f64 / max) * 255.0 + 0.5).floor() as u8);
        assert_eq!(v.color[2], ((b as f64 / max) * 255.0 + 0.5).floor() as u8);
    }
    assert_eq!(
        mesh.vertices,
        decode_mesh(&bytes, &params, true).unwrap().vertices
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
    assert_eq!(fast.vertices, general.vertices);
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
        assert_eq!(mesh.vertices[i as usize].color, [i * 30, i * 30, i * 30]);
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
