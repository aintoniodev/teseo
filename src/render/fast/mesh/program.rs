//! Programa compilado de una página solo de mallas y evaluación en un punto.

use super::vertex_cache::VertexCache;
use crate::geom::{Matrix, Point, Rect};
use crate::scene::Blend;

/// Recorte rectangular resuelto en coordenadas de dispositivo.
#[derive(Clone)]
pub(super) struct RectClip {
    pub inv: Matrix,
    pub rect: Rect,
}

/// Sombreado de malla compilado.
#[derive(Clone)]
pub(super) struct CShade {
    pub geom: usize,
    pub alpha: f32,
    pub blend: Blend,
    pub clips: Vec<RectClip>,
    pub shading_bbox: Option<Rect>,
    pub shading_inv: Matrix,
    pub mask: Option<Box<CMask>>,
}

/// Máscara suave compilada: su nodo se evalúa en un lienzo aislado.
#[derive(Clone)]
pub(super) struct CMask {
    pub node: CNode,
    pub single: Option<CShade>,
}

/// Grupo hijo o hijo directo; `has_group` distingue el hijo sin grupo.
#[derive(Clone)]
pub(super) struct CGroup {
    pub child: CNode,
    pub alpha: f32,
    pub blend: Blend,
    pub clips: Vec<RectClip>,
    pub mask: Option<Box<CMask>>,
    pub has_group: bool,
    pub isolated: bool,
}

#[derive(Clone)]
pub(super) enum COp {
    Shade(CShade),
    Group(CGroup),
}

/// Nodo compilado con su bbox local y la inversa de su matriz a dispositivo.
#[derive(Clone)]
pub(super) struct CNode {
    pub bbox: Option<Rect>,
    pub inv_device: Matrix,
    pub ops: Vec<COp>,
}

/// Programa de la página entera.
pub(super) struct CompiledProgram {
    pub root: CNode,
    pub geom_count: usize,
    pub flat: Option<Vec<CShade>>,
    /// Color opaco que hay bajo la página; sin él, la página es transparente
    /// sobre blanco.
    pub backdrop: Option<[f32; 3]>,
}

impl CompiledProgram {
    /// Ninguna operación ni grupo mezcla con un modo que no sea normal.
    pub fn is_normal(&self) -> bool {
        fn normal(node: &CNode) -> bool {
            node.ops.iter().all(|op| match op {
                COp::Shade(shade) => shade.blend == Blend::Normal,
                COp::Group(group) => group.blend == Blend::Normal && normal(&group.child),
            })
        }
        normal(&self.root)
    }

    /// Un solo sombreado en toda la página: lo de debajo se mezcla una vez.
    pub fn single_shade(&self) -> bool {
        fn count(node: &CNode) -> usize {
            let shades = node.ops.iter().map(|op| match op {
                COp::Shade(_) => 1,
                COp::Group(group) => count(&group.child),
            });
            shades.sum()
        }
        count(&self.root) <= 1
    }
}

/// Fuente del color de un triángulo visible en un punto de dispositivo.
pub(super) trait GeometrySource: Sync {
    fn color(
        &self,
        geom: usize,
        tri_key: u32,
        p_dev: Point,
        scratch: &mut SampleScratch,
    ) -> Option<[f32; 3]>;
}

/// Lienzo de una sola muestra con alfa recta, como el del modo exacto.
#[derive(Clone, Copy, Default)]
pub(super) struct Canvas {
    pub rgba: [f32; 4],
    pub own_alpha: f32,
    pub track_own: bool,
}

impl Canvas {
    fn isolated() -> Self {
        Self::default()
    }

    /// Lienzo con un fondo opaco ya pintado.
    fn page(backdrop: Option<[f32; 3]>) -> Self {
        match backdrop {
            Some([r, g, b]) => Self {
                rgba: [r, g, b, 1.0],
                ..Self::default()
            },
            None => Self::isolated(),
        }
    }

    fn non_isolated(parent: &Canvas) -> Self {
        Self {
            rgba: parent.rgba,
            own_alpha: 0.0,
            track_own: true,
        }
    }

