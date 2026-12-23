//! Construcción en flujo del programa de `shrink` para evitar materializar
//! una `Scene` con cientos de miles de `PathData`.

use super::polygon::MAX_EDGES;
use super::program::{self, Program};
use super::shape::{Outlines, Shape};
use super::{MIN_CLIPS, render_program};
use crate::content::parallel::OutputChunk;
use crate::content::parallel::render::{
    OpenPath, new_scene_pool, prefix_has_clip, return_scene, stream_accepted_lazy,
    stream_accepted_lazy_serial,
};
use crate::document::Document;
use crate::geom::Matrix;
use crate::image::Image;
use crate::pages::PageInfo;
use crate::pool;
use crate::scene::{Blend, ClipId, FillRule, Op, Paint, PathData, PathId, Scene};
use crate::view::View;

#[derive(Default)]
struct Collector {
    clip_parents: Vec<Option<ClipId>>,
    clip_shapes: Vec<u32>,
    fills: Vec<([f32; 3], f32, Option<ClipId>, u32)>,
    shapes: Vec<Shape>,
    /// Lados de los polígonos; vacío hasta saber el tamaño de la página.
    outlines: Option<Outlines>,
    chunks: usize,
    ok: bool,
    /// Un relleno sin recorte que no cubre la página: obliga a seguir el
    /// recorte fila a fila en todas las bandas, y se compone mejor por capas.
    partial_root: bool,
}

impl Collector {
    fn new() -> Self {
        Self {
            ok: true,
            ..Self::default()
        }
    }

    fn push_shape(&mut self, shape: Shape) -> Option<u32> {
        // Un trazado sin polígono necesitaría la escena, que aquí no se guarda.
        if matches!(shape, Shape::Path { .. }) {
            return None;
        }
        let id = u32::try_from(self.shapes.len()).ok()?;
        self.shapes.push(shape);
        Some(id)
    }

    fn shape_of(
        scene: &Scene,
        override_path: Option<&(PathId, PathData)>,
        path: PathId,
        to_device: &Matrix,
        rule: FillRule,
        outlines: &mut Outlines,
    ) -> Shape {
        if let Some((oid, data)) = override_path
            && *oid == path
        {
            return Shape::from_ref(data.path_ref(), path, to_device, rule, outlines);
        }
        Shape::new(scene, path, to_device, rule, outlines)
    }

    fn absorb(&mut self, chunk: &OutputChunk, view: &View) -> bool {
        let scene = &chunk.scene;
        if scene.nodes.len() != 1
            || scene.nodes[0].bbox.is_some()
            || scene.nodes[0].group.is_some()
            || !scene.images.is_empty()
            || !scene.shadings.is_empty()
            || !scene.runs.is_empty()
            || !scene.tilings.is_empty()
            || !scene.strokes.is_empty()
        {
            return false;
        }
        // Si el primer bloque no trae recortes, no es una página de recortes
        // encadenados: abortamos antes de inflar el resto del flujo.
        if self.chunks == 0 && scene.clips.is_empty() {
            return false;
        }
        self.chunks += 1;
        if chunk.bases.clip != self.clip_parents.len() {
            return false;
        }
        let ov = chunk.path_override.as_ref();
        let mut outlines = self
            .outlines
            .take()
            .unwrap_or_else(|| Outlines::new(view.width, view.height));
        let Some(path_base) = u32::try_from(chunk.bases.path).ok() else {
            return false;
        };
        for clip in &scene.clips {
            let Some(local_id) = clip.path.0.checked_sub(path_base) else {
                return false;
            };
            let local_path = PathId(local_id);
            let to_device = clip.to_node.then(view.page_to_pixel);
            let shape = Self::shape_of(scene, ov, local_path, &to_device, clip.rule, &mut outlines);
            let Some(shape_id) = self.push_shape(shape) else {
                return false;
            };
            self.clip_parents.push(clip.parent);
            self.clip_shapes.push(shape_id);
        }
        for op in &chunk.ops {
            let Op::Fill {
                path,
                to_node,
                paint,
                state,
                rule,
            } = *op
            else {
                return false;
            };
            let Some(st) = scene.states.get(state.index()) else {
                return false;
            };
            if st.blend != Blend::Normal || st.soft_mask.is_some() {
                return false;
            }
            let Some(Paint::Rgb(color)) = scene.paints.get(paint.index()) else {
                return false;
            };
            let Some(m) = scene.matrices.get(to_node.index()) else {
                return false;
            };
            let to_device = m.then(view.page_to_pixel);
            let shape = Self::shape_of(scene, ov, path, &to_device, rule, &mut outlines);
            let Some(shape_id) = self.push_shape(shape) else {
                return false;
            };
            if st.clip.is_none() && !self.covers_page(shape_id, view) {
                self.partial_root = true;
            }
            self.fills
                .push((*color, st.fill_alpha.clamp(0.0, 1.0), st.clip, shape_id));
        }
        let fits = outlines.edges.len() <= MAX_EDGES;
        self.outlines = Some(outlines);
        fits
    }

    fn covers_page(&self, shape: u32, view: &View) -> bool {
        matches!(
            self.shapes[shape as usize],
            Shape::Rect { x0, y0, x1, y1 }
                if view.is_filled_by((x0.into(), y0.into(), x1.into(), y1.into()))
        )
    }

    fn finish(self) -> Option<Program> {
        if !self.ok || self.partial_root || self.clip_parents.len() < MIN_CLIPS {
            return None;
        }
        program::build_from_stream(
            &self.clip_parents,
            &self.clip_shapes,
            &self.fills,
            self.shapes,
            self.outlines.map_or_else(Vec::new, |o| o.edges),
        )
    }
}

/// Intenta dibujar una página de recortes y rellenos lisos directamente en
/// flujo, sin construir la `Scene` completa.
pub(crate) fn render_streaming(
    doc: &Document,
    page: &PageInfo,
    raws: &[&[u8]],
    view: &View,
) -> Option<Image> {
    if view.width == 0
        || view.height == 0
        || view.page_to_pixel.invert().is_none()
        || !prefix_has_clip(raws)
    {
        return None;
    }
    let pool = new_scene_pool();
    let mut collector = Collector::new();
    let mut on_chunk = |chunk: OutputChunk, _open: OpenPath<'_>| {
        let accepted = collector.absorb(&chunk, view);
        if !accepted {
            collector.ok = false;
        }
        return_scene(&pool, chunk.scene);
        accepted
    };
    let threads = pool::thread_count();
    let completed = if threads < 2 {
        stream_accepted_lazy_serial(doc, page, raws, &pool, &mut on_chunk)
    } else {
        let interpreters = threads.min(8);
        stream_accepted_lazy(doc, page, raws, interpreters, &pool, &mut on_chunk)
    };
    if !completed {
        return None;
    }
    let program = collector.finish()?;
    let empty = Scene::default();
    render_program(
        &empty,
        &program,
        view.width as usize,
        view.height as usize,
        None,
    )
}
