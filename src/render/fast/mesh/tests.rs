//! Pruebas de la aceleración de mallas contra el modo exacto.

use super::accel;
use crate::geom::{Matrix, Rect};
use crate::image::Image;
use crate::render::{self, Mode, Options};
use crate::scene::{
    Blend, Clip, ClipId, FillRule, Group, MatrixId, Node, Op, Paint, PathBuilder, Scene, ShadingId,
    SoftMask, State,
};
use crate::shading::{MeshVertex, Shading, ShadingKind};
use crate::view::View;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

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

fn view_of(width: u32, height: u32) -> View {
    View {
        width,
        height,
        page_to_pixel: Matrix::identity(),
    }
}

fn fast(scene: &Scene, view: &View) -> Image {
    render::render(scene, view, &Options { mode: Mode::Fast }).expect("camino rápido")
}

fn exact(scene: &Scene, view: &View, samples: u32, seed: u32) -> Image {
    render::render(
        scene,
        view,
        &Options {
            mode: Mode::Exact { samples, seed },
        },
    )
    .expect("modo exacto")
}

fn compare(got: &Image, want: &Image) -> (f64, f64) {
    assert_eq!((got.width, got.height), (want.width, want.height));
    assert_eq!(got.rgb.len(), want.rgb.len());
    let mut total = 0.0f64;
    let mut diffs = Vec::with_capacity(got.rgb.len());
    for (a, b) in got.rgb.iter().zip(want.rgb.iter()) {
        let d = f64::from(a.abs_diff(*b));
        total += d;
        diffs.push(d);
    }
    diffs.sort_by(|a, b| a.total_cmp(b));
    let mean = total / diffs.len() as f64;
    let p99 = diffs[(diffs.len() * 99) / 100].min(diffs[diffs.len() - 1]);
    (mean, p99)
}

fn assert_close(got: &Image, want: &Image, label: &str) {
    let (mean, p99) = compare(got, want);
    assert!(mean <= 1.0, "{label}: media {mean} > 1");
    assert!(p99 <= 8.0, "{label}: p99 {p99} > 8");
}

fn pixel(image: &Image, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * image.width + x) * 3) as usize;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

fn folded_vertices(
    rng: &mut Rng,
    cols: u32,
    rows: u32,
    area: Rect,
    phase: f64,
    fold: f64,
) -> Vec<MeshVertex> {
    let w = area.width();
    let h = area.height();
    let mut out = Vec::with_capacity((cols * rows) as usize);
    let jitter = rng.range(0.01, 0.08);
    for j in 0..rows {
        let v = f64::from(j) / f64::from(rows - 1);
        for i in 0..cols {
            let u = f64::from(i) / f64::from(cols - 1);
            let dx = 0.35 * (v * 6.3 + u * 4.1 + phase).sin()
                + 0.22 * (u * 11.0 + phase).sin() * (v * 7.0).cos();
            let dy = 0.35 * (u * 5.7 - v * 3.9 + phase).cos()
                + 0.22 * (v * 10.0 + phase).sin() * (u * 8.0).cos();
            let px = u + fold * dx + rng.range(-jitter, jitter);
            let py = v + fold * dy + rng.range(-jitter, jitter);
            let x = (area.x0() + px * w) as f32;
            let y = (area.y0() + py * h) as f32;
            let cr = 0.5 + 0.5 * (u * 9.0 + v * 5.0 + phase).sin();
            let cg = 0.5 + 0.5 * (u * 4.0 - v * 8.0 + 2.0 * phase).cos();
            let cb = 0.5 + 0.5 * (u * 7.0 * v + phase * 3.0).sin();
            let q = |t: f64| (t.clamp(0.0, 1.0) * 255.0).round() as u8;
            out.push(MeshVertex {
                x,
                y,
                color: [q(cr), q(cg), q(cb)],
            });
        }
    }
    out
}

fn add_mesh_shading(
    scene: &mut Scene,
    cols: u32,
    rows: u32,
    vertices: Vec<MeshVertex>,
) -> ShadingId {
    scene.add_shading(Shading {
        kind: ShadingKind::LatticeMesh {
            columns: cols,
            rows,
            vertices: vertices.into(),
        },
        background: None,
        bbox: None,
    })
}

