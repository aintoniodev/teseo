//! Tipos del camino memorizado: grupos repetidos como funciones fijas.

use crate::geom::{Matrix, Point, Rect};
use crate::render::exact::geometry::{FillShape, StrokeShape};
use crate::scene::{Blend, FillRule};
use std::sync::Arc;

/// Color recto y opacidad en un punto, como el lienzo del modo exacto.
pub(super) type Sample = [f32; 4];

/// Recorte de un estado, ya llevado al sistema del nodo destino.
#[derive(Clone)]
pub(super) struct ClipData {
    pub(super) shape: Option<Arc<FillShape>>,
    pub(super) fast: Option<Arc<super::point_shape::FastFill>>,
    pub(super) rule: FillRule,
    /// Del sistema del nodo destino al del trazado del recorte.
    pub(super) inv: Matrix,
}

/// Uso de una máscara de luminosidad.
#[derive(Clone, Copy)]
pub(super) struct MaskUse {
    pub(super) mask: usize,
    /// Del sistema del nodo destino al de la máscara.
    pub(super) inv: Matrix,
}

/// Estado ya compilado para una operación.
#[derive(Clone)]
pub(super) struct CompiledState {
    pub(super) clips: Vec<ClipData>,
    pub(super) blend: Blend,
    pub(super) alpha: f32,
    pub(super) mask: Option<MaskUse>,
}

/// Sombreado evaluable en coordenadas del nodo destino.
#[derive(Clone, Copy)]
pub(super) struct ShadeEval {
    pub(super) shading: usize,
    /// Del nodo destino al espacio del sombreado, para la caja `/BBox`.
    pub(super) to_shade: Matrix,
    /// Del nodo destino al argumento de `color_at` y `colors_at`.
    pub(super) to_domain: Matrix,
    pub(super) bbox: Option<Rect>,
}

/// Operación compilada en el sistema de su nodo destino.
#[derive(Clone)]
pub(super) enum CompiledOp {
    Child {
        child: usize,
        /// Del nodo destino al sistema del hijo.
        inv: Matrix,
        /// Caja del hijo ya transformada al nodo destino.
        placed: Rect,
        state: CompiledState,
    },
    Fill {
        shape: Arc<FillShape>,
        /// Del nodo destino al sistema del trazado.
        inv: Matrix,
        rule: FillRule,
        color: [f32; 3],
        state: CompiledState,
    },
    Stroke {
        shape: Arc<StrokeShape>,
        inv: Matrix,
        color: [f32; 3],
        state: CompiledState,
    },
    Shade {
        eval: ShadeEval,
        state: CompiledState,
    },
}

/// Resolución elegida para la textura de un nodo.
#[derive(Clone, Copy, Debug)]
pub(super) struct TextureSpec {
    pub(super) width: u32,
    pub(super) height: u32,
}

/// Textura de muestras puntuales de un nodo.
pub(super) struct Texture {
    pub(super) bbox: Rect,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) dx: f64,
    pub(super) dy: f64,
    pub(super) data: Vec<Sample>,
}

impl Texture {
    /// Muestra más cercana al punto, o transparente fuera de la caja.
    #[inline]
    pub(super) fn lookup(&self, p: Point) -> Sample {
        if p.x < self.bbox.x0()
            || p.x > self.bbox.x1()
            || p.y < self.bbox.y0()
            || p.y > self.bbox.y1()
        {
            return [0.0; 4];
        }
        let cx = ((p.x - self.bbox.x0()) / self.dx).floor();
        let cy = ((p.y - self.bbox.y0()) / self.dy).floor();
        let ix = (cx as i32).clamp(0, self.width as i32 - 1) as usize;
        let iy = (cy as i32).clamp(0, self.height as i32 - 1) as usize;
        self.data[iy * self.width as usize + ix]
    }
}

/// Nodo de grupo aislado compilado.
pub(super) struct NodePlan {
    pub(super) bbox: Rect,
    pub(super) ops: Vec<CompiledOp>,
    pub(super) texture: Option<TextureSpec>,
}

/// Máscara de luminosidad compilada.
pub(super) struct MaskNode {
    pub(super) bbox: Option<Rect>,
    pub(super) simple: Option<SimpleMask>,
    pub(super) ops: Vec<CompiledOp>,
}

/// Máscara reducida a un único sombreado normal con alfa 1.
#[derive(Clone, Copy)]
pub(super) struct SimpleMask {
    pub(super) eval: ShadeEval,
    pub(super) alpha: f32,
}

/// Plan completo del camino memorizado.
pub(super) struct MemoPlan {
    pub(super) nodes: Vec<NodePlan>,
    pub(super) root_ops: Vec<CompiledOp>,
    pub(super) masks: Vec<MaskNode>,
    pub(super) before: Vec<crate::scene::Op>,
    pub(super) after: Vec<crate::scene::Op>,
    pub(super) pyramid: Option<super::pyramid::Plan>,
    pub(super) stack: Option<super::layered::Stack>,
}

/// Compone `source` con alfa `alpha` sobre un píxel `[r,g,b,a]` recto.
#[inline(always)]
pub(super) fn composite(pixel: &mut Sample, source: [f32; 3], alpha: f32, mode: Blend) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    let cs = [
        source[0].clamp(0.0, 1.0),
        source[1].clamp(0.0, 1.0),
        source[2].clamp(0.0, 1.0),
    ];
    if pixel[3] == 0.0 {
        pixel[0] = 0.0 + cs[0];
        pixel[1] = 0.0 + cs[1];
        pixel[2] = 0.0 + cs[2];
        pixel[3] = alpha;
        return;
    }
    let cb = [pixel[0], pixel[1], pixel[2]];
    let ab = pixel[3];
    let ar = ab + alpha - ab * alpha;
    if ar <= 0.0 {
        *pixel = [0.0; 4];
        return;
    }
    let t = alpha / ar;
    let cr = if mode == Blend::Normal {
        [
            (1.0 - t) * cb[0] + t * cs[0],
            (1.0 - t) * cb[1] + t * cs[1],
            (1.0 - t) * cb[2] + t * cs[2],
        ]
    } else {
        let blended = crate::render::blend::blend(mode, cb, cs);
        [
            (1.0 - t) * cb[0] + t * ((1.0 - ab) * cs[0] + ab * blended[0]),
            (1.0 - t) * cb[1] + t * ((1.0 - ab) * cs[1] + ab * blended[1]),
            (1.0 - t) * cb[2] + t * ((1.0 - ab) * cs[2] + ab * blended[2]),
        ]
    };
    pixel[0] = cr[0].clamp(0.0, 1.0);
    pixel[1] = cr[1].clamp(0.0, 1.0);
    pixel[2] = cr[2].clamp(0.0, 1.0);
    pixel[3] = ar.clamp(0.0, 1.0);
}

/// Luminancia de un lienzo con color recto.
#[inline]
pub(super) fn luminance(pixel: &Sample) -> f32 {
    let a = pixel[3];
    (0.30 * pixel[0] * a + 0.59 * pixel[1] * a + 0.11 * pixel[2] * a).clamp(0.0, 1.0)
}

/// Cubo de la norma espectral de la parte lineal de una matriz.
pub(super) fn norm(matrix: &Matrix) -> f64 {
    let s = matrix.a * matrix.a + matrix.b * matrix.b + matrix.c * matrix.c + matrix.d * matrix.d;
    let det = matrix.a * matrix.d - matrix.b * matrix.c;
    let disc = (s * s - 4.0 * det * det).max(0.0);
    ((s + disc.sqrt()) * 0.5).sqrt()
}
