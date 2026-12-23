//! Caché de texturas por nivel de detalle para la cadena de grupos repetidos.
//!
//! Cada nivel de la cadena se dibuja una vez en una textura a su tamaño
//! proyectado en la página, con supermuestreo. La textura de un nivel se compone
//! remuestreando (bilineal) la del nivel inferior con cada colocación de la
//! plantilla: el coste es una pasada de texeles por nivel y no depende del
//! número de hojas. El nivel más alto, que se ve a tamaño de página, no tiene
//! textura: la página compone en cada píxel sus colocaciones de la textura del
//! nivel inferior, que cuesta menos que dibujarla y remuestrearla. El nodo base
//! (las hojas, que no son grupos) se integra por área evaluándolo punto a punto.
//!
//! Los niveles se componen de abajo arriba sobre las texturas ya promediadas
//! (`texel.rs`).
//!
//! Es una aproximación: solo se usa cuando todo cabe en texturas acotadas y la
//! composición se puede hacer por capas sin cambiar la semántica; si no, se
//! vuelve al estimador puntual.

pub(super) mod disjoint;
mod texel;

use super::super::types::Sample;
use super::plan::{MaskRef, Plan, RootKind, RootOp};
use super::render::{EvalCtx, RunState, Timings, Worker, eval_base_point, eval_root_op};
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::pool;
use crate::scene::{Blend, Scene};
use crate::sys::F4;
use crate::view::View;
use std::ops::Range;
use std::sync::Mutex;
use std::time::Instant;
use texel::{EMPTY, Texel, over, premultiplied, scaled};

/// Texeles por píxel proyectado en cada lado de una textura.
const SUPERSAMPLE: f64 = 2.0;
/// Lo mismo, si las texturas siguen siendo moderadas, cuando el nodo base no se
/// distingue: con copias menores que un píxel cada remuestreo emborrona, el
/// error se acumula nivel a nivel, y los niveles guardados son pequeños.
const FINE_SUPERSAMPLE: f64 = 3.0;
/// Lo mismo, y muestras de página por lado del píxel, cuando el nodo base se
/// distingue en la página (mide `RESOLVED_BASE_PX` o más): ahí los bordes de
/// las copias pesan en el píxel y una sola muestra por píxel los deforma. Con
/// copias menores el píxel ya promedia varias y no compensa el coste.
const RESOLVED_SUPERSAMPLE: f64 = 4.0;
const RESOLVED_PAGE_SAMPLES: usize = 2;
const RESOLVED_BASE_PX: f64 = 4.0;
/// Lado máximo de una textura con `RESOLVED_SUPERSAMPLE`, por la memoria.
const RESOLVED_MAX_SIDE: f64 = 2048.0;
/// Muestras por lado del píxel en las páginas tan pequeñas que el total no pasa
/// de `SMALL_PAGE_BUDGET`.
const SMALL_PAGE_SAMPLES: usize = 4;
const SMALL_PAGE_BUDGET: usize = 1 << 18;
/// Lado mínimo de una textura. Los niveles hondos se ven diminutos, pero cada
/// texel se reutiliza en miles de copias: su error de muestreo se vuelve sesgo
/// del color medio si la textura es demasiado basta.
const MIN_SIDE: usize = 32;
/// Lado máximo de cualquier textura; por encima se usa el estimador puntual.
const MAX_SIDE: f64 = 4096.0;
/// Muestras por lado con que se integra el nodo base entero, repartidas entre
/// sus texeles (entre 2 y 16 por texel y lado).
const BASE_SAMPLES_PER_SIDE: f64 = 128.0;
/// Filas de la página que dibuja cada tarea, con las mismas filas de trabajo.
const PAGE_BLOCK_ROWS: usize = 8;
/// Filas de textura que dibuja cada tarea.
const TEXTURE_BLOCK_ROWS: usize = 4;
/// Filas a partir de las cuales una pasada se reparte entre hilos.
const PARALLEL_ROWS: usize = 64;

/// Textura de texeles sobre un rectángulo de su espacio.
///
/// Se guarda en un solo bloque con un marco de un texel vacío alrededor, para
/// que el remuestreo bilineal lea sus cuatro vecinos sin comprobar bordes.
struct Texture {
    /// Del espacio del nodo a coordenadas de texel (centro del texel 0 en 0).
    to_texel: Matrix,
    width: usize,
    height: usize,
    /// Filas de `width + 2` texeles, con el marco incluido.
    texels: Vec<Texel>,
}

impl Texture {
    /// Dibuja la textura de `width × height` texeles sobre `bbox` fila a
    /// fila con `fill(fila, texeles)`, repartiendo bloques de filas entre
    /// hilos si `parallel`; `fill` recibe la fila ya vacía.
    fn build(
        bbox: &Rect,
        (width, height): (usize, usize),
        parallel: bool,
        fill: impl Fn(usize, &mut [Texel]) + Sync,
    ) -> Self {
        let stride = width + 2;
        let mut texels = vec![EMPTY; stride * (height + 2)];
        let block = stride * TEXTURE_BLOCK_ROWS;
        let inner = &mut texels[stride..stride * (height + 1)];
        for_each_block(inner, block, parallel, |index, rows| {
            for (k, row) in rows.chunks_exact_mut(stride).enumerate() {
                fill(index * TEXTURE_BLOCK_ROWS + k, &mut row[1..=width]);
            }
        });
        let sx = width as f64 / bbox.width();
        let sy = height as f64 / bbox.height();
        let to_texel = Matrix::new(
            sx,
            0.0,
            0.0,
            sy,
            -bbox.x0() * sx - 0.5,
            -bbox.y0() * sy - 0.5,
        );
        Self {
            to_texel,
            width,
            height,
            texels,
        }
    }

    /// Rectángulo (abierto) donde el remuestreo no es nulo, en coordenadas de texel.
    fn texel_rect(&self) -> Rect {
        Rect::new(-1.0, -1.0, self.width as f64, self.height as f64)
    }

