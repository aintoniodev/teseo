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
    Blend, ClipId, FillRule, Node, Op, Paint, PathBuilder, PathId, RunGlyph, ShadingId, SoftMask,
    State, StrokeId,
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
        if let Some(color) = background {
            self.push_background(exec, path, path_ctm, target, color, state.clone());
        }
        let state = self.shape_state(path, path_ctm, target, state, exec.depth);
        self.push_shade(exec, shading, matrix, state);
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

    /// `/Background` se pinta debajo, en toda la figura (solo con patrón, no con `sh`).
    fn push_background(
        &mut self,
        exec: &mut Exec<'_>,
        path: PathId,
        path_ctm: Matrix,
        target: Target,
        color: [f32; 3],
        mut state: State,
    ) {
        let paint = self.intern_paint(Paint::Rgb(color));
        let to_node = self.intern_matrix(path_ctm);
        let op = match target {
            Target::Fill(rule) => Op::Fill {
                path,
                to_node,
                rule,
                paint,
                state: self.intern_state(state),
            },
            Target::Stroke(style) => {
                state.stroke_alpha = state.fill_alpha;
                Op::Stroke {
                    path,
                    to_node,
                    style,
                    paint,
                    state: self.intern_state(state),
                }
            }
        };
        exec.ops.push(op);
    }

    /// Limita `state` a la figura: recorte en el relleno, máscara en el trazo.
    fn shape_state(
        &mut self,
        path: PathId,
        path_ctm: Matrix,
        target: Target,
        mut state: State,
        depth: usize,
    ) -> State {
        match target {
            Target::Fill(rule) => {
                state.clip = Some(self.intern_clip(state.clip, path, path_ctm, rule));
            }
            Target::Stroke(style) => {
                // Sin este recorte, cada trazo sombrea y enmascara la página.
                state.clip = self.stroke_box_clip(state.clip, path, path_ctm, style, depth);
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
        depth: usize,
    ) -> Option<ClipId> {
        let style = self.scene.strokes[style.index()].clone();
        let Some(area) = self.painted_box(path, path_ctm, style, depth) else {
            return parent;
        };
        let mut outline = PathBuilder::new();
        outline.move_to(Point::new(area.x0(), area.y0()));
        outline.line_to(Point::new(area.x1(), area.y0()));
        outline.line_to(Point::new(area.x1(), area.y1()));
        outline.line_to(Point::new(area.x0(), area.y1()));
        outline.close();
        let rect = self.scene.add_path_slice(&outline.verbs, &outline.points);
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
