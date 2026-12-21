//! Aceleración del sombreado tipo 1 con la función de Mandelbrot del oráculo.
//!
//! La función se reconoce por la semántica de su bucle compilado y de sus
//! salidas (ver `function::batch::compile`). El interior de la cardioide
//! principal y del disco de periodo 2 se pinta directamente en negro; el
//! resto del negro se rellena por Mariani–Silver (`tiles`) y cada punto que
//! hay que calcular se itera en carriles anchos con detección de periodicidad
//! (`lanes`, tipo Brent con igualdad exacta: si `z` se repite, el bucle no
//! escapa nunca, porque cada paso es determinista). La imagen es idéntica
//! byte a byte con uno o con todos los hilos.

mod lanes;
mod tiles;

use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::image::Image;
use crate::render::fast::layers::{Paper, clip_covers_view};
use crate::scene::{Blend, ClipId, Op, Scene};
use crate::shading::ShadingKind;
use crate::view::View;

/// Límite de `Form` anidados alrededor del sombreado.
const MAX_FORMS: usize = 8;

#[derive(Clone, Copy)]
pub(super) struct RenderParams {
    to_domain: Matrix,
    domain: [f64; 4],
    range: [[f64; 2]; 3],
    scale: f64,
    cos_d: [f64; 3],
    sin_d: [f64; 3],
    threshold: u32,
    width: usize,
    height: usize,
}

/// Si la escena es un único sombreado de función con la función reconocida,
/// la dibuja directamente y devuelve `None` en cualquier otro caso.
pub(super) fn try_render(scene: &Scene, view: &View) -> Option<Result<Image, Error>> {
    let params = recognize(scene, &scene.nodes.get(scene.root.index())?.ops, None, view)?;
    Some(render(&params, Paper::WHITE))
}

/// Reconoce el oráculo en un tramo de las operaciones de la raíz.
pub(super) fn recognize_ops(
    scene: &Scene,
    ops: &[Op],
    clip: Option<ClipId>,
    view: &View,
) -> Option<RenderParams> {
    recognize(scene, ops, clip, view)
}

fn recognize(scene: &Scene, ops: &[Op], clip: Option<ClipId>, view: &View) -> Option<RenderParams> {
    if view.width == 0 || view.height == 0 {
        return None;
    }
    let root = scene.nodes.get(scene.root.index())?;
    if root.bbox.is_some() || root.group.is_some() || ops.len() != 1 {
        return None;
    }
    let (op, to_pixel, inside_form) = unwrap_forms(scene, &ops[0], clip, view)?;
    let Op::Shade {
        shading,
        to_node,
        state,
    } = *op
    else {
        return None;
    };
    // Dentro de un Form no se admite ningún recorte.
    let clip = if inside_form { None } else { clip };
    let state = scene.states.get(state.index())?;
    if state.fill_alpha != 1.0
        || state.blend != Blend::Normal
        || (state.clip != clip
            // El `/BBox` de un Form que envuelve la página entera no recorta.
            && !(clip.is_none()
                && !inside_form
                && state.clip.is_some_and(|id| clip_covers_view(scene, id, view))))
        || state.soft_mask.is_some()
    {
        return None;
    }
    let shade = scene.shadings.get(shading.index())?;
    if shade.bbox.is_some() {
        return None;
    }
    let ShadingKind::FunctionBased {
        domain,
        matrix,
        function,
    } = &shade.kind
    else {
        return None;
    };
    let to_mat = *scene.matrices.get(to_node.index())?;
    let op_to_device = to_mat.then(to_pixel);
    let inv_dev = op_to_device.invert()?;
    let inv_matrix = matrix.invert()?;
    let to_domain = inv_dev.then(inv_matrix);
    let batch = function.batch();
    let plan = batch.mandelbrot_plan()?;
    if plan.domain.len() != 2 || plan.range.len() < 3 || !plan.scale.is_finite() {
        return None;
    }
    let mut range = [[0.0f64; 2]; 3];
    for (i, slot) in range.iter_mut().enumerate() {
        *slot = [plan.range[i].0, plan.range[i].1];
    }
    let mut cos_d = [1.0f64; 3];
    let mut sin_d = [0.0f64; 3];
    for i in 0..3 {
        let rad = plan.offsets[i].to_radians();
        cos_d[i] = rad.cos();
        sin_d[i] = rad.sin();
    }
    Some(RenderParams {
        to_domain,
        domain: [domain[0], domain[1], domain[2], domain[3]],
        range,
        scale: plan.scale,
        cos_d,
        sin_d,
        threshold: plan.threshold,
        width: view.width as usize,
        height: view.height as usize,
    })
}

