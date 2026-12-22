//! Página como lista de tramos: cada Form recursiva enorme de la raíz va por
//! la pirámide y lo demás por el camino general, en orden y sobre los mismos
//! píxeles.
//!
//! Componer por capas sobre papel blanco equivale a componer en el grupo de
//! página (aislado) mientras lo que va encima de otra cosa use la mezcla
//! Normal, que es asociativa: con cualquier otra se renuncia.

use super::pyramid;
use super::render::render_general_subset;
use crate::error::Error;
use crate::image::Image;
use crate::scene::{Blend, Op, Paint, Scene};
use crate::view::View;
use std::collections::HashSet;

/// Tope de tramos con pirámide: cada uno construye sus texturas.
const MAX_PYRAMIDS: usize = 8;
/// Hojas mínimas para que una Form cuente como enorme.
const MIN_LEAVES: u64 = 256;
/// Tope de Form compiladas como prueba: cada una puede costar tanto como el
/// fichero.
const MAX_ATTEMPTS: usize = 32;

enum Layer {
    Pyramid(Box<pyramid::Plan>),
    General(Vec<Op>),
}

pub(super) struct Stack {
    layers: Vec<Layer>,
}

/// Lo que es una operación de la raíz para el reparto.
enum Found {
    Plain,
    Pyramid(Box<pyramid::Plan>),
    /// Una Form enorme que la pirámide no puede guardar, o demasiadas Form
    /// distintas que probar: no se parte la página.
    GiveUp,
}

/// Busca las pirámides de la raíz sin repetir el trabajo ya descartado.
#[derive(Default)]
struct Finder {
    plain: HashSet<usize>,
    attempts: usize,
}

impl Finder {
    fn look(&mut self, scene: &Scene, view: &View, op: &Op) -> Found {
        let Op::Child { node, .. } = op else {
            return Found::Plain;
        };
        let group = scene.nodes.get(node.index()).and_then(|n| n.group);
        // Antes que la memoria, que es por Form: lo que depende de este `Do`.
        if group.is_none() || !placed_plainly(scene, op) || self.plain.contains(&node.index()) {
            return Found::Plain;
        }
        self.attempts += 1;
        if self.attempts > MAX_ATTEMPTS {
            return Found::GiveUp;
        }
        let plan = pyramid::compile_parts(scene, view, op, &[], &[]);
        let Some(plan) = plan.filter(|plan| leaves(plan) >= MIN_LEAVES) else {
            self.plain.insert(node.index());
            return Found::Plain;
        };
        if pyramid::cacheable(&plan) {
            Found::Pyramid(Box::new(plan))
        } else {
            Found::GiveUp
        }
    }
}

/// El estado y la matriz del `Do` admiten una pirámide; si no, no dicen nada
/// de la Form.
fn placed_plainly(scene: &Scene, op: &Op) -> bool {
    let Op::Child { to_node, state, .. } = *op else {
        return false;
    };
    let state = scene.states.get(state.index());
    let matrix = scene.matrices.get(to_node.index());
    state.is_some_and(|s| {
        s.blend == Blend::Normal && s.fill_alpha == 1.0 && s.clip.is_none() && s.soft_mask.is_none()
    }) && matrix.is_some_and(|m| m.invert().is_some())
}

/// Hojas que dibuja la cadena.
fn leaves(plan: &pyramid::Plan) -> u64 {
    let levels = u32::try_from(plan.template_count).unwrap_or(u32::MAX);
    (plan.template.len() as u64)
        .saturating_pow(levels)
        .saturating_mul(plan.bottom.len() as u64)
}

/// Lo que pinta `op` sobre lo que ya hay usa siempre la mezcla Normal. Un grupo
/// aislado solo se compone con su propia mezcla; lo demás lee el fondo y se
/// recorre entero.
fn normal_over(scene: &Scene, op: &Op, seen: &mut HashSet<usize>) -> bool {
    let state = match *op {
        Op::Fill { state, .. }
        | Op::Stroke { state, .. }
        | Op::Shade { state, .. }
        | Op::Image { state, .. }
        | Op::Glyphs { state, .. }
        | Op::Child { state, .. } => state,
    };
    if scene.states.get(state.index()).map(|s| s.blend) != Some(Blend::Normal) {
        return false;
    }
    let paint = match *op {
        Op::Fill { paint, .. } | Op::Stroke { paint, .. } => Some(paint),
        Op::Glyphs { run, .. } => scene.runs.get(run.index()).map(|r| r.paint),
        _ => None,
    };
    if let Some(paint) = paint
        && !matches!(scene.paints.get(paint.index()), Some(Paint::Rgb(_)))
    {
        return false;
    }
    let Op::Child { node, .. } = *op else {
        return true;
    };
    let Some(child) = scene.nodes.get(node.index()) else {
        return false;
    };
    if child.group.is_some_and(|g| g.isolated && !g.knockout) || !seen.insert(node.index()) {
        return true;
    }
    !child.group.is_some_and(|g| g.knockout)
        && child.ops.iter().all(|op| normal_over(scene, op, seen))
}

/// Parte la raíz en tramos; `None` si no hay pirámide, si la raíz es solo una
/// (eso ya tiene su camino) o si componer por capas cambiaría el resultado.
pub(super) fn compile(scene: &Scene, view: &View) -> Option<Stack> {
    let root = scene.nodes.get(scene.root.index())?;
    if root.group.is_some_and(|g| g.knockout) || root.ops.len() < 2 {
        return None;
    }
    let mut layers = Vec::new();
    let mut general = Vec::new();
    let mut pyramids = 0;
    let mut seen = HashSet::new();
    let mut finder = Finder::default();
    for (index, op) in root.ops.iter().enumerate() {
        let found = finder.look(scene, view, op);
        if matches!(found, Found::GiveUp) {
            return None;
        }
        if let Found::Pyramid(plan) = found {
            pyramids += 1;
            if pyramids > MAX_PYRAMIDS {
                return None;
            }
            if !general.is_empty() {
                layers.push(Layer::General(std::mem::take(&mut general)));
            }
            layers.push(Layer::Pyramid(plan));
        } else {
            // Solo el primer tramo se pinta sobre el papel desnudo.
            let bare = pyramids == 0 && index == general.len();
            if !bare && !normal_over(scene, op, &mut seen) {
                return None;
            }
            general.push(*op);
        }
    }
    if pyramids == 0 {
        return None;
    }
    if !general.is_empty() {
        layers.push(Layer::General(general));
    }
    Some(Stack { layers })
}

/// Dibuja los tramos en orden, cada uno sobre el anterior.
pub(super) fn render(scene: &Scene, view: &View, stack: &Stack) -> Result<Image, Error> {
    let mut page: Option<Image> = None;
    for layer in &stack.layers {
        let below = page.as_ref().map(|image| image.rgb.as_slice());
        page = Some(match layer {
            Layer::General(ops) => render_general_subset(scene, view, ops, below)?,
            Layer::Pyramid(plan) => match pyramid::render_over(scene, view, plan, below) {
                Some(image) => image?,
                // Las texturas no caben: la página entera por el camino general.
                None => {
                    let ops = &scene.nodes[scene.root.index()].ops;
                    return render_general_subset(scene, view, ops, None);
                }
            },
        });
    }
    match page {
        Some(image) => Ok(image),
        None => render_general_subset(scene, view, &[], None),
    }
}
