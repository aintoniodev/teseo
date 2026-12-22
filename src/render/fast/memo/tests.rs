//! Pruebas del camino memorizado.

use super::compile;
use super::recognize;
use crate::function::{Function, FunctionKind};
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pages::{PageInfo, Rotate};
use crate::render::{self, Mode, Options};
use crate::scene::{
    Blend, Clip, FillRule, Group, MatrixId, Node, NodeId, Op, Paint, PathBuilder, PathId, Scene,
    ShadingId, SoftMask, State, StateId, StrokeStyle,
};
use crate::shading::{Shading, ShadingKind};
use crate::syntax::Dict;
use crate::view::View;
use std::sync::Arc;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1) ^ 0x9E37_79B9_7F4A_7C15)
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

    fn pick<T: Copy>(&mut self, values: &[T]) -> T {
        values[(self.next() as usize) % values.len()]
    }

    fn b(&mut self, p: f64) -> bool {
        self.unit() < p
    }
}

const BLENDS: [Blend; 16] = [
    Blend::Normal,
    Blend::Multiply,
    Blend::Screen,
    Blend::Overlay,
    Blend::Darken,
    Blend::Lighten,
    Blend::ColorDodge,
    Blend::ColorBurn,
    Blend::HardLight,
    Blend::SoftLight,
    Blend::Difference,
    Blend::Exclusion,
    Blend::Hue,
    Blend::Saturation,
    Blend::Color,
    Blend::Luminosity,
];

pub(super) fn page_view(side: u32) -> View {
    let page = PageInfo {
        media_box: Rect::new(0.0, 0.0, 1000.0, 1000.0),
        crop_box: Rect::new(0.0, 0.0, 1000.0, 1000.0),
        rotate: Rotate::Deg0,
        user_unit: 1.0,
        resources: Arc::new(Dict::new()),
        contents: Vec::new(),
        group: None,
        annots: None,
    };
    View::new(&page, side)
}

fn type2(c0: [f64; 3], c1: [f64; 3], n: f64) -> Arc<Function> {
    Arc::new(Function {
        kind: FunctionKind::Type2 {
            domain: [0.0, 1.0],
            c0: c0.to_vec(),
            c1: c1.to_vec(),
            n,
            range: None,
        },
    })
}

fn radial_shading(scene: &mut Scene, c0: [f64; 3], c1: [f64; 3]) -> ShadingId {
    let shading = Shading {
        kind: ShadingKind::Radial {
            coords: [500.0, 500.0, 0.0, 500.0, 500.0, 520.0],
            domain: [0.0, 1.0],
            function: type2(c0, c1, 1.3),
            extend: [true, true],
        },
        background: None,
        bbox: None,
    };
    scene.add_shading(shading)
}

fn diamond_path() -> crate::scene::PathData {
    let mut b = PathBuilder::new();
    b.move_to(Point::new(500.0, 80.0));
    b.line_to(Point::new(930.0, 500.0));
    b.line_to(Point::new(500.0, 920.0));
    b.line_to(Point::new(70.0, 500.0));
    b.close();
    b.finish()
}

fn blob_path() -> crate::scene::PathData {
    let mut b = PathBuilder::new();
    b.move_to(Point::new(500.0, 120.0));
    b.cubic_to(
        Point::new(760.0, 120.0),
        Point::new(900.0, 300.0),
        Point::new(880.0, 520.0),
    );
    b.cubic_to(
        Point::new(860.0, 800.0),
        Point::new(620.0, 920.0),
        Point::new(360.0, 860.0),
    );
    b.cubic_to(
        Point::new(150.0, 800.0),
        Point::new(80.0, 480.0),
        Point::new(180.0, 300.0),
    );
    b.cubic_to(
        Point::new(260.0, 160.0),
        Point::new(380.0, 120.0),
        Point::new(500.0, 120.0),
    );
    b.close();
    b.finish()
}

fn zigzag_path() -> crate::scene::PathData {
    let mut b = PathBuilder::new();
    b.move_to(Point::new(120.0, 180.0));
    for i in 1..=8 {
        let x = 120.0 + f64::from(i) * 95.0;
        let y = if i % 2 == 0 { 180.0 } else { 820.0 };
        b.line_to(Point::new(x, y));
    }
    b.finish()
}