/// Baja por los `Form` sin grupo que solo envuelven otra operación y no
/// quitan ningún píxel. Devuelve esa operación, la matriz de su nodo a
/// píxeles y si estaba dentro de alguno.
fn unwrap_forms<'a>(
    scene: &'a Scene,
    mut op: &'a Op,
    clip: Option<ClipId>,
    view: &View,
) -> Option<(&'a Op, Matrix, bool)> {
    let mut to_pixel = view.page_to_pixel;
    for depth in 0..MAX_FORMS {
        let Op::Child {
            node,
            to_node,
            state,
        } = *op
        else {
            return Some((op, to_pixel, depth > 0));
        };
        let state = scene.states.get(state.index())?;
        let clipped = state.clip != clip
            && !(depth == 0
                && clip.is_none()
                && state
                    .clip
                    .is_some_and(|id| clip_covers_view(scene, id, view)));
        if clipped
            || state.fill_alpha != 1.0
            || state.blend != Blend::Normal
            || state.soft_mask.is_some()
        {
            return None;
        }
        let child = scene.nodes.get(node.index())?;
        to_pixel = scene.matrices.get(to_node.index())?.then(to_pixel);
        if child.group.is_some() || child.ops.len() != 1 {
            return None;
        }
        if let Some(bbox) = child.bbox {
            let inverse = to_pixel.invert()?;
            let (w, h) = (f64::from(view.width), f64::from(view.height));
            let inside = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)]
                .into_iter()
                .all(|(x, y)| bbox.contains(inverse.apply(Point::new(x, y))));
            if !inside {
                return None;
            }
        }
        op = &child.ops[0];
    }
    None
}

pub(super) fn render(params: &RenderParams, paper: Paper<'_>) -> Result<Image, Error> {
    let total = params
        .width
        .checked_mul(params.height)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| Error::Invalid("imagen demasiado grande".into()))?;
    let mut rgb = vec![0u8; total];
    tiles::render(params, &mut rgb, paper);
    Image::new(params.width as u32, params.height as u32, rgb)
}

fn in_main_components(cr: f64, ci: f64) -> bool {
    let x = cr - 0.25;
    let y2 = ci * ci;
    let q = x * x + y2;
    let cardioid = q * (q + x) + 2.0e-12 < 0.25 * y2;
    let x1 = cr + 1.0;
    let disk = x1 * x1 + y2 + 2.0e-12 < 0.0625;
    cardioid || disk
}