    /// Remuestreo bilineal en coordenadas de texel, con borde vacío: el filtro
    /// de tienda reparte cada texel sin perder ni ganar cobertura, también en
    /// los bordes del grupo, que así quedan suavizados.
    #[inline(always)]
    fn fetch(&self, u: f64, v: f64) -> Texel {
        if !(u > -1.0 && u < self.width as f64 && v > -1.0 && v < self.height as f64) {
            return EMPTY;
        }
        // Con el marco, el texel (-1, -1) es el primero del bloque.
        let (x0, y0) = ((u + 1.0).floor(), (v + 1.0).floor());
        let tx = (u + 1.0 - x0) as f32;
        let ty = (v + 1.0 - y0) as f32;
        let stride = self.width + 2;
        let top = y0 as usize * stride + x0 as usize;
        let corners = &self.texels[top..top + stride + 2];
        let (a, b) = (&corners[0], &corners[1]);
        let (c, d) = (&corners[stride], &corners[stride + 1]);
        let (a, b) = (F4::load(a, 0), F4::load(b, 0));
        let (c, d) = (F4::load(c, 0), F4::load(d, 0));
        let upper = a.mul_add(b - a, F4::splat(tx));
        let lower = c.mul_add(d - c, F4::splat(tx));
        let mut out = EMPTY;
        upper
            .mul_add(lower - upper, F4::splat(ty))
            .store(&mut out, 0);
        out
    }
}

/// Una colocación de una textura dentro de la rejilla que se está dibujando.
struct Placement<'a> {
    texture: &'a Texture,
    /// De la rejilla del destino (píxeles o texeles) a texeles de la fuente.
    grid_to_texel: Matrix,
    alpha: f32,
    mask: Option<MaskRef>,
    blend: Blend,
    /// No se solapa con las anteriores de su tanda: sus áreas se suman.
    joins: bool,
}

/// Un grupo de la cadena colocado sin textura propia: su contenido se compone
/// en cada píxel con una pasada interior y después se funde como una sola capa,
/// igual que un grupo aislado. Se usa en el nivel que se ve a tamaño de página,
/// cuya textura costaría tanto como la propia página.
struct GroupPlacement<'a> {
    pass: Pass<'a>,
    alpha: f32,
    mask: Option<MaskRef>,
    blend: Blend,
    joins: bool,
}

/// Una pasada: compone las colocaciones en cada texel (o píxel) del destino,
/// evaluando en su centro.
struct Pass<'a> {
    width: usize,
    height: usize,
    /// De la rejilla del destino al espacio del nodo (para máscaras y recorte).
    grid_to_node: Matrix,
    /// Recorte del nodo (su `BBox`) cuando la rejilla no se limita a él, con
    /// las unidades del nodo que mide una celda de la rejilla.
    clip: Option<(Rect, f64)>,
    placements: &'a [Placement<'a>],
    groups: &'a [GroupPlacement<'a>],
    masks: &'a [super::plan::MaskDef],
}