struct Paths {
    blob: PathId,
    diamond: PathId,
    rect: PathId,
    zigzag: PathId,
}

fn build_paths(scene: &mut Scene) -> Paths {
    let blob = scene.add_path(blob_path());
    let diamond = scene.add_path(diamond_path());
    let mut rb = PathBuilder::new();
    rb.rect(Rect::new(160.0, 160.0, 840.0, 840.0));
    let rect = scene.add_path(rb.finish());
    let zigzag = scene.add_path(zigzag_path());
    Paths {
        blob,
        diamond,
        rect,
        zigzag,
    }
}

fn random_state(
    scene: &mut Scene,
    rng: &mut Rng,
    mask: Option<NodeId>,
    clip: Option<crate::scene::ClipId>,
) -> StateId {
    let blend = rng.pick(&BLENDS);
    let alpha = rng.pick(&[0.35, 0.5, 0.7, 0.85, 1.0]);
    let soft_mask = if rng.b(0.3) {
        mask.map(|node| SoftMask {
            params: None,
            node,
            to_node: Matrix::identity(),
        })
    } else {
        None
    };
    scene.add_state(State {
        clip,
        blend,
        fill_alpha: alpha,
        stroke_alpha: alpha,
        soft_mask,
    })
}

fn leaf_ops(
    scene: &mut Scene,
    rng: &mut Rng,
    paths: &Paths,
    shade: ShadingId,
    mask: Option<NodeId>,
    clip: Option<crate::scene::ClipId>,
) -> Vec<Op> {
    let style = scene.add_stroke(StrokeStyle {
        width: 28.0,
        cap: crate::scene::LineCap::Round,
        join: crate::scene::LineJoin::Round,
        miter_limit: 10.0,
        dash: Vec::new(),
        dash_phase: 0.0,
    });
    let paint_a = scene.add_paint(Paint::Rgb([0.85, 0.25, 0.2]));
    let paint_b = scene.add_paint(Paint::Rgb([0.2, 0.45, 0.9]));
    let paint_c = scene.add_paint(Paint::Rgb([0.25, 0.75, 0.35]));
    let paint_stroke = scene.add_paint(Paint::Rgb([0.12, 0.05, 0.25]));
    let p1 = if rng.b(0.5) {
        paths.blob
    } else {
        paths.diamond
    };
    let p2 = if rng.b(0.5) {
        paths.rect
    } else {
        paths.diamond
    };
    let mut ops = Vec::new();
    let s1 = random_state(scene, rng, mask, clip);
    ops.push(Op::Fill {
        path: p1,
        to_node: MatrixId(0),
        rule: FillRule::NonZero,
        paint: rng.pick(&[paint_a, paint_b, paint_c]),
        state: s1,
    });
    let s2 = random_state(scene, rng, mask, clip);
    ops.push(Op::Fill {
        path: p2,
        to_node: MatrixId(0),
        rule: if rng.b(0.3) {
            FillRule::EvenOdd
        } else {
            FillRule::NonZero
        },
        paint: rng.pick(&[paint_b, paint_c, paint_a]),
        state: s2,
    });
    if rng.b(0.7) {
        let s3 = random_state(scene, rng, mask, clip);
        ops.push(Op::Shade {
            shading: shade,
            to_node: MatrixId(0),
            state: s3,
        });
    }
    let s4 = random_state(scene, rng, mask, None);
    ops.push(Op::Stroke {
        path: paths.zigzag,
        to_node: MatrixId(0),
        style,
        paint: paint_stroke,
        state: s4,
    });
    ops
}

fn random_placement(rng: &mut Rng, cx: f64, cy: f64) -> Matrix {
    let scale = 0.42 + rng.unit() * 0.16;
    let angle = (rng.unit() * 2.0 - 1.0) * std::f64::consts::PI * 0.45;
    let (sn, cs) = angle.sin_cos();
    let a = scale * cs;
    let b = scale * sn;
    let c = -scale * sn;
    let d = scale * cs;
    let e = cx - (a * 500.0 + c * 500.0);
    let f = cy - (b * 500.0 + d * 500.0);
    Matrix::new(a, b, c, d, e, f)
}