    #[inline(always)]
    fn composite(&mut self, source: [f32; 3], alpha: f32, mode: Blend) {
        let alpha = alpha.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return;
        }
        let cs = [
            source[0].clamp(0.0, 1.0),
            source[1].clamp(0.0, 1.0),
            source[2].clamp(0.0, 1.0),
        ];
        if self.rgba[3] == 0.0 && mode == Blend::Normal {
            self.rgba = [cs[0], cs[1], cs[2], alpha];
            if self.track_own {
                let old = self.own_alpha;
                self.own_alpha = old + alpha - old * alpha;
            }
            return;
        }
        let cb = [self.rgba[0], self.rgba[1], self.rgba[2]];
        let ab = self.rgba[3];
        let ar = ab + alpha - ab * alpha;
        if ar <= 0.0 {
            self.rgba = [0.0; 4];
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
        self.rgba[0] = cr[0].clamp(0.0, 1.0);
        self.rgba[1] = cr[1].clamp(0.0, 1.0);
        self.rgba[2] = cr[2].clamp(0.0, 1.0);
        self.rgba[3] = ar.clamp(0.0, 1.0);
        if self.track_own {
            let old = self.own_alpha;
            self.own_alpha = old + alpha - old * alpha;
        }
    }
}

/// Estado reutilizable por hilo para evaluar muestras.
pub(super) struct SampleScratch {
    canvases: Vec<Canvas>,
    /// Marca de cada malla: `epoch` si no tiene color en esta muestra,
    /// `epoch + 1` si está en `color_cache`; menor si no se ha mirado.
    color_stamp: Vec<u64>,
    epoch: u64,
    color_cache: Vec<[f32; 3]>,
    pub(super) vertices: VertexCache,
}

impl SampleScratch {
    pub fn new(geom_count: usize) -> Self {
        Self {
            canvases: vec![Canvas::default(); 4],
            color_stamp: vec![0; geom_count],
            epoch: 0,
            color_cache: vec![[0.0; 3]; geom_count],
            vertices: VertexCache::new(geom_count),
        }
    }

    /// Olvida los colores de la muestra anterior sin tocar las marcas: poner a
    /// cero unos pocos bytes por muestra costaba una llamada a `memset`.
    #[inline(always)]
    fn begin(&mut self, geom_count: usize) {
        if self.color_stamp.len() < geom_count {
            self.color_stamp.resize(geom_count, 0);
            self.color_cache.resize(geom_count, [0.0; 3]);
        }
        self.epoch += 2;
    }

    fn ensure_canvas(&mut self, depth: usize) {
        if self.canvases.len() <= depth {
            self.canvases.resize(depth + 1, Canvas::default());
        }
    }
}

/// Comprueba que todos los sombreados planos son sencillos: sin recortes, sin
/// caja propia y como mucho una máscara de un solo sombreado sin recortes.
pub(super) fn simple_flat(program: &CompiledProgram) -> Option<&[CShade]> {
    // Un fondo bajo la página lo lee el camino general.
    let flat = program
        .flat
        .as_deref()
        .filter(|_| program.backdrop.is_none())?;
    let simple = flat.iter().all(|shade| {
        shade.clips.is_empty()
            && shade.shading_bbox.is_none()
            && match &shade.mask {
                None => true,
                Some(mask) => mask.single.as_ref().is_some_and(|single| {
                    single.clips.is_empty()
                        && single.shading_bbox.is_none()
                        && single.mask.is_none()
                        && single.blend == Blend::Normal
                }),
            }
    });
    simple.then_some(flat)
}