impl Pass<'_> {
    /// Tramo de la fila que puede tener contenido (todo si no hay recorte).
    fn span(&self, y: f64, n: usize) -> Range<usize> {
        match &self.clip {
            Some((rect, cell)) => {
                let grown = Rect::new(
                    rect.x0() - cell,
                    rect.y0() - cell,
                    rect.x1() + cell,
                    rect.y1() + cell,
                );
                clip_span(&self.grid_to_node, y, n, &grown)
            }
            None => 0..n,
        }
    }

    /// Como `compose`, para quien lee la fila entera: fuera del tramo queda
    /// vacía en vez de con restos de la fila anterior.
    fn compose_row(&self, y: f64, line: &mut [Texel], rows: &mut RowBuffers) {
        let span = self.compose(y, line, rows);
        line[..span.start].fill(EMPTY);
        line[span.end..].fill(EMPTY);
    }

    /// Compone todas las colocaciones en la fila de centros a altura `y`.
    /// Solo escribe en el tramo devuelto; `rows` da las filas de trabajo.
    fn compose(&self, y: f64, line: &mut [Texel], rows: &mut RowBuffers) -> Range<usize> {
        let span = self.span(y, line.len());
        line[span.clone()].fill(EMPTY);
        if self.placements.iter().any(|p| p.joins) || self.groups.iter().any(|g| g.joins) {
            self.compose_runs(y, span.clone(), line, rows);
        } else {
            for placement in self.placements {
                let buffers = (&mut rows.mask[..], &[][..]);
                self.compose_texture::<false>(placement, y, span.clone(), line, buffers);
            }
            for group in self.groups {
                self.compose_group(group, y, span.clone(), line, rows, None);
            }
        }
        if let Some((rect, cell)) = &self.clip {
            self.clip_edges(rect, *cell, y, span.clone(), line);
        }
        span
    }

    /// Multiplica por la cobertura del recorte los píxeles del tramo que lo
    /// cruzan; los que caen dentro con media celda de margen quedan enteros.
    fn clip_edges(&self, rect: &Rect, cell: f64, y: f64, span: Range<usize>, line: &mut [Texel]) {
        let half = 0.5 * cell;
        let interior = if rect.width() > cell && rect.height() > cell {
            let inner = Rect::new(
                rect.x0() + half,
                rect.y0() + half,
                rect.x1() - half,
                rect.y1() - half,
            );
            clip_span(&self.grid_to_node, y, line.len(), &inner)
        } else {
            0..0
        };
        for k in span {
            if interior.contains(&k) {
                continue;
            }
            let p = self.grid_to_node.apply(Point::new(k as f64 + 0.5, y));
            let coverage = rect_coverage(rect, cell, p);
            // El píxel mezcla contenido y vacío.
            line[k] = line[k].map(|c| c * coverage);
        }
    }

    /// Como el bucle de `compose`, sumando las tandas de copias que se tocan.
    /// Solo hace falta sumar donde el tramo de una cruza el de las anteriores.
    #[inline(never)]
    fn compose_runs(&self, y: f64, span: Range<usize>, line: &mut [Texel], rows: &mut RowBuffers) {
        for run in self.placements.chunk_by(|_, next| next.joins) {
            if run.len() > 1 {
                rows.keep_backdrop(line, &span);
            }
            let mut covered = span.start..span.start;
            for placement in run {
                let rect = placement.texture.texel_rect();
                let inside = clip_span(&placement.grid_to_texel, y, line.len(), &rect);
                for (part, sum) in split(overlap(&span, &inside), &mut covered) {
                    let buffers = (&mut rows.mask[..], &rows.backdrop[..]);
                    if sum {
                        self.compose_texture::<true>(placement, y, part, line, buffers);
                    } else if !part.is_empty() {
                        self.compose_texture::<false>(placement, y, part, line, buffers);
                    }
                }
            }
        }
        for run in self.groups.chunk_by(|_, next| next.joins) {
            if run.len() > 1 {
                rows.keep_backdrop(line, &span);
            }
            let mut covered = span.start..span.start;
            for group in run {
                self.compose_group(group, y, span.clone(), line, rows, Some(&mut covered));
            }
        }
    }

    /// Compone un grupo; con `covered`, el tramo de las copias anteriores de su
    /// tanda, suma donde las cruza.
    #[inline(always)]
    fn compose_group(
        &self,
        group: &GroupPlacement<'_>,
        y: f64,
        span: Range<usize>,
        line: &mut [Texel],
        rows: &mut RowBuffers,
        covered: Option<&mut Range<usize>>,
    ) {
        // El grupo usa la fila de máscara antes que su colocación.
        let mut inner_rows = RowBuffers {
            group: Vec::new(),
            backdrop: std::mem::take(&mut rows.inner_backdrop),
            inner_backdrop: Vec::new(),
            mask: std::mem::take(&mut rows.mask),
        };
        let inner = group.pass.compose(y, &mut rows.group, &mut inner_rows);
        rows.mask = inner_rows.mask;
        rows.inner_backdrop = inner_rows.backdrop;
        let range = overlap(&span, &inner);
        self.mask_row(group.mask, y, range.clone(), &mut rows.mask);
        match covered {
            None => blend_row::<false>(group, range, line, rows),
            Some(covered) => {
                for (part, sum) in split(range, covered) {
                    if sum {
                        blend_row::<true>(group, part, line, rows);
                    } else {
                        blend_row::<false>(group, part, line, rows);
                    }
                }
            }
        }
    }

    fn compose_texture<const SUM: bool>(
        &self,
        placement: &Placement<'_>,
        y: f64,
        span: Range<usize>,
        line: &mut [Texel],
        (mask, backdrop): (&mut [f32], &[Texel]),
    ) {
        let m = &placement.grid_to_texel;
        let inside = clip_span(m, y, line.len(), &placement.texture.texel_rect());
        let start = m.apply(Point::new(0.5, y));
        let range = overlap(&span, &inside);
        self.mask_row(placement.mask, y, range.clone(), mask);
        for k in range {
            let kf = k as f64;
            let sample = placement
                .texture
                .fetch(start.x + m.a * kf, start.y + m.b * kf);
            if sample[3] <= 0.0 {
                continue;
            }
            let factor = placement.alpha * mask[k];
            if factor > 0.0 {
                let top = scaled(sample, factor.min(1.0));
                put::<SUM>(&mut line[k], backdrop, k, top, placement.blend);
            }
        }
    }

    /// Valor de la máscara en los centros `range` de la fila (1 sin máscara).
    /// Es la máscara de `mask_value`, con los puntos avanzando a paso fijo.
    fn mask_row(&self, mask: Option<MaskRef>, y: f64, range: Range<usize>, out: &mut [f32]) {
        let Some(mask) = mask else {
            out[range].fill(1.0);
            return;
        };
        let Some(def) = self.masks.get(mask.mask) else {
            out[range].fill(0.0);
            return;
        };
        let to_mask = self.grid_to_node.then(mask.to_mask_node);
        let to_domain = to_mask.then(def.to_domain);
        let (m0, dm) = (
            to_mask.apply(Point::new(0.5, y)),
            Point::new(to_mask.a, to_mask.b),
        );
        let (q0, dq) = (
            to_domain.apply(Point::new(0.5, y)),
            Point::new(to_domain.a, to_domain.b),
        );
        for k in range {
            let kf = k as f64;
            if let Some(bbox) = def.bbox
                && !bbox.contains(Point::new(m0.x + dm.x * kf, m0.y + dm.y * kf))
            {
                out[k] = 0.0;
                continue;
            }
            let dx = q0.x + dq.x * kf - def.cx;
            let dy = q0.y + dq.y * kf - def.cy;
            let t = ((dx * dx + dy * dy).sqrt() * def.inv_r1).clamp(0.0, 1.0);
            let power = if def.n == 1.5 {
                t * t.sqrt()
            } else {
                t.powf(def.n)
            };
            out[k] = ((1.0 - power).clamp(0.0, 1.0) * f64::from(def.alpha)).clamp(0.0, 1.0) as f32;
        }
    }

    /// Dibuja la pasada entera como textura sobre `bbox`.
    fn texture(&self, bbox: &Rect) -> Texture {
        let parallel = self.height >= PARALLEL_ROWS;
        Texture::build(bbox, (self.width, self.height), parallel, |row, line| {
            self.compose(row as f64 + 0.5, line, &mut RowBuffers::new(0, self.width));
        })
    }
}

/// Filas de trabajo de una pasada: el contenido de un grupo sin textura y
/// los valores de la máscara.
struct RowBuffers {
    group: Vec<Texel>,
    /// Lo que había bajo la tanda que se está sumando, y la fila equivalente
    /// para las pasadas de los grupos.
    backdrop: Vec<Texel>,
    inner_backdrop: Vec<Texel>,
    mask: Vec<f32>,
}

impl RowBuffers {
    fn new(group: usize, mask: usize) -> Self {
        Self {
            group: vec![EMPTY; group],
            backdrop: Vec::new(),
            inner_backdrop: Vec::new(),
            mask: vec![1.0; mask],
        }
    }

    fn keep_backdrop(&mut self, line: &[Texel], span: &Range<usize>) {
        self.backdrop.resize(line.len(), EMPTY);
        self.backdrop[span.clone()].copy_from_slice(&line[span.clone()]);
    }
}

/// Compone `top` en `texel`. Con `SUM` lo compone sobre `backdrop[k]` y suma la
/// diferencia: las copias de una tanda no se ven entre sí.
#[inline(always)]
fn put<const SUM: bool>(texel: &mut Texel, backdrop: &[Texel], k: usize, top: Texel, blend: Blend) {
    // Un texel que la tanda aún no ha tocado es el caso corriente.
    if !SUM || *texel == backdrop[k] {
        over(texel, top, blend);
        return;
    }
    let under = backdrop[k];
    let mut alone = under;
    over(&mut alone, top, blend);
    for ((sum, with), without) in texel.iter_mut().zip(alone).zip(under) {
        *sum += with - without;
    }
    // Dos rampas de distinto ancho pueden sumar algo más que el píxel entero,
    // y las diferencias de dos capas sobre lo mismo, pasarse del color.
    if texel[3] > 1.0 {
        let inv = 1.0 / texel[3];
        *texel = texel.map(|c| c * inv);
    }
    let alpha = texel[3].max(0.0);
    for channel in &mut texel[..3] {
        *channel = channel.clamp(0.0, alpha);
    }
}

