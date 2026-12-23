//! De la escena a una lista de recortes, restauraciones y rellenos.

use super::polygon::{Edge, MAX_EDGES};
use super::shape::{Outlines, Shape};
use crate::pool;
use crate::scene::{Blend, ClipId, Op, Paint, Scene};
use crate::view::View;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Marca de la raíz: sin recorte.
pub(super) const ROOT: u32 = u32::MAX;

/// Un paso del dibujo de una banda.
#[derive(Debug, Clone, Copy)]
pub(super) enum Step {
    /// Guarda el recorte vigente, que más tarde habrá que recuperar.
    Save(u32),
    /// Vuelve al recorte guardado con esa marca.
    Restore(u32),
    /// Interseca el recorte vigente con la figura.
    Clip(u32),
    /// Pinta la figura con un color y una opacidad.
    Fill {
        shape: u32,
        color: [f32; 3],
        alpha: f32,
    },
}

pub(super) struct Program {
    pub steps: Vec<Step>,
    pub shapes: Vec<Shape>,
    /// Lados de las figuras poligonales.
    pub edges: Vec<Edge>,
}

/// Cambios de recorte entre dos operaciones: hasta dónde se vuelve y qué se
/// añade después.
struct Change {
    back_to: Option<u32>,
    pushed: std::ops::Range<usize>,
    op: usize,
}

struct Chain {
    changes: Vec<Change>,
    pushed: Vec<ClipId>,
    saved: Vec<bool>,
    root_saved: bool,
}

/// Recorre las operaciones y sigue la cadena de recortes como una pila.
fn follow_clips(scene: &Scene, clips_of_ops: &[Option<ClipId>]) -> Option<Chain> {
    let mut chain = Chain {
        changes: Vec::with_capacity(clips_of_ops.len()),
        pushed: Vec::new(),
        saved: vec![false; scene.clips.len()],
        root_saved: false,
    };
    let mut stack: Vec<ClipId> = Vec::new();
    let mut depth = vec![usize::MAX; scene.clips.len()];
    for (op, &target) in clips_of_ops.iter().enumerate() {
        let start = chain.pushed.len();
        let mut current = target;
        let mut keep = 0;
        while let Some(id) = current {
            let level = *depth.get(id.index())?;
            if level < stack.len() && stack[level] == id {
                keep = level + 1;
                break;
            }
            chain.pushed.push(id);
            current = scene.clips.get(id.index())?.parent;
        }
        chain.pushed[start..].reverse();
        let mut back_to = None;
        if keep < stack.len() {
            stack.truncate(keep);
            match stack.last() {
                Some(id) => {
                    chain.saved[id.index()] = true;
                    back_to = Some(id.0);
                }
                None => {
                    chain.root_saved = true;
                    back_to = Some(ROOT);
                }
            }
        }
        for &id in &chain.pushed[start..] {
            depth[id.index()] = stack.len();
            stack.push(id);
        }
        chain.changes.push(Change {
            back_to,
            pushed: start..chain.pushed.len(),
            op,
        });
    }
    Some(chain)
}

/// Color, opacidad y recorte de cada operación; `None` si alguna no es un
/// relleno liso en modo normal.
type Fills = Vec<([f32; 3], f32, Option<ClipId>)>;

fn plain_fills(scene: &Scene, ops: &[Op]) -> Option<Fills> {
    ops.iter()
        .map(|op| {
            let Op::Fill { paint, state, .. } = *op else {
                return None;
            };
            let state = scene.states.get(state.index())?;
            if state.blend != Blend::Normal || state.soft_mask.is_some() {
                return None;
            }
            let Paint::Rgb(color) = *scene.paints.get(paint.index())? else {
                return None;
            };
            Some((color, state.fill_alpha.clamp(0.0, 1.0), state.clip))
        })
        .collect()
}