/// Igual que `evaluate`, para una lista plana de sombreados ya comprobada con
/// `simple_flat`. Evita el despacho por operaciones y las comprobaciones que
/// no pueden fallar.
pub(super) fn evaluate_simple<G: GeometrySource>(
    flat: &[CShade],
    vis: &[Vec<u32>],
    sample_index: usize,
    source: &G,
    p_dev: Point,
    scratch: &mut SampleScratch,
) -> [f32; 3] {
    scratch.begin(0);
    let mut canvas = Canvas::isolated();
    let mut opaque = false;
    let mut acc = [0.0f32; 3];
    for shade in flat {
        if shade.alpha <= 0.0 {
            continue;
        }
        let mask = simple_mask_luminance(vis, sample_index, source, scratch, shade, p_dev);
        let Some(color) = geometry_color(vis, sample_index, source, scratch, shade.geom, p_dev)
        else {
            continue;
        };
        let alpha = (shade.alpha * mask).clamp(0.0, 1.0);
        if alpha <= 0.0 {
            continue;
        }
        let source_color = [
            color[0].clamp(0.0, 1.0),
            color[1].clamp(0.0, 1.0),
            color[2].clamp(0.0, 1.0),
        ];
        if opaque {
            let mixed = if shade.blend == Blend::Normal {
                source_color
            } else {
                crate::render::blend::blend(shade.blend, acc, source_color)
            };
            for ch in 0..3 {
                acc[ch] = (1.0 - alpha) * acc[ch] + alpha * mixed[ch];
            }
            continue;
        }
        if shade.blend == Blend::Normal && alpha >= 1.0 {
            acc = source_color;
            opaque = true;
            continue;
        }
        canvas.composite(source_color, alpha, shade.blend);
    }
    if opaque {
        return [
            acc[0].clamp(0.0, 1.0),
            acc[1].clamp(0.0, 1.0),
            acc[2].clamp(0.0, 1.0),
        ];
    }
    finish_canvas(&canvas)
}

fn simple_mask_luminance<G: GeometrySource>(
    vis: &[Vec<u32>],
    sample_index: usize,
    source: &G,
    scratch: &mut SampleScratch,
    shade: &CShade,
    p_dev: Point,
) -> f32 {
    let Some(mask) = &shade.mask else {
        return 1.0;
    };
    let single = mask.single.as_ref().expect("máscara sencilla");
    let inside = mask
        .node
        .bbox
        .is_none_or(|bbox| bbox.contains(mask.node.inv_device.apply(p_dev)));
    if !inside || single.alpha <= 0.0 {
        return 0.0;
    }
    match geometry_color(vis, sample_index, source, scratch, single.geom, p_dev) {
        Some(color) => {
            let lum = (0.30 * color[0] + 0.59 * color[1] + 0.11 * color[2]) * single.alpha;
            lum.clamp(0.0, 1.0)
        }
        None => 0.0,
    }
}

/// Evalúa el programa en un punto de dispositivo y devuelve el color final
/// sobre blanco, sin redondear, en [0,1].
pub(super) fn evaluate<G: GeometrySource>(
    program: &CompiledProgram,
    vis: &[Vec<u32>],
    sample_index: usize,
    source: &G,
    p_dev: Point,
    scratch: &mut SampleScratch,
) -> [f32; 3] {
    scratch.begin(program.geom_count);
    if let Some(flat) = &program.flat {
        let mut canvas = Canvas::page(program.backdrop);
        for shade in flat {
            eval_flat_shade(
                shade,
                &mut canvas,
                vis,
                sample_index,
                source,
                scratch,
                p_dev,
            );
        }
        return finish_canvas(&canvas);
    }
    scratch.ensure_canvas(0);
    scratch.canvases[0] = Canvas::page(program.backdrop);
    let mut eval = Evaluator {
        vis,
        sample_index,
        source,
        scratch,
    };
    eval.run_node(&program.root, 0, p_dev);
    let c = eval.scratch.canvases[0];
    finish_canvas(&c)
}

#[inline(always)]
fn finish_canvas(c: &Canvas) -> [f32; 3] {
    let alpha = c.rgba[3].clamp(0.0, 1.0);
    let mut out = [0.0f32; 3];
    for ch in 0..3 {
        let straight = c.rgba[ch].clamp(0.0, 1.0);
        out[ch] = (straight * alpha + (1.0 - alpha)).clamp(0.0, 1.0);
    }
    out
}