fn make_mask(scene: &mut Scene) -> NodeId {
    let rad = radial_shading(scene, [1.0, 1.0, 1.0], [0.0, 0.0, 0.0]);
    let st = scene.add_state(State::default());
    scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group: Some(Group {
            isolated: false,
            knockout: false,
        }),
        ops: vec![Op::Shade {
            shading: rad,
            to_node: MatrixId(0),
            state: st,
        }],
    })
}

fn make_scene(seed: u64, with_own_group: bool, depth: usize) -> Scene {
    let mut rng = Rng::new(seed);
    let mut scene = Scene::new();
    let paths = build_paths(&mut scene);
    let mask_node = make_mask(&mut scene);
    let shade = radial_shading(&mut scene, [0.95, 0.6, 0.2], [0.1, 0.25, 0.65]);
    let normal = scene.add_state(State::default());
    let mut cp = PathBuilder::new();
    cp.move_to(Point::new(500.0, 40.0));
    cp.line_to(Point::new(960.0, 500.0));
    cp.line_to(Point::new(500.0, 960.0));
    cp.line_to(Point::new(40.0, 500.0));
    cp.close();
    let clip_path = scene.add_path(cp.finish());
    let clip_id = if rng.b(0.6) {
        Some(scene.add_clip(Clip {
            parent: None,
            path: clip_path,
            to_node: Matrix::identity(),
            rule: FillRule::NonZero,
        }))
    } else {
        None
    };
    let leaf_mask = if rng.b(0.5) { Some(mask_node) } else { None };
    let ops = leaf_ops(&mut scene, &mut rng, &paths, shade, leaf_mask, clip_id);
    let leaf_group = if with_own_group {
        Some(Group {
            isolated: true,
            knockout: false,
        })
    } else {
        None
    };
    let leaf = scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group: leaf_group,
        ops,
    });
    let mut prev = leaf;
    for _level in 0..depth {
        let mut ops = Vec::with_capacity(4);
        let centers = [
            (250.0, 250.0),
            (750.0, 250.0),
            (750.0, 750.0),
            (250.0, 750.0),
        ];
        for &(cx, cy) in &centers {
            let m = random_placement(&mut rng, cx, cy);
            let to_node = scene.add_matrix(m);
            let child_is_group = scene.nodes[prev.index()].group.is_some();
            let state = if child_is_group {
                random_state(&mut scene, &mut rng, Some(mask_node), clip_id)
            } else {
                normal
            };
            ops.push(Op::Child {
                node: prev,
                to_node,
                state,
            });
        }
        prev = scene.add_node(Node {
            bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
            group: Some(Group {
                isolated: true,
                knockout: false,
            }),
            ops,
        });
    }
    let root = scene.root.index();
    let top = scene.add_matrix(Matrix::scale(0.9, 0.9));
    scene.nodes[root].ops.push(Op::Child {
        node: prev,
        to_node: top,
        state: normal,
    });
    scene
}

pub(super) fn image_diff(a: &Image, b: &Image) -> (f64, u8) {
    let mut d: Vec<u8> = a
        .rgb
        .iter()
        .zip(&b.rgb)
        .map(|(&x, &y)| x.abs_diff(y))
        .collect();
    let mean = d.iter().map(|&v| f64::from(v)).sum::<f64>() / d.len() as f64;
    d.sort_unstable();
    let p99 = d[d.len() * 99 / 100];
    (mean, p99)
}

fn render_pair(scene: &Scene, side: u32, samples: u32) -> (Image, Image) {
    let view = page_view(side);
    let exact = render::render(
        scene,
        &view,
        &Options {
            mode: Mode::Exact { samples, seed: 10 },
        },
    )
    .expect("modo exacto");
    let fast = render::render(scene, &view, &Options { mode: Mode::Fast }).expect("camino rápido");
    (exact, fast)
}

#[test]
fn random_repeated_groups_match_exact() {
    let mut worst_mean = 0.0f64;
    let mut worst_p99 = 0u8;
    for case in 0..40u64 {
        let depth = 2 + (case as usize % 5);
        let own_group = case % 2 == 0;
        let scene = make_scene(1000 + case * 37, own_group, depth);
        let view = page_view(60);
        assert!(
            recognize(&scene, &view).is_some(),
            "caso {case}: no se reconoció"
        );
        let (exact, fast) = render_pair(&scene, 60, 64);
        let (mean, p99) = image_diff(&exact, &fast);
        worst_mean = worst_mean.max(mean);
        worst_p99 = worst_p99.max(p99);
        assert!(
            mean <= 1.0 && p99 <= 8,
            "caso {case} (niveles {depth}, grupo propio {own_group}): media {mean:.3}, p99 {p99}"
        );
    }
    eprintln!("peor media {worst_mean:.3}, peor p99 {worst_p99}");
}