#[inline]
fn sin_cos_full(x: f64) -> (f64, f64) {
    const TAU: f64 = std::f64::consts::TAU;
    let k = (x / TAU).round();
    let r = x - k * TAU;
    let r2 = r * r;
    let mut sp = 1.0 / 51_090_942_171_709_440_000.0;
    sp = sp * r2 - 1.0 / 121_645_100_408_832_000.0;
    sp = sp * r2 + 1.0 / 355_687_428_096_000.0;
    sp = sp * r2 - 1.0 / 1_307_674_368_000.0;
    sp = sp * r2 + 1.0 / 6_227_020_800.0;
    sp = sp * r2 - 1.0 / 39_916_800.0;
    sp = sp * r2 + 1.0 / 362_880.0;
    sp = sp * r2 - 1.0 / 5040.0;
    sp = sp * r2 + 1.0 / 120.0;
    sp = sp * r2 - 1.0 / 6.0;
    sp = sp * r2 + 1.0;
    let sin_r = r * sp;
    let mut cp = -1.0 / 1_124_000_727_777_607_680_000.0;
    cp = cp * r2 + 1.0 / 2_432_902_008_176_640_000.0;
    cp = cp * r2 - 1.0 / 6_402_373_705_728_000.0;
    cp = cp * r2 + 1.0 / 20_922_789_888_000.0;
    cp = cp * r2 - 1.0 / 87_178_291_200.0;
    cp = cp * r2 + 1.0 / 479_001_600.0;
    cp = cp * r2 - 1.0 / 3_628_800.0;
    cp = cp * r2 + 1.0 / 40_320.0;
    cp = cp * r2 - 1.0 / 720.0;
    cp = cp * r2 + 1.0 / 24.0;
    cp = cp * r2 - 0.5;
    let cos_r = cp * r2 + 1.0;
    (sin_r, cos_r)
}