fn pair_scene(
    cols: u32,
    rows: u32,
    first: Vec<MeshVertex>,
    second: Vec<MeshVertex>,
    blend: Blend,
    alpha: f32,
    with_mask: bool,
) -> Scene {
    let mut scene = Scene::new();
    let shade0 = add_mesh_shading(&mut scene, cols, rows, first);
    let shade1 = add_mesh_shading(&mut scene, cols, rows, second);
    let base_state = scene.add_state(State::default());
    let mask_node = with_mask.then(|| {
        scene.add_node(Node {
            bbox: None,
            group: None,
            ops: vec![Op::Shade {
                shading: shade0,
                to_node: MatrixId(0),
                state: base_state,
            }],
        })
    });
    let state1 = scene.add_state(State {
        blend,
        fill_alpha: alpha,
        soft_mask: mask_node.map(|node| SoftMask {
            node,
            to_node: Matrix::identity(),
        }),
        ..State::default()
    });
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading: shade0,
        to_node: MatrixId(0),
        state: base_state,
    });
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading: shade1,
        to_node: MatrixId(0),
        state: state1,
    });
    scene.validate().expect("escena válida");
    scene
}

#[test]
fn thirty_random_folded_mesh_cases_match_exact() {
    let mut rng = Rng::new(0x5eed_1234);
    let width = 24u32;
    let height = 24u32;
    let view = view_of(width, height);
    let area = Rect::new(-2.0, -2.0, width as f64 + 2.0, height as f64 + 2.0);
    for case in 0..30u32 {
        let cols = 5 + case % 4;
        let rows = 4 + (case / 3) % 4;
        let first = folded_vertices(&mut rng, cols, rows, area, 0.3 + case as f64 * 0.7, 0.55);
        let second = folded_vertices(&mut rng, cols, rows, area, 1.9 + case as f64 * 0.4, 0.55);
        let hue = case & 1 != 0;
        let alpha = if case & 2 != 0 { 0.68 } else { 1.0 };
        let with_mask = case & 4 != 0;
        let blend = if hue { Blend::Hue } else { Blend::Normal };
        let scene = pair_scene(cols, rows, first, second, blend, alpha, with_mask);
        let got = fast(&scene, &view);
        let want = exact(&scene, &view, 64, 7000 + case);
        assert_close(&got, &want, &format!("caso {case}"));
    }
}

#[test]
fn mesh_not_covering_whole_page_matches_exact() {
    let mut rng = Rng::new(42);
    let width = 24u32;
    let height = 24u32;
    let view = view_of(width, height);
    let area = Rect::new(2.0, 3.0, 11.0, 14.0);
    let first = folded_vertices(&mut rng, 3, 3, area, 0.4, 0.15);
    let second = folded_vertices(&mut rng, 3, 3, area, 1.7, 0.15);
    let scene = pair_scene(3, 3, first, second, Blend::Hue, 0.8, true);
    let got = fast(&scene, &view);
    let want = exact(&scene, &view, 64, 55);
    assert_close(&got, &want, "malla parcial");
    assert_eq!(pixel(&got, width - 1, height - 1), [255, 255, 255]);
    assert_eq!(pixel(&want, width - 1, height - 1), [255, 255, 255]);
}

#[test]
fn degenerate_triangles_are_skipped_and_do_not_break_visibility() {
    let mut scene = Scene::new();
    let mut vertices = Vec::new();
    for j in 0..4 {
        for i in 0..4 {
            let x = 2.0 + i as f32 * 5.0;
            let y = 2.0 + j as f32 * 5.0;
            let color = if (i + j) % 2 == 0 {
                [220, 40, 20]
            } else {
                [20, 160, 230]
            };
            vertices.push(MeshVertex { x, y, color });
        }
    }
    // Colapsa varias filas y columnas para crear triángulos degenerados.
    for j in 0..4 {
        vertices[4 + j] = vertices[j];
    }
    for i in 0..4 {
        vertices[8 + i] = vertices[8];
    }
    let shade = add_mesh_shading(&mut scene, 4, 4, vertices);
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading: shade,
        to_node: MatrixId(0),
        state,
    });
    scene.validate().expect("escena válida");
    let view = view_of(24, 24);
    let got = fast(&scene, &view);
    let want = exact(&scene, &view, 64, 88);
    assert_close(&got, &want, "triángulos degenerados");
    assert_ne!(pixel(&got, 5, 5), [255, 255, 255]);
}

