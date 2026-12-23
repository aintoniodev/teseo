//! Marcas de las piezas de pintura que se omiten por estar dañadas. Cada una
//! guarda la forma de la pieza en su sitio del orden de pintado; con la escena
//! completa, las que pisan algo pintado antes se rellenan de gris, para no
//! destapar lo que la pieza tapaba, y las demás desaparecen.

use crate::content::builder::Builder;
use crate::content::interp::Exec;
use crate::content::interp::PaintMode;
use crate::geom::{Matrix, Point, Rect};
use crate::scene::{FillRule, Op, Paint, PathBuilder, PathId, Scene, State, StateId, StrokeStyle};
use std::collections::HashSet;

/// Gris neutro de las marcas que se pintan.
pub(crate) const GRAY: [f32; 3] = [0.75; 3];
/// Con más marcas u operaciones que estas no se miran los solapes: se pintan
/// todas, que es lo que no destapa nada.
const MAX_MARKS: usize = 512;
const MAX_VISITS: usize = 2_000_000;

fn rectangle(x0: f64, y0: f64, x1: f64, y1: f64) -> PathBuilder {
    let mut path = PathBuilder::new();
    path.move_to(Point::new(x0, y0));
    path.line_to(Point::new(x1, y0));
    path.line_to(Point::new(x1, y1));
    path.line_to(Point::new(x0, y1));
    path.close();
    path
}

/// La operación de una marca, sin trazo: rellena `path` bajo el recorte de
/// `state`.
pub(crate) fn mark_op(scene: &mut Scene, path: PathId, to_node: Matrix, state: StateId) -> Op {
    let clip = scene.states.get(state.index()).and_then(|s| s.clip);
    let state = scene.add_state(State {
        clip,
        ..State::default()
    });
    Op::Fill {
        path,
        to_node: scene.add_matrix(to_node),
        rule: FillRule::NonZero,
        paint: scene.add_paint(Paint::Mark),
        state,
    }
}

/// El cuadrado unidad, la forma de una imagen.
pub(crate) fn unit_square(scene: &mut Scene) -> PathId {
    let square = rectangle(0.0, 0.0, 1.0, 1.0);
    scene.add_path_slice(&square.verbs, &square.points)
}

pub(crate) fn is_mark(scene: &Scene, op: &Op) -> bool {
    match op {
        Op::Fill { paint, .. } | Op::Stroke { paint, .. } => {
            matches!(scene.paints.get(paint.index()), Some(Paint::Mark))
        }
        _ => false,
    }
}

