//! Relleno y trazo con un color ya resuelto, incluido el patrón de sombreado
//! (`PatternType 2`).
//!
//! El relleno recorta el sombreado con el trazado. El trazo no se puede
//! recortar así: se pinta el sombreado a través de una máscara de luminosidad
//! que es el mismo trazo en blanco.

use super::{Exec, ResolvedPaint};
use crate::content::builder::{Builder, PatternInfo};
use crate::content::resources::ExtGStateDef;
use crate::content::state::PatternDefId;
use crate::error::Error;
use crate::font;
use crate::geom::{Matrix, Point};
use crate::scene::{
    Blend, ClipId, FillRule, Group, Node, Op, Paint, PathBuilder, PathId, RunGlyph, ShadingId,
    SoftMask, State, StrokeId,
};

/// Qué parte del trazado se pinta.
#[derive(Clone, Copy)]
enum Target {
    Fill(FillRule),
    Stroke(StrokeId),
}

impl Builder<'_> {
    /// Una serie de glifos con patrón de sombreado: sus contornos juntos son
    /// el trazado que se rellena.
    pub(super) fn push_shaded_run(
        &mut self,
        exec: &mut Exec<'_>,
        glyphs: &[RunGlyph],
        to_node: Matrix,
        resolved: ResolvedPaint,
    ) -> Result<(), Error> {
        let mut verbs = Vec::new();
        let mut points = Vec::new();
        for glyph in glyphs {
            let outline = font::outline(glyph.glyph)?;
            verbs.extend_from_slice(&outline.verbs);
            let at = |p: &Point| Point::new(p.x + f64::from(glyph.x), p.y);
            points.extend(outline.points.iter().map(at));
        }
        let path = self.scene.add_path_slice(&verbs, &points);
        self.push_fill(exec, path, to_node, FillRule::NonZero, resolved)
    }

    pub(crate) fn push_fill(
        &mut self,
        exec: &mut Exec<'_>,
        path: PathId,
        path_ctm: Matrix,
        rule: FillRule,
        resolved: ResolvedPaint,
    ) -> Result<(), Error> {
        match resolved {
            ResolvedPaint::Paint(paint) => {
                let state = self.intern_state(exec.state.scene_state());
                let paint = self.intern_paint(paint);
                let to_node = self.intern_matrix(path_ctm);
                exec.ops.push(Op::Fill {
                    path,
                    to_node,
                    rule,
                    paint,
                    state,
                });
                Ok(())
            }
            ResolvedPaint::Shading(def) => {
                self.paint_shading_pattern(exec, path, path_ctm, Target::Fill(rule), def)
            }
        }
    }

    pub(crate) fn push_stroke(
        &mut self,
        exec: &mut Exec<'_>,
        path: PathId,
        path_ctm: Matrix,
        resolved: ResolvedPaint,
    ) -> Result<(), Error> {
        let style = self.intern_stroke(exec.state.stroke_style());
        match resolved {
            ResolvedPaint::Paint(paint) => {
                let state = self.intern_state(exec.state.scene_state());
                let paint = self.intern_paint(paint);
                let to_node = self.intern_matrix(path_ctm);
                exec.ops.push(Op::Stroke {
                    path,
                    to_node,
                    style,
                    paint,
                    state,
                });
                Ok(())
            }
            ResolvedPaint::Shading(def) => {
                self.paint_shading_pattern(exec, path, path_ctm, Target::Stroke(style), def)
            }
        }
    }

    fn paint_shading_pattern(
        &mut self,
        exec: &mut Exec<'_>,
        path: PathId,
        path_ctm: Matrix,
        target: Target,
        def: PatternDefId,
    ) -> Result<(), Error> {
        let PatternInfo::Shading {
            shading,
            matrix,
            ext_gstate,
            background,
        } = self.pattern_info(def).clone()
        else {
            return Err(Error::Invalid("el patrón no es de sombreado".into()));
        };
        let state = self.shading_pattern_state(exec, target, matrix, ext_gstate.as_deref())?;
        let state = self.shape_state(path, path_ctm, target, state);
        match background {
            Some(color) => {
                let under = (path, path_ctm, color);
                self.push_backed_shade(exec, under, shading, matrix, state);
            }
            None => self.push_shade(exec, shading, matrix, state),
        }
        Ok(())
    }

    /// Estado con el que se pinta el patrón: el actual, con el alfa de la
    /// operación y lo que cambie el `/ExtGState` del patrón.
    fn shading_pattern_state(
        &mut self,
        exec: &Exec<'_>,
        target: Target,
        matrix: Matrix,
        ext: Option<&ExtGStateDef>,
    ) -> Result<State, Error> {
        let mut state = exec.state.scene_state();
        if matches!(target, Target::Stroke(_)) {
            state.fill_alpha = state.stroke_alpha;
        }
        let Some(ext) = ext else {
            return Ok(state);
        };
        self.scene.alpha_is_shape |= ext.ais_true;
        state.fill_alpha = ext.fill_alpha.unwrap_or(state.fill_alpha);
        state.blend = ext.blend.unwrap_or(state.blend);
        if let Some(action) = &ext.soft_mask {
            let mut graphics = exec.state.clone();
            let depth = exec.depth + 1;
            self.apply_soft_mask_action(&mut graphics, exec.scope, action, matrix, depth)?;
            state.soft_mask = graphics.soft_mask;
        }
        Ok(state)
    }

    /// `/Background` y sombreado forman un solo objeto (solo con patrón, no con
    /// `sh`): un grupo aislado al que el recorte, el alfa y la mezcla se
    /// aplican una vez. Pintados por separado, el borde suave del recorte
    /// contaba dos veces y el fondo asomaba sobre el papel.
    fn push_backed_shade(
        &mut self,
        exec: &mut Exec<'_>,
        (path, path_ctm, color): (PathId, Matrix, [f32; 3]),
        shading: ShadingId,
        matrix: Matrix,
        state: State,
    ) {
        let Some(local) = self.scene.paths.get(path).and_then(|p| p.bbox()) else {
            return;
        };
        // El fondo desborda el recorte para no sumar su propio borde; un trazo
        // lo desborda con su grosor, así que se cubre su caja.
        let area = match state.clip {
            Some(clip) if state.soft_mask.is_some() => {
                let clip = &self.scene.clips[clip.index()];
                let outline = self.scene.paths.get(clip.path).and_then(|p| p.bbox());
                outline.unwrap_or(local)
            }
            _ => local.transform_bbox(&path_ctm),
        };
        let margin = 2.0 * self.room.unit().unwrap_or(1.0);
        let cover = self.add_box(area.x0(), area.y0(), area.x1(), area.y1(), margin);
        // Dentro del grupo nada se dibuja fuera de esa caja.
        let inner = State {
            clip: Some(self.intern_clip(None, cover, Matrix::identity(), FillRule::NonZero)),
            ..State::default()
        };
        let inner = self.intern_state(inner);
        let fill = Op::Fill {
            path: cover,
            to_node: self.intern_matrix(Matrix::identity()),
            rule: FillRule::NonZero,
            paint: self.intern_paint(Paint::Rgb(color)),
            state: inner,
        };
        let shade = Op::Shade {
            shading,
            to_node: self.intern_matrix(matrix),
            state: inner,
        };
        let node = self.scene.add_node(Node {
            bbox: None,
            group: Some(Group {
                isolated: true,
                knockout: false,
            }),
            ops: vec![fill, shade],
        });
        let state = self.intern_state(state);
        let to_node = self.intern_matrix(Matrix::identity());
        exec.ops.push(Op::Child {
            node,
            to_node,
            state,
        });
    }

    fn add_box(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, margin: f64) -> PathId {
        let mut outline = PathBuilder::new();
        outline.move_to(Point::new(x0 - margin, y0 - margin));
        outline.line_to(Point::new(x1 + margin, y0 - margin));
        outline.line_to(Point::new(x1 + margin, y1 + margin));
        outline.line_to(Point::new(x0 - margin, y1 + margin));
        outline.close();
        self.scene.add_path_slice(&outline.verbs, &outline.points)
    }

    /// Limita `state` a la figura: recorte en el relleno, máscara en el trazo.
    fn shape_state(
        &mut self,
        path: PathId,
        path_ctm: Matrix,
        target: Target,
        mut state: State,
    ) -> State {
        match target {
            Target::Fill(rule) => {
                state.clip = Some(self.intern_clip(state.clip, path, path_ctm, rule));
            }
            Target::Stroke(style) => {
                // Sin este recorte, cada trazo sombrea y enmascara la página.
                state.clip = self.stroke_box_clip(state.clip, path, path_ctm, style);
                state.soft_mask =
                    Some(self.stroke_mask(path, path_ctm, style, state.soft_mask.take()));
            }
        }
        state
    }

    fn stroke_box_clip(
        &mut self,
        parent: Option<ClipId>,
        path: PathId,
        path_ctm: Matrix,
        style: StrokeId,
    ) -> Option<ClipId> {
        let style = self.scene.strokes[style.index()].clone();
        let Some(area) = self.painted_box(path, path_ctm, style) else {
            return parent;
        };
        let rect = self.add_box(area.x0(), area.y0(), area.x1(), area.y1(), 0.0);
        Some(self.intern_clip(parent, rect, Matrix::identity(), FillRule::NonZero))
    }

    /// Máscara con el trazo en blanco; la máscara anterior, si la hay, lo atenúa.
    fn stroke_mask(
        &mut self,
        path: PathId,
        path_ctm: Matrix,
        style: StrokeId,
        outer: Option<SoftMask>,
    ) -> SoftMask {
        let state = self.intern_state(State {
            blend: Blend::Normal,
            soft_mask: outer,
            ..State::default()
        });
        let paint = self.intern_paint(Paint::Rgb([1.0; 3]));
        let to_node = self.intern_matrix(path_ctm);
        let node = self.scene.add_node(Node {
            bbox: None,
            group: None,
            ops: vec![Op::Stroke {
                path,
                to_node,
                style,
                paint,
                state,
            }],
        });
        SoftMask {
            node,
            to_node: Matrix::identity(),
            params: None,
        }
    }

    fn push_shade(
        &mut self,
        exec: &mut Exec<'_>,
        shading: ShadingId,
        matrix: Matrix,
        state: State,
    ) {
        let state = self.intern_state(state);
        let to_node = self.intern_matrix(matrix);
        exec.ops.push(Op::Shade {
            shading,
            to_node,
            state,
        });
    }
}