#[test]
fn mesh_larger_than_pixel_matches_exact() {
    let vertices = vec![
        MeshVertex {
            x: -1.0,
            y: -1.0,
            color: [255, 0, 0],
        },
        MeshVertex {
            x: 17.0,
            y: -1.0,
            color: [0, 255, 0],
        },
        MeshVertex {
            x: -1.0,
            y: 17.0,
            color: [0, 0, 255],
        },
        MeshVertex {
            x: 17.0,
            y: 17.0,
            color: [240, 240, 40],
        },
    ];
    let mut scene = Scene::new();
    let shade = add_mesh_shading(&mut scene, 2, 2, vertices);
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading: shade,
        to_node: MatrixId(0),
        state,
    });
    let view = view_of(16, 16);
    let got = fast(&scene, &view);
    let want = exact(&scene, &view, 64, 31);
    assert_close(&got, &want, "malla mayor que el píxel");
}

#[test]
fn mesh_smaller_than_pixel_is_not_lost() {
    let mut rng = Rng::new(9);
    let vertices = folded_vertices(&mut rng, 2, 2, Rect::new(5.2, 5.2, 5.8, 5.8), 0.0, 0.0);
    let mut scene = Scene::new();
    let shade = add_mesh_shading(&mut scene, 2, 2, vertices);
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading: shade,
        to_node: MatrixId(0),
        state,
    });
    let view = view_of(16, 16);
    let got = fast(&scene, &view);
    let want = exact(&scene, &view, 128, 17);
    let (mean, p99) = compare(&got, &want);
    assert!(mean <= 1.0, "media {mean}");
    assert!(p99 <= 8.0, "p99 {p99}");
    assert_ne!(pixel(&got, 5, 5), [255, 255, 255]);
    assert_eq!(pixel(&got, 0, 0), [255, 255, 255]);
}

fn rectangle_clip(scene: &mut Scene, rect: Rect, parent: Option<ClipId>) -> ClipId {
    let mut builder = PathBuilder::new();
    builder.rect(rect);
    let path = scene.add_path(builder.finish());
    scene.add_clip(Clip {
        parent,
        path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    })
}

#[test]
fn groups_and_rectangular_clips_match_exact() {
    let mut rng = Rng::new(77);
    let view = view_of(24, 24);
    let area = Rect::new(0.0, 0.0, 24.0, 24.0);
    let first = folded_vertices(&mut rng, 4, 4, area, 0.2, 0.25);
    let second = folded_vertices(&mut rng, 4, 4, area, 2.4, 0.25);
    let mut scene = Scene::new();
    let shade0 = add_mesh_shading(&mut scene, 4, 4, first);
    let shade1 = add_mesh_shading(&mut scene, 4, 4, second);
    let base = scene.add_state(State::default());
    let clip = rectangle_clip(&mut scene, Rect::new(3.0, 2.0, 19.0, 17.0), None);
    let clipped_state = scene.add_state(State {
        clip: Some(clip),
        ..State::default()
    });
    let child = scene.add_node(Node {
        group: Some(Group {
            isolated: true,
            knockout: false,
        }),
        bbox: None,
        ops: vec![Op::Shade {
            shading: shade1,
            to_node: MatrixId(0),
            state: base,
        }],
    });
    let group_state = scene.add_state(State {
        blend: Blend::Hue,
        fill_alpha: 0.75,
        clip: Some(clip),
        ..State::default()
    });
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading: shade0,
        to_node: MatrixId(0),
        state: clipped_state,
    });
    scene.nodes[root.index()].ops.push(Op::Child {
        node: child,
        to_node: MatrixId(0),
        state: group_state,
    });
    scene.validate().expect("escena válida");
    let got = fast(&scene, &view);
    let want = exact(&scene, &view, 64, 123);
    assert_close(&got, &want, "grupos y recortes");
}

