//! Una ruta rápida es una capa dentro de la escena, no la escena entera.
//!
//! Los reconocedores (`density`, `ovillo`, `shrink`, `hatch`, el oráculo y la
//! malla) aceptan hoy solo páginas que son exactamente su objeto. Aquí se
//! parte la lista de operaciones de la raíz en tres tramos: lo de debajo (P),
//! el núcleo (M) y lo de encima (S). Algún reconocedor acepta M como escena;
//! P y S son operaciones corrientes (rellenos y trazos lisos, texto) que se
//! dibujan por el camino general.
//!
//! Orden de pintado: P, el núcleo sobre P y S sobre el núcleo. El núcleo se
//! dibuja sobre el papel que deja P: cada ruta sabe pintar sobre un papel liso
//! o sobre una imagen ya dibujada. Las que no lo saben (la malla) solo se usan
//! si P no deja nada visible. Nada se copia: P y S son escenas pequeñas que
//! solo llevan lo que usan sus operaciones.

use super::{band, density, hatch, mandelbrot, mesh, ovillo, plan, shrink, stream_image};
use crate::error::Error;
use crate::geom::{Matrix, Point, Rect};
use crate::image::Image;
use crate::scene::{
    Blend, ClipId, Node, Op, Paint, PaintId, PathId, Scene, Segment, State, StateId,
};
use crate::view::View;
use std::collections::HashMap;

/// Operaciones corrientes que se aceptan como mucho a cada lado del núcleo.
const MAX_PIECES: usize = 4;
/// Largo de cadena de recortes desde el que se copia como un solo rectángulo.
const DEEP_CLIPS: usize = 32;

/// Lo que hay bajo una ruta rápida: papel liso o un dibujo ya hecho.
#[derive(Clone, Copy)]
pub(crate) enum Paper<'a> {
    Color([f32; 3]),
    Image(&'a [u8]),
}

impl<'a> Paper<'a> {
    pub(crate) const WHITE: Paper<'static> = Paper::Color([1.0; 3]);

    /// Papel de un dibujo: liso si todos sus píxeles son iguales.
    pub(super) fn of(under: &'a Image) -> Self {
        match uniform_color(&under.rgb) {
            Some(color) => Paper::Color(color.map(|c| f32::from(c) / 255.0)),
            None => Paper::Image(&under.rgb),
        }
    }

    /// El color, si el papel es liso.
    pub(crate) fn uniform(self) -> Option<[f32; 3]> {
        match self {
            Paper::Color(color) => Some(color),
            Paper::Image(_) => None,
        }
    }

    /// Color del píxel `index` en [0, 1].
    pub(crate) fn pixel(self, index: usize) -> [f64; 3] {
        match self {
            Paper::Color(color) => color.map(f64::from),
            Paper::Image(rgb) => {
                let at = index * 3;
                [0, 1, 2].map(|ch| f64::from(rgb[at + ch]) / 255.0)
            }
        }
    }

    /// El color en bytes, si el papel es liso.
    pub(crate) fn uniform_bytes(self) -> Option<[u8; 3]> {
        self.uniform()
            .map(|color| color.map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8))
    }

    /// Color del píxel `index` en bytes.
    pub(crate) fn bytes(self, index: usize) -> [u8; 3] {
        match self {
            Paper::Color(color) => color.map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8),
            Paper::Image(rgb) => {
                let at = index * 3;
                [rgb[at], rgb[at + 1], rgb[at + 2]]
            }
        }
    }
}

/// Color de la racha si todos sus píxeles son iguales.
pub(super) fn uniform_color(rgb: &[u8]) -> Option<[u8; 3]> {
    let (first, rest) = rgb.as_chunks::<3>().0.split_first()?;
    rest.iter().all(|pixel| pixel == first).then_some(*first)
}

/// El objeto que una ruta rápida sabe dibujar.
enum Core<'a> {
    Density(density::Density),
    Ovillo(ovillo::Ovillo),
    Shrink(shrink::Shrink<'a>),
    Hatch(hatch::Hatch),
    Oracle(mandelbrot::RenderParams),
    Mesh(mesh::Mesh),
}