/// Prepara en paralelo las figuras de los rellenos y de los recortes, y los
/// lados de sus polígonos.
fn shapes_of(scene: &Scene, ops: &[Op], clips: &[ClipId], view: &View) -> (Vec<Shape>, Vec<Edge>) {
    let total = ops.len() + clips.len();
    let mut shapes = vec![Shape::Empty; total];
    let chunk = 1024;
    let parts: Vec<Mutex<(&mut [Shape], Vec<Edge>)>> = shapes
        .chunks_mut(chunk)
        .map(|part| Mutex::new((part, Vec::new())))
        .collect();
    let used = Arc::new(AtomicUsize::new(0));
    pool::parallel_chunks(total, chunk, |_, range| {
        let mut part = parts[range.start / chunk].lock().expect("figuras");
        let mut outlines = Outlines::sharing(view.width, view.height, Arc::clone(&used));
        for (slot, i) in part.0.iter_mut().zip(range) {
            *slot = match ops.get(i) {
                Some(op) => shape_of_fill(scene, op, view, &mut outlines),
                None => {
                    let clip = &scene.clips[clips[i - ops.len()].index()];
                    let to_device = clip.to_node.then(view.page_to_pixel);
                    Shape::new(scene, clip.path, &to_device, clip.rule, &mut outlines)
                }
            };
        }
        part.1 = outlines.edges;
    });
    let locals: Vec<Vec<Edge>> = parts
        .into_iter()
        .map(|part| part.into_inner().expect("figuras").1)
        .collect();
    // El total no depende del reparto, así que la decisión tampoco.
    if used.load(Ordering::Relaxed) > MAX_EDGES {
        drop(locals);
        flatten_per_band(&mut shapes, scene, ops, clips, view);
        return (shapes, Vec::new());
    }
    let edges = gather(&mut shapes, chunk, locals);
    (shapes, edges)
}

/// Junta los lados de cada tanda, en su orden.
fn gather(shapes: &mut [Shape], chunk: usize, locals: Vec<Vec<Edge>>) -> Vec<Edge> {
    let mut edges: Vec<Edge> = Vec::with_capacity(locals.iter().map(Vec::len).sum());
    for (part, local) in shapes.chunks_mut(chunk).zip(locals) {
        let base = edges.len() as u32;
        for shape in part {
            if let Shape::Polygon(polygon) = shape {
                polygon.start += base;
            }
        }
        edges.extend(local);
    }
    edges
}

/// Cambia cada polígono por su trazado.
fn flatten_per_band(
    shapes: &mut [Shape],
    scene: &Scene,
    ops: &[Op],
    clips: &[ClipId],
    view: &View,
) {
    for (i, shape) in shapes.iter_mut().enumerate() {
        let Shape::Polygon(polygon) = shape else {
            continue;
        };
        let rule = polygon.rule;
        let (path, to_device) = match ops.get(i) {
            Some(&Op::Fill { path, to_node, .. }) => {
                let matrix = scene.matrices.get(to_node.index());
                (path, matrix.map(|m| m.then(view.page_to_pixel)))
            }
            _ => {
                let clip = &scene.clips[clips[i - ops.len()].index()];
                (clip.path, Some(clip.to_node.then(view.page_to_pixel)))
            }
        };
        *shape = to_device.map_or(Shape::Empty, |to_device| Shape::Path {
            path,
            to_device,
            rule,
        });
    }
}