#[test]
fn scene_with_other_operations_uses_general_path() {
    let mut scene = Scene::new();
    let mut builder = PathBuilder::new();
    builder.rect(Rect::new(0.0, 0.0, 16.0, 16.0));
    let path = scene.add_path(builder.finish());
    let paint = scene.add_paint(Paint::Rgb([0.2, 0.4, 0.6]));
    let state = scene.add_state(State::default());
    let shade = add_mesh_shading(
        &mut scene,
        2,
        2,
        vec![
            MeshVertex {
                x: 4.0,
                y: 4.0,
                color: [255, 0, 0],
            },
            MeshVertex {
                x: 12.0,
                y: 4.0,
                color: [0, 255, 0],
            },
            MeshVertex {
                x: 4.0,
                y: 12.0,
                color: [0, 0, 255],
            },
            MeshVertex {
                x: 12.0,
                y: 12.0,
                color: [255, 255, 0],
            },
        ],
    );
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Fill {
        path,
        to_node: MatrixId(0),
        rule: FillRule::NonZero,
        paint,
        state,
    });
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading: shade,
        to_node: MatrixId(0),
        state,
    });
    scene.validate().expect("escena válida");
    let view = view_of(16, 16);
    let recognized = accel::recognize(&scene, &view).expect("sin error de reconocimiento");
    assert!(
        recognized.is_none(),
        "no debe reconocerse como solo de mallas"
    );
    let got = fast(&scene, &view);
    let want = exact(&scene, &view, 64, 44);
    assert_close(&got, &want, "escena general");
}

/// Los bytes de un flujo de tipo 5 de 16 bits por coordenada y 8 por
/// componente, con sus parámetros.
fn encoded(vertices: &[MeshVertex], cols: u32) -> (Vec<u8>, crate::shading::MeshParams) {
    let (lo, hi) = (-4.0f64, 28.0f64);
    let mut bytes = Vec::with_capacity(vertices.len() * 7);
    for v in vertices {
        for c in [v.x, v.y] {
            let raw = ((f64::from(c) - lo) / (hi - lo) * 65535.0)
                .round()
                .clamp(0.0, 65535.0);
            bytes.extend_from_slice(&(raw as u16).to_be_bytes());
        }
        bytes.extend_from_slice(&v.color);
    }
    let params = crate::shading::MeshParams {
        bits_per_coordinate: 16,
        bits_per_component: 8,
        components: 3,
        decode: vec![(lo, hi), (lo, hi), (0.0, 1.0), (0.0, 1.0), (0.0, 1.0)],
        vertices_per_row: cols,
    };
    (bytes, params)
}

/// Codifica `vertices` como un flujo de tipo 5 de 16 bits por coordenada y 8
/// por componente y lo lee: da la malla empaquetada y sus vértices ya
/// convertidos, iguales uno a uno.
fn packed_and_decoded(
    vertices: &[MeshVertex],
    cols: u32,
) -> (crate::shading::MeshVertices, Vec<MeshVertex>) {
    let (bytes, params) = encoded(vertices, cols);
    let mesh = crate::shading::LatticeMesh::decode(&bytes, &params).expect("malla");
    assert!(matches!(
        mesh.vertices,
        crate::shading::MeshVertices::Packed(_)
    ));
    let decoded = mesh.vertices.to_vec();
    let plain = crate::shading::MeshVertices::from(decoded.clone());
    assert_eq!(
        mesh.vertices
            .bounds()
            .map(|r| [r.x0(), r.y0(), r.x1(), r.y1()]),
        plain.bounds().map(|r| [r.x0(), r.y0(), r.x1(), r.y1()])
    );
    (mesh.vertices, decoded)
}

#[test]
fn packed_meshes_draw_like_decoded_ones() {
    let mut rng = Rng::new(0x7ac4_e11e);
    let area = Rect::new(-2.0, -2.0, 26.0, 26.0);
    let views = [
        view_of(24, 24),
        View {
            width: 31,
            height: 27,
            page_to_pixel: Matrix::new(1.3, 0.0, 0.0, -1.1, 0.4, 26.0),
        },
        View {
            width: 30,
            height: 30,
            page_to_pixel: Matrix::new(0.9, 0.35, -0.3, 0.95, 6.0, -2.0),
        },
    ];
    for case in 0..6u32 {
        let (cols, rows) = (6 + case % 3, 5 + case % 4);
        let first = folded_vertices(&mut rng, cols, rows, area, 0.5 + case as f64, 0.55);
        let second = folded_vertices(&mut rng, cols, rows, area, 2.1 + case as f64, 0.55);
        let (packed0, decoded0) = packed_and_decoded(&first, cols);
        let (packed1, decoded1) = packed_and_decoded(&second, cols);
        let blend = if case & 1 != 0 {
            Blend::Hue
        } else {
            Blend::Normal
        };
        let mut packed = pair_scene(
            cols,
            rows,
            decoded0.clone(),
            decoded1.clone(),
            blend,
            0.8,
            true,
        );
        for (shade, vertices) in packed.shadings.iter_mut().zip([packed0, packed1]) {
            if let ShadingKind::LatticeMesh { vertices: slot, .. } = &mut shade.kind {
                *slot = vertices;
            }
        }
        let decoded = pair_scene(cols, rows, decoded0, decoded1, blend, 0.8, true);
        for view in &views {
            let got = fast(&packed, view);
            let want = fast(&decoded, view);
            assert_eq!(got.rgb, want.rgb, "caso {case}");
        }
    }
}