impl Builder<'_> {
    fn push_mark(&mut self, exec: &mut Exec<'_>, path: PathBuilder, to_node: Matrix) {
        if exec.marks.hidden() {
            return;
        }
        let path = self.scene.add_path_slice(&path.verbs, &path.points);
        let state = self.intern_state(exec.state.scene_state());
        let op = mark_op(&mut self.scene, path, to_node, state);
        exec.ops.push(op);
    }

    /// Una imagen que falta, o algo de lo que no se sabe la forma.
    pub(crate) fn mark_square(&mut self, exec: &mut Exec<'_>, to_node: Matrix) {
        self.push_mark(exec, rectangle(0.0, 0.0, 1.0, 1.0), to_node);
    }

    /// Un sombreado que falta: todo lo que deje ver el recorte.
    pub(crate) fn mark_clip(&mut self, exec: &mut Exec<'_>) {
        const FAR: f64 = 1e7;
        self.push_mark(exec, rectangle(-FAR, -FAR, FAR, FAR), Matrix::identity());
    }

    /// Los lados de un pintado que ha fallado.
    pub(crate) fn mark_paint(
        &mut self,
        exec: &mut Exec<'_>,
        mode: PaintMode,
        path: PathId,
        to_node: Matrix,
        rule: FillRule,
    ) {
        if mode != PaintMode::Stroke {
            self.mark_painted(exec, path, to_node, rule, None);
        }
        if mode != PaintMode::Fill {
            let style = exec.state.stroke_style();
            self.mark_painted(exec, path, to_node, rule, Some(style));
        }
    }

    /// Un relleno o trazo que no se puede pintar.
    pub(crate) fn mark_painted(
        &mut self,
        exec: &mut Exec<'_>,
        path: PathId,
        to_node: Matrix,
        rule: FillRule,
        stroke: Option<StrokeStyle>,
    ) {
        if exec.marks.hidden() {
            return;
        }
        let state = self.intern_state(exec.state.scene_state());
        let mut op = mark_op(&mut self.scene, path, to_node, state);
        if let Op::Fill {
            path,
            to_node,
            paint,
            state,
            ..
        } = op
        {
            op = match stroke {
                Some(style) => Op::Stroke {
                    path,
                    to_node,
                    style: self.intern_stroke(style),
                    paint,
                    state,
                },
                None => Op::Fill {
                    path,
                    to_node,
                    rule,
                    paint,
                    state,
                },
            };
        }
        exec.ops.push(op);
    }

    /// Un XObject que existe y no se puede pintar: la caja de un formulario,
    /// todo el recorte si no se sabe, o el cuadrado de una imagen.
    pub(crate) fn mark_xobject(&mut self, exec: &mut Exec<'_>, name: &[u8]) {
        let Ok(raw) = self.get_xobject_raw(exec.scope, name) else {
            return;
        };
        let ctm = exec.state.ctm;
        let is_form = self.doc.deref(&raw).is_ok_and(|obj| {
            let subtype = obj.as_stream().and_then(|s| s.dict.get(b"Subtype"));
            subtype.and_then(|s| s.as_name()) == Some(b"Form")
        });
        if !is_form {
            return self.mark_square(exec, ctm);
        }
        let Some(def) = raw.as_ref().and_then(|r| self.get_form_def(r).ok()) else {
            return self.mark_clip(exec);
        };
        // Un formulario que se llama a sí mismo no oculta nada propio.
        if self.is_active(def.object) {
            return;
        }
        let Some(b) = def.bbox else {
            return self.mark_clip(exec);
        };
        let placement = def.matrix.then(ctm);
        self.push_mark(exec, rectangle(b.x0(), b.y0(), b.x1(), b.y1()), placement);
    }
}

/// Una operación en su sitio de la página.
struct Painted {
    area: Rect,
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    let width = a.x1().min(b.x1()) - a.x0().max(b.x0());
    let height = a.y1().min(b.y1()) - a.y0().max(b.y0());
    width > 0.01 && height > 0.01
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x0().max(b.x0()), a.y0().max(b.y0()));
    let (x1, y1) = (a.x1().min(b.x1()), a.y1().min(b.y1()));
    Rect::new(x0, y0, x1.max(x0), y1.max(y0))
}

/// La caja de `op` en las coordenadas de su nodo; `None` si no tiene forma.
fn local_area(scene: &Scene, op: &Op) -> Option<Rect> {
    let path_box = |path: PathId| scene.paths.get(path).and_then(|p| p.bbox());
    let placed = |rect: Rect, to_node: usize| rect.transform_bbox(&scene.matrices[to_node]);
    match *op {
        Op::Fill { path, to_node, .. } => Some(placed(path_box(path)?, to_node.index())),
        Op::Stroke {
            path,
            to_node,
            style,
            ..
        } => {
            let style = scene.strokes.get(style.index())?;
            let pad = style.width.abs().max(0.5) * style.miter_limit.clamp(1.0, 4.0) / 2.0;
            let r = path_box(path)?;
            let wide = Rect::new(r.x0() - pad, r.y0() - pad, r.x1() + pad, r.y1() + pad);
            Some(placed(wide, to_node.index()))
        }
        Op::Image { to_node, .. } => Some(placed(Rect::new(0.0, 0.0, 1.0, 1.0), to_node.index())),
        Op::Shade {
            shading, to_node, ..
        } => {
            let bbox = scene.shadings.get(shading.index()).and_then(|s| s.bbox);
            Some(bbox.map_or(everywhere(), |r| placed(r, to_node.index())))
        }
        Op::Glyphs { run, .. } => {
            let run = scene.runs.get(run.index())?;
            let glyphs = scene
                .glyphs
                .get(run.glyphs.start as usize..run.glyphs.end as usize)?;
            glyphs
                .iter()
                .map(|g| {
                    let at = Matrix::new(1.0, 0.0, 0.0, 1.0, f64::from(g.x), 0.0);
                    Rect::new(0.0, -0.3, 1.0, 1.0).transform_bbox(&at.then(run.to_node))
                })
                .reduce(|a, b| a.union(&b))
        }
        Op::Child { .. } => None,
    }
}

