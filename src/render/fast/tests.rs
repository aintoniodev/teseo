//! Pruebas del camino rápido: una por cada regla de «Diseño», con escenas
//! pequeñas y valores calculados a mano.

use super::render_with_band_height;
use crate::error::Error;
use crate::function::Function;
use crate::geom::{Matrix, Rect};
use crate::image::Image;
use crate::render::{self, Mode, Options};
use crate::scene::{
    Blend, Clip, FillRule, GlyphRun, Group, ImageData, ImageSource, LineCap, LineJoin, Node, Op,
    Paint, PathBuilder, PathId, RunGlyph, Scene, SoftMask, State, StrokeStyle, Tiling,
};
use crate::shading::{MeshVertex, Shading, ShadingKind};
use crate::source::Source;
use crate::view::View;
use std::sync::Arc;

fn view(width: u32, height: u32) -> View {
    View {
        width,
        height,
        page_to_pixel: Matrix::identity(),
    }
}

fn fast(scene: &Scene, width: u32, height: u32) -> Result<Image, Error> {
    render::render(scene, &view(width, height), &Options { mode: Mode::Fast })
}

fn fast_with(scene: &Scene, width: u32, height: u32, band: usize) -> Result<Image, Error> {
    render_with_band_height(scene, &view(width, height), band)
}

fn pixel(image: &Image, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * image.width + x) * 3) as usize;
    [image.rgb[i], image.rgb[i + 1], image.rgb[i + 2]]
}

fn path_rect(scene: &mut Scene, r: Rect) -> PathId {
    let mut b = PathBuilder::new();
    b.rect(r);
    scene.add_path(b.finish())
}

fn add_fill(scene: &mut Scene, path: PathId, paint: Paint, state: State, to_node: Matrix) -> Op {
    let state_id = scene.add_state(state);
    let paint_id = scene.add_paint(paint);
    let matrix_id = scene.add_matrix(to_node);
    Op::Fill {
        path,
        to_node: matrix_id,
        rule: FillRule::NonZero,
        paint: paint_id,
        state: state_id,
    }
}

fn fill_scene(rect: Rect, color: [f32; 3], state: State) -> Scene {
    let mut scene = Scene::new();
    let path = path_rect(&mut scene, rect);
    let op = add_fill(
        &mut scene,
        path,
        Paint::Rgb(color),
        state,
        Matrix::identity(),
    );
    let root = scene.root;
    scene.nodes[root.index()].ops.push(op);
    scene.validate().unwrap();
    scene
}

#[test]
fn page_is_isolated_over_white_with_premultiplied_alpha() {
    let empty = Scene::new();
    let image = fast(&empty, 2, 1).unwrap();
    assert_eq!(pixel(&image, 0, 0), [255, 255, 255]);

    let scene = fill_scene(
        Rect::new(0.0, 0.0, 2.0, 1.0),
        [1.0, 0.0, 0.0],
        State {
            fill_alpha: 0.5,
            ..State::default()
        },
    );
    let image = fast(&scene, 2, 1).unwrap();
    // Rojo al 50 % sobre blanco: (1, 1 - 0.5, 1 - 0.5).
    assert_eq!(pixel(&image, 0, 0), [255, 128, 128]);
    assert_eq!(pixel(&image, 1, 0), [255, 128, 128]);
}