/// Rejilla casi lineal (se guarda en el almacén compacto) con unos pocos
/// vértices lanzados lejos, que hacen pliegues y triángulos grandes.
fn lattice_vertices(
    rng: &mut Rng,
    cols: u32,
    rows: u32,
    area: Rect,
    phase: f64,
) -> Vec<MeshVertex> {
    let mut out = Vec::with_capacity((cols * rows) as usize);
    for j in 0..rows {
        let v = f64::from(j) / f64::from(rows - 1);
        for i in 0..cols {
            let u = f64::from(i) / f64::from(cols - 1);
            let x = area.x0() + (u + 0.05 * v * phase.sin()) * area.width();
            let y = area.y0() + (v + 0.05 * u * phase.cos()) * area.height();
            out.push(MeshVertex {
                x: x as f32,
                y: y as f32,
                color: [(i * 8) as u8, (j * 8) as u8, 10 + (i + j) as u8 * 3],
            });
        }
    }
    for _ in 0..2 {
        let index = (rng.next() % u64::from(cols * rows)) as usize;
        out[index].x += rng.range(-0.4, 0.4) as f32 * area.width() as f32;
        out[index].y += rng.range(-0.4, 0.4) as f32 * area.height() as f32;
    }
    out
}

/// Escena de dos mallas compactas (como las del inflado de un flujo grande).
fn compact_scene(rng: &mut Rng, case: u32, area: Rect) -> (Scene, Scene) {
    let (cols, rows) = (25 + case % 3, 30 + case % 4);
    let first = lattice_vertices(rng, cols, rows, area, 0.5 + f64::from(case));
    let second = lattice_vertices(rng, cols, rows, area, 2.1 + f64::from(case));
    let blend = if case & 1 != 0 {
        Blend::Hue
    } else {
        Blend::Normal
    };
    let mut compact = pair_scene(cols, rows, first.clone(), second.clone(), blend, 0.8, true);
    let slots = [encoded(&first, cols), encoded(&second, cols)];
    for (shade, (bytes, params)) in compact.shadings.iter_mut().zip(slots) {
        if let ShadingKind::LatticeMesh { vertices, .. } = &mut shade.kind {
            *vertices = crate::shading::compact_vertices(&bytes, &params).expect("compacta");
        }
    }
    let plain = pair_scene(cols, rows, first, second, blend, 0.8, true);
    (compact, plain)
}

#[test]
fn gpu_meshes_match_cpu_and_repeat() {
    if !super::gpu::available() {
        return;
    }
    let mut rng = Rng::new(0x9b0_c0de);
    let view = view_of(24, 24);
    let area = Rect::new(-2.0, -2.0, 26.0, 26.0);
    for case in 0..8u32 {
        let (scene, _) = compact_scene(&mut rng, case, area);
        let gpu = fast(&scene, &view);
        assert_eq!(gpu.rgb, fast(&scene, &view).rgb, "repetición, caso {case}");
        super::gpu::FORCE_FAILURE.with(|f| f.set(true));
        let cpu = fast(&scene, &view);
        super::gpu::FORCE_FAILURE.with(|f| f.set(false));
        let (mean, p99) = compare(&gpu, &cpu);
        assert!(mean <= 1.5 && p99 <= 24.0, "caso {case}: {mean} {p99}");
    }
}

#[test]
fn gpu_failure_falls_back_to_the_cpu_path() {
    let mut rng = Rng::new(0x51_1ab);
    let view = view_of(24, 24);
    let area = Rect::new(-2.0, -2.0, 26.0, 26.0);
    let (scene, plain) = compact_scene(&mut rng, 3, area);
    super::gpu::FORCE_FAILURE.with(|f| f.set(true));
    let forced = fast(&scene, &view);
    super::gpu::FORCE_FAILURE.with(|f| f.set(false));
    assert_close(&forced, &fast(&plain, &view), "respaldo de la CPU");
}