/// Cobertura aproximada de una celda de lado `cell` centrada en `p` por `rect`:
/// producto de las rampas de un lado a cada borde.
#[inline]
fn rect_coverage(rect: &Rect, cell: f64, p: Point) -> f32 {
    let ramp = |d: f64| (0.5 + d / cell).clamp(0.0, 1.0);
    let x = ramp(p.x - rect.x0()).min(ramp(rect.x1() - p.x));
    let y = ramp(p.y - rect.y0()).min(ramp(rect.y1() - p.y));
    (x * y) as f32
}

/// Intersección de dos tramos (vacía, pero bien formada, si no se tocan).
fn overlap(a: &Range<usize>, b: &Range<usize>) -> Range<usize> {
    let start = a.start.max(b.start);
    start..a.end.min(b.end).max(start)
}

/// Parte `own` en lo que va antes, dentro y después de `covered` (dentro se
/// suma), y añade `own` a `covered`.
fn split(own: Range<usize>, covered: &mut Range<usize>) -> [(Range<usize>, bool); 3] {
    let shared = overlap(&own, covered);
    if !own.is_empty() {
        *covered = if covered.start >= covered.end {
            own.clone()
        } else {
            covered.start.min(own.start)..covered.end.max(own.end)
        };
    }
    if shared.is_empty() {
        return [(own, false), (0..0, false), (0..0, false)];
    }
    let (before, after) = (own.start..shared.start, shared.end..own.end);
    [(before, false), (shared, true), (after, false)]
}

/// Funde en `line` la fila ya compuesta de un grupo.
#[inline(always)]
fn blend_row<const SUM: bool>(
    group: &GroupPlacement<'_>,
    range: Range<usize>,
    line: &mut [Texel],
    rows: &RowBuffers,
) {
    for k in range {
        let sample = rows.group[k];
        if sample[3] <= 0.0 {
            continue;
        }
        let factor = group.alpha * rows.mask[k];
        if factor > 0.0 {
            let top = scaled(sample, factor.min(1.0));
            put::<SUM>(&mut line[k], &rows.backdrop, k, top, group.blend);
        }
    }
}

/// Índices `k` de la fila cuyo centro `(k + 0.5, y)`, llevado por `m`, cae en `rect`.
fn clip_span(m: &Matrix, y: f64, n: usize, rect: &Rect) -> Range<usize> {
    let p0 = m.apply(Point::new(0.5, y));
    let (mut lo, mut hi) = (0.0f64, n as f64 - 1.0);
    for (start, delta, min, max) in [
        (p0.x, m.a, rect.x0(), rect.x1()),
        (p0.y, m.b, rect.y0(), rect.y1()),
    ] {
        if delta.abs() < 1e-300 {
            if start < min || start > max {
                return 0..0;
            }
            continue;
        }
        let (a, b) = ((min - start) / delta, (max - start) / delta);
        lo = lo.max(a.min(b));
        hi = hi.min(a.max(b));
    }
    if hi.is_nan() || lo.is_nan() || hi < lo {
        return 0..0;
    }
    let first = lo.ceil().max(0.0) as usize;
    let last = (hi.floor() as usize + 1).min(n);
    first..last.max(first)
}

/// Píxeles por unidad del nodo superior y mayor escala de una colocación.
fn projected_scales(plan: &Plan) -> Option<(f64, f64)> {
    let top = plan.top_inv.determinant().abs().sqrt();
    let mut child = 0.0f64;
    for op in &plan.template {
        child = child.max(1.0 / op.inv.determinant().abs().sqrt());
    }
    (top.is_finite() && top > 0.0 && child.is_finite() && child > 0.0).then_some((1.0 / top, child))
}

/// Tamaño en texeles de un rectángulo proyectado a `scale` píxeles por unidad,
/// con `density` texeles por píxel y lado.
fn texture_size(bbox: &Rect, scale: f64, density: f64) -> Option<(usize, usize)> {
    let w = (bbox.width() * scale * density).ceil().max(1.0);
    let h = (bbox.height() * scale * density).ceil().max(1.0);
    if !(w <= MAX_SIDE && h <= MAX_SIDE) {
        return None;
    }
    Some(((w as usize).max(MIN_SIDE), (h as usize).max(MIN_SIDE)))
}

/// Finura con que se dibuja una cadena.
#[derive(Clone, Copy)]
struct Sampling {
    /// Texeles por píxel proyectado en cada lado de las texturas.
    density: f64,
    /// Muestras de la cadena por lado de cada píxel de la página.
    page: usize,
}

/// Fina si el nodo base se distingue en la página y sus texturas son
/// moderadas; corriente si no. La usan la comprobación y la construcción.
fn sampling(plan: &Plan) -> Sampling {
    let mut coarse = Sampling {
        density: SUPERSAMPLE,
        page: 1,
    };
    let Some(scales) = projected_scales(plan) else {
        return coarse;
    };
    let side = plan.base_bbox.width().max(plan.base_bbox.height());
    let base = side * level_scale(plan, scales, 1);
    // La textura mayor es la del nivel más alto, o la del base si las
    // colocaciones amplían.
    let largest = (1..=cached_levels(plan).max(1))
        .map(|level| side * level_scale(plan, scales, level))
        .fold(0.0f64, f64::max);
    if largest * FINE_SUPERSAMPLE <= RESOLVED_MAX_SIDE {
        coarse.density = FINE_SUPERSAMPLE;
    }
    if base >= RESOLVED_BASE_PX && largest * RESOLVED_SUPERSAMPLE <= RESOLVED_MAX_SIDE {
        Sampling {
            density: RESOLVED_SUPERSAMPLE,
            page: RESOLVED_PAGE_SAMPLES,
        }
    } else {
        coarse
    }
}