impl Core<'_> {
    /// Dibuja el núcleo sobre `under` (papel blanco si no hay). `None` si la
    /// ruta no sabe componerse sobre ese dibujo y hay que seguir por el camino
    /// general.
    fn render(
        self,
        scene: &Scene,
        view: &View,
        under: Option<&Image>,
        flat: Option<[f32; 3]>,
        tone: Option<[f32; 3]>,
    ) -> Result<Option<Image>, Error> {
        let paper = under.map_or(Paper::WHITE, Paper::of);
        Ok(match self {
            Core::Density(density) => Some(density.render_over(paper)),
            Core::Ovillo(ovillo) => Some(ovillo.render_over(paper)),
            Core::Oracle(params) => Some(mandelbrot::render(&params, paper)?),
            Core::Shrink(shrink) => match under {
                None => shrink.render(),
                Some(under) => shrink.render_over(under),
            },
            Core::Hatch(hatch) => Some(match under {
                None => hatch.render(),
                Some(under) => hatch.render_over(under),
            }),
            Core::Mesh(mut mesh) => {
                let under = match (under, flat, tone) {
                    (None, ..) => mesh::Under::Clear,
                    (Some(_), Some(color), _) => mesh::Under::Solid(color),
                    (Some(image), None, Some(color)) => mesh::Under::Tone(color, image),
                    (Some(image), None, None) => mesh::Under::Over(image),
                };
                mesh.render(scene, view, under)?
            }
        })
    }
}

/// Dibuja la escena como capas si algún corte de sus operaciones deja un
/// núcleo que una ruta rápida reconoce. `None` si no hay tal corte.
pub(super) fn render(scene: &Scene, view: &View) -> Result<Option<Image>, Error> {
    let Some(root) = scene.nodes.get(scene.root.index()) else {
        return Ok(None);
    };
    // Un grupo ni aislado ni de exclusión en la raíz no cambia cómo se pinta
    // sobre la página; la malla lo admite, los demás reconocedores no.
    if root.bbox.is_some()
        || root.group.is_some_and(|g| g.knockout || g.isolated)
        || root.ops.len() < 2
    {
        return Ok(None);
    }
    let ops = &root.ops;
    let below = ops
        .iter()
        .take(MAX_PIECES)
        .take_while(|op| is_piece(scene, op))
        .count();
    let above = ops
        .iter()
        .rev()
        .take(MAX_PIECES)
        .take_while(|op| is_piece(scene, op))
        .count();
    for total in 1..=below + above {
        for under in (0..=total.min(below)).rev() {
            let over = total - under;
            if over > above || under + over >= ops.len() {
                continue;
            }
            let core = &ops[under..ops.len() - over];
            if let Some(image) =
                try_core(scene, view, (&ops[..under], core, &ops[ops.len() - over..]))?
            {
                return Ok(Some(image));
            }
        }
    }
    Ok(None)
}

/// Reconoce el núcleo y dibuja las tres capas. `None` si no es un núcleo o no
/// se puede componer.
fn try_core(
    scene: &Scene,
    view: &View,
    (under, core, over): (&[Op], &[Op], &[Op]),
) -> Result<Option<Image>, Error> {
    let (found, clip) = match recognize(scene, core, None, view)? {
        Some(found) => (found, None),
        None => {
            // Un recorte rectangular común se quita del núcleo y se compone
            // después a través de él.
            let Some((id, rect)) = common_rect_clip(scene, core, view) else {
                return Ok(None);
            };
            match recognize(scene, core, Some(id), view)? {
                Some(found) => (found, Some(rect)),
                None => return Ok(None),
            }
        }
    };
    let Some(below) = draw_below(scene, view, under)? else {
        return Ok(None);
    };
    // Lo de debajo, descrito por las operaciones: un único relleno opaco de la
    // página entera es un fondo liso exacto, también si es blanco.
    let flat = match under {
        [op] => page_fill(scene, op, view),
        _ => None,
    };
    let tone = if flat.is_none() {
        single_tone(scene, under, view)
    } else {
        None
    };
    let Some(mut image) = found.render(scene, view, below.as_ref(), flat, tone)? else {
        return Ok(None);
    };
    if let Some(rect) = clip {
        clip_through(&mut image, below.as_ref(), rect);
    }
    if over.is_empty() {
        return Ok(Some(image));
    }
    compose(scene, view, over, Some(image))
}