fn everywhere() -> Rect {
    Rect::new(-1e9, -1e9, 1e9, 1e9)
}

/// Un fondo de un solo color que ocupa la página: no es algo que una pieza
/// tapara.
fn is_backdrop(scene: &Scene, op: &Op, area: &Rect, page: &Rect) -> bool {
    let Op::Fill { path, paint, .. } = *op else {
        return false;
    };
    matches!(scene.paints.get(paint.index()), Some(Paint::Rgb(_)))
        && scene.paths.get(path).is_some_and(|p| p.point_count() <= 5)
        && area.x0() <= page.x0() + 0.5
        && area.y0() <= page.y0() + 0.5
        && area.x1() >= page.x1() - 0.5
        && area.y1() >= page.y1() - 0.5
}

/// Recorre en orden de pintado todo lo que cae en la página. `false` si es
/// demasiado.
fn walk(scene: &Scene, page: Rect, visit: &mut dyn FnMut(Painted, &Op)) -> bool {
    let mut left = MAX_VISITS;
    // Nodo, operación siguiente, matriz hasta la página y recorte.
    let mut pending = vec![(scene.root.index(), 0, Matrix::identity(), page)];
    while let Some((node, at, to_page, clip)) = pending.pop() {
        let Some(op) = scene.nodes[node].ops.get(at) else {
            continue;
        };
        let Some(rest) = left.checked_sub(cost(scene, op)) else {
            return false;
        };
        left = rest;
        pending.push((node, at + 1, to_page, clip));
        let (Op::Fill { state, .. }
        | Op::Stroke { state, .. }
        | Op::Shade { state, .. }
        | Op::Image { state, .. }
        | Op::Glyphs { state, .. }
        | Op::Child { state, .. }) = *op;
        let clip = clipped(scene, scene.states[state.index()].clip, to_page, clip);
        if let Op::Child {
            node: child,
            to_node,
            ..
        } = *op
        {
            let inner = scene.matrices[to_node.index()].then(to_page);
            let bbox = scene.nodes[child.index()].bbox;
            let clip = bbox.map_or(clip, |b| intersect(clip, b.transform_bbox(&inner)));
            pending.push((child.index(), 0, inner, clip));
            continue;
        }
        let Some(area) = local_area(scene, op) else {
            continue;
        };
        let area = intersect(area.transform_bbox(&to_page), clip);
        visit(Painted { area }, op);
        if !cell_marks(scene, op, area, &mut left, visit) {
            return false;
        }
    }
    true
}

/// Lo que cuesta mirar `op`: uno, o un punto por glifo.
fn cost(scene: &Scene, op: &Op) -> usize {
    match op {
        Op::Glyphs { run, .. } => scene
            .runs
            .get(run.index())
            .map_or(1, |run| run.glyphs.len().max(1)),
        _ => 1,
    }
}