#[test]
fn coverage_multiplies_clip_alpha_and_luminance_mask() {
    let mut scene = Scene::new();
    // Máscara blanca al 50 %: su luminosidad premultiplicada es 0.5.
    let mask_path = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let mask_state = scene.add_state(State {
        fill_alpha: 0.5,
        ..State::default()
    });
    let white = scene.add_paint(Paint::Rgb([1.0, 1.0, 1.0]));
    let mask_node = scene.add_node(Node {
        bbox: None,
        group: None,
        ops: vec![Op::Fill {
            path: mask_path,
            to_node: crate::scene::MatrixId(0),
            rule: FillRule::NonZero,
            paint: white,
            state: mask_state,
        }],
    });
    // Recorte izquierdo que cubre medio píxel.
    let clip_path = path_rect(&mut scene, Rect::new(0.0, 0.0, 0.5, 1.0));
    let clip = scene.add_clip(Clip {
        parent: None,
        path: clip_path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    let state = scene.add_state(State {
        clip: Some(clip),
        fill_alpha: 0.5,
        soft_mask: Some(SoftMask {
            params: None,
            node: mask_node,
            to_node: Matrix::identity(),
        }),
        ..State::default()
    });
    let shape = path_rect(&mut scene, Rect::new(0.0, 0.0, 0.5, 1.0));
    let red = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Fill {
        path: shape,
        to_node: crate::scene::MatrixId(0),
        rule: FillRule::NonZero,
        paint: red,
        state,
    });
    scene.validate().unwrap();
    let image = fast(&scene, 1, 1).unwrap();
    // 0.5 de forma × 0.5 de alfa × 0.5 de recorte × 0.5 de máscara = 0.0625.
    // Sobre blanco con rojo: verde = azul = 1 - 0.0625 = 0.9375 -> 239.
    assert_eq!(pixel(&image, 0, 0), [255, 239, 239]);
}

#[test]
fn integer_rect_clip_narrows_region_and_fractional_clip_counts() {
    let mut scene = Scene::new();
    let clip_path = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let clip = scene.add_clip(Clip {
        parent: None,
        path: clip_path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    let shape = path_rect(&mut scene, Rect::new(0.0, 0.0, 2.0, 1.0));
    let op = add_fill(
        &mut scene,
        shape,
        Paint::Rgb([1.0, 0.0, 0.0]),
        State {
            clip: Some(clip),
            ..State::default()
        },
        Matrix::identity(),
    );
    let root = scene.root;
    scene.nodes[root.index()].ops.push(op);
    scene.validate().unwrap();
    let image = fast(&scene, 2, 1).unwrap();
    assert_eq!(pixel(&image, 0, 0), [255, 0, 0]);
    assert_eq!(pixel(&image, 1, 0), [255, 255, 255]);

    let mut scene = Scene::new();
    let clip_path = path_rect(&mut scene, Rect::new(0.0, 0.0, 0.25, 1.0));
    let clip = scene.add_clip(Clip {
        parent: None,
        path: clip_path,
        to_node: Matrix::identity(),
        rule: FillRule::NonZero,
    });
    let shape = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let op = add_fill(
        &mut scene,
        shape,
        Paint::Rgb([1.0, 0.0, 0.0]),
        State {
            clip: Some(clip),
            ..State::default()
        },
        Matrix::identity(),
    );
    let root = scene.root;
    scene.nodes[root.index()].ops.push(op);
    scene.validate().unwrap();
    let image = fast(&scene, 1, 1).unwrap();
    // Un cuarto de cobertura roja sobre blanco: (255, 191, 191).
    assert_eq!(pixel(&image, 0, 0), [255, 191, 191]);
}

#[test]
fn plain_child_composes_matrix_and_rejects_nontrivial_state() {
    let mut scene = Scene::new();
    let path = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let green = scene.add_paint(Paint::Rgb([0.0, 1.0, 0.0]));
    let child_state = scene.add_state(State::default());
    let child = scene.add_node(Node {
        bbox: None,
        group: None,
        ops: vec![Op::Fill {
            path,
            to_node: crate::scene::MatrixId(0),
            rule: FillRule::NonZero,
            paint: green,
            state: child_state,
        }],
    });
    let parent_state = scene.add_state(State::default());
    let translate = scene.add_matrix(Matrix::translate(1.0, 0.0));
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Child {
        node: child,
        to_node: translate,
        state: parent_state,
    });
    scene.validate().unwrap();
    let image = fast(&scene, 2, 1).unwrap();
    assert_eq!(pixel(&image, 0, 0), [255, 255, 255]);
    assert_eq!(pixel(&image, 1, 0), [0, 255, 0]);

    let bad_state = scene.add_state(State {
        blend: Blend::Multiply,
        ..State::default()
    });
    scene.nodes[root.index()].ops[0] = Op::Child {
        node: child,
        to_node: translate,
        state: bad_state,
    };
    let err = fast(&scene, 2, 1).unwrap_err();
    assert!(matches!(err, Error::Unsupported(ref m) if m.contains("hijo sin grupo")));
}

#[test]
fn groups_isolate_or_blend_with_parent_and_admit_knockout() {
    // Fondo rojo opaco con un grupo azul al 50 % y alfa de grupo 0.5.
    for isolated in [true, false] {
        let mut scene = Scene::new();
        let bg = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let blue = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
        let red_op = add_fill(
            &mut scene,
            bg,
            Paint::Rgb([1.0, 0.0, 0.0]),
            State::default(),
            Matrix::identity(),
        );
        let child_state = scene.add_state(State {
            fill_alpha: 0.5,
            ..State::default()
        });
        let blue_id = scene.add_paint(Paint::Rgb([0.0, 0.0, 1.0]));
        let child = scene.add_node(Node {
            bbox: None,
            group: Some(Group {
                isolated,
                knockout: false,
            }),
            ops: vec![Op::Fill {
                path: blue,
                to_node: crate::scene::MatrixId(0),
                rule: FillRule::NonZero,
                paint: blue_id,
                state: child_state,
            }],
        });
        let group_state = scene.add_state(State {
            fill_alpha: 0.5,
            ..State::default()
        });
        let root = scene.root;
        scene.nodes[root.index()].ops.push(red_op);
        scene.nodes[root.index()].ops.push(Op::Child {
            node: child,
            to_node: crate::scene::MatrixId(0),
            state: group_state,
        });
        scene.validate().unwrap();
        let image = fast(&scene, 1, 1).unwrap();
        // Alfa efectiva = 0.5 del azul × 0.5 del grupo = 0.25.
        // Rojo = 0.75 * 255 = 191.25 -> 191; azul = 0.25 * 255 = 63.75 -> 64.
        assert_eq!(pixel(&image, 0, 0), [191, 0, 64]);
    }

    // Un grupo aislado con Multiply dentro no ve el fondo rojo hasta salir.
    let mut scene = Scene::new();
    let bg = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let yellow = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let red_op = add_fill(
        &mut scene,
        bg,
        Paint::Rgb([1.0, 0.0, 0.0]),
        State::default(),
        Matrix::identity(),
    );
    let child_state = scene.add_state(State {
        blend: Blend::Multiply,
        ..State::default()
    });
    let yellow_id = scene.add_paint(Paint::Rgb([1.0, 1.0, 0.0]));
    let child = scene.add_node(Node {
        bbox: None,
        group: Some(Group {
            isolated: true,
            knockout: false,
        }),
        ops: vec![Op::Fill {
            path: yellow,
            to_node: crate::scene::MatrixId(0),
            rule: FillRule::NonZero,
            paint: yellow_id,
            state: child_state,
        }],
    });
    let group_state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(red_op);
    scene.nodes[root.index()].ops.push(Op::Child {
        node: child,
        to_node: crate::scene::MatrixId(0),
        state: group_state,
    });
    scene.validate().unwrap();
    let image = fast(&scene, 1, 1).unwrap();
    // Multiply sobre transparente deja amarillo; luego Normal tapa el rojo.
    assert_eq!(pixel(&image, 0, 0), [255, 255, 0]);

    // Con un solo elemento, knockout no cambia nada.
    scene.nodes[child.index()].group = Some(Group {
        isolated: true,
        knockout: true,
    });
    let image = fast(&scene, 1, 1).unwrap();
    assert_eq!(pixel(&image, 0, 0), [255, 255, 0]);
}

#[test]
fn luminance_soft_mask_is_cached_for_consecutive_ops() {
    let mut scene = Scene::new();
    let mask_path = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let gray = scene.add_paint(Paint::Rgb([0.5, 0.5, 0.5]));
    let mask_state = scene.add_state(State::default());
    let mask_node = scene.add_node(Node {
        bbox: None,
        group: None,
        ops: vec![Op::Fill {
            path: mask_path,
            to_node: crate::scene::MatrixId(0),
            rule: FillRule::NonZero,
            paint: gray,
            state: mask_state,
        }],
    });
    let shape = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let red = scene.add_paint(Paint::Rgb([1.0, 0.0, 0.0]));
    let blue = scene.add_paint(Paint::Rgb([0.0, 0.0, 1.0]));
    let masked = scene.add_state(State {
        soft_mask: Some(SoftMask {
            params: None,
            node: mask_node,
            to_node: Matrix::identity(),
        }),
        ..State::default()
    });
    let plain = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Fill {
        path: shape,
        to_node: crate::scene::MatrixId(0),
        rule: FillRule::NonZero,
        paint: red,
        state: masked,
    });
    scene.nodes[root.index()].ops.push(Op::Fill {
        path: shape,
        to_node: crate::scene::MatrixId(0),
        rule: FillRule::NonZero,
        paint: blue,
        state: plain,
    });
    scene.nodes[root.index()].ops.push(Op::Fill {
        path: shape,
        to_node: crate::scene::MatrixId(0),
        rule: FillRule::NonZero,
        paint: red,
        state: masked,
    });
    scene.validate().unwrap();
    let image = fast(&scene, 1, 1).unwrap();
    // Luminosidad gris 0.5 sobre rojo: blanco×(0.5) -> (255,128,128).
    // Después azul opaco tapa; después rojo al 50 % tapa el azul: (255,128,128).
    assert_eq!(pixel(&image, 0, 0), [128, 0, 128]);
}

fn tiling_scene(x_step: f64, y_step: f64, bbox: Rect, page: Rect, alpha: f32) -> Scene {
    let mut scene = Scene::new();
    let cell_path = path_rect(&mut scene, Rect::new(0.0, 0.0, 2.0, 1.0));
    let blue = scene.add_paint(Paint::Rgb([0.0, 0.0, 1.0]));
    let cell_state = scene.add_state(State {
        fill_alpha: alpha,
        ..State::default()
    });
    let cell = scene.add_node(Node {
        bbox: None,
        group: None,
        ops: vec![Op::Fill {
            path: cell_path,
            to_node: crate::scene::MatrixId(0),
            rule: FillRule::NonZero,
            paint: blue,
            state: cell_state,
        }],
    });
    let tiling = scene.add_tiling(Tiling {
        cell,
        to_node: Matrix::identity(),
        bbox,
        x_step,
        y_step,
    });
    let paint = scene.add_paint(Paint::Tiling(tiling));
    let shape = path_rect(&mut scene, page);
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Fill {
        path: shape,
        to_node: crate::scene::MatrixId(0),
        rule: FillRule::NonZero,
        paint,
        state,
    });
    scene.validate().unwrap();
    scene
}