fn eval_flat_shade<G: GeometrySource>(
    shade: &CShade,
    canvas: &mut Canvas,
    vis: &[Vec<u32>],
    sample_index: usize,
    source: &G,
    scratch: &mut SampleScratch,
    p_dev: Point,
) {
    if shade.alpha <= 0.0 {
        return;
    }
    if let Some(bbox) = shade.shading_bbox
        && !bbox.contains(shade.shading_inv.apply(p_dev))
    {
        return;
    }
    let Some(color) = geometry_color(vis, sample_index, source, scratch, shade.geom, p_dev) else {
        return;
    };
    let mask = match &shade.mask {
        None => 1.0,
        Some(mask) => match &mask.single {
            Some(single) => single_mask_luminance(
                &mask.node,
                single,
                vis,
                sample_index,
                source,
                scratch,
                p_dev,
            ),
            None => return,
        },
    };
    let alpha = shade.alpha * mask;
    if alpha > 0.0 {
        canvas.composite(color, alpha, shade.blend);
    }
}

fn geometry_color<G: GeometrySource>(
    vis: &[Vec<u32>],
    sample_index: usize,
    source: &G,
    scratch: &mut SampleScratch,
    geom: usize,
    p_dev: Point,
) -> Option<[f32; 3]> {
    let stamp = scratch.color_stamp[geom];
    if stamp > scratch.epoch {
        return Some(scratch.color_cache[geom]);
    }
    if stamp == scratch.epoch {
        return None;
    }
    let tri_key = vis[geom][sample_index];
    let result = if tri_key == 0 {
        None
    } else {
        source.color(geom, tri_key, p_dev, scratch)
    };
    match result {
        Some(color) => {
            scratch.color_stamp[geom] = scratch.epoch + 1;
            scratch.color_cache[geom] = color;
            Some(color)
        }
        None => {
            scratch.color_stamp[geom] = scratch.epoch;
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn single_mask_luminance<G: GeometrySource>(
    node: &CNode,
    shade: &CShade,
    vis: &[Vec<u32>],
    sample_index: usize,
    source: &G,
    scratch: &mut SampleScratch,
    p_dev: Point,
) -> f32 {
    if let Some(bbox) = node.bbox
        && !bbox.contains(node.inv_device.apply(p_dev))
    {
        return 0.0;
    }
    if shade.alpha <= 0.0 || !clips_contain(&shade.clips, p_dev) {
        return 0.0;
    }
    if let Some(bbox) = shade.shading_bbox
        && !bbox.contains(shade.shading_inv.apply(p_dev))
    {
        return 0.0;
    }
    let Some(color) = geometry_color(vis, sample_index, source, scratch, shade.geom, p_dev) else {
        return 0.0;
    };
    let lum = (0.30 * color[0] + 0.59 * color[1] + 0.11 * color[2]) * shade.alpha;
    lum.clamp(0.0, 1.0)
}

struct Evaluator<'a, G: GeometrySource> {
    vis: &'a [Vec<u32>],
    sample_index: usize,
    source: &'a G,
    scratch: &'a mut SampleScratch,
}

impl<G: GeometrySource> Evaluator<'_, G> {
    fn run_node(&mut self, node: &CNode, canvas: usize, p_dev: Point) {
        if let Some(bbox) = node.bbox
            && !bbox.contains(node.inv_device.apply(p_dev))
        {
            return;
        }
        for op in &node.ops {
            match op {
                COp::Shade(shade) => self.eval_shade(shade, canvas, p_dev),
                COp::Group(group) => self.eval_group(group, canvas, p_dev),
            }
        }
    }

    fn eval_shade(&mut self, shade: &CShade, canvas: usize, p_dev: Point) {
        if shade.alpha <= 0.0 || !clips_contain(&shade.clips, p_dev) {
            return;
        }
        if let Some(bbox) = shade.shading_bbox
            && !bbox.contains(shade.shading_inv.apply(p_dev))
        {
            return;
        }
        let Some(color) = self.geometry_color(shade.geom, p_dev) else {
            return;
        };
        let mask = match &shade.mask {
            None => 1.0,
            Some(mask) => self.mask_luminance(mask, canvas, p_dev),
        };
        let alpha = shade.alpha * mask;
        if alpha > 0.0 {
            self.scratch.canvases[canvas].composite(color, alpha, shade.blend);
        }
    }

    fn eval_group(&mut self, group: &CGroup, canvas: usize, p_dev: Point) {
        if !clips_contain(&group.clips, p_dev) {
            return;
        }
        if !group.has_group {
            self.run_node(&group.child, canvas, p_dev);
            return;
        }
        if group.alpha <= 0.0 {
            return;
        }
        let mask = match &group.mask {
            None => 1.0,
            Some(mask) => self.mask_luminance(mask, canvas, p_dev),
        };
        if group.isolated {
            self.eval_isolated_group(group, canvas, p_dev, mask);
        } else {
            self.eval_non_isolated_group(group, canvas, p_dev, mask);
        }
    }

    fn eval_isolated_group(&mut self, group: &CGroup, canvas: usize, p_dev: Point, mask: f32) {
        let child_idx = canvas + 1;
        self.scratch.ensure_canvas(child_idx);
        self.scratch.canvases[child_idx] = Canvas::isolated();
        self.run_node(&group.child, child_idx, p_dev);
        let child = self.scratch.canvases[child_idx];
        let ca = child.rgba[3].clamp(0.0, 1.0);
        let alpha = ca * group.alpha * mask;
        if alpha > 0.0 {
            let cs = [child.rgba[0], child.rgba[1], child.rgba[2]];
            self.scratch.canvases[canvas].composite(cs, alpha, group.blend);
        }
    }

    fn eval_non_isolated_group(&mut self, group: &CGroup, canvas: usize, p_dev: Point, mask: f32) {
        let child_idx = canvas + 1;
        self.scratch.ensure_canvas(child_idx);
        let parent = self.scratch.canvases[canvas];
        self.scratch.canvases[child_idx] = Canvas::non_isolated(&parent);
        self.run_node(&group.child, child_idx, p_dev);
        let child = self.scratch.canvases[child_idx];
        let fast_normal =
            group.blend == Blend::Normal && group.alpha == 1.0 && group.mask.is_none();
        if fast_normal {
            let parent = &mut self.scratch.canvases[canvas];
            parent.rgba = child.rgba;
            if parent.track_own {
                let source_alpha = child.own_alpha.clamp(0.0, 1.0);
                let old = parent.own_alpha;
                parent.own_alpha = old + source_alpha - old * source_alpha;
            }
            return;
        }
        let ag = child.own_alpha.clamp(0.0, 1.0);
        if ag <= 0.0 {
            return;
        }
        let coeff = parent.rgba[3] / ag - parent.rgba[3];
        let mut c = [0.0f32; 3];
        for ch in 0..3 {
            let c0 = parent.rgba[ch];
            let cn = child.rgba[ch];
            c[ch] = cn + (cn - c0) * coeff;
        }
        let alpha = ag * group.alpha * mask;
        if alpha > 0.0 {
            self.scratch.canvases[canvas].composite(c, alpha, group.blend);
        }
    }

    fn mask_luminance(&mut self, mask: &CMask, canvas: usize, p_dev: Point) -> f32 {
        if let Some(shade) = &mask.single {
            return single_mask_luminance(
                &mask.node,
                shade,
                self.vis,
                self.sample_index,
                self.source,
                self.scratch,
                p_dev,
            );
        }
        let child_idx = canvas + 1;
        self.scratch.ensure_canvas(child_idx);
        self.scratch.canvases[child_idx] = Canvas::isolated();
        self.run_node(&mask.node, child_idx, p_dev);
        let c = self.scratch.canvases[child_idx];
        let lum = 0.30 * c.rgba[0] * c.rgba[3]
            + 0.59 * c.rgba[1] * c.rgba[3]
            + 0.11 * c.rgba[2] * c.rgba[3];
        lum.clamp(0.0, 1.0)
    }

    fn geometry_color(&mut self, geom: usize, p_dev: Point) -> Option<[f32; 3]> {
        geometry_color(
            self.vis,
            self.sample_index,
            self.source,
            self.scratch,
            geom,
            p_dev,
        )
    }
}

fn clips_contain(clips: &[RectClip], p_dev: Point) -> bool {
    for clip in clips {
        if !clip.rect.contains(clip.inv.apply(p_dev)) {
            return false;
        }
    }
    true
}