/// Las marcas de la celda de un patrón ocupan todo lo que el patrón rellena.
/// `false` si no queda presupuesto para mirar la celda.
fn cell_marks(
    scene: &Scene,
    op: &Op,
    area: Rect,
    left: &mut usize,
    visit: &mut dyn FnMut(Painted, &Op),
) -> bool {
    let (Op::Fill { paint, .. } | Op::Stroke { paint, .. }) = *op else {
        return true;
    };
    let Some(Paint::Tiling(id)) = scene.paints.get(paint.index()) else {
        return true;
    };
    let node = scene.tilings[id.index()].cell.index();
    let ops = &scene.nodes[node].ops;
    let Some(rest) = left.checked_sub(ops.len()) else {
        return false;
    };
    *left = rest;
    for inner in ops {
        if is_mark(scene, inner) {
            visit(Painted { area }, inner);
        }
    }
    true
}

fn clipped(
    scene: &Scene,
    mut clip: Option<crate::scene::ClipId>,
    to_page: Matrix,
    mut area: Rect,
) -> Rect {
    let mut left = 64;
    while let Some(id) = clip
        && left > 0
    {
        let c = &scene.clips[id.index()];
        let shape = scene.paths.get(c.path).and_then(|p| p.bbox());
        let matrix = c.to_node.then(to_page);
        area = shape.map_or(Rect::new(0.0, 0.0, 0.0, 0.0), |r| {
            intersect(area, r.transform_bbox(&matrix))
        });
        clip = c.parent;
        left -= 1;
    }
    area
}

/// Los índices en `paints` de las marcas que pisan algo pintado antes; `None`
/// si pisan todas.
fn touched(scene: &Scene, page: Rect) -> Option<Vec<usize>> {
    let paint_of = |op: &Op| match *op {
        Op::Fill { paint, .. } | Op::Stroke { paint, .. } => paint.index(),
        _ => usize::MAX,
    };
    let mut marks: Vec<(usize, Rect, bool)> = Vec::new();
    let complete = walk(scene, page, &mut |painted, op| {
        if is_mark(scene, op) && marks.len() <= MAX_MARKS {
            marks.push((paint_of(op), painted.area, false));
        }
    });
    if !complete || marks.len() > MAX_MARKS {
        return None;
    }
    let mut passed = 0;
    walk(scene, page, &mut |painted, op| {
        if is_mark(scene, op) {
            passed += 1;
            return;
        }
        if is_backdrop(scene, op, &painted.area, &page) {
            return;
        }
        let from = passed.min(marks.len());
        for mark in &mut marks[from..] {
            mark.2 |= overlaps(&mark.1, &painted.area);
        }
    });
    // Las que el recorrido no alcanza, como las de un formulario dentro de una
    // celda, se pintan: no se sabe qué tienen debajo.
    let seen: HashSet<usize> = marks.iter().map(|m| m.0).collect();
    let unseen = scene.paints.iter().enumerate();
    let unseen =
        unseen.filter_map(|(i, p)| (matches!(p, Paint::Mark) && !seen.contains(&i)).then_some(i));
    let hiding = marks.iter().filter(|m| m.2).map(|m| m.0);
    Some(hiding.chain(unseen).collect())
}

/// Pinta de gris las marcas que tapaban algo y quita las demás. Sin marcas no
/// hace nada.
pub(crate) fn settle(scene: &mut Scene, page: Rect) {
    if !scene.paints.iter().any(|p| matches!(p, Paint::Mark)) {
        return;
    }
    let gray = Paint::Rgb(GRAY);
    match touched(scene, page) {
        Some(paints) => paints.iter().for_each(|&i| scene.paints[i] = gray.clone()),
        None => {
            for paint in &mut scene.paints {
                if matches!(paint, Paint::Mark) {
                    *paint = gray.clone();
                }
            }
        }
    }
    let paints = &scene.paints;
    for node in &mut scene.nodes {
        node.ops.retain(|op| match *op {
            Op::Fill { paint, .. } | Op::Stroke { paint, .. } => {
                !matches!(paints.get(paint.index()), Some(Paint::Mark))
            }
            _ => true,
        });
    }
}