/// Dibuja el nodo base (nivel 1) evaluando sus hojas punto a punto e
/// integrando por área cada texel. Así las hojas, que no son grupos, se
/// componen con su modo de fusión sobre lo ya dibujado, como manda la norma.
fn base_texture(scene: &Scene, plan: &Plan, scale: f64, density: f64) -> Option<Texture> {
    let bbox = plan.base_bbox;
    let (width, height) = texture_size(&bbox, scale, density)?;
    let grid = (BASE_SAMPLES_PER_SIDE / width.min(height) as f64)
        .ceil()
        .clamp(2.0, 16.0) as usize;
    let dx = bbox.width() / width as f64;
    let dy = bbox.height() / height as f64;
    let parallel = height >= PARALLEL_ROWS / 4;
    let texture = Texture::build(&bbox, (width, height), parallel, |ty, out| {
        let mut worker = Worker::default();
        let mut ranges = Vec::new();
        let mut jitter = Jitter::new(ty as u64);
        for (tx, texel) in out.iter_mut().enumerate() {
            let mut sum = EMPTY;
            for iy in 0..grid {
                for ix in 0..grid {
                    let u = (ix as f64 + jitter.next()) / grid as f64;
                    let v = (iy as f64 + jitter.next()) / grid as f64;
                    let p = Point::new(
                        bbox.x0() + (tx as f64 + u) * dx,
                        bbox.y0() + (ty as f64 + v) * dy,
                    );
                    let mut canvas = [0.0f32; 4];
                    eval_base_point(scene, plan, p, &mut worker, &mut ranges, &mut canvas);
                    let point = premultiplied(canvas);
                    for ch in 0..4 {
                        sum[ch] += point[ch];
                    }
                }
            }
            let inv = 1.0 / (grid * grid) as f32;
            *texel = sum.map(|c| c * inv);
        }
    });
    Some(texture)
}

/// Generador fijo de desplazamientos dentro de cada submuestra (SplitMix64).
struct Jitter(u64);

impl Jitter {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x1234_5678)
    }

    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

/// Dibuja un nivel de la cadena aplicando la plantilla a la textura del
/// nivel inferior.
fn group_texture(plan: &Plan, scale: f64, density: f64, below: &Texture) -> Option<Texture> {
    let bbox = plan.base_bbox;
    let (width, height) = texture_size(&bbox, scale, density)?;
    let grid_to_node = Matrix::new(
        bbox.width() / width as f64,
        0.0,
        0.0,
        bbox.height() / height as f64,
        bbox.x0(),
        bbox.y0(),
    );
    let placements = template_placements(plan, below, grid_to_node);
    let pass = Pass {
        width,
        height,
        grid_to_node,
        clip: None,
        placements: &placements,
        groups: &[],
        masks: &plan.masks,
    };
    Some(pass.texture(&bbox))
}

fn template_placements<'a>(
    plan: &Plan,
    texture: &'a Texture,
    grid_to_node: Matrix,
) -> Vec<Placement<'a>> {
    plan.template
        .iter()
        .zip(&plan.joins)
        .filter(|(op, _)| op.state.alpha > 0.0)
        .map(|(op, &joins)| Placement {
            texture,
            grid_to_texel: grid_to_node.then(op.inv).then(texture.to_texel),
            alpha: op.state.alpha.clamp(0.0, 1.0),
            mask: op.state.mask,
            blend: op.state.blend,
            joins,
        })
        .collect()
}

/// Operaciones de la raíz y los píxeles que pueden tocar.
struct RootOps<'a> {
    ops: &'a [RootOp],
    cols: Range<usize>,
    rows: Range<usize>,
}

impl<'a> RootOps<'a> {
    fn new(view: &View, plan: &Plan, ops: &'a [RootOp]) -> Self {
        let none = Self {
            ops,
            cols: 0..0,
            rows: 0..0,
        };
        if ops.is_empty() {
            return none;
        }
        let full = Rect::new(0.0, 0.0, f64::from(view.width), f64::from(view.height));
        let device = match (root_bounds(ops), plan.device_to_root.invert()) {
            (Some(rect), Some(to_device)) => rect.transform_bbox(&to_device),
            _ => full,
        };
        let Some(device) = device.intersect(&full) else {
            return none;
        };
        let cols =
            device.x0().floor() as usize..(device.x1().ceil() as usize).min(view.width as usize);
        let rows =
            device.y0().floor() as usize..(device.y1().ceil() as usize).min(view.height as usize);
        Self { ops, cols, rows }
    }

    #[inline(always)]
    fn covers(&self, col: usize, row: usize) -> bool {
        self.rows.contains(&row) && self.cols.contains(&col)
    }

    /// Compone las operaciones sobre `canvas` (color recto) en el punto
    /// `(x, y)` de la página.
    #[inline]
    fn paint(
        &self,
        ctx: &EvalCtx<'_>,
        (x, y): (f64, f64),
        canvas: &mut Sample,
        worker: &mut RootWorker,
    ) {
        let run = RunState {
            origin: ctx.plan.device_to_root.apply(Point::new(x, y)),
            dir: Point::new(1.0, 0.0),
            t: 0.0,
        };
        for op in self.ops {
            eval_root_op(op, run, canvas, ctx, &mut worker.worker, &mut worker.ranges);
        }
    }
}

#[derive(Default)]
struct RootWorker {
    worker: Worker,
    ranges: Vec<Range<usize>>,
}

fn root_bounds(ops: &[RootOp]) -> Option<Rect> {
    let mut union: Option<Rect> = None;
    for op in ops {
        let rect = match &op.kind {
            RootKind::Glyphs { bbox, .. } => (*bbox)?,
            RootKind::Fill { fast, inv, .. } => fast.bounds()?.transform_bbox(&inv.invert()?),
            RootKind::Stroke { shape, inv, .. } => shape.bounds()?.transform_bbox(&inv.invert()?),
            RootKind::Shade { eval } => eval.bbox?.transform_bbox(&eval.to_shade.invert()?),
        };
        union = Some(union.map_or(rect, |u| u.union(&rect)));
    }
    union
}

/// Lleva un color premultiplicado a recto.
#[inline]
fn straight(premul: Sample) -> Sample {
    let a = premul[3].clamp(0.0, 1.0);
    if a <= 0.0 {
        return [0.0; 4];
    }
    [premul[0] / a, premul[1] / a, premul[2] / a, a].map(|c| c.clamp(0.0, 1.0))
}

/// Lo que rodea a la cadena en la página.
#[derive(Clone, Copy)]
struct Roots<'a> {
    before: &'a RootOps<'a>,
    after: &'a RootOps<'a>,
    /// RGB opaco ya pintado debajo de la cadena; `None`: papel blanco.
    below: Option<&'a [u8]>,
}

/// El píxel `index` de `below` como color opaco.
#[inline]
fn opaque(below: &[u8], index: usize) -> Sample {
    let byte = |k: usize| f32::from(below[index * 3 + k]) / 255.0;
    [byte(0), byte(1), byte(2), 1.0]
}

