//! `B`, `B*`, `b` y `b*` con transparencia: el relleno y el trazo forman un
//! grupo knockout no aislado, para que el trazo no se componga sobre el
//! relleno (ISO 32000-1, 11.7.4.4).

use super::Exec;
use crate::content::builder::Builder;
use crate::content::state::{ColorValue, GraphicsState};
use crate::error::Error;
use crate::geom::{Matrix, Rect};
use crate::scene::{Blend, FillRule, Group, Node, Op, PathId, State, StrokeStyle};

/// Holgura en unidades de página para los trazos de un píxel.
const HAIRLINE_ROOM: f64 = 4.0;

/// Si pintar uno tras otro se distingue de pintarlos como grupo.
pub(crate) fn needs_group(state: &GraphicsState) -> bool {
    let plain = state.blend == Blend::Normal && state.soft_mask.is_none();
    if plain && state.fill_alpha == 1.0 && state.stroke_alpha == 1.0 {
        return false;
    }
    // Un relleno invisible no aporta nada que el trazo deba tapar, y un trazo
    // opaco tapa lo mismo dentro que fuera del grupo.
    let opaque_stroke =
        plain && state.stroke_alpha == 1.0 && matches!(state.stroke_color, ColorValue::Rgb(_));
    state.fill_alpha != 0.0 && !opaque_stroke
}

impl Builder<'_> {
    pub(super) fn push_knockout_pair(
        &mut self,
        exec: &mut Exec<'_>,
        path: PathId,
        path_ctm: Matrix,
        rule: FillRule,
    ) -> Result<(), Error> {
        let fill = self.resolve_paint(exec.state.fill_color, exec.depth)?;
        let stroke = self.resolve_paint(exec.state.stroke_color, exec.depth)?;
        let bbox = self.painted_box(path, path_ctm, exec.state.stroke_style(), exec.depth);
        self.push_knockout_group(exec, bbox, |builder, exec| {
            builder.push_fill(exec, path, path_ctm, rule, fill)?;
            builder.push_stroke(exec, path, path_ctm, stroke)
        })
    }

    /// Lo que pinte `paint` queda dentro de un grupo knockout no aislado. La
    /// caja evita que el evaluador exacto recorra la página por cada grupo.
    pub(crate) fn push_knockout_group(
        &mut self,
        exec: &mut Exec<'_>,
        bbox: Option<Rect>,
        paint: impl FnOnce(&mut Self, &mut Exec<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        // El recorte se aplica al grupo entero, no a cada parte.
        let clip = exec.state.clip.take();
        let outer = std::mem::take(&mut exec.ops);
        let painted = paint(self, exec);
        let ops = std::mem::replace(&mut exec.ops, outer);
        exec.state.clip = clip;
        painted?;
        let node = self.scene.add_node(Node {
            bbox,
            group: Some(Group {
                isolated: false,
                knockout: true,
            }),
            ops,
        });
        let state = self.intern_state(State {
            clip,
            ..State::default()
        });
        let to_node = self.intern_matrix(Matrix::identity());
        exec.ops.push(Op::Child {
            node,
            to_node,
            state,
        });
        Ok(())
    }

    /// Caja, con holgura, de lo que pintan el relleno y el trazo de `path`.
    /// Dentro de un formulario (`depth > 0`) no la hay: allí las unidades no
    /// son las de la página y la holgura podría quedarse en nada.
    pub(crate) fn painted_box(
        &self,
        path: PathId,
        ctm: Matrix,
        stroke: StrokeStyle,
        depth: usize,
    ) -> Option<Rect> {
        if depth > 0 {
            return None;
        }
        let local = self.scene.paths.get(path)?.bbox()?;
        // Una punta en inglete llega a `miter_limit` medios anchos; un extremo
        // cuadrado, a raíz de dos.
        let reach = stroke.width.abs() / 2.0 * stroke.miter_limit.max(1.5);
        let grown = Rect::new(
            local.x0() - reach,
            local.y0() - reach,
            local.x1() + reach,
            local.y1() + reach,
        );
        let placed = grown.transform_bbox(&ctm);
        // Los trazos finos ocupan al menos un píxel, mida lo que mida.
        Some(Rect::new(
            placed.x0() - HAIRLINE_ROOM,
            placed.y0() - HAIRLINE_ROOM,
            placed.x1() + HAIRLINE_ROOM,
            placed.y1() + HAIRLINE_ROOM,
        ))
    }
}