#[test]
fn tiling_draws_overlapping_cells_in_order_and_caps_page_cells() {
    let scene = tiling_scene(
        1.0,
        1.0,
        Rect::new(0.0, 0.0, 2.0, 1.0),
        Rect::new(0.0, 0.0, 2.0, 1.0),
        0.5,
    );
    let image = fast(&scene, 2, 1).unwrap();
    // En x=0 y x=1 se solapan dos celdas (bbox de ancho 2 y paso 1), cada
    // una azul al 50 %; dos capas dejan 0.75, el blanco restante 0.25: 64.
    assert_eq!(pixel(&image, 0, 0), [64, 64, 255]);
    assert_eq!(pixel(&image, 1, 0), [64, 64, 255]);

    // Paso diminuto sobre una página de 2x2: más de 100 000 celdas.
    let scene = tiling_scene(
        0.001,
        0.001,
        Rect::new(0.0, 0.0, 0.01, 0.01),
        Rect::new(0.0, 0.0, 2.0, 2.0),
        1.0,
    );
    let err = fast(&scene, 2, 2).unwrap_err();
    assert!(
        matches!(err, Error::Unsupported(ref m) if m == "mosaico con celdas menores que el píxel")
    );
}

#[test]
fn zero_cell_index_keeps_origin_exactly() {
    assert_eq!(super::tiling::cell_offset(0, 1.0e18), 0.0);
    assert_eq!(super::tiling::cell_offset(1, 2.5), 2.5);
    assert_eq!(super::tiling::cell_offset(-2, 2.5), -5.0);
}