fn simple_group_scene(group: Option<Group>, bbox: Option<Rect>) -> Scene {
    let mut scene = Scene::new();
    let mut b = PathBuilder::new();
    b.rect(Rect::new(100.0, 100.0, 900.0, 900.0));
    let path = scene.add_path(b.finish());
    let paint = scene.add_paint(Paint::Rgb([0.5, 0.2, 0.1]));
    let state = scene.add_state(State::default());
    let leaf = scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group: None,
        ops: vec![Op::Fill {
            path,
            to_node: MatrixId(0),
            rule: FillRule::NonZero,
            paint,
            state,
        }],
    });
    let mut ops = Vec::new();
    for &(x, y) in &[(0.0, 0.0), (500.0, 0.0), (0.0, 500.0), (500.0, 500.0)] {
        let m = scene.add_matrix(Matrix::scale(0.5, 0.5).then(Matrix::translate(x, y)));
        ops.push(Op::Child {
            node: leaf,
            to_node: m,
            state,
        });
    }
    let g = scene.add_node(Node { bbox, group, ops });
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Child {
        node: g,
        to_node: MatrixId(0),
        state,
    });
    scene
}

#[test]
fn broken_conditions_return_none() {
    let view = page_view(60);
    let good = make_scene(1000, true, 2);
    assert!(recognize(&good, &view).is_some());
    let mut not_isolated = good.clone();
    for node in &mut not_isolated.nodes {
        if let Some(g) = &mut node.group {
            g.isolated = false;
        }
    }
    assert!(recognize(&not_isolated, &view).is_none());
    let mut knockout = good.clone();
    for node in &mut knockout.nodes {
        if let Some(g) = &mut node.group {
            g.knockout = true;
        }
    }
    assert!(recognize(&knockout, &view).is_none());
    let mut no_bbox = good.clone();
    for node in &mut no_bbox.nodes {
        if node.group.is_some() {
            node.bbox = None;
        }
    }
    assert!(recognize(&no_bbox, &view).is_none());
}

#[test]
fn non_repeated_scenes_return_none() {
    let view = page_view(60);
    let mut single = Scene::new();
    let mut b = PathBuilder::new();
    b.rect(Rect::new(0.0, 0.0, 800.0, 800.0));
    let path = single.add_path(b.finish());
    let paint = single.add_paint(Paint::Rgb([0.3, 0.4, 0.5]));
    let state = single.add_state(State::default());
    let leaf = single.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group: Some(Group {
            isolated: true,
            knockout: false,
        }),
        ops: vec![Op::Fill {
            path,
            to_node: MatrixId(0),
            rule: FillRule::NonZero,
            paint,
            state,
        }],
    });
    let root = single.root.index();
    single.nodes[root].ops.push(Op::Child {
        node: leaf,
        to_node: MatrixId(0),
        state,
    });
    assert!(recognize(&single, &view).is_none());
    let empty = Scene::new();
    assert!(recognize(&empty, &view).is_none());
}

fn first_group_with_child(scene: &Scene) -> usize {
    scene
        .nodes
        .iter()
        .position(|n| {
            n.group.is_some_and(|g| g.isolated)
                && n.ops.iter().any(|o| matches!(o, Op::Child { .. }))
        })
        .expect("grupo")
}