/// Construye el programa a partir de rellenos y recortes ya extraídos de
/// bloques en flujo, sin guardar `PathData`.
pub(super) fn build_from_stream(
    clip_parents: &[Option<ClipId>],
    clip_shapes: &[u32],
    fills: &[([f32; 3], f32, Option<ClipId>, u32)],
    shapes: Vec<Shape>,
    edges: Vec<Edge>,
) -> Option<Program> {
    let mut chain = Chain {
        changes: Vec::with_capacity(fills.len()),
        pushed: Vec::new(),
        saved: vec![false; clip_parents.len()],
        root_saved: false,
    };
    let mut stack: Vec<ClipId> = Vec::new();
    let mut depth = vec![usize::MAX; clip_parents.len()];
    for (op, &(_, _, target, _)) in fills.iter().enumerate() {
        let start = chain.pushed.len();
        let mut current = target;
        let mut keep = 0;
        while let Some(id) = current {
            let level = *depth.get(id.index())?;
            if level < stack.len() && stack[level] == id {
                keep = level + 1;
                break;
            }
            chain.pushed.push(id);
            current = *clip_parents.get(id.index())?;
        }
        chain.pushed[start..].reverse();
        let mut back_to = None;
        if keep < stack.len() {
            stack.truncate(keep);
            match stack.last() {
                Some(id) => {
                    chain.saved[id.index()] = true;
                    back_to = Some(id.0);
                }
                None => {
                    chain.root_saved = true;
                    back_to = Some(ROOT);
                }
            }
        }
        for &id in &chain.pushed[start..] {
            depth[id.index()] = stack.len();
            stack.push(id);
        }
        chain.changes.push(Change {
            back_to,
            pushed: start..chain.pushed.len(),
            op,
        });
    }
    let mut steps = Vec::with_capacity(fills.len() + chain.pushed.len());
    if chain.root_saved {
        steps.push(Step::Save(ROOT));
    }
    for change in &chain.changes {
        if let Some(mark) = change.back_to {
            steps.push(Step::Restore(mark));
        }
        for i in change.pushed.clone() {
            let id = chain.pushed[i];
            steps.push(Step::Clip(clip_shapes[id.index()]));
            if chain.saved[id.index()] {
                steps.push(Step::Save(id.0));
            }
        }
        let (color, alpha, _, shape) = fills[change.op];
        steps.push(Step::Fill {
            shape,
            color,
            alpha,
        });
    }
    Some(Program {
        steps,
        shapes,
        edges,
    })
}

/// Un relleno sin recorte que no cubre la página obliga a seguir el recorte
/// fila a fila en todas las bandas: se deja a la composición por capas.
fn covers_page(shape: &Shape, view: &View) -> bool {
    matches!(*shape, Shape::Rect { x0, y0, x1, y1 }
        if view.is_filled_by((x0.into(), y0.into(), x1.into(), y1.into())))
}

/// Hay un relleno sin recorte que no cubre la página. Solo prepara las figuras
/// sin recorte y para en la primera parcial.
fn has_loose_partial(scene: &Scene, ops: &[Op], fills: &Fills, view: &View) -> bool {
    let loose = ops.iter().zip(fills).filter(|(_, fill)| fill.2.is_none());
    let mut outlines = Outlines::new(view.width, view.height);
    loose
        .map(|(op, _)| shape_of_fill(scene, op, view, &mut outlines))
        .any(|shape| !covers_page(&shape, view))
}

fn shape_of_fill(scene: &Scene, op: &Op, view: &View, outlines: &mut Outlines) -> Shape {
    let Op::Fill {
        path,
        to_node,
        rule,
        ..
    } = op
    else {
        return Shape::Empty;
    };
    let matrix = scene.matrices.get(to_node.index());
    matrix.map_or(Shape::Empty, |m| {
        Shape::new(scene, *path, &m.then(view.page_to_pixel), *rule, outlines)
    })
}

/// Con `strict`, un relleno parcial sin recorte la rechaza (páginas con muchos
/// recortes, donde seguir el recorte fila a fila en cada banda sale caro).
pub(super) fn build(scene: &Scene, ops: &[Op], view: &View, strict: bool) -> Option<Program> {
    let root = scene.nodes.get(scene.root.index())?;
    if root.bbox.is_some() || root.group.is_some() {
        return None;
    }
    let fills = plain_fills(scene, ops)?;
    if strict && has_loose_partial(scene, ops, &fills, view) {
        return None;
    }
    let clips_of_ops: Vec<_> = fills.iter().map(|f| f.2).collect();
    let chain = follow_clips(scene, &clips_of_ops)?;
    let (shapes, edges) = shapes_of(scene, ops, &chain.pushed, view);
    let mut steps = Vec::with_capacity(ops.len() + chain.pushed.len());
    if chain.root_saved {
        steps.push(Step::Save(ROOT));
    }
    for change in &chain.changes {
        if let Some(mark) = change.back_to {
            steps.push(Step::Restore(mark));
        }
        for i in change.pushed.clone() {
            steps.push(Step::Clip((ops.len() + i) as u32));
            let id = chain.pushed[i];
            if chain.saved[id.index()] {
                steps.push(Step::Save(id.0));
            }
        }
        let (color, alpha, _) = fills[change.op];
        steps.push(Step::Fill {
            shape: change.op as u32,
            color,
            alpha,
        });
    }
    Some(Program {
        steps,
        shapes,
        edges,
    })
}