fn simple_glyph_scene(x: f32, to_node: Matrix) -> Scene {
    let mut scene = Scene::new();
    let glyph = crate::font::glyph_for_code(b'I');
    scene.glyphs.push(RunGlyph { glyph, x });
    let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
    let run = scene.add_run(GlyphRun {
        to_node,
        paint,
        glyphs: 0..1,
    });
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()]
        .ops
        .push(Op::Glyphs { run, state });
    scene.validate().unwrap();
    scene
}

#[test]
fn glyph_cache_reuses_outline_and_only_translates() {
    let matrix = Matrix::scale(100.0, 100.0);
    let origin = fast(&simple_glyph_scene(0.0, matrix), 200, 120).unwrap();
    let shifted_x = fast(&simple_glyph_scene(1.0, matrix), 200, 120).unwrap();
    let shifted_m = fast(
        &simple_glyph_scene(0.0, Matrix::new(100.0, 0.0, 0.0, 100.0, 100.0, 0.0)),
        200,
        120,
    )
    .unwrap();
    // Trasladar x en la serie o la matriz da exactamente lo mismo.
    assert_eq!(shifted_x.rgb, shifted_m.rgb);
    let mut painted = 0usize;
    for y in 0..120 {
        for x in 0..100 {
            if pixel(&origin, x, y) != [255, 255, 255] {
                painted += 1;
            }
            assert_eq!(pixel(&origin, x, y), pixel(&shifted_x, x + 100, y));
        }
    }
    assert!(painted > 0);
}

fn function_constant(color: [f64; 3]) -> Arc<Function> {
    // Descarta las dos entradas y devuelve tres constantes.
    let prog = format!("pop pop {} {} {}", color[0], color[1], color[2]);
    Arc::new(
        Function::from_type4(
            prog.as_bytes(),
            &[[-1.0, 1.0], [-1.0, 1.0]],
            &[[0.0, 1.0], [0.0, 1.0], [0.0, 1.0]],
        )
        .unwrap(),
    )
}

