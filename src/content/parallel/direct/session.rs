//! Estado real de la página entre bloques del intérprete directo: comprueba
//! lo que cada bloque supuso, rellena sus huecos y une el trazado abierto.

use super::exec::{BlockOut, ExactStart, Fail};
use crate::content::interp::{
    INH_CHAR_SPACING, INH_DASH, INH_FILL_COLOR, INH_FILL_SPACE, INH_FONT, INH_FONT_SIZE,
    INH_HORIZONTAL_SCALE, INH_LEADING, INH_LINE_CAP, INH_LINE_JOIN, INH_LINE_WIDTH,
    INH_MITER_LIMIT, INH_RENDER_MODE, INH_RISE, INH_STROKE_COLOR, INH_STROKE_SPACE,
    INH_TEXT_LINE_MATRIX, INH_TEXT_MATRIX, INH_WORD_SPACING,
};
use crate::content::parallel::{ChunkKind, OutputChunk, TableCounts};
use crate::content::state::{ColorValue, GraphicsState, matrix_bits};
use crate::geom::Matrix;
use crate::scene::{Op, Paint, PathBuilder, PathData, PathId, VERB_CLOSE, VERB_MOVE, append_path};

pub(super) struct Session {
    pub(super) state: GraphicsState,
    saved: Vec<GraphicsState>,
    pub(super) path: PathBuilder,
    pub(super) path_ctm: Matrix,
    pub(super) has_path: bool,
}

/// Un campo leído por el bloque coincide con el real.
fn same_field(bit: u32, real: &GraphicsState, guess: &GraphicsState) -> bool {
    let eq = |a: f64, b: f64| a.to_bits() == b.to_bits();
    match bit {
        INH_LINE_CAP => real.line_cap == guess.line_cap,
        INH_LINE_JOIN => real.line_join == guess.line_join,
        INH_MITER_LIMIT => eq(real.miter_limit, guess.miter_limit),
        INH_DASH => {
            real.dash.len() == guess.dash.len()
                && real
                    .dash
                    .iter()
                    .zip(guess.dash.iter())
                    .all(|(a, b)| eq(*a, *b))
                && eq(real.dash_phase, guess.dash_phase)
        }
        INH_FILL_SPACE => real.fill_space == guess.fill_space,
        INH_STROKE_SPACE => real.stroke_space == guess.stroke_space,
        INH_CHAR_SPACING => eq(real.char_spacing, guess.char_spacing),
        INH_WORD_SPACING => eq(real.word_spacing, guess.word_spacing),
        INH_HORIZONTAL_SCALE => eq(real.horizontal_scale, guess.horizontal_scale),
        INH_LEADING => eq(real.leading, guess.leading),
        INH_RENDER_MODE => real.render_mode == guess.render_mode,
        INH_RISE => eq(real.rise, guess.rise),
        INH_TEXT_MATRIX => matrix_bits(real.text_matrix) == matrix_bits(guess.text_matrix),
        INH_TEXT_LINE_MATRIX => {
            matrix_bits(real.text_line_matrix) == matrix_bits(guess.text_line_matrix)
        }
        // Grosor, fuente y tamaño nunca llegan aquí: el estilo de trazo usa
        // un hueco o repite el bloque sin anotar la lectura, y mostrar texto
        // sin un `Tf` propio repite el bloque antes de comparar. Si algún día
        // se anotaran, `false` lo repite.
        _ => false,
    }
}

/// Copia en `real` el campo que el bloque fijó.
fn copy_field(bit: u32, real: &mut GraphicsState, end: &GraphicsState) {
    match bit {
        INH_LINE_WIDTH => real.line_width = end.line_width,
        INH_LINE_CAP => real.line_cap = end.line_cap,
        INH_LINE_JOIN => real.line_join = end.line_join,
        INH_MITER_LIMIT => real.miter_limit = end.miter_limit,
        INH_DASH => {
            real.dash.clone_from(&end.dash);
            real.dash_phase = end.dash_phase;
        }
        INH_FILL_SPACE => real.fill_space = end.fill_space.clone(),
        INH_FILL_COLOR => real.fill_color = end.fill_color,
        INH_STROKE_SPACE => real.stroke_space = end.stroke_space.clone(),
        INH_STROKE_COLOR => real.stroke_color = end.stroke_color,
        INH_CHAR_SPACING => real.char_spacing = end.char_spacing,
        INH_WORD_SPACING => real.word_spacing = end.word_spacing,
        INH_HORIZONTAL_SCALE => real.horizontal_scale = end.horizontal_scale,
        INH_LEADING => real.leading = end.leading,
        INH_FONT => real.font = end.font,
        INH_FONT_SIZE => real.font_size = end.font_size,
        INH_RENDER_MODE => real.render_mode = end.render_mode,
        INH_RISE => real.rise = end.rise,
        INH_TEXT_MATRIX => real.text_matrix = end.text_matrix,
        INH_TEXT_LINE_MATRIX => real.text_line_matrix = end.text_line_matrix,
        _ => {}
    }
}

fn bits(mask: u32) -> impl Iterator<Item = u32> {
    (0..32).map(|i| 1u32 << i).filter(move |b| mask & b != 0)
}