/// El color común de unas operaciones que son todas rellenos de rectángulos
/// opacos, lisos y sin mezcla (lo de debajo descrito por lo que pintan).
fn single_tone(scene: &Scene, ops: &[Op], view: &View) -> Option<[f32; 3]> {
    let (first, rest) = ops.split_first()?;
    let (_, tone) = solid_rect(scene, first, view)?;
    rest.iter()
        .all(|op| solid_rect(scene, op, view).is_some_and(|(_, c)| c == tone))
        .then_some(tone)
}

/// Dibuja las operaciones sobre `onto` (papel blanco si no hay): los
/// rectángulos lisos, directamente; lo demás, por el camino general. `None`
/// si alguna no se sabe copiar.
fn compose(
    scene: &Scene,
    view: &View,
    ops: &[Op],
    onto: Option<Image>,
) -> Result<Option<Image>, Error> {
    let rects: Option<Vec<_>> = ops.iter().map(|op| solid_rect(scene, op, view)).collect();
    if let Some(rects) = rects {
        let mut image = onto.unwrap_or_else(|| white(view));
        for (rect, rgb) in rects {
            paint_rect(&mut image, rect, rgb);
        }
        return Ok(Some(image));
    }
    let Some(piece) = piece_scene(scene, ops, view.page_to_pixel) else {
        return Ok(None);
    };
    draw_over(&piece, view, onto).map(Some)
}

fn white(view: &View) -> Image {
    Image {
        width: view.width,
        height: view.height,
        rgb: vec![255; view.width as usize * view.height as usize * 3],
    }
}