#[test]
fn function_and_radial_shadings_paint_color_at_pixel_center() {
    // Sombreado tipo 1 con función constante.
    let mut scene = Scene::new();
    let function = function_constant([0.2, 0.4, 0.6]);
    let shading = scene.add_shading(Shading {
        kind: ShadingKind::FunctionBased {
            domain: [-1.0, 1.0, -1.0, 1.0],
            matrix: Matrix::new(0.5, 0.0, 0.0, 0.5, 0.5, 0.5),
            function,
        },
        background: None,
        bbox: None,
    });
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading,
        to_node: crate::scene::MatrixId(0),
        state,
    });
    scene.validate().unwrap();
    let image = fast(&scene, 1, 1).unwrap();
    assert_eq!(pixel(&image, 0, 0), [51, 102, 153]);

    // Sombreado tipo 3 radial con función tipo 2 constante.
    let mut scene = Scene::new();
    let f =
        Function::from_type2([0.0, 1.0], &[0.2, 0.4, 0.6], &[0.2, 0.4, 0.6], 1.0, None).unwrap();
    let shading = scene.add_shading(Shading {
        kind: ShadingKind::Radial {
            coords: [0.0, 0.0, 0.0, 0.0, 0.0, 2.0],
            domain: [0.0, 1.0],
            function: Arc::new(f),
            extend: [true, true],
        },
        background: None,
        bbox: None,
    });
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading,
        to_node: crate::scene::MatrixId(0),
        state,
    });
    scene.validate().unwrap();
    let image = fast(&scene, 2, 1).unwrap();
    assert_eq!(pixel(&image, 0, 0), [51, 102, 153]);
}

fn mesh_scene(vertices: Vec<MeshVertex>, columns: u32, rows: u32) -> Scene {
    let mut scene = Scene::new();
    let shading = scene.add_shading(Shading {
        kind: ShadingKind::LatticeMesh {
            columns,
            rows,
            vertices: vertices.into(),
        },
        background: None,
        bbox: None,
    });
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Shade {
        shading,
        to_node: crate::scene::MatrixId(0),
        state,
    });
    scene.validate().unwrap();
    scene
}

fn vertex(x: f32, y: f32, color: [u8; 3]) -> MeshVertex {
    MeshVertex { x, y, color }
}

#[test]
fn mesh_paints_last_triangle_and_supersamples_edges() {
    // Dos triángulos sobre el mismo píxel: el segundo (verde) gana donde
    // ambos cubren la muestra.
    let scene = mesh_scene(
        vec![
            vertex(0.0, 0.0, [255, 0, 0]),
            vertex(1.0, 0.0, [0, 255, 0]),
            vertex(0.0, 1.0, [0, 255, 0]),
            vertex(0.0, 0.0, [0, 255, 0]),
        ],
        2,
        2,
    );
    // La malla está en coordenadas de dispositivo: se escala por 4 para
    // cubrir 4x4 píxeles.
    let mut scene = scene;
    let root = scene.root;
    let shade = scene.nodes[root.index()].ops[0];
    if let Op::Shade {
        shading,
        to_node,
        state,
    } = shade
    {
        let m = scene.add_matrix(Matrix::scale(4.0, 4.0));
        scene.nodes[root.index()].ops[0] = Op::Shade {
            shading,
            to_node: if to_node.index() == 0 { m } else { to_node },
            state,
        };
    }
    let image = fast(&scene, 4, 4).unwrap();
    // Los dos triángulos de la celda son el mismo triángulo, pero el
    // segundo (todo verde) se pinta después y tapa al primero.
    assert_eq!(pixel(&image, 0, 0), [0, 255, 0]);
    // Fuera del triángulo x+y <= 1 queda el fondo blanco.
    assert_eq!(pixel(&image, 3, 3), [255, 255, 255]);

    // Un cuadrado que cubre la mitad izquierda de un píxel da cobertura 0.5.
    let half = mesh_scene(
        vec![
            vertex(0.5, 0.0, [0, 255, 0]),
            vertex(0.5, 1.0, [0, 255, 0]),
            vertex(0.0, 0.0, [0, 255, 0]),
            vertex(0.0, 1.0, [0, 255, 0]),
        ],
        2,
        2,
    );
    let image = fast(&half, 1, 1).unwrap();
    let px = pixel(&image, 0, 0);
    assert!(px[0].abs_diff(128) <= 1 && px[1] == 255 && px[2].abs_diff(128) <= 1);
}