#[test]
fn unsupported_conditions_return_none() {
    let view = page_view(60);
    let mut bad = simple_group_scene(
        Some(Group {
            isolated: true,
            knockout: false,
        }),
        Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
    );
    let root_idx = bad.root.index();
    let group_id = match bad.nodes[root_idx].ops[0] {
        Op::Child { node, .. } => node,
        _ => panic!(),
    };
    let multiply = bad.add_state(State {
        blend: Blend::Multiply,
        ..State::default()
    });
    let Op::Child { state, .. } = &mut bad.nodes[group_id.index()].ops[0] else {
        panic!();
    };
    *state = multiply;
    assert!(recognize(&bad, &view).is_none());

    let mut bad_op = make_scene(1001, true, 2);
    let first_group = first_group_with_child(&bad_op);
    let bad_state = bad_op.add_state(State::default());
    bad_op.nodes[first_group].ops.push(Op::Image {
        image: crate::scene::ImageId(0),
        to_node: MatrixId(0),
        state: bad_state,
    });
    assert!(recognize(&bad_op, &view).is_none());

    let mut bad_mask = make_scene(55, true, 2);
    let mask_id = bad_mask.nodes.iter().position(|n| {
        n.group.is_some_and(|g| !g.isolated) && n.ops.iter().any(|o| matches!(o, Op::Shade { .. }))
    });
    let mask_id = mask_id.expect("máscara");
    bad_mask.nodes[mask_id].group = Some(Group {
        isolated: false,
        knockout: true,
    });
    assert!(recognize(&bad_mask, &view).is_none());

    let mut bad_matrix = make_scene(56, true, 2);
    let zero = bad_matrix.add_matrix(Matrix::scale(0.0, 0.0));
    let child_idx = first_group_with_child(&bad_matrix);
    for op in &mut bad_matrix.nodes[child_idx].ops {
        if let Op::Child { to_node, .. } = op {
            *to_node = zero;
        }
    }
    assert!(recognize(&bad_matrix, &view).is_none());
}

pub(super) fn fixed_placement(cx: f64, cy: f64, scale: f64, degrees: f64) -> Matrix {
    let angle = degrees.to_radians();
    let (sn, cs) = angle.sin_cos();
    let a = scale * cs;
    let b = scale * sn;
    let c = -scale * sn;
    let d = scale * cs;
    let e = cx - (a * 500.0 + c * 500.0);
    let f = cy - (b * 500.0 + d * 500.0);
    Matrix::new(a, b, c, d, e, f)
}

pub(super) fn radial_mask_node(scene: &mut Scene) -> NodeId {
    let inner = Function {
        kind: FunctionKind::Type2 {
            domain: [0.0, 1.0],
            c0: vec![1.0],
            c1: vec![0.0],
            n: 1.5,
            range: None,
        },
    };
    let function = Arc::new(Function {
        kind: FunctionKind::GrayToRgb {
            inner: Box::new(inner),
        },
    });
    let shading = scene.add_shading(Shading {
        kind: ShadingKind::Radial {
            coords: [500.0, 500.0, 0.0, 500.0, 500.0, 520.0],
            domain: [0.0, 1.0],
            function,
            extend: [true, true],
        },
        background: None,
        bbox: None,
    });
    let state = scene.add_state(State::default());
    scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group: Some(Group {
            isolated: false,
            knockout: false,
        }),
        ops: vec![Op::Shade {
            shading,
            to_node: MatrixId(0),
            state,
        }],
    })
}

