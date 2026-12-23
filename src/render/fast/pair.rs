//! Relleno y trazo translúcidos de un mismo `B` por el dibujante rápido.
//!
//! El intérprete los deja en un grupo knockout no aislado. Si los dos son de
//! color liso, en modo normal y sin máscara, el grupo se resuelve con la
//! cobertura de cada uno y no hace falta el evaluador exacto: con `R` el
//! relleno sobre el fondo `P` y `s` la cobertura del trazo,
//! `(1 − s)·R + s·(P + αs·(Cs − P))`.

use super::band::BandWorker;
use super::canvas::Layer;
use super::clip::ClipMask;
use super::plan::{GroupPlan, Plan, Step};
use crate::geom::Rect;
use crate::scene::{Blend, Node, Op, Paint, Scene, StateId};

/// Si el grupo knockout `node` es un relleno y un trazo que se pueden pintar así.
pub(super) fn is_pair(scene: &Scene, node: &Node) -> bool {
    let (Some(group), [fill, stroke]) = (node.group, node.ops.as_slice()) else {
        return false;
    };
    let (
        Op::Fill {
            paint: a,
            state: fs,
            ..
        },
        Op::Stroke {
            paint: b,
            state: ss,
            ..
        },
    ) = (fill, stroke)
    else {
        return false;
    };
    let solid =
        |p: &crate::scene::PaintId| matches!(scene.paints.get(p.index()), Some(Paint::Rgb(_)));
    let plain = |id: &StateId| {
        scene
            .states
            .get(id.index())
            .is_some_and(|s| s.blend == Blend::Normal && s.soft_mask.is_none() && s.clip.is_none())
    };
    group.knockout
        && !group.isolated
        && solid(a)
        && solid(b)
        && plain(fs)
        && plain(ss)
        && scene.states[fs.index()].fill_alpha > 0.0
        && scene.states[ss.index()].stroke_alpha > 0.0
}

/// Las capas de cada pareja solo abarcan lo que pintan sus dos operaciones.
pub(super) fn bound_pairs(plan: &mut Plan) {
    let mut open: Vec<(u32, Option<Rect>)> = Vec::new();
    for (step, pixels) in plan.steps.iter().zip(&plan.boxes) {
        match *step {
            Step::GroupStart { group } if plan.groups[group as usize].pair.is_some() => {
                open.push((group, None));
            }
            Step::GroupEnd { group } if open.last().is_some_and(|&(g, _)| g == group) => {
                if let Some((_, bounds)) = open.pop() {
                    plan.groups[group as usize].bounds =
                        bounds.or(Some(Rect::new(0.0, 0.0, 0.0, 0.0)));
                }
            }
            Step::Draw { .. } if !pixels.is_empty() => {
                if let Some((_, bounds)) = open.last_mut() {
                    let here = Rect::new(
                        f64::from(pixels.x0),
                        f64::from(pixels.y0),
                        f64::from(pixels.x1),
                        f64::from(pixels.y1),
                    );
                    *bounds = Some(bounds.map_or(here, |b| {
                        Rect::new(
                            b.x0().min(here.x0()),
                            b.y0().min(here.y0()),
                            b.x1().max(here.x1()),
                            b.y1().max(here.y1()),
                        )
                    }));
                }
            }
            _ => {}
        }
    }
}

impl BandWorker<'_> {
    /// Pasa de la capa del relleno, arriba, a la del trazo.
    pub(super) fn swap_pair(&mut self) {
        let top = self.st.stack.len();
        if top >= 2 {
            self.st.stack.swap(top - 1, top - 2);
        }
    }

    /// Compone las dos capas de una pareja sobre la de debajo.
    pub(super) fn composite_pair(&mut self, gp: GroupPlan, clip: &ClipMask) {
        let (Some(stroke), Some(fill)) = (self.st.stack.pop(), self.st.stack.pop()) else {
            return;
        };
        let alpha = gp.pair.unwrap_or(1.0);
        let (width, band_top) = (self.width, self.band_top);
        if let Some(parent) = self.st.stack.last_mut() {
            for row in fill.rect.y0..fill.rect.y1 {
                for col in fill.rect.x0..fill.rect.x1 {
                    let cover = clip.alpha_at(col, row, band_top, width);
                    if cover > 0.0 {
                        blend_pixel(parent, (&fill, &stroke), (col, row), (alpha, cover));
                    }
                }
            }
        }
        self.st.free.push(stroke);
        self.st.free.push(fill);
    }
}

fn blend_pixel(
    parent: &mut Layer,
    (fill, stroke): (&Layer, &Layer),
    (col, row): (i32, i32),
    (alpha, cover): (f32, f32),
) {
    let from = fill.index_of(col, row);
    let (f, s) = (from * 4, stroke.index_of(col, row) * 4);
    let (fa, sa) = (fill.rgba[f + 3], stroke.rgba[s + 3]);
    if fa <= 0.0 && sa <= 0.0 {
        return;
    }
    let shape = (sa / alpha).clamp(0.0, 1.0);
    let to = parent.index_of(col, row);
    for ch in 0..4 {
        let under = parent.rgba[to * 4 + ch];
        let filled = under * (1.0 - fa) + fill.rgba[f + ch];
        let out = (1.0 - shape) * filled + shape * (1.0 - alpha) * under + stroke.rgba[s + ch];
        parent.rgba[to * 4 + ch] = under + (out - under) * cover;
    }
    if parent.track_own {
        let own = ((1.0 - shape) * fa + sa) * cover;
        let old = parent.own_alpha[to];
        parent.own_alpha[to] = old + own - old * own;
    }
}