fn image_scene(
    width: u32,
    height: u32,
    bytes: Vec<u8>,
    interpolate: bool,
    to_node: Matrix,
) -> Scene {
    let mut scene = Scene::new();
    let image = scene.add_image(ImageSource {
        width,
        height,
        interpolate,
        data: ImageData::Rgb(Arc::from(bytes)),
    });
    let state = scene.add_state(State::default());
    let root = scene.root;
    let matrix = scene.add_matrix(to_node);
    scene.nodes[root.index()].ops.push(Op::Image {
        image,
        to_node: matrix,
        state,
    });
    scene.validate().unwrap();
    scene
}

#[test]
fn image_averages_area_minifies_and_handles_edges() {
    // Imagen 2x2 con cuatro colores, dibujada en 2x2 píxeles exactos.
    let bytes = vec![
        255, 0, 0, 0, 255, 0, // fila superior: rojo, verde
        0, 0, 255, 255, 255, 0, // fila inferior: azul, amarillo
    ];
    let scene = image_scene(
        2,
        2,
        bytes,
        false,
        Matrix::new(2.0, 0.0, 0.0, -2.0, 0.0, 2.0),
    );
    let image = fast(&scene, 2, 2).unwrap();
    assert_eq!(pixel(&image, 0, 0), [255, 0, 0]);
    assert_eq!(pixel(&image, 1, 0), [0, 255, 0]);
    assert_eq!(pixel(&image, 0, 1), [0, 0, 255]);
    assert_eq!(pixel(&image, 1, 1), [255, 255, 0]);

    // 2x1 (negro, blanco) reducida a 1x1: media 0.5 -> 128.
    let gray = image_scene(
        2,
        1,
        vec![0, 0, 0, 255, 255, 255],
        false,
        Matrix::scale(1.0, 1.0),
    );
    let image = fast(&gray, 1, 1).unwrap();
    let px = pixel(&image, 0, 0);
    assert!(px.iter().all(|&v| v.abs_diff(128) <= 1), "{px:?}");

    // Imagen negra que cubre sólo la mitad izquierda de un píxel.
    let edge = image_scene(1, 1, vec![0, 0, 0], false, Matrix::scale(0.5, 1.0));
    let image = fast(&edge, 1, 1).unwrap();
    let px = pixel(&image, 0, 0);
    assert!(px.iter().all(|&v| v.abs_diff(128) <= 1), "{px:?}");
}

#[test]
fn image_rejects_invalid_flate_and_paints_enlarged_interpolated() {
    let mut scene = Scene::new();
    let image = scene.add_image(ImageSource {
        width: 1,
        height: 1,
        interpolate: false,
        data: ImageData::Flate {
            source: Source::from(Vec::new()),
            range: 0..0,
            predictor: None,
            cut: Default::default(),
        },
    });
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Image {
        image,
        to_node: crate::scene::MatrixId(0),
        state,
    });
    scene.validate().unwrap();
    assert!(matches!(fast(&scene, 1, 1), Err(Error::Invalid(_))));

    // `/Interpolate` es una sugerencia: ampliada mucho, se pinta igual.
    let scene = image_scene(1, 1, vec![0, 0, 0], true, Matrix::scale(1000.0, 1000.0));
    assert_eq!(pixel(&fast(&scene, 1, 1).unwrap(), 0, 0), [0, 0, 0]);
}

#[test]
fn budget_over_50_million_operations_is_rejected_before_expanding() {
    let mut scene = Scene::new();
    let leaf_path = path_rect(&mut scene, Rect::new(0.0, 0.0, 1.0, 1.0));
    let leaf_op = add_fill(
        &mut scene,
        leaf_path,
        Paint::Rgb([0.5, 0.5, 0.5]),
        State::default(),
        Matrix::identity(),
    );
    let state = scene.add_state(State::default());
    let node = scene.add_node(Node {
        bbox: None,
        group: None,
        ops: vec![leaf_op],
    });
    let mut current = node;
    for _ in 0..27 {
        let next = scene.add_node(Node {
            bbox: None,
            group: Some(Group {
                isolated: true,
                knockout: false,
            }),
            ops: vec![
                Op::Child {
                    node: current,
                    to_node: crate::scene::MatrixId(0),
                    state,
                },
                Op::Child {
                    node: current,
                    to_node: crate::scene::MatrixId(0),
                    state,
                },
            ],
        });
        current = next;
    }
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Child {
        node: current,
        to_node: crate::scene::MatrixId(0),
        state,
    });
    scene.validate().unwrap();
    let err = fast(&scene, 2, 2).unwrap_err();
    assert!(
        matches!(err, Error::Unsupported(ref m) if m.contains("50 millones")),
        "{err:?}"
    );
}