/// Dibuja la página directamente a RGB sobre fondo blanco: las operaciones de
/// la raíz anteriores, la cadena encima (media de cada píxel) y después las
/// posteriores, evaluadas en el centro del píxel sobre lo ya compuesto.
fn page_rgb(ctx: &EvalCtx<'_>, pass: &Pass<'_>, roots: Roots<'_>) -> Vec<u8> {
    // Sin nada debajo, el bucle por píxel no llega a mirarlo.
    match roots.below {
        None => page_rows::<false>(ctx, pass, roots),
        Some(_) => page_rows::<true>(ctx, pass, roots),
    }
}

fn page_rows<const UNDER: bool>(
    ctx: &EvalCtx<'_>,
    pass: &Pass<'_>,
    Roots {
        before,
        after,
        below,
    }: Roots<'_>,
) -> Vec<u8> {
    let width = ctx.width;
    let samples = pass.width / width.max(1);
    let mut rgb = vec![0u8; width * (pass.height / samples.max(1)) * 3];
    let block = width * 3 * PAGE_BLOCK_ROWS;
    for_each_block(&mut rgb, block, true, |index, out| {
        let mut line = vec![EMPTY; width];
        let mut sub = vec![EMPTY; pass.width];
        let groups = if pass.groups.is_empty() {
            0
        } else {
            pass.width
        };
        let mut buffers = RowBuffers::new(groups, pass.width);
        let mut worker = RootWorker::default();
        for (k, out) in out.chunks_exact_mut(width * 3).enumerate() {
            let row = index * PAGE_BLOCK_ROWS + k;
            compose_pixels(pass, row, samples, &mut line, &mut sub, &mut buffers);
            for (col, (texel, pixel)) in line.iter().zip(out.as_chunks_mut::<3>().0).enumerate() {
                let mut canvas = *texel;
                if UNDER && let Some(below) = below {
                    let mut under = opaque(below, row * width + col);
                    over(&mut under, canvas, Blend::Normal);
                    canvas = under;
                }
                if before.covers(col, row) || after.covers(col, row) {
                    canvas = paint_roots(ctx, before, after, (col, row), canvas, &mut worker);
                }
                // Sobre fondo blanco: color premultiplicado más lo que deja ver.
                let alpha = canvas[3].clamp(0.0, 1.0);
                for (byte, &channel) in pixel.iter_mut().zip(&canvas[..3]) {
                    let value = channel.clamp(0.0, alpha) + (1.0 - alpha);
                    *byte = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    });
    rgb
}

/// Deja en `line` la cadena de la fila `row` de la página: la media de las
/// `samples × samples` muestras de cada píxel, con `sub` de fila de trabajo.
fn compose_pixels(
    pass: &Pass<'_>,
    row: usize,
    samples: usize,
    line: &mut [Texel],
    sub: &mut [Texel],
    buffers: &mut RowBuffers,
) {
    if samples <= 1 {
        pass.compose_row(row as f64 + 0.5, line, buffers);
        return;
    }
    line.fill(EMPTY);
    for j in 0..samples {
        pass.compose_row((row * samples + j) as f64 + 0.5, sub, buffers);
        for (sum, group) in line.iter_mut().zip(sub.chunks_exact(samples)) {
            for texel in group {
                for ch in 0..4 {
                    sum[ch] += texel[ch];
                }
            }
        }
    }
    let inv = 1.0 / (samples * samples) as f32;
    for sum in line {
        *sum = sum.map(|c| c * inv);
    }
}

/// Reparte `data` en bloques de `block` elementos y llama a `f(índice,
/// bloque)` en cada uno, entre los hilos del pool si `parallel`. Cada hilo
/// toma el bloque siguiente cuando acaba el suyo.
fn for_each_block<T: Send>(
    data: &mut [T],
    block: usize,
    parallel: bool,
    f: impl Fn(usize, &mut [T]) + Sync,
) {
    let total = data.len().div_ceil(block.max(1));
    let threads = if parallel {
        pool::thread_count().min(total)
    } else {
        1
    };
    let queue = Mutex::new(data.chunks_mut(block.max(1)).enumerate());
    let drain = || {
        loop {
            let next = queue.lock().map(|mut blocks| blocks.next());
            match next {
                Ok(Some((index, chunk))) => f(index, chunk),
                _ => break,
            }
        }
    };
    if threads <= 1 {
        drain();
        return;
    }
    pool::run_workers(threads, &drain);
}

/// Muestras por lado del píxel con que se pintan las operaciones de la raíz
/// que van sobre o bajo la cadena: son formas nítidas (rótulos, trazos) y con
/// una sola salían sin suavizar.
const ROOT_SAMPLES: usize = 4;
/// Casillas de la rejilla que se miran primero, una por fila y columna: si
/// coinciden, el píxel no corta ningún borde y no hace falta el resto.
const ROOT_PROBES: [(usize, usize); ROOT_SAMPLES] = [(1, 0), (3, 1), (0, 2), (2, 3)];

/// Compone sobre el píxel la cadena (`chain`, premultiplicada) entre las
/// operaciones de la raíz anteriores y posteriores; devuelve premultiplicado.
fn paint_roots(
    ctx: &EvalCtx<'_>,
    before: &RootOps<'_>,
    after: &RootOps<'_>,
    (col, row): (usize, usize),
    chain: Sample,
    worker: &mut RootWorker,
) -> Sample {
    let step = 1.0 / ROOT_SAMPLES as f64;
    let mut sample = |i: usize, j: usize| {
        let at = (
            col as f64 + (i as f64 + 0.5) * step,
            row as f64 + (j as f64 + 0.5) * step,
        );
        paint_sample(ctx, before, after, (col, row), at, chain, worker)
    };
    let probes = ROOT_PROBES.map(|(i, j)| sample(i, j));
    if let Some(mean) = flat_mean(&probes) {
        return mean;
    }
    let mut sum = [0.0f32; 4];
    for j in 0..ROOT_SAMPLES {
        for i in 0..ROOT_SAMPLES {
            let value = ROOT_PROBES
                .iter()
                .position(|&at| at == (i, j))
                .map_or_else(|| sample(i, j), |k| probes[k]);
            for ch in 0..4 {
                sum[ch] += value[ch];
            }
        }
    }
    let inv = 1.0 / (ROOT_SAMPLES * ROOT_SAMPLES) as f32;
    sum.map(|c| c * inv)
}

/// La media de las sondas si ningún canal difiere entre ellas 1/510 (medio
/// nivel de 8 bits) o más: un degradado suave no necesita las demás muestras.
fn flat_mean(probes: &[Sample; ROOT_SAMPLES]) -> Option<Sample> {
    let mut mean = [0.0f32; 4];
    for (ch, out) in mean.iter_mut().enumerate() {
        let (mut low, mut high) = (probes[0][ch], probes[0][ch]);
        for probe in probes {
            low = low.min(probe[ch]);
            high = high.max(probe[ch]);
            *out += probe[ch] / ROOT_SAMPLES as f32;
        }
        if high - low >= 1.0 / 510.0 {
            return None;
        }
    }
    Some(mean)
}

/// Una muestra de [`paint_roots`] en el punto `at` del píxel `(col, row)`.
fn paint_sample(
    ctx: &EvalCtx<'_>,
    before: &RootOps<'_>,
    after: &RootOps<'_>,
    (col, row): (usize, usize),
    at: (f64, f64),
    chain: Sample,
    worker: &mut RootWorker,
) -> Sample {
    let mut canvas = [0.0f32; 4];
    if before.covers(col, row) {
        before.paint(ctx, at, &mut canvas, worker);
        canvas = premultiplied(canvas);
    }
    over(&mut canvas, chain, Blend::Normal);
    if after.covers(col, row) {
        let mut color = straight(canvas);
        after.paint(ctx, at, &mut color, worker);
        canvas = premultiplied(color);
    }
    canvas
}

/// Dibuja la página con el nivel más alto sin textura: cada colocación de la
/// plantilla en la página es un grupo que compone, píxel a píxel, las
/// colocaciones de `top` (el nivel inferior) en su propio espacio.
fn fused_page_rgb(
    ctx: &EvalCtx<'_>,
    view: &View,
    top: &Texture,
    samples: usize,
    roots: Roots<'_>,
) -> Vec<u8> {
    let plan = ctx.plan;
    let inner: Vec<(Matrix, Vec<Placement<'_>>)> = plan
        .template
        .iter()
        .map(|op| {
            let grid_to_child = page_grid(plan, samples).then(op.inv);
            (grid_to_child, template_placements(plan, top, grid_to_child))
        })
        .collect();
    let groups: Vec<GroupPlacement<'_>> = plan
        .template
        .iter()
        .zip(&inner)
        .zip(&plan.joins)
        .filter(|((op, _), _)| op.state.alpha > 0.0)
        .map(
            |((op, (grid_to_child, placements)), &joins)| GroupPlacement {
                pass: Pass {
                    width: view.width as usize * samples,
                    height: view.height as usize * samples,
                    grid_to_node: *grid_to_child,
                    clip: Some((plan.base_bbox, grid_to_child.determinant().abs().sqrt())),
                    placements,
                    groups: &[],
                    masks: &plan.masks,
                },
                alpha: op.state.alpha.clamp(0.0, 1.0),
                mask: op.state.mask,
                blend: op.state.blend,
                joins,
            },
        )
        .collect();
    page_rgb(ctx, &page_pass(view, plan, samples, &[], &groups), roots)
}

/// De la rejilla de muestras de la página, `samples` por píxel y lado, al nodo
/// superior.
fn page_grid(plan: &Plan, samples: usize) -> Matrix {
    let step = 1.0 / samples as f64;
    Matrix::new(step, 0.0, 0.0, step, 0.0, 0.0).then(plan.top_inv)
}

/// Pasada de la página sobre el nodo superior, recortada por su `BBox`.
fn page_pass<'a>(
    view: &View,
    plan: &'a Plan,
    samples: usize,
    placements: &'a [Placement<'a>],
    groups: &'a [GroupPlacement<'a>],
) -> Pass<'a> {
    Pass {
        width: view.width as usize * samples,
        height: view.height as usize * samples,
        grid_to_node: page_grid(plan, samples),
        clip: Some((
            plan.base_bbox,
            page_grid(plan, samples).determinant().abs().sqrt(),
        )),
        placements,
        groups,
        masks: &plan.masks,
    }
}