impl Session {
    pub(super) fn new() -> Self {
        Self {
            state: GraphicsState::default(),
            saved: Vec::new(),
            path: PathBuilder::new(),
            path_ctm: Matrix::identity(),
            has_path: false,
        }
    }

    pub(super) fn exact_start(&self) -> ExactStart {
        ExactStart {
            state: self.state.clone(),
            saved: self.saved.clone(),
            has_path: self.has_path,
        }
    }

    /// Lo que el bloque supuso del estado inicial coincide con el real.
    pub(super) fn matches(&self, out: &BlockOut) -> bool {
        if out.used_ctm && matrix_bits(out.guess.ctm) != matrix_bits(self.state.ctm) {
            return false;
        }
        bits(out.used).all(|bit| same_field(bit, &self.state, &out.guess))
    }

    /// Acepta un bloque ya comprobado: rellena huecos, une el trazado y
    /// avanza el estado. Devuelve el bloque listo y si el trazado abierto al
    /// empezar acabó en él.
    pub(super) fn accept(
        &mut self,
        mut out: BlockOut,
        exact: bool,
    ) -> Result<(OutputChunk, bool), Fail> {
        self.fill_holes(&mut out)?;
        let path_override = self.join_prior(&mut out)?;
        let reset = !out.path.prefix;
        self.advance_path(&mut out, reset)?;
        if exact {
            self.state = out.state;
            self.saved = out.saved;
        } else {
            for bit in bits(out.written) {
                copy_field(bit, &mut self.state, &out.state);
            }
            if out.ctm_written {
                self.state.ctm = out.state.ctm;
            }
        }
        let chunk = OutputChunk {
            kind: ChunkKind::Spec,
            scene: out.scene,
            ops: out.ops,
            path_override,
            bases: TableCounts::initial(),
            run_boxes: Vec::new(),
        };
        Ok((chunk, reset))
    }

    fn fill_holes(&self, out: &mut BlockOut) -> Result<(), Fail> {
        let rgb = |color: ColorValue| match color {
            ColorValue::Rgb(rgb) => Ok(Paint::Rgb(rgb)),
            _ => Err(Fail::Unsupported),
        };
        if let Some(id) = out.holes.fill {
            out.scene.paints[id.index()] = rgb(self.state.fill_color)?;
        }
        if let Some(id) = out.holes.stroke {
            out.scene.paints[id.index()] = rgb(self.state.stroke_color)?;
        }
        if let Some(id) = out.holes.style {
            out.scene.strokes[id.index()] = self.state.stroke_style();
        }
        if let Some(id) = out.holes.matrix {
            out.scene.matrices[id.index()] = if self.has_path {
                self.path_ctm
            } else {
                out.path.local_ctm.unwrap_or_else(Matrix::identity)
            };
        }
        Ok(())
    }

    /// Primer pintado del bloque, que continúa el trazado abierto.
    fn join_prior(&mut self, out: &mut BlockOut) -> Result<Option<(PathId, PathData)>, Fail> {
        let Some(pid) = out.path.prior_pid else {
            return Ok(None);
        };
        let paths = &out.scene.paths;
        let span = paths.spans.get(pid.index()).ok_or(Fail::Unsupported)?;
        let local_verbs = &paths.verbs[span.verbs.clone()];
        let local_points = &paths.points[span.points.clone()];
        if !self.has_path {
            if local_verbs.is_empty() {
                // Pintar sin trazado no dibuja nada.
                out.ops.retain(|op| !uses_path(op, pid));
            } else if local_verbs[0] != VERB_MOVE {
                return Err(Fail::Unsupported);
            }
            return Ok(None);
        }
        let old = std::mem::take(&mut self.path);
        let (mut verbs, mut points) = (old.verbs, old.points);
        if out.path.leading_close && verbs.last() != Some(&VERB_CLOSE) {
            verbs.push(VERB_CLOSE);
        }
        append_path(&mut verbs, &mut points, local_verbs, local_points);
        Ok(Some((pid, PathData { verbs, points })))
    }

    /// Trazado abierto tras el bloque.
    fn advance_path(&mut self, out: &mut BlockOut, reset: bool) -> Result<(), Fail> {
        let local = std::mem::take(&mut out.path.builder);
        if reset {
            self.path = local;
            self.has_path = out.path.has_path;
            self.path_ctm = out.path.ctm;
            return Ok(());
        }
        if local.verbs.is_empty() {
            if out.path.leading_close && self.has_path {
                self.path.close();
            }
            return Ok(());
        }
        if self.has_path {
            if out.path.leading_close && self.path.verbs.last() != Some(&VERB_CLOSE) {
                self.path.verbs.push(VERB_CLOSE);
            }
            let (verbs, points) = (&mut self.path.verbs, &mut self.path.points);
            append_path(verbs, points, &local.verbs, &local.points);
            return Ok(());
        }
        if local.verbs[0] != VERB_MOVE {
            return Err(Fail::Unsupported);
        }
        self.path = local;
        self.has_path = true;
        self.path_ctm = out.path.local_ctm.unwrap_or_else(Matrix::identity);
        Ok(())
    }
}

fn uses_path(op: &Op, pid: PathId) -> bool {
    matches!(op, Op::Fill { path, .. } | Op::Stroke { path, .. } if *path == pid)
}