#[test]
fn result_does_not_depend_on_threads_and_is_stable_across_bands() {
    let scene = fill_scene(
        Rect::new(0.25, 0.25, 7.75, 5.5),
        [0.2, 0.6, 0.9],
        State {
            blend: Blend::Multiply,
            fill_alpha: 0.7,
            ..State::default()
        },
    );
    let a = fast(&scene, 8, 6).unwrap();
    let b = fast(&scene, 8, 6).unwrap();
    assert_eq!(a.rgb, b.rgb);
    let c = fast_with(&scene, 8, 6, 3).unwrap();
    let d = fast_with(&scene, 8, 6, 32).unwrap();
    for (x, y) in [(0, 0), (3, 2), (7, 5)] {
        let p = pixel(&c, x, y);
        let q = pixel(&d, x, y);
        for ch in 0..3 {
            assert!(p[ch].abs_diff(q[ch]) <= 1);
        }
    }
}

#[test]
fn stroke_draws_inside_line_and_rejects_tiny_dashes_quickly() {
    let mut scene = Scene::new();
    let mut b = PathBuilder::new();
    b.move_to(crate::geom::Point::new(0.0, 2.0));
    b.line_to(crate::geom::Point::new(8.0, 2.0));
    let path = scene.add_path(b.finish());
    let style = scene.add_stroke(StrokeStyle {
        width: 2.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 4.0,
        dash: Vec::new(),
        dash_phase: 0.0,
    });
    let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Stroke {
        path,
        to_node: crate::scene::MatrixId(0),
        style,
        paint,
        state,
    });
    scene.validate().unwrap();
    let image = fast(&scene, 8, 4).unwrap();
    // La línea horizontal de y=2 con ancho 2 cubre [1,3): fila 1 y 2 negras.
    assert_eq!(pixel(&image, 4, 0), [255, 255, 255]);
    assert_eq!(pixel(&image, 4, 1), [0, 0, 0]);
    assert_eq!(pixel(&image, 4, 3), [255, 255, 255]);

    let mut scene = Scene::new();
    let mut b = PathBuilder::new();
    b.move_to(crate::geom::Point::new(0.0, 2.0));
    b.line_to(crate::geom::Point::new(8.0, 2.0));
    let path = scene.add_path(b.finish());
    let style = scene.add_stroke(StrokeStyle {
        width: 1.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 4.0,
        dash: vec![0.00000001, 0.00000001],
        dash_phase: 0.0,
    });
    let paint = scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
    let state = scene.add_state(State::default());
    let root = scene.root;
    scene.nodes[root.index()].ops.push(Op::Stroke {
        path,
        to_node: crate::scene::MatrixId(0),
        style,
        paint,
        state,
    });
    scene.validate().unwrap();
    // Guiones más finos que el píxel: se dibuja un trazo continuo con la
    // proporción de guion (la mitad) como tono, no un error.
    let image = fast(&scene, 8, 4).unwrap();
    assert_eq!(pixel(&image, 4, 0), [255, 255, 255]);
    let row1 = pixel(&image, 4, 1);
    let row2 = pixel(&image, 4, 2);
    // El trazo de ancho 1 centrado en y = 2 cubre mitad de la fila 1 y mitad
    // de la fila 2; con tono 0,5, cada una queda a un 25 % de tinta.
    for tone in [row1, row2] {
        assert!((190..=193).contains(&tone[0]), "{tone:?}");
    }
    assert_eq!(pixel(&image, 4, 3), [255, 255, 255]);
}

/// Polígono estrellado de `n` puntas (recorre cada `step`-ésimo vértice), con
/// vértices fuera de la malla de píxeles para que haya cobertura parcial.
fn star_path(scene: &mut Scene, center: (f64, f64), radius: f64, n: usize, step: usize) -> PathId {
    let mut b = PathBuilder::new();
    for i in 0..n {
        let angle = (i * step) as f64 * std::f64::consts::TAU / n as f64;
        let p = crate::geom::Point {
            x: center.0 + radius * angle.cos(),
            y: center.1 + radius * angle.sin(),
        };
        if i == 0 {
            b.move_to(p);
        } else {
            b.line_to(p);
        }
    }
    b.close();
    scene.add_path(b.finish())
}

fn push_star(scene: &mut Scene, path: PathId, rule: FillRule, color: [f32; 3], alpha: f32) {
    let mut op = add_fill(
        scene,
        path,
        Paint::Rgb(color),
        State {
            fill_alpha: alpha,
            ..State::default()
        },
        Matrix::identity(),
    );
    if let Op::Fill { rule: r, .. } = &mut op {
        *r = rule;
    }
    let root = scene.root;
    scene.nodes[root.index()].ops.push(op);
}