/// Indica si la cadena encaja en las texturas: la plantilla no recorta (el
/// estimador puntual tampoco lo admite) y hay al menos un nivel.
pub(crate) fn cacheable(plan: &Plan) -> bool {
    let unclipped = plan.template.iter().all(|op| op.state.clips.is_empty());
    unclipped && plan.template_count > 0 && levels_fit(plan)
}

/// Muestras por lado de cada píxel de una página de `width × height`: las de la
/// cadena, o más si la página es tan pequeña que salen baratas.
fn page_samples(chain: usize, (width, height): (u32, u32)) -> usize {
    let total = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(SMALL_PAGE_SAMPLES * SMALL_PAGE_SAMPLES);
    if total <= SMALL_PAGE_BUDGET {
        SMALL_PAGE_SAMPLES
    } else {
        chain
    }
}

/// Niveles que se guardan en textura: el más alto se compone en la página.
fn cached_levels(plan: &Plan) -> usize {
    plan.template_count - usize::from(plan.template_count >= 2)
}

/// Píxeles por unidad de la textura del nivel `level`.
fn level_scale(plan: &Plan, (top, child): (f64, f64), level: usize) -> f64 {
    top * child.powi((plan.template_count + 1 - level) as i32)
}

/// Indica si las texturas de todos los niveles guardados caben.
fn levels_fit(plan: &Plan) -> bool {
    let density = sampling(plan).density;
    projected_scales(plan).is_some_and(|scales| {
        (1..=cached_levels(plan)).all(|level| {
            let scale = level_scale(plan, scales, level);
            texture_size(&plan.base_bbox, scale, density).is_some()
        })
    })
}

/// Construye las texturas del nodo base hacia arriba hasta `levels`; `None`
/// si no caben.
fn build_levels(
    scene: &Scene,
    plan: &Plan,
    levels: usize,
    density: f64,
    timings: &mut Timings,
) -> Option<Texture> {
    let scales = projected_scales(plan)?;
    let start = Instant::now();
    let mut texture = base_texture(scene, plan, level_scale(plan, scales, 1), density)?;
    let base_done = Instant::now();
    for level in 2..=levels {
        texture = group_texture(plan, level_scale(plan, scales, level), density, &texture)?;
    }
    timings.leaf_ms = ms(base_done - start);
    timings.levels_ms = ms(base_done.elapsed());
    Some(texture)
}