/// Pinta un rectángulo opaco con la cobertura de área de cada píxel.
fn paint_rect(image: &mut Image, (x0, y0, x1, y1): DeviceRect, rgb: [f32; 3]) {
    let (width, height) = (image.width as usize, image.height as usize);
    let cover =
        |lo: f64, hi: f64, at: usize| (hi.min(at as f64 + 1.0) - lo.max(at as f64)).clamp(0.0, 1.0);
    let first_x = x0.floor().max(0.0) as usize;
    let last_x = (x1.ceil().max(0.0) as usize).min(width);
    let first_y = y0.floor().max(0.0) as usize;
    let last_y = (y1.ceil().max(0.0) as usize).min(height);
    for y in first_y..last_y {
        let weight_y = cover(y0, y1, y);
        for x in first_x..last_x {
            let weight = (weight_y * cover(x0, x1, x)) as f32;
            let at = (y * width + x) * 3;
            for (ch, &c) in rgb.iter().enumerate() {
                let behind = f32::from(image.rgb[at + ch]);
                let mixed = behind + (c * 255.0 - behind) * weight;
                image.rgb[at + ch] = mixed.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Dibuja las piezas de debajo. Un primer relleno liso que cubre la página
/// entera no se dibuja: da el color del papel. `None` si no se pueden copiar;
/// `Some(None)` si no hay piezas.
fn draw_below(scene: &Scene, view: &View, under: &[Op]) -> Result<Option<Option<Image>>, Error> {
    let Some(first) = under.first() else {
        return Ok(Some(None));
    };
    let (mut image, rest) = match page_color(scene, first, view) {
        Some(color) => {
            let pixels = view.width as usize * view.height as usize;
            let mut rgb = vec![0u8; pixels * 3];
            rgb.as_chunks_mut::<3>().0.fill(color);
            let image = Image {
                width: view.width,
                height: view.height,
                rgb,
            };
            (Some(image), &under[1..])
        }
        None => (None, under),
    };
    if !rest.is_empty() {
        let Some(drawn) = compose(scene, view, rest, image)? else {
            return Ok(None);
        };
        image = Some(drawn);
    }
    Ok(Some(image))
}

/// Un relleno de color liso, opaco y sin recorte, de un rectángulo alineado
/// con los ejes: su caja en píxeles y su color.
fn solid_rect(scene: &Scene, op: &Op, view: &View) -> Option<(DeviceRect, [f32; 3])> {
    let Op::Fill {
        path,
        to_node,
        paint,
        state,
        ..
    } = *op
    else {
        return None;
    };
    let state = scene.states.get(state.index())?;
    let Paint::Rgb(rgb) = scene.paints.get(paint.index())? else {
        return None;
    };
    if state.clip.is_some()
        || state.blend != Blend::Normal
        || state.soft_mask.is_some()
        || state.fill_alpha < 1.0
    {
        return None;
    }
    let to_pixel = scene
        .matrices
        .get(to_node.index())?
        .then(view.page_to_pixel);
    Some((
        path_rect(scene, path, to_pixel)?,
        rgb.map(|c| c.clamp(0.0, 1.0)),
    ))
}

/// El color de un relleno que cubre toda la página.
fn page_color(scene: &Scene, op: &Op, view: &View) -> Option<[u8; 3]> {
    page_fill(scene, op, view).map(|rgb| rgb.map(|c| (c * 255.0).round() as u8))
}

/// Como `page_color`, con el color sin redondear.
fn page_fill(scene: &Scene, op: &Op, view: &View) -> Option<[f32; 3]> {
    let ((x0, y0, x1, y1), rgb) = solid_rect(scene, op, view)?;
    (x0 <= 0.0 && y0 <= 0.0 && x1 >= f64::from(view.width) && y1 >= f64::from(view.height))
        .then_some(rgb)
}

/// Prueba cada reconocedor sobre el tramo, del más barato al más caro. Con
/// `clip`, el tramo puede ir bajo ese recorte, que la ruta no dibuja.
fn recognize<'a>(
    scene: &'a Scene,
    ops: &[Op],
    clip: Option<ClipId>,
    view: &View,
) -> Result<Option<Core<'a>>, Error> {
    if ops.len() == 1 {
        if let Some(density) = density::recognize_ops(scene, ops, clip, view) {
            return Ok(Some(Core::Density(density)));
        }
        if let Some(ovillo) = ovillo::recognize_ops(scene, ops, clip, view) {
            return Ok(Some(Core::Ovillo(ovillo)));
        }
        if let Some(params) = mandelbrot::recognize_ops(scene, ops, clip, view) {
            return Ok(Some(Core::Oracle(params)));
        }
    }
    if clip.is_none()
        && let Some(shrink) = shrink::recognize_ops(scene, ops, view)
    {
        return Ok(Some(Core::Shrink(shrink)));
    }
    if ops.iter().all(|op| matches!(op, Op::Stroke { .. }))
        && let Some(hatch) = hatch::recognize_ops(scene, ops, clip, view)
    {
        return Ok(Some(Core::Hatch(hatch)));
    }
    if clip.is_none()
        && ops.iter().any(|op| matches!(op, Op::Shade { .. }))
        && let Some(mesh) = mesh::recognize_ops(scene, ops, view)?
    {
        return Ok(Some(Core::Mesh(mesh)));
    }
    Ok(None)
}

/// Caja de píxeles de un recorte rectangular.
type DeviceRect = (f64, f64, f64, f64);

/// El recorte que comparten todas las operaciones del tramo, si es un
/// rectángulo alineado con los ejes y sin recorte padre.
fn common_rect_clip(scene: &Scene, ops: &[Op], view: &View) -> Option<(ClipId, DeviceRect)> {
    let mut common = None;
    for op in ops {
        let state = match *op {
            Op::Fill { state, .. } | Op::Stroke { state, .. } => state,
            _ => return None,
        };
        let clip = scene.states.get(state.index())?.clip?;
        if *common.get_or_insert(clip) != clip {
            return None;
        }
    }
    let id = common?;
    let clip = scene.clips.get(id.index())?;
    if clip.parent.is_some() {
        return None;
    }
    let rect = clip_rect(scene, id, view.page_to_pixel)?;
    Some((id, rect))
}

/// Si el recorte y todos sus padres son rectángulos que contienen la imagen
/// entera: entonces no quitan ningún píxel.
pub(super) fn clip_covers_view(scene: &Scene, id: ClipId, view: &View) -> bool {
    const EDGE: f64 = 1e-6;
    let (width, height) = (f64::from(view.width), f64::from(view.height));
    let mut next = Some(id);
    // Una cadena más larga que la lista de recortes sería un ciclo.
    for _ in 0..=scene.clips.len() {
        let Some(id) = next else {
            return true;
        };
        let Some((x0, y0, x1, y1)) = clip_rect(scene, id, view.page_to_pixel) else {
            return false;
        };
        if x0 > EDGE || y0 > EDGE || x1 < width - EDGE || y1 < height - EDGE {
            return false;
        }
        next = scene.clips.get(id.index()).and_then(|c| c.parent);
    }
    false
}

/// Caja de un recorte que es un rectángulo alineado con los ejes, tras `to`.
fn clip_rect(scene: &Scene, id: ClipId, to: Matrix) -> Option<DeviceRect> {
    let clip = scene.clips.get(id.index())?;
    path_rect(scene, clip.path, clip.to_node.then(to))
}

/// Caja de un trazado que es un rectángulo alineado con los ejes, tras
/// `to_pixel`: un solo subtrazado de cuatro esquinas (cerrado o que vuelve al
/// punto de partida) cuyos lados son alternativamente horizontales y verticales.
fn path_rect(scene: &Scene, path: PathId, to_pixel: Matrix) -> Option<DeviceRect> {
    let mut corners = Vec::with_capacity(5);
    let mut closed = false;
    for (index, segment) in scene.paths.get(path)?.segments().enumerate() {
        match (segment, index) {
            (Segment::Move(p), 0) => corners.push(to_pixel.apply(p)),
            (Segment::Line(p), 1..) if !closed => corners.push(to_pixel.apply(p)),
            (Segment::Close, 1..) if !closed => closed = true,
            _ => return None,
        }
    }
    const EDGE: f64 = 1e-6;
    let same = |a: f64, b: f64| (a - b).abs() < EDGE;
    if corners.len() == 5 {
        let (first, last) = (corners[0], corners[4]);
        if !same(first.x, last.x) || !same(first.y, last.y) {
            return None;
        }
        corners.pop();
    }
    let [c0, c1, c2, c3] = corners[..] else {
        return None;
    };
    let across = same(c0.y, c1.y) && same(c1.x, c2.x) && same(c2.y, c3.y) && same(c3.x, c0.x);
    let upright = same(c0.x, c1.x) && same(c1.y, c2.y) && same(c2.x, c3.x) && same(c3.y, c0.y);
    let (x0, x1) = (c0.x.min(c2.x), c0.x.max(c2.x));
    let (y0, y1) = (c0.y.min(c2.y), c0.y.max(c2.y));
    ((across || upright) && [x0, y0, x1, y1].iter().all(|v| v.is_finite()))
        .then_some((x0, y0, x1, y1))
}

/// Deja en `image` lo dibujado solo dentro del rectángulo, y lo de debajo
/// fuera; en los bordes, por cobertura de área.
fn clip_through(image: &mut Image, below: Option<&Image>, (x0, y0, x1, y1): DeviceRect) {
    let width = image.width as usize;
    let cover =
        |lo: f64, hi: f64, at: usize| (hi.min(at as f64 + 1.0) - lo.max(at as f64)).clamp(0.0, 1.0);
    let columns: Vec<f32> = (0..width).map(|x| cover(x0, x1, x) as f32).collect();
    for (row, line) in image.rgb.chunks_exact_mut(width * 3).enumerate() {
        let weight_y = cover(y0, y1, row) as f32;
        for (x, pixel) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let weight = weight_y * columns[x];
            if weight >= 1.0 {
                continue;
            }
            let at = (row * width + x) * 3;
            for (ch, value) in pixel.iter_mut().enumerate() {
                let behind = f32::from(below.map_or(255, |b| b.rgb[at + ch]));
                let mixed = behind + (f32::from(*value) - behind) * weight;
                *value = mixed.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Una operación corriente: relleno o trazo liso, o texto.
fn is_piece(scene: &Scene, op: &Op) -> bool {
    let (paint, state) = match *op {
        Op::Fill { paint, state, .. } | Op::Stroke { paint, state, .. } => (Some(paint), state),
        Op::Glyphs { run, state } => {
            let Some(run) = scene.runs.get(run.index()) else {
                return false;
            };
            (Some(run.paint), state)
        }
        _ => return false,
    };
    let plain = paint.is_none_or(|id| matches!(scene.paints.get(id.index()), Some(Paint::Rgb(_))));
    // Solo la mezcla normal: `draw_over` parte de una base opaca, y cualquier
    // otro modo lee la opacidad de lo de debajo.
    plain
        && scene
            .states
            .get(state.index())
            .is_some_and(|state| state.soft_mask.is_none() && state.blend == Blend::Normal)
}

/// Dibuja las operaciones de la escena `piece` por el camino general, sobre
/// `onto` (papel blanco si no hay). Solo se recorre la caja que tocan.
fn draw_over(piece: &Piece, view: &View, onto: Option<Image>) -> Result<Image, Error> {
    let (width, height) = (view.width as usize, view.height as usize);
    let mut image = onto.unwrap_or_else(|| Image {
        width: view.width,
        height: view.height,
        rgb: vec![255; width * height * 3],
    });
    let whole = Some((0, 0, width, height));
    let area = match piece.area {
        Some(rect) if !piece.unbounded => clamp_area(rect, width, height),
        _ => whole,
    };
    let Some(area) = area else {
        return Ok(image);
    };
    let (x0, y0, x1, y1) = area;
    let local = View {
        width: (x1 - x0) as u32,
        height: (y1 - y0) as u32,
        page_to_pixel: view
            .page_to_pixel
            .then(Matrix::translate(-(x0 as f64), -(y0 as f64))),
    };
    let base = crop_layer(&image, area);
    let materialized = stream_image::materialize(&piece.scene, &local)?;
    let scene = materialized.as_ref().unwrap_or(&piece.scene);
    let plan = plan::prepare(scene, &local, plan::BAND_HEIGHT)?;
    let drawn = band::render_bands(scene, &plan, &local, Some(&base))?;
    for (row, line) in drawn.rgb.chunks_exact((x1 - x0) * 3).enumerate() {
        let start = ((y0 + row) * width + x0) * 3;
        image.rgb[start..start + line.len()].copy_from_slice(line);
    }
    Ok(image)
}

/// La caja de píxeles, ya redondeada hacia fuera, dentro de la imagen; `None`
/// si queda vacía.
fn clamp_area(rect: Rect, width: usize, height: usize) -> Option<(usize, usize, usize, usize)> {
    let clamp = |v: f64, max: usize| (v.clamp(0.0, max as f64)) as usize;
    let x0 = clamp((rect.x0() - 1.0).floor(), width);
    let y0 = clamp((rect.y0() - 1.0).floor(), height);
    let x1 = clamp((rect.x1() + 1.0).ceil(), width);
    let y1 = clamp((rect.y1() + 1.0).ceil(), height);
    (x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
}

/// Recorte de la imagen como capa base: RGBA premultiplicado y opaco.
fn crop_layer(image: &Image, (x0, y0, x1, y1): (usize, usize, usize, usize)) -> Vec<f32> {
    let width = image.width as usize;
    let mut layer = Vec::with_capacity((x1 - x0) * (y1 - y0) * 4);
    for row in y0..y1 {
        let line = &image.rgb[(row * width + x0) * 3..(row * width + x1) * 3];
        for pixel in line.as_chunks::<3>().0 {
            layer.extend(pixel.map(|c| f32::from(c) / 255.0));
            layer.push(1.0);
        }
    }
    layer
}

/// Escena mínima con unas operaciones de la raíz, y la caja de píxeles que
/// pueden tocar (`None` si no se sabe acotarla).
struct Piece {
    scene: Scene,
    area: Option<Rect>,
    /// Alguna operación no se sabe acotar: vale la página entera.
    unbounded: bool,
}

/// Copia a una escena nueva solo lo que usan las operaciones, sin tocar el
/// resto de la escena. `None` si alguna usa algo que no se sabe copiar.
fn piece_scene(src: &Scene, ops: &[Op], to_pixel: Matrix) -> Option<Piece> {
    let mut copy = Cloner {
        src,
        dst: Scene::new(),
        paths: HashMap::new(),
        states: HashMap::new(),
        matrices: HashMap::new(),
        paints: HashMap::new(),
        clips: HashMap::new(),
        infos: HashMap::new(),
        area: None,
        bounded: true,
        to_pixel,
    };
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        out.push(copy.op(op)?);
    }
    copy.dst.nodes[0] = Node {
        bbox: None,
        group: None,
        ops: out,
    };
    Some(Piece {
        area: copy.area.filter(|_| copy.bounded),
        unbounded: !copy.bounded,
        scene: copy.dst,
    })
}

/// Lo que se sabe de la cadena de recortes que acaba en un recorte.
#[derive(Clone, Copy)]
struct ClipInfo {
    depth: usize,
    /// Intersección de toda la cadena, si todos son rectángulos.
    rect: Option<DeviceRect>,
}

/// Intersección de dos cajas; vacía si no se tocan.
fn intersect(a: DeviceRect, b: DeviceRect) -> DeviceRect {
    (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3))
}

struct Cloner<'a> {
    src: &'a Scene,
    dst: Scene,
    paths: HashMap<u32, PathId>,
    states: HashMap<u32, StateId>,
    matrices: HashMap<u32, crate::scene::MatrixId>,
    paints: HashMap<u32, PaintId>,
    clips: HashMap<u32, ClipId>,
    infos: HashMap<u32, ClipInfo>,
    area: Option<Rect>,
    bounded: bool,
    to_pixel: Matrix,
}

impl Cloner<'_> {
    fn path(&mut self, id: PathId) -> Option<PathId> {
        if let Some(&done) = self.paths.get(&id.0) {
            return Some(done);
        }
        let path = self.src.paths.get(id)?;
        let new = self.dst.add_path_slice(path.verbs, path.points);
        self.paths.insert(id.0, new);
        Some(new)
    }

    fn matrix(&mut self, id: crate::scene::MatrixId) -> Option<crate::scene::MatrixId> {
        if let Some(&done) = self.matrices.get(&id.0) {
            return Some(done);
        }
        let new = self.dst.add_matrix(*self.src.matrices.get(id.index())?);
        self.matrices.insert(id.0, new);
        Some(new)
    }

    fn paint(&mut self, id: PaintId) -> Option<PaintId> {
        if let Some(&done) = self.paints.get(&id.0) {
            return Some(done);
        }
        let paint = self.src.paints.get(id.index())?.clone();
        let new = self.dst.add_paint(paint);
        self.paints.insert(id.0, new);
        Some(new)
    }

    fn state(&mut self, id: StateId) -> Option<StateId> {
        if let Some(&done) = self.states.get(&id.0) {
            return Some(done);
        }
        let old = self.src.states.get(id.index())?;
        let clip = match old.clip {
            Some(clip) => Some(self.clip(clip)?),
            None => None,
        };
        let new = self.dst.add_state(State {
            clip,
            soft_mask: None,
            ..old.clone()
        });
        self.states.insert(id.0, new);
        Some(new)
    }

    /// Copia la cadena de recortes, del más viejo al más nuevo. Sin recursión
    /// y con memoria por recorte: cada uno se mira y se copia una sola vez.
    fn clip(&mut self, id: ClipId) -> Option<ClipId> {
        self.describe(id)?;
        // Se sube hasta un recorte ya copiado o que se copia como un rectángulo.
        let mut pending = Vec::new();
        let mut base = None;
        let mut at = Some(id);
        while let Some(clip) = at {
            if let Some(&done) = self.clips.get(&clip.0) {
                base = Some(done);
                break;
            }
            let info = *self.infos.get(&clip.0)?;
            if let (true, Some(rect)) = (info.depth > DEEP_CLIPS, info.rect) {
                let new = self.rect_clip(rect);
                self.clips.insert(clip.0, new);
                base = Some(new);
                break;
            }
            pending.push(clip);
            at = self.src.clips.get(clip.index())?.parent;
        }
        for clip in pending.into_iter().rev() {
            let old = self.src.clips.get(clip.index())?;
            let path = self.path(old.path)?;
            let mut copy = old.clone();
            copy.parent = base;
            copy.path = path;
            let new = self.dst.add_clip(copy);
            self.clips.insert(clip.0, new);
            base = Some(new);
        }
        base
    }

    /// Anota, de la raíz de la cadena hacia `id`, el largo de cada cadena y la
    /// intersección de sus recortes si todos son rectángulos alineados con los
    /// ejes. Cada recorte se anota una sola vez.
    fn describe(&mut self, id: ClipId) -> Option<()> {
        let mut chain = Vec::new();
        let mut at = Some(id);
        while let Some(clip) = at {
            if self.infos.contains_key(&clip.0) {
                break;
            }
            chain.push(clip);
            at = self.src.clips.get(clip.index())?.parent;
        }
        for clip in chain.into_iter().rev() {
            let parent = self.src.clips.get(clip.index())?.parent;
            let above = match parent {
                Some(parent) => Some(*self.infos.get(&parent.0)?),
                None => None,
            };
            let own = clip_rect(self.src, clip, Matrix::identity());
            let rect = match (above, own) {
                (None, own) => own,
                (Some(above), Some(own)) => above.rect.map(|r| intersect(r, own)),
                _ => None,
            };
            let depth = above.map_or(0, |info| info.depth) + 1;
            self.infos.insert(clip.0, ClipInfo { depth, rect });
        }
        Some(())
    }

    fn rect_clip(&mut self, rect: DeviceRect) -> ClipId {
        // Una intersección vacía es un recorte vacío, no un rectángulo al revés.
        let (x0, y0, x1, y1) = if rect.0 < rect.2 && rect.1 < rect.3 {
            rect
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
        let mut b = crate::scene::PathBuilder::new();
        b.move_to(Point::new(x0, y0));
        b.line_to(Point::new(x1, y0));
        b.line_to(Point::new(x1, y1));
        b.line_to(Point::new(x0, y1));
        b.close();
        let path = self.dst.add_path(b.finish());
        self.dst.add_clip(crate::scene::Clip {
            parent: None,
            path,
            to_node: Matrix::identity(),
            rule: crate::scene::FillRule::NonZero,
        })
    }

    /// Une a la caja de píxeles la de un trazado ensanchado en `pad`.
    fn grow(&mut self, path: PathId, to_node: crate::scene::MatrixId, pad: f64) {
        let bounds = self.src.paths.get(path).and_then(|p| p.bbox());
        let matrix = self.src.matrices.get(to_node.index());
        let (Some(bounds), Some(matrix)) = (bounds, matrix) else {
            self.bounded = false;
            return;
        };
        let to_pixel = matrix.then(self.to_pixel);
        let scale = to_pixel
            .a
            .hypot(to_pixel.b)
            .max(to_pixel.c.hypot(to_pixel.d));
        let corners = [
            Point::new(bounds.x0(), bounds.y0()),
            Point::new(bounds.x1(), bounds.y0()),
            Point::new(bounds.x1(), bounds.y1()),
            Point::new(bounds.x0(), bounds.y1()),
        ];
        for corner in corners {
            let p = to_pixel.apply(corner);
            let reach = pad * scale;
            let point = Rect::new(p.x - reach, p.y - reach, p.x + reach, p.y + reach);
            self.area = Some(self.area.map_or(point, |area| {
                Rect::new(
                    area.x0().min(point.x0()),
                    area.y0().min(point.y0()),
                    area.x1().max(point.x1()),
                    area.y1().max(point.y1()),
                )
            }));
        }
    }

    fn op(&mut self, op: &Op) -> Option<Op> {
        match *op {
            Op::Fill {
                path,
                to_node,
                rule,
                paint,
                state,
            } => {
                self.grow(path, to_node, 0.0);
                Some(Op::Fill {
                    path: self.path(path)?,
                    to_node: self.matrix(to_node)?,
                    rule,
                    paint: self.paint(paint)?,
                    state: self.state(state)?,
                })
            }
            Op::Stroke {
                path,
                to_node,
                style,
                paint,
                state,
            } => {
                let stroke = self.src.strokes.get(style.index())?.clone();
                let reach = 0.5 * stroke.width * stroke.miter_limit.max(std::f64::consts::SQRT_2);
                self.grow(path, to_node, reach);
                let style = self.dst.add_stroke(stroke);
                Some(Op::Stroke {
                    path: self.path(path)?,
                    to_node: self.matrix(to_node)?,
                    style,
                    paint: self.paint(paint)?,
                    state: self.state(state)?,
                })
            }
            Op::Glyphs { run, state } => {
                self.bounded = false;
                let old = self.src.runs.get(run.index())?.clone();
                let start = self.dst.glyphs.len() as u32;
                let glyphs = self
                    .src
                    .glyphs
                    .get(old.glyphs.start as usize..old.glyphs.end as usize)?;
                self.dst.glyphs.extend_from_slice(glyphs);
                let mut new = old;
                new.paint = self.paint(new.paint)?;
                new.glyphs = start..self.dst.glyphs.len() as u32;
                self.dst.runs.push(new);
                Some(Op::Glyphs {
                    run: crate::scene::RunId((self.dst.runs.len() - 1) as u32),
                    state: self.state(state)?,
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