#[inline]
fn color_from_count_into(n: u32, params: &RenderParams, out: &mut [u8; 3]) {
    let q = (n as f64).sqrt() * params.scale;
    let r = q.to_radians();
    let (s, c) = sin_cos_full(r);
    for ch in 0..3 {
        let sv = s * params.cos_d[ch] + c * params.sin_d[ch];
        let raw = (sv + 1.0) / 2.0;
        let (lo, hi) = (params.range[ch][0], params.range[ch][1]);
        let clamped = if raw < lo {
            lo
        } else if raw > hi {
            hi
        } else {
            raw
        };
        let value = (clamped as f32).clamp(0.0, 1.0);
        out[ch] = (value * 255.0).round() as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::function::Function;
    use crate::geom::Rect;
    use crate::scene::{Clip, FillRule, Group, Node, PathBuilder, State};
    use crate::shading::Shading;
    use std::sync::Arc;

    const THRESHOLD: u32 = 10_000;

    struct SplitMix64 {
        state: u64,
    }

    impl SplitMix64 {
        fn new(seed: u64) -> Self {
            Self { state: seed }
        }

        fn next_u64(&mut self) -> u64 {
            self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn next_unit(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
        }
    }

    fn pixel_center(row: usize, col: usize) -> (f64, f64) {
        let cx = (col as f64 + 0.5) * 2.8 / 2000.0 - 1.4 - 0.7;
        let cy = 1.4 - (row as f64 + 0.5) * 2.8 / 2000.0;
        (cx, cy)
    }

    fn reference_iterations(cx: f64, cy: f64) -> (u32, bool) {
        let mut zr = 0.0f64;
        let mut zi = 0.0f64;
        let mut n = 0u32;
        while n < THRESHOLD {
            let zr2 = zr * zr;
            let zi2 = zi * zi;
            if zi2 + zr2 >= 4.0 {
                return (n, true);
            }
            let next_zr = (zr2 - zi2) + cx;
            let next_zi = (zr * zi) * 2.0 + cy;
            zr = next_zr;
            zi = next_zi;
            n += 1;
        }
        (n, false)
    }

    fn fast_iterations(cx: f64, cy: f64) -> (u32, bool) {
        let mut lanes = lanes::Lanes::new(THRESHOLD);
        let mut point = Some(lanes::Point::new(0, cx, cy));
        let mut result = (0, false);
        lanes.run(
            || point.take(),
            |_, outcome| {
                result = match outcome {
                    lanes::Outcome::Escaped(n) => (n, true),
                    lanes::Outcome::Black => (THRESHOLD, false),
                }
            },
        );
        result
    }

    fn assert_fast_matches_reference(cx: f64, cy: f64) {
        let reference = reference_iterations(cx, cy);
        let fast = fast_iterations(cx, cy);
        if reference.1 {
            assert_eq!(
                fast, reference,
                "c = ({cx:?}, {cy:?}) debe escapar con las mismas iteraciones"
            );
        } else {
            assert!(
                !fast.1,
                "c = ({cx:?}, {cy:?}) no debe escapar en la ruta rápida"
            );
            assert!(
                fast.0 <= THRESHOLD,
                "c = ({cx:?}, {cy:?}) debe terminar como máximo en {THRESHOLD} iteraciones"
            );
        }
    }

    /// Parámetros que llevan una imagen de `width` × `height` al rectángulo
    /// `domain` del plano de `c`, con la paleta del oráculo.
    fn params_for(domain: [f64; 4], width: usize, height: usize, threshold: u32) -> RenderParams {
        let sx = (domain[1] - domain[0]) / width as f64;
        let sy = (domain[3] - domain[2]) / height as f64;
        let mut cos_d = [0.0; 3];
        let mut sin_d = [0.0; 3];
        for (i, offset) in [0.0f64, 50.0, 110.0].into_iter().enumerate() {
            cos_d[i] = offset.to_radians().cos();
            sin_d[i] = offset.to_radians().sin();
        }
        RenderParams {
            to_domain: Matrix::new(sx, 0.0, 0.0, -sy, domain[0], domain[3]),
            domain: [-2.1, 0.7, -1.4, 1.4],
            range: [[0.0, 1.0]; 3],
            scale: 40.0,
            cos_d,
            sin_d,
            threshold,
            width,
            height,
        }
    }

    /// Color de un píxel por el bucle escalar, sin atajos.
    fn scalar_pixel(params: &RenderParams, x: usize, y: usize) -> [u8; 3] {
        let m = params.to_domain;
        let (fx, fy) = (x as f64 + 0.5, y as f64 + 0.5);
        let cx = m.a * fx + m.c * fy + m.e;
        let cy = m.b * fx + m.d * fy + m.f;
        let d = params.domain;
        if !(cx >= d[0] && cx <= d[1] && cy >= d[2] && cy <= d[3]) {
            return [255; 3];
        }
        let (mut zr, mut zi, mut n) = (0.0f64, 0.0f64, 0u32);
        while n < params.threshold {
            let (zr2, zi2) = (zr * zr, zi * zi);
            if zi2 + zr2 >= 4.0 {
                let mut color = [0u8; 3];
                color_from_count_into(n, params, &mut color);
                return color;
            }
            let next_zr = (zr2 - zi2) + cx;
            zi = (zr * zi) * 2.0 + cy;
            zr = next_zr;
            n += 1;
        }
        [0; 3]
    }

    #[test]
    fn render_matches_scalar_loop_on_every_kind_of_domain() {
        let cases = [
            // Solo exterior, solo interior (cardioide), el borde y todo el
            // dominio (con píxeles fuera de él).
            ([0.45, 0.7, 0.8, 1.05], 61, 47),
            ([-0.3, 0.1, -0.2, 0.2], 50, 50),
            ([-0.80, -0.70, 0.05, 0.15], 73, 67),
            ([-0.16, -0.10, 1.00, 1.06], 64, 64),
            ([-2.3, 0.9, -1.5, 1.5], 97, 83),
        ];
        for (domain, width, height) in cases {
            let params = params_for(domain, width, height, 3000);
            let mut one = vec![0u8; width * height * 3];
            let mut many = vec![0u8; width * height * 3];
            tiles::render_with_threads(&params, &mut one, 1, Paper::WHITE);
            tiles::render_with_threads(&params, &mut many, 7, Paper::WHITE);
            assert_eq!(one, many, "{domain:?}: 1 y 7 hilos deben dar lo mismo");
            for y in 0..height {
                for x in 0..width {
                    let at = (y * width + x) * 3;
                    assert_eq!(
                        one[at..at + 3],
                        scalar_pixel(&params, x, y),
                        "{domain:?}: píxel ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn late_escaping_pixels_match_scalar_reference() {
        let pixels = [
            (338, 1424),
            (378, 1436),
            (533, 1293),
            (740, 1767),
            (813, 675),
            (854, 891),
        ];
        for (row, col) in pixels {
            let (cx, cy) = pixel_center(row, col);
            assert_fast_matches_reference(cx, cy);
        }
    }

    #[test]
    fn random_boundary_ring_matches_scalar_reference() {
        let mut rng = SplitMix64::new(0x5EED_1234);
        for _ in 0..1_000 {
            let angle = rng.next_unit() * std::f64::consts::TAU;
            let radius = 0.9 + 0.25 * rng.next_unit();
            let cx = -0.75 + radius * angle.cos();
            let cy = radius * angle.sin();
            assert_fast_matches_reference(cx, cy);
        }
    }

    /// Cómo envuelve el Form al sombreado.
    #[derive(Clone, Copy, Debug)]
    enum Wrap {
        None,
        Form,
        SmallBbox,
        Group,
        InnerClip,
    }

    /// El oráculo de 200 vueltas sobre 64 × 64, envuelto según `wrap`.
    fn oracle_scene(wrap: Wrap) -> Scene {
        const STEP: &str = "2 copy dup mul exch dup mul add 4 lt {2 copy mul 2 mul 3 1 roll \
            dup mul exch dup mul exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll} if\n";
        const COLOR: &str = "pop pop 3 1 roll pop pop dup 200 ge {pop 0 0 0} {sqrt 40 mul dup sin \
            1 add 2 div exch dup 50 add sin 1 add 2 div exch 110 add sin 1 add 2 div} ifelse";
        let text = format!("{{ 0 0 0\n{}{COLOR} }}", STEP.repeat(200));
        let domain = [[-2.1, 0.7], [-1.4, 1.4]];
        let function = Function::from_type4(text.as_bytes(), &domain, &[[0.0, 1.0]; 3]).unwrap();
        let mut scene = Scene::new();
        let scale = 64.0 / 2.8;
        let shading = scene.add_shading(Shading {
            kind: ShadingKind::FunctionBased {
                domain: [-2.1, 0.7, -1.4, 1.4],
                matrix: Matrix::new(scale, 0.0, 0.0, scale, 2.1 * scale, 1.4 * scale),
                function: Arc::new(function),
            },
            background: None,
            bbox: None,
        });
        let identity = scene.add_matrix(Matrix::identity());
        let mut state = State::default();
        if let Wrap::InnerClip = wrap {
            let mut path = PathBuilder::new();
            path.rect(Rect::new(0.0, 0.0, 64.0, 64.0));
            let path = scene.add_path(path.finish());
            state.clip = Some(scene.add_clip(Clip {
                parent: None,
                path,
                to_node: Matrix::identity(),
                rule: FillRule::NonZero,
            }));
        }
        let shade = Op::Shade {
            shading,
            to_node: identity,
            state: scene.add_state(state),
        };
        let root = scene.root.index();
        if let Wrap::None = wrap {
            scene.nodes[root].ops.push(shade);
            return scene;
        }
        let side = if let Wrap::SmallBbox = wrap {
            32.0
        } else {
            64.0
        };
        let node = scene.add_node(Node {
            bbox: Some(Rect::new(0.0, 0.0, side, side)),
            group: matches!(wrap, Wrap::Group).then_some(Group {
                isolated: true,
                knockout: false,
            }),
            ops: vec![shade],
            ..Node::default()
        });
        let state = scene.add_state(State::default());
        scene.nodes[root].ops.push(Op::Child {
            node,
            to_node: identity,
            state,
        });
        scene
    }

    #[test]
    fn a_covering_form_renders_like_the_bare_shading() {
        let view = View {
            width: 64,
            height: 64,
            page_to_pixel: Matrix::identity(),
        };
        let image = |wrap| {
            let scene = oracle_scene(wrap);
            scene.validate().unwrap();
            try_render(&scene, &view).map(|r| r.unwrap().rgb)
        };
        let bare = image(Wrap::None).expect("se reconoce");
        assert_eq!(image(Wrap::Form), Some(bare));
        for wrap in [Wrap::SmallBbox, Wrap::Group, Wrap::InnerClip] {
            assert!(image(wrap).is_none(), "{wrap:?}");
        }
    }
}