/// Cadena de `depth` grupos aislados repetidos: cada nivel coloca dos copias
/// reducidas y solapadas del inferior con `blend` (y máscara suave si se pide);
/// el nodo base coloca dos veces una hoja con un disco degradado. Las formas se
/// ven pequeñas en la página, que es donde la caché debe coincidir con el
/// dibujo exacto.
pub(super) fn pyramid_scene(blend: Blend, with_mask: bool, depth: usize) -> Scene {
    let mut scene = Scene::new();
    let mask_node = with_mask.then(|| radial_mask_node(&mut scene));
    let normal = scene.add_state(State::default());
    // Un disco con degradado que no llega al borde de la hoja.
    let shade = scene.add_shading(Shading {
        kind: ShadingKind::Radial {
            coords: [500.0, 500.0, 0.0, 500.0, 500.0, 430.0],
            domain: [0.0, 1.0],
            function: type2([0.95, 0.6, 0.2], [0.1, 0.25, 0.65], 1.3),
            extend: [true, false],
        },
        background: None,
        bbox: None,
    });
    let leaf = scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group: None,
        ops: vec![Op::Shade {
            shading: shade,
            to_node: MatrixId(0),
            state: normal,
        }],
    });
    let base_placements = [
        fixed_placement(430.0, 470.0, 0.55, 0.0),
        fixed_placement(580.0, 540.0, 0.5, 25.0),
    ];
    let mut base_ops = Vec::new();
    for matrix in base_placements {
        let to_node = scene.add_matrix(matrix);
        base_ops.push(Op::Child {
            node: leaf,
            to_node,
            state: normal,
        });
    }
    let isolated = Some(Group {
        isolated: true,
        knockout: false,
    });
    let mut below = scene.add_node(Node {
        bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        group: isolated,
        ops: base_ops,
    });
    let soft_mask = mask_node.map(|node| SoftMask {
        params: None,
        node,
        to_node: Matrix::identity(),
    });
    let level_state = scene.add_state(State {
        clip: None,
        blend,
        fill_alpha: 0.85,
        stroke_alpha: 0.85,
        soft_mask,
    });
    let placements = [
        scene.add_matrix(fixed_placement(400.0, 450.0, 0.55, 12.0)),
        scene.add_matrix(fixed_placement(600.0, 560.0, 0.55, -21.0)),
    ];
    for _ in 0..depth {
        let ops = placements
            .iter()
            .map(|&to_node| Op::Child {
                node: below,
                to_node,
                state: level_state,
            })
            .collect();
        below = scene.add_node(Node {
            bbox: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
            group: isolated,
            ops,
        });
    }
    let root_matrix = scene.add_matrix(Matrix::identity());
    let root = scene.root.index();
    scene.nodes[root].ops.push(Op::Child {
        node: below,
        to_node: root_matrix,
        state: normal,
    });
    scene
}

/// Diferencia del color medio por canal entre dos imágenes.
fn channel_bias(a: &Image, b: &Image) -> [f64; 3] {
    let mut sums = [0.0f64; 3];
    for (pa, pb) in a
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .zip(b.rgb.as_chunks::<3>().0)
    {
        for ch in 0..3 {
            sums[ch] += f64::from(pb[ch]) - f64::from(pa[ch]);
        }
    }
    let n = (a.rgb.len() / 3) as f64;
    sums.map(|s| s / n)
}

#[test]
fn lod_cache_blend_modes_and_soft_mask_match_exact() {
    let mut cases: Vec<(Blend, bool, usize)> = Vec::new();
    for depth in [1, 2, 4, 7] {
        cases.extend(BLENDS.iter().map(|&b| (b, false, depth)));
        cases.extend(BLENDS.iter().map(|&b| (b, true, depth)));
    }
    for (blend, with_mask, depth) in cases {
        let scene = pyramid_scene(blend, with_mask, depth);
        let view = page_view(128);
        // Con menos de 256 hojas solo va por la pirámide lo que no mezcla.
        assert_eq!(
            recognize(&scene, &view).is_some(),
            depth >= 7 || (blend == Blend::Normal && !with_mask),
            "ruta inesperada {blend:?} máscara {with_mask} niveles {depth}"
        );
        let exact = render::render(
            &scene,
            &view,
            &Options {
                mode: Mode::Exact {
                    samples: 256,
                    seed: 7,
                },
            },
        )
        .expect("modo exacto");
        let fast =
            render::render(&scene, &view, &Options { mode: Mode::Fast }).expect("camino rápido");
        let (mean, p99) = image_diff(&exact, &fast);
        let bias = channel_bias(&exact, &fast);
        assert!(
            mean <= 2.1 && p99 <= 8 && bias.iter().all(|b| b.abs() <= 1.0),
            "{blend:?} máscara {with_mask} niveles {depth}: media {mean:.3}, p99 {p99}, sesgo {bias:?}"
        );
    }
}

/// Con pocas hojas, una plantilla que mezcla o enmascara no se compone sobre
/// medias: va por el camino general.
#[test]
fn a_small_chain_that_blends_is_not_averaged() {
    let view = page_view(128);
    let pyramid = |blend, mask, depth| {
        let scene = pyramid_scene(blend, mask, depth);
        compile::compile(&scene, &view).is_some_and(|plan| plan.pyramid.is_some())
    };
    assert!(!pyramid(Blend::Multiply, false, 3));
    assert!(!pyramid(Blend::Normal, true, 3));
    assert!(pyramid(Blend::Normal, false, 3));
    assert!(pyramid(Blend::Multiply, false, 7));
}