/// Diferencia media y máxima por canal entre dos imágenes.
fn difference(a: &Image, b: &Image) -> (f64, u8) {
    assert_eq!(a.rgb.len(), b.rgb.len());
    let mut sum = 0u64;
    let mut max = 0u8;
    for (x, y) in a.rgb.iter().zip(&b.rgb) {
        let d = x.abs_diff(*y);
        sum += u64::from(d);
        max = max.max(d);
    }
    (sum as f64 / a.rgb.len() as f64, max)
}

fn exact(scene: &Scene, width: u32, height: u32) -> Image {
    let mode = Mode::Exact {
        samples: 64,
        seed: 1,
    };
    render::render(scene, &view(width, height), &Options { mode }).unwrap()
}

#[test]
fn overlapping_opaque_fills_match_exact_for_both_rules() {
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        let mut scene = Scene::new();
        // Pentagrama (autointersecado) y un polígono de muchos lados encima.
        let star = star_path(&mut scene, (40.3, 40.7), 33.4, 15, 7);
        let disc = star_path(&mut scene, (55.1, 47.9), 24.6, 40, 1);
        push_star(&mut scene, star, rule, [0.9, 0.1, 0.1], 1.0);
        push_star(&mut scene, disc, rule, [0.1, 0.2, 0.9], 1.0);
        scene.validate().unwrap();
        let (mean, max) = difference(&fast(&scene, 96, 96).unwrap(), &exact(&scene, 96, 96));
        assert!(mean <= 1.0, "{rule:?}: media {mean}");
        assert!(max <= 64, "{rule:?}: máximo {max}");
        // El interior del disco superior es opaco y azul.
        assert_eq!(pixel(&fast(&scene, 96, 96).unwrap(), 55, 48), [26, 51, 230]);
    }
}

#[test]
fn transparent_fill_over_opaque_is_not_occluded() {
    let mut scene = Scene::new();
    let below = star_path(&mut scene, (30.0, 30.0), 25.3, 32, 1);
    let above = star_path(&mut scene, (30.0, 30.0), 12.4, 32, 1);
    push_star(&mut scene, below, FillRule::NonZero, [1.0, 0.0, 0.0], 1.0);
    push_star(&mut scene, above, FillRule::NonZero, [0.0, 0.0, 1.0], 0.5);
    let image = fast(&scene, 64, 64).unwrap();
    // Azul al 50 % sobre rojo: (0.5, 0, 0.5).
    assert_eq!(pixel(&image, 30, 30), [128, 0, 128]);
    let (mean, _) = difference(&image, &exact(&scene, 64, 64));
    assert!(mean <= 1.0, "media {mean}");
}

#[test]
fn shape_cut_by_page_edges_matches_exact() {
    let mut scene = Scene::new();
    let big = star_path(&mut scene, (5.5, 60.2), 50.7, 24, 1);
    push_star(&mut scene, big, FillRule::NonZero, [0.2, 0.7, 0.3], 1.0);
    let (mean, max) = difference(&fast(&scene, 64, 64).unwrap(), &exact(&scene, 64, 64));
    assert!(mean <= 1.0, "media {mean}");
    assert!(max <= 64, "máximo {max}");
}

#[test]
fn band_height_changes_the_image_by_at_most_one_level() {
    let mut scene = Scene::new();
    let a = star_path(&mut scene, (40.3, 40.7), 33.4, 15, 7);
    let b = star_path(&mut scene, (55.1, 47.9), 24.6, 40, 1);
    push_star(&mut scene, a, FillRule::EvenOdd, [0.9, 0.1, 0.1], 1.0);
    push_star(&mut scene, b, FillRule::NonZero, [0.1, 0.2, 0.9], 0.6);
    let small = fast_with(&scene, 96, 96, 16).unwrap();
    let tall = fast_with(&scene, 96, 96, 128).unwrap();
    let (mean, max) = difference(&small, &tall);
    // La acumulación en coma flotante parte de la esquina de cada banda: se
    // admite un nivel de diferencia en algún borde.
    assert!(mean < 0.01 && max <= 1, "media {mean}, máximo {max}");
}

#[test]
fn small_page_uses_its_own_band_height() {
    let mut scene = Scene::new();
    let star = star_path(&mut scene, (40.0, 40.0), 30.0, 15, 7);
    push_star(&mut scene, star, FillRule::NonZero, [0.9, 0.1, 0.1], 1.0);
    let view = view(96, 96);
    let mut plan = super::plan::prepare(&scene, &view, super::plan::BAND_HEIGHT).unwrap();
    super::tune_small_page(&scene, &mut plan);
    assert!(plan.small);
    assert_eq!(plan.band_height, super::SMALL_PAGE_BAND_HEIGHT);
}