fn ms(duration: std::time::Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Dibuja la página con la caché de texturas; `None` si la cadena no encaja y
/// hay que usar el estimador puntual.
pub(super) fn render_timed(
    scene: &Scene,
    view: &View,
    plan: &Plan,
) -> Option<Result<(Image, Timings), Error>> {
    render_on(scene, view, plan, None)
}

/// Dibuja la cadena sobre `below` (RGB opaco) o, sin él, sobre papel blanco;
/// `None` si no cabe en texturas y había algo debajo.
pub(crate) fn render_over(
    scene: &Scene,
    view: &View,
    plan: &Plan,
    below: Option<&[u8]>,
) -> Option<Result<Image, Error>> {
    if below.is_none() {
        return Some(super::render::render_plan(scene, view, &[], &[], plan));
    }
    render_on(scene, view, plan, below).map(|result| result.map(|(image, _)| image))
}

fn render_on(
    scene: &Scene,
    view: &View,
    plan: &Plan,
    below: Option<&[u8]>,
) -> Option<Result<(Image, Timings), Error>> {
    if !cacheable(plan) {
        return None;
    }
    let start = Instant::now();
    let mut timings = Timings::default();
    // El nivel más alto se ve a tamaño de página: se compone en cada píxel en
    // vez de dibujar su textura.
    let fused = plan.template_count >= 2;
    let fine = sampling(plan);
    let levels = cached_levels(plan);
    let top = build_levels(scene, plan, levels, fine.density, &mut timings)?;
    let samples = page_samples(fine.page, (view.width, view.height));
    let page_start = Instant::now();
    let before = RootOps::new(view, plan, &plan.root_before);
    let after = RootOps::new(view, plan, &plan.root_after);
    let ctx = EvalCtx {
        scene,
        plan,
        width: view.width as usize,
        prune: false,
        batches: &[],
    };
    let roots = Roots {
        before: &before,
        after: &after,
        below,
    };
    let rgb = if fused {
        fused_page_rgb(&ctx, view, &top, samples, roots)
    } else {
        let placements = template_placements(plan, &top, page_grid(plan, samples));
        page_rgb(
            &ctx,
            &page_pass(view, plan, samples, &placements, &[]),
            roots,
        )
    };
    timings.page_ms = ms(page_start.elapsed());
    timings.draw_ms = ms(start.elapsed());
    Some(Image::new(view.width, view.height, rgb).map(|image| (image, timings)))
}

#[cfg(test)]
mod row_tests {
    use super::*;

    #[test]
    fn a_row_outside_the_clip_keeps_nothing_of_the_previous_one() {
        let pass = Pass {
            width: 8,
            height: 8,
            grid_to_node: Matrix::identity(),
            clip: Some((Rect::new(0.0, 0.0, 4.0, 4.0), 1.0)),
            placements: &[],
            groups: &[],
            masks: &[],
        };
        let mut line = vec![[1.0; 4]; 8];
        let mut rows = RowBuffers::new(0, 8);
        pass.compose_row(7.5, &mut line, &mut rows);
        assert!(line.iter().all(|texel| *texel == EMPTY));
    }
}

#[cfg(test)]
mod sampling_tests {
    use super::super::plan::{PyState, TemplateOp};
    use super::*;

    /// Tres grupos de 28 unidades a 2 px por unidad, colocados al triple.
    fn enlarging_plan() -> Plan {
        let bbox = Rect::new(0.0, 0.0, 28.0, 28.0);
        let halve = Matrix::new(0.5, 0.0, 0.0, 0.5, 0.0, 0.0);
        let third = Matrix::new(1.0 / 3.0, 0.0, 0.0, 1.0 / 3.0, 0.0, 0.0);
        let state = PyState {
            clips: Vec::new(),
            blend: Blend::Normal,
            alpha: 1.0,
            mask: None,
        };
        Plan {
            top_inv: halve,
            root_inv: Matrix::identity(),
            device_to_root: Matrix::identity(),
            base_bbox: bbox,
            template: vec![TemplateOp {
                inv: third,
                placed: bbox,
                state,
            }],
            bottom: Vec::new(),
            leaves: Vec::new(),
            masks: Vec::new(),
            template_count: 3,
            joins: vec![false],
            root_before: Vec::new(),
            root_after: Vec::new(),
        }
    }

    #[test]
    fn a_base_level_larger_than_the_top_one_still_fits() {
        let plan = enlarging_plan();
        assert!(cacheable(&plan));
        let density = sampling(&plan).density;
        let scales = projected_scales(&plan).expect("escalas");
        for level in 1..=cached_levels(&plan) {
            let scale = level_scale(&plan, scales, level);
            let size = texture_size(&plan.base_bbox, scale, density);
            assert!(size.is_some(), "nivel {level} con densidad {density}");
        }
    }

    #[test]
    fn faint_copies_get_finer_textures_only_while_they_stay_moderate() {
        let mut plan = enlarging_plan();
        plan.template[0].inv = Matrix::new(1000.0, 0.0, 0.0, 1000.0, 0.0, 0.0);
        plan.base_bbox = Rect::new(0.0, 0.0, 1.0, 1.0);
        assert_eq!(sampling(&plan).density, FINE_SUPERSAMPLE);
        // Con la textura del nivel más alto guardada en 1500 px, 3 por píxel
        // ya no caben en el tope.
        plan.top_inv = Matrix::new(1.0 / 1.5e9, 0.0, 0.0, 1.0 / 1.5e9, 0.0, 0.0);
        assert_eq!(sampling(&plan).density, SUPERSAMPLE);
    }

    #[test]
    fn only_tiny_pages_get_more_samples() {
        assert_eq!(page_samples(1, (90, 120)), SMALL_PAGE_SAMPLES);
        assert_eq!(page_samples(2, (600, 800)), 2);
        assert_eq!(page_samples(1, (u32::MAX, u32::MAX)), 1);
    }

    #[test]
    fn probes_that_barely_differ_stand_for_the_pixel() {
        let near = |step: f32| [0, 1, 2, 3].map(|k| [0.5 + step * k as f32, 0.2, 0.1, 1.0]);
        let mean = flat_mean(&near(0.000_4)).expect("casi iguales");
        assert!((mean[0] - 0.5006).abs() < 1e-6);
        assert!(flat_mean(&near(1.0 / 255.0)).is_none());
    }
}
