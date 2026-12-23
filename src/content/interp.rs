//! Intérprete de operadores de contenido PDF a operaciones de `Scene`.

use crate::color::{MAX_COMPONENTS, Space};
use crate::content::builder::{Builder, PatternInfo};
use crate::content::lenient::{LOST_PATTERN, is_damage, is_piece};
use crate::content::lexer::{Lexer, StringKind, TokenKind, decode_name, decode_string};
use crate::content::operands::{ArrayItem, Operand, OperandStack, parse_array, skip_dict};
use crate::content::optional::MarkedContent;
use crate::content::resources::{ExtGStateDef, PaintType, ResourceScopeId};
use crate::content::state::{
    ColorSpace, ColorValue, DeviceSpace, GraphicsState, PatternColor, PatternDefId, SharedSpace,
    StateKey, StrokeKey, clamp_unit, parse_line_cap, parse_line_join, state_key, stroke_key,
};
use crate::content::text;
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::scene::{
    Blend, Clip, ClipId, FillRule, GlyphId, GlyphRun, MatrixId, Op, Paint, PaintId, PathBuilder,
    PathId, RunGlyph, SoftMask, State, StateId, StrokeId, StrokeStyle, Tiling,
};
use crate::syntax::ObjRef;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) mod fill_stroke;
mod shading_pattern;

pub(crate) struct PathState {
    pub(crate) builder: PathBuilder,
    pub(crate) has_path: bool,
    pub(crate) path_ctm: Matrix,
    pub(crate) current: Option<Point>,
    pub(crate) subpath_start: Option<Point>,
    pub(crate) pending_nonzero: bool,
    pub(crate) pending_evenodd: bool,
    /// Se ha perdido algún trozo: como recorte no vale.
    pub(crate) broken: bool,
}

impl PathState {
    pub(crate) fn new() -> Self {
        Self {
            builder: PathBuilder::new(),
            has_path: false,
            path_ctm: Matrix::identity(),
            current: None,
            subpath_start: None,
            pending_nonzero: false,
            pending_evenodd: false,
            broken: false,
        }
    }

    fn ensure_started(&mut self, ctm: Matrix) {
        if !self.has_path {
            self.has_path = true;
            self.path_ctm = ctm;
            self.builder.verbs.clear();
            self.builder.points.clear();
            self.current = None;
            self.subpath_start = None;
            // `W` puede venir antes del trazado: la marca espera al operador
            // de pintura, que es quien deja el estado limpio.
        }
    }
}

// Campos de `GraphicsState` que un trozo especulativo no conoce al empezar.
// Un bit a uno significa «heredado»: el valor real se toma del estado inicial
// al unir. Un bit a cero significa que el trozo lo fijó con un operador.
pub(crate) const INH_LINE_WIDTH: u32 = 1 << 0;
pub(crate) const INH_LINE_CAP: u32 = 1 << 1;
pub(crate) const INH_LINE_JOIN: u32 = 1 << 2;
pub(crate) const INH_MITER_LIMIT: u32 = 1 << 3;
pub(crate) const INH_DASH: u32 = 1 << 4;
pub(crate) const INH_FILL_SPACE: u32 = 1 << 5;
pub(crate) const INH_FILL_COLOR: u32 = 1 << 6;
pub(crate) const INH_STROKE_SPACE: u32 = 1 << 7;
pub(crate) const INH_STROKE_COLOR: u32 = 1 << 8;
pub(crate) const INH_CHAR_SPACING: u32 = 1 << 9;
pub(crate) const INH_WORD_SPACING: u32 = 1 << 10;
pub(crate) const INH_HORIZONTAL_SCALE: u32 = 1 << 11;
pub(crate) const INH_LEADING: u32 = 1 << 12;
pub(crate) const INH_FONT: u32 = 1 << 13;
pub(crate) const INH_FONT_SIZE: u32 = 1 << 14;
pub(crate) const INH_RENDER_MODE: u32 = 1 << 15;
pub(crate) const INH_RISE: u32 = 1 << 16;
pub(crate) const INH_TEXT_MATRIX: u32 = 1 << 17;
pub(crate) const INH_TEXT_LINE_MATRIX: u32 = 1 << 18;
pub(crate) const INH_BLEND: u32 = 1 << 19;
pub(crate) const INH_FILL_ALPHA: u32 = 1 << 20;
pub(crate) const INH_STROKE_ALPHA: u32 = 1 << 21;
pub(crate) const INH_SOFT_MASK: u32 = 1 << 22;
pub(crate) const INH_CLIP: u32 = 1 << 23;
pub(crate) const INH_ALL: u32 = (1 << 24) - 1;
pub(crate) const STATE_INH_MASK: u32 =
    INH_BLEND | INH_FILL_ALPHA | INH_STROKE_ALPHA | INH_SOFT_MASK | INH_CLIP;
pub(crate) const STROKE_INH_MASK: u32 =
    INH_LINE_WIDTH | INH_LINE_CAP | INH_LINE_JOIN | INH_MITER_LIMIT | INH_DASH;
pub(crate) const DEFAULT_CHECK_MASK: u32 = INH_FILL_SPACE
    | INH_STROKE_SPACE
    | INH_CHAR_SPACING
    | INH_WORD_SPACING
    | INH_HORIZONTAL_SCALE
    | INH_LEADING
    | INH_FONT
    | INH_FONT_SIZE
    | INH_RENDER_MODE
    | INH_RISE
    | INH_TEXT_MATRIX
    | INH_TEXT_LINE_MATRIX
    | INH_BLEND
    | INH_FILL_ALPHA
    | INH_STROKE_ALPHA
    | INH_SOFT_MASK;

/// Punto simbólico que hace referencia al estado del trazado anterior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorPoint {
    Current,
    Subpath,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PathFixup {
    pub point_index: usize,
    pub source: PriorPoint,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct InheritedStroke {
    pub flags: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ClipParent {
    Local(Option<ClipId>),
    Inherited,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ClipMeta {
    pub parent: ClipParent,
    /// Matriz local de `path_ctm` si el clip es del primer trazado y su
    /// `path_ctm` depende de si el trozo anterior dejó un trazado abierto.
    pub path_ctm_local: Option<Matrix>,
}

#[derive(Debug, Clone)]
pub(crate) struct PathEntryMeta {
    pub continues_prior: bool,
    pub fixups: Vec<PathFixup>,
    pub leading_virtual_close: bool,
}

/// Estado auxiliar de un trozo especulativo. Vivia con su `Exec`.
pub(crate) struct SpecControl {
    pub flags: u32,
    pub saved_flags: Vec<u32>,
    pub used_ctm: bool,
    pub used_default: u32,
    // Trazado mientras el primer reset del trozo aún no ha ocurrido.
    pub prior_possible: bool,
    pub current_sym: Option<PriorPoint>,
    pub subpath_sym: Option<PriorPoint>,
    pub fixups: Vec<PathFixup>,
    pub leading_virtual_close: bool,
    pub path_has_data: bool,
    pub local_ctm_captured: bool,
    pub local_path_ctm: Matrix,
    pub resets: usize,
    pub pending_nz_inherited: bool,
    pub pending_eo_inherited: bool,
    pub used_inherited_nz: bool,
    pub used_inherited_eo: bool,
    pub pending_nz_override: Option<bool>,
    pub pending_eo_override: Option<bool>,
    pub requires_prior_open: bool,
    /// `W` o `W*` llegó antes de construir ningún trazado en el trozo: solo
    /// recorta si el trozo anterior dejó un trazado abierto.
    pub clip_before_path: bool,
    pub bt_depth: i64,
    pub renounced: bool,
    // Entradas locales con valores por completar al unir.
    pub inherited_paint_fill: Option<PaintId>,
    pub inherited_paint_stroke: Option<PaintId>,
    pub stroke_meta: HashMap<StrokeId, InheritedStroke>,
    pub stroke_ids: HashMap<(StrokeKey, u32), StrokeId>,
    pub state_meta: HashMap<StateId, u32>,
    pub state_ids: HashMap<(StateKey, u32), StateId>,
    pub last_state: Option<(State, u32, StateId)>,
    pub clip_meta: HashMap<ClipId, ClipMeta>,
    pub path_meta: Option<(PathId, PathEntryMeta)>,
    pub dual_matrices: HashMap<MatrixId, Matrix>,
}

impl SpecControl {
    pub(crate) fn new() -> Self {
        Self {
            flags: INH_ALL,
            saved_flags: Vec::new(),
            used_ctm: false,
            used_default: 0,
            prior_possible: true,
            current_sym: Some(PriorPoint::Current),
            subpath_sym: Some(PriorPoint::Subpath),
            fixups: Vec::new(),
            leading_virtual_close: false,
            path_has_data: false,
            local_ctm_captured: false,
            local_path_ctm: Matrix::identity(),
            resets: 0,
            pending_nz_inherited: true,
            pending_eo_inherited: true,
            used_inherited_nz: false,
            used_inherited_eo: false,
            pending_nz_override: None,
            pending_eo_override: None,
            requires_prior_open: false,
            clip_before_path: false,
            bt_depth: 0,
            renounced: false,
            inherited_paint_fill: None,
            inherited_paint_stroke: None,
            stroke_meta: HashMap::new(),
            stroke_ids: HashMap::new(),
            state_meta: HashMap::new(),
            state_ids: HashMap::new(),
            last_state: None,
            clip_meta: HashMap::new(),
            path_meta: None,
            dual_matrices: HashMap::new(),
        }
    }

    /// Deja limpios los datos del trazado en curso tras el primer reset.
    pub(crate) fn reset_path_state(&mut self) {
        self.prior_possible = false;
        self.current_sym = None;
        self.subpath_sym = None;
        self.fixups.clear();
        self.leading_virtual_close = false;
        self.path_has_data = false;
        self.pending_nz_inherited = false;
        self.pending_eo_inherited = false;
        self.pending_nz_override = None;
        self.pending_eo_override = None;
        self.resets += 1;
    }
}

/// Entrada de un trozo concreto (rehecho o serie) que puede continuar el
/// estado gráfico, la pila `q/Q`, el trazado abierto y la compatibilidad BX.
pub(crate) struct ExecStart {
    pub state: GraphicsState,
    pub saved: Vec<GraphicsState>,
    pub path: PathState,
    pub bx_depth: u32,
    pub spec: Option<Box<SpecControl>>,
}

/// Estado devuelto por una ejecución acotada a un rango global.
pub(crate) struct ExecOutcome {
    pub ops: Vec<Op>,
    pub state: GraphicsState,
    pub saved: Vec<GraphicsState>,
    pub path: PathState,
    pub bx_depth: u32,
    pub operands_len: usize,
    pub boundary_bad: bool,
    pub spec: Option<Box<SpecControl>>,
}

// Marcador de «sin estado inicial» para el camino en serie.
impl ExecStart {
    pub(crate) fn serial(initial: GraphicsState) -> Self {
        Self {
            state: initial,
            saved: Vec::new(),
            path: PathState::new(),
            bx_depth: 0,
            spec: None,
        }
    }

    pub(crate) fn speculative(
        ctm: Matrix,
        fill_space: ColorSpace,
        stroke_space: ColorSpace,
    ) -> Self {
        let mut path = PathState::new();
        path.has_path = true;
        path.current = Some(Point::new(0.0, 0.0));
        path.subpath_start = Some(Point::new(0.0, 0.0));
        let state = GraphicsState {
            ctm,
            fill_space,
            stroke_space,
            ..GraphicsState::default()
        };
        Self {
            state,
            saved: Vec::new(),
            path,
            bx_depth: 0,
            spec: Some(Box::new(SpecControl::new())),
        }
    }
}

/// Acumulador de una serie de glifos dentro de un operador de texto.
///
/// `local_x` mide el avance en el espacio de texto (el de la matriz de texto
/// antes de `to_node`), desde el origen de la serie; al guardar cada glifo se
/// pasa a unidades de em del contorno dividiendo por la escala horizontal.
struct RunBuilder {
    origin_text_matrix: Matrix,
    font_size: f64,
    hscale: f64,
    rise: f64,
    ctm: Matrix,
    local_x: f64,
    glyphs: Vec<RunGlyph>,
}

impl RunBuilder {
    fn new(exec: &mut Exec<'_>) -> Self {
        let state = &exec.state;
        let glyphs = std::mem::take(&mut exec.run_glyphs);
        Self {
            origin_text_matrix: state.text_matrix,
            font_size: state.font_size,
            hscale: state.horizontal_scale / 100.0,
            rise: state.rise,
            ctm: state.ctm,
            local_x: 0.0,
            glyphs,
        }
    }

    fn to_node(&self) -> Matrix {
        Matrix::scale(self.font_size * self.hscale, self.font_size)
            .then(Matrix::translate(0.0, self.rise))
            .then(self.origin_text_matrix)
            .then(self.ctm)
    }
}

fn flawed_array(offset: u64) -> Error {
    Error::Syntax {
        offset,
        what: "array sin cerrar o con basura",
    }
}

/// Un camino por pintar, ya guardado en la escena.
#[derive(Clone, Copy)]
struct PaintedPath {
    mode: PaintMode,
    rule: FillRule,
    path_id: PathId,
    path_ctm: Matrix,
    dual: bool,
    spec_local_ctm: Matrix,
}

pub struct Exec<'a> {
    pub(crate) scope: ResourceScopeId,
    pub(crate) depth: usize,
    pub(crate) state: GraphicsState,
    saved: Vec<GraphicsState>,
    pub(crate) ops: Vec<Op>,
    operands: OperandStack<'a>,
    arena: Vec<ArrayItem<'a>>,
    path: PathState,
    bx_depth: u32,
    pub(crate) spec: Option<Box<SpecControl>>,
    run_glyphs: Vec<RunGlyph>,
    last_font: Option<(Vec<u8>, crate::content::state::FontDefId)>,
    pub(crate) marks: MarkedContent,
}

impl<'a> Exec<'a> {
    /// Estado de ejecución de un flujo completo. Va en el montón y se monta
    /// en un marco propio: en la pila se repetiría en cada nivel de anidamiento.
    #[inline(never)]
    fn nested(scope: ResourceScopeId, initial: Box<GraphicsState>, depth: usize) -> Box<Self> {
        Box::new(Exec {
            scope,
            depth,
            state: *initial,
            saved: Vec::new(),
            ops: Vec::new(),
            operands: OperandStack::new(),
            arena: Vec::new(),
            path: PathState::new(),
            bx_depth: 0,
            spec: None,
            run_glyphs: Vec::new(),
            last_font: None,
            marks: MarkedContent::default(),
        })
    }
}

impl<'a> Exec<'a> {
    /// Dentro de una capa apagada no se pinta.
    pub(crate) fn hidden(&self) -> bool {
        self.marks.hidden()
    }

    pub(crate) fn scope(&self) -> ResourceScopeId {
        self.scope
    }

    pub(crate) fn graphics(&self) -> &GraphicsState {
        &self.state
    }

    pub(crate) fn path_mut(&mut self) -> &mut PathState {
        &mut self.path
    }

    pub(crate) fn push(&mut self, op: Op) {
        self.ops.push(op);
    }

    /// El trozo especulativo se rehará en serie.
    pub(crate) fn renounce(&mut self) {
        if let Some(spec) = self.spec.as_mut() {
            spec.renounced = true;
        }
    }
}

type Resolved = Result<ResolvedPaint, Error>;

pub(crate) enum ResolvedPaint {
    Paint(Paint),
    Shading(PatternDefId),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PaintMode {
    Fill,
    Stroke,
    Both,
}

impl<'d> Builder<'d> {
    pub fn execute_content(
        &mut self,
        chunks: &[Vec<u8>],
        scope: ResourceScopeId,
        initial: Box<GraphicsState>,
        depth: usize,
    ) -> Result<Vec<Op>, Error> {
        let mut exec = Exec::nested(scope, initial, depth);
        let mut lex = Lexer::new(chunks);
        loop {
            let tok = match lex.next_common() {
                Ok(Some(tok)) => tok,
                Ok(None) => break,
                Err(e) => {
                    self.skip_token(&mut exec, &mut lex, e)?;
                    continue;
                }
            };
            match tok.kind {
                TokenKind::Number(v) => exec.operands.push(Operand::Number(v)),
                TokenKind::Name(n) => exec.operands.push(Operand::Name(n)),
                TokenKind::Literal(s) => exec.operands.push(Operand::Str(s, StringKind::Literal)),
                TokenKind::Hex(s) => exec.operands.push(Operand::Str(s, StringKind::Hex)),
                TokenKind::ArrayStart => match parse_array(&mut lex, &mut exec.arena, tok.offset) {
                    Ok((start, len, flawed)) => {
                        let (start, len) = (start as u32, len as u32);
                        exec.operands.push(Operand::Array { start, len });
                        self.forgive_array(flawed, false, tok.offset)?;
                    }
                    Err(e) => self.skip_token(&mut exec, &mut lex, e)?,
                },
                TokenKind::DictStart => match skip_dict(&mut lex) {
                    Ok(()) => exec.operands.push(Operand::Dict),
                    Err(e) => self.skip_token(&mut exec, &mut lex, e)?,
                },
                // Cierres sueltos.
                TokenKind::ArrayEnd | TokenKind::DictEnd => {
                    self.forgive(stray_close(tok.offset))?;
                }
                TokenKind::Keyword(word) => match word {
                    b"true" | b"false" => exec.operands.push(Operand::Bool),
                    b"null" => exec.operands.push(Operand::Null),
                    _ => {
                        // `Do` no pasa por `handle_operator`: su marco se
                        // repetiría en cada nivel de formularios anidados.
                        let done = if word == b"Do" {
                            self.draw_xobject(&mut exec)
                        } else {
                            self.operator::<false, false>(&mut exec, &mut lex, word, tok.offset)
                        };
                        if let Err(e) = done {
                            self.forgive_operator(&mut exec, word, e)?;
                        }
                        exec.operands.reset();
                        exec.arena.clear();
                    }
                },
            }
        }
        Ok(exec.ops)
    }

    /// Ejecuta el rango global `[start, end)` de los flujos. Con `SPEC = true`
    /// es el modo especulativo de un trozo: el estado inicial es desconocido y
    /// las operaciones que crearían nodos renuncian. Con `SPEC = false` se usa
    /// para rehacer un trozo con el estado real ya conocido.
    pub(crate) fn execute_range<const SPEC: bool>(
        &mut self,
        chunks: &[Vec<u8>],
        start: u64,
        end: u64,
        scope: ResourceScopeId,
        depth: usize,
        init: ExecStart,
    ) -> Result<ExecOutcome, Error> {
        let ExecStart {
            state,
            saved,
            path,
            bx_depth,
            spec,
        } = init;
        let mut exec = Exec {
            scope,
            depth,
            state,
            saved,
            ops: Vec::new(),
            operands: OperandStack::new(),
            arena: Vec::new(),
            path,
            bx_depth,
            spec,
            run_glyphs: Vec::new(),
            last_font: None,
            marks: MarkedContent::default(),
        };
        let finish = |exec: Exec<'_>, boundary_bad: bool| -> ExecOutcome {
            let Exec {
                ops,
                state,
                saved,
                path,
                bx_depth,
                spec,
                operands,
                ..
            } = exec;
            ExecOutcome {
                ops,
                state,
                saved,
                path,
                bx_depth,
                operands_len: operands.len(),
                boundary_bad,
                spec,
            }
        };
        let total: u64 = chunks.iter().map(|c| c.len() as u64).sum();
        // Un rango que abarca todos los flujos no necesita comprobar el
        // límite artificial en cada byte: va con el léxico sin rango.
        let boundary_bad = if start == 0 && end >= total {
            let mut lex = Lexer::new(chunks);
            self.run_exec::<SPEC, false>(&mut exec, &mut lex)?
        } else {
            let mut lex = Lexer::<true>::new_range(chunks, start, end);
            self.run_exec::<SPEC, true>(&mut exec, &mut lex)?
        };
        Ok(finish(exec, boundary_bad))
    }

    /// Bucle de `execute_range`; devuelve si una pieza quedó cortada por el
    /// límite artificial del rango.
    fn run_exec<'a, const SPEC: bool, const B: bool>(
        &mut self,
        exec: &mut Exec<'a>,
        lex: &mut Lexer<'a, B>,
    ) -> Result<bool, Error> {
        loop {
            let tok = match lex.next() {
                Ok(Some(tok)) => tok,
                Ok(None) => break,
                Err(e) => {
                    if lex.boundary_bad() {
                        return Ok(true);
                    }
                    // Un trozo especulativo no perdona: se rehace en serie.
                    if SPEC {
                        return Err(e);
                    }
                    self.skip_token(exec, lex, e)?;
                    continue;
                }
            };
            match tok.kind {
                TokenKind::Number(v) => exec.operands.push(Operand::Number(v)),
                TokenKind::Name(n) => exec.operands.push(Operand::Name(n)),
                TokenKind::Literal(s) => exec.operands.push(Operand::Str(s, StringKind::Literal)),
                TokenKind::Hex(s) => exec.operands.push(Operand::Str(s, StringKind::Hex)),
                TokenKind::ArrayStart => match parse_array(lex, &mut exec.arena, tok.offset) {
                    Ok((start, len, flawed)) => {
                        let (start, len) = (start as u32, len as u32);
                        exec.operands.push(Operand::Array { start, len });
                        self.forgive_array(flawed, SPEC, tok.offset)?;
                    }
                    Err(e) => {
                        if lex.boundary_bad() {
                            return Ok(true);
                        }
                        if SPEC {
                            return Err(e);
                        }
                        self.skip_token(exec, lex, e)?;
                    }
                },
                TokenKind::DictStart => match skip_dict(lex) {
                    Ok(()) => exec.operands.push(Operand::Dict),
                    Err(e) => {
                        if lex.boundary_bad() {
                            return Ok(true);
                        }
                        if SPEC {
                            return Err(e);
                        }
                        self.skip_token(exec, lex, e)?;
                    }
                },
                TokenKind::ArrayEnd | TokenKind::DictEnd => {
                    if SPEC {
                        return Err(stray_close(tok.offset));
                    }
                    self.forgive(stray_close(tok.offset))?;
                }
                TokenKind::Keyword(word) => match word {
                    b"true" | b"false" => exec.operands.push(Operand::Bool),
                    b"null" => exec.operands.push(Operand::Null),
                    _ => {
                        if let Err(e) = self.operator::<SPEC, B>(exec, lex, word, tok.offset) {
                            if SPEC {
                                return Err(e);
                            }
                            self.forgive_operator(exec, word, e)?;
                        }
                        exec.operands.reset();
                        exec.arena.clear();
                        if SPEC && exec.spec.as_ref().is_some_and(|s| s.renounced) {
                            break;
                        }
                    }
                },
            }
        }
        Ok(lex.boundary_bad())
    }

    fn skip_token<const B: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        lex: &mut Lexer<'_, B>,
        error: Error,
    ) -> Result<(), Error> {
        self.forgive_token(lex, error)?;
        self.lose_text_clip(exec);
        exec.path.broken |= exec.path.has_path;
        Ok(())
    }

    /// Si `scn` nombraba un patrón, queda uno que no se puede pintar: el
    /// relleno dejará su marca.
    fn lose_pattern(exec: &mut Exec<'_>, fill: bool) {
        let (space, color) = if fill {
            (&exec.state.fill_space, &mut exec.state.fill_color)
        } else {
            (&exec.state.stroke_space, &mut exec.state.stroke_color)
        };
        if matches!(
            space,
            ColorSpace::Pattern(_) | ColorSpace::PatternSpecial(_)
        ) {
            *color = ColorValue::Pattern {
                def: PatternDefId(u32::MAX),
                color: None,
            };
        }
    }

    /// En los modos que recortan, lo que se salta puede ser texto del recorte:
    /// queda al menos un recorte vacío, nunca ninguno.
    fn lose_text_clip(&mut self, exec: &Exec<'_>) {
        if exec.state.render_mode >= 4 {
            self.text.open_clip();
        }
    }

    /// Si el `Do` que ha fallado nombra una imagen.
    fn draws_image(&mut self, exec: &Exec<'_>) -> bool {
        let raw = exec
            .operands
            .name(0, "Do")
            .and_then(|name| self.get_xobject_raw(exec.scope, name.as_ref()));
        raw.and_then(|raw| self.doc.deref(&raw))
            .is_ok_and(|object| {
                let subtype = object.as_stream().and_then(|s| s.dict.get(b"Subtype"));
                subtype.and_then(crate::syntax::Obj::as_name) == Some(b"Image")
            })
    }

    /// Un operador que falla por el fichero no hace nada.
    fn forgive_operator(
        &mut self,
        exec: &mut Exec<'_>,
        word: &[u8],
        error: Error,
    ) -> Result<(), Error> {
        if is_piece(word, &error) || word == b"Do" && self.draws_image(exec) {
            self.forgive_piece(error)?;
        } else {
            self.forgive(error)?;
        }
        self.lose_text_clip(exec);
        let builds_path = matches!(word, b"m" | b"l" | b"c" | b"v" | b"y" | b"h" | b"re");
        exec.path.broken |= builds_path || exec.path.has_path;
        match word {
            // Su `EMC` no debe cerrar la secuencia de fuera. Si no se sabe qué
            // capa es, no se enseña.
            b"BMC" => exec.marks.begin(false),
            b"BDC" => {
                let layer = matches!(exec.operands.name(1, "BDC"), Ok(b"OC"));
                exec.marks.begin(layer);
            }
            // Con la fuente anterior se escribiría otro texto.
            b"Tf" => {
                exec.state.font = None;
                exec.last_font = None;
            }
            b"BI" => self.mark_square(exec, exec.state.ctm),
            b"sh" => self.mark_clip(exec),
            // Un patrón que no se lee no deja el color anterior.
            b"scn" | b"SCN" => Self::lose_pattern(exec, word == b"scn"),
            _ => {}
        }
        Ok(())
    }

    #[inline]
    fn spec<'e>(exec: &'e mut Exec<'_>) -> &'e mut SpecControl {
        exec.spec.as_mut().expect("modo especulativo sin control")
    }

    pub(crate) fn handle_operator<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        word: &[u8],
        _offset: u64,
    ) -> Result<(), Error> {
        if word == b"BX" {
            exec.bx_depth = exec.bx_depth.saturating_add(1);
            return Ok(());
        }
        if word == b"EX" {
            exec.bx_depth = exec.bx_depth.saturating_sub(1);
            return Ok(());
        }
        if exec.bx_depth > 0 && !is_known_operator(word) {
            return Ok(());
        }
        match word {
            _ if self.skips_color(word) => {}
            b"d0" => {}
            b"d1" => self.text.uncolored = true,
            b"q" => {
                exec.saved.push(exec.state.clone());
                if SPEC {
                    let flags = Self::spec(exec).flags;
                    Self::spec(exec).saved_flags.push(flags);
                }
            }
            b"Q" => {
                if SPEC {
                    if exec.saved.is_empty() {
                        Self::spec(exec).renounced = true;
                        return Ok(());
                    }
                    if let Some(saved) = exec.saved.pop() {
                        exec.state = saved;
                    }
                    let flags = Self::spec(exec).saved_flags.pop().unwrap_or(INH_ALL);
                    Self::spec(exec).flags = flags;
                } else if let Some(saved) = exec.saved.pop() {
                    exec.state = saved;
                }
            }
            b"cm" => {
                exec.operands.require(6, "cm")?;
                let m = Matrix::new(
                    exec.operands.number(5, "cm")?,
                    exec.operands.number(4, "cm")?,
                    exec.operands.number(3, "cm")?,
                    exec.operands.number(2, "cm")?,
                    exec.operands.number(1, "cm")?,
                    exec.operands.number(0, "cm")?,
                );
                exec.state.ctm = m.then(exec.state.ctm);
                if SPEC {
                    Self::spec(exec).used_ctm = true;
                }
            }
            b"w" => {
                exec.operands.require(1, "w")?;
                // Un ancho negativo se toma sin signo, como los demás lectores.
                exec.state.line_width = exec.operands.number(0, "w")?.abs();
                if SPEC {
                    Self::spec(exec).flags &= !INH_LINE_WIDTH;
                }
            }
            b"J" => {
                exec.operands.require(1, "J")?;
                let n = exec.operands.integer(0, "J")?;
                exec.state.line_cap = parse_line_cap(n)?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_LINE_CAP;
                }
            }
            b"j" => {
                exec.operands.require(1, "j")?;
                let n = exec.operands.integer(0, "j")?;
                exec.state.line_join = parse_line_join(n)?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_LINE_JOIN;
                }
            }
            b"M" => {
                exec.operands.require(1, "M")?;
                exec.state.miter_limit = exec.operands.number(0, "M")?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_MITER_LIMIT;
                }
            }
            b"d" => {
                exec.operands.require(2, "d")?;
                let (start, len) = exec.operands.array(1, "d")?;
                let phase = exec.operands.number(0, "d")?;
                let items = &exec.arena[start..start + len];
                if !items
                    .iter()
                    .all(|item| matches!(item, ArrayItem::Number(_)))
                {
                    return Err(Error::Invalid("d espera números en el array".into()));
                }
                exec.state.dash = items
                    .iter()
                    .filter_map(|item| match item {
                        ArrayItem::Number(v) => Some(*v),
                        _ => None,
                    })
                    .collect();
                exec.state.dash_phase = phase;
                if SPEC {
                    Self::spec(exec).flags &= !INH_DASH;
                }
            }
            b"i" => {
                exec.operands.require(1, "i")?;
                let _ = exec.operands.number(0, "i")?;
            }
            b"ri" => {
                exec.operands.require(1, "ri")?;
                let _ = exec.operands.name(0, "ri")?;
            }
            b"gs" => {
                if SPEC {
                    Self::spec(exec).renounced = true;
                    return Ok(());
                }
                exec.operands.require(1, "gs")?;
                let raw = exec.operands.name(0, "gs")?;
                let name = decode_name(raw)?;
                let def = self.get_extgstate(exec.scope, name.as_ref())?;
                self.apply_extgstate(exec, &def)?;
            }
            b"cs" | b"CS" => self.select_color_space::<SPEC>(exec, word)?,
            b"g" | b"G" => {
                let name = word_name(word);
                exec.operands.require(1, name)?;
                let g = clamp_unit(exec.operands.number(0, name)?);
                let rgb = [g, g, g];
                if word == b"g" {
                    exec.state.fill_space = ColorSpace::Device(DeviceSpace::Gray);
                    exec.state.fill_color = ColorValue::Rgb(rgb);
                    if SPEC {
                        Self::spec(exec).flags &= !(INH_FILL_SPACE | INH_FILL_COLOR);
                    }
                } else {
                    exec.state.stroke_space = ColorSpace::Device(DeviceSpace::Gray);
                    exec.state.stroke_color = ColorValue::Rgb(rgb);
                    if SPEC {
                        Self::spec(exec).flags &= !(INH_STROKE_SPACE | INH_STROKE_COLOR);
                    }
                }
            }
            b"rg" | b"RG" => {
                let name = word_name(word);
                exec.operands.require(3, name)?;
                let rgb = [
                    clamp_unit(exec.operands.number(2, name)?),
                    clamp_unit(exec.operands.number(1, name)?),
                    clamp_unit(exec.operands.number(0, name)?),
                ];
                if word == b"rg" {
                    exec.state.fill_space = ColorSpace::Device(DeviceSpace::Rgb);
                    exec.state.fill_color = ColorValue::Rgb(rgb);
                    if SPEC {
                        Self::spec(exec).flags &= !(INH_FILL_SPACE | INH_FILL_COLOR);
                    }
                } else {
                    exec.state.stroke_space = ColorSpace::Device(DeviceSpace::Rgb);
                    exec.state.stroke_color = ColorValue::Rgb(rgb);
                    if SPEC {
                        Self::spec(exec).flags &= !(INH_STROKE_SPACE | INH_STROKE_COLOR);
                    }
                }
            }
            b"k" | b"K" => {
                let name = word_name(word);
                exec.operands.require(4, name)?;
                let comps = [
                    clamp_unit(exec.operands.number(3, name)?),
                    clamp_unit(exec.operands.number(2, name)?),
                    clamp_unit(exec.operands.number(1, name)?),
                    clamp_unit(exec.operands.number(0, name)?),
                ];
                let rgb = DeviceSpace::Cmyk.to_rgb(&comps);
                if word == b"k" {
                    exec.state.fill_space = ColorSpace::Device(DeviceSpace::Cmyk);
                    exec.state.fill_color = ColorValue::Rgb(rgb);
                    if SPEC {
                        Self::spec(exec).flags &= !(INH_FILL_SPACE | INH_FILL_COLOR);
                    }
                } else {
                    exec.state.stroke_space = ColorSpace::Device(DeviceSpace::Cmyk);
                    exec.state.stroke_color = ColorValue::Rgb(rgb);
                    if SPEC {
                        Self::spec(exec).flags &= !(INH_STROKE_SPACE | INH_STROKE_COLOR);
                    }
                }
            }
            b"sc" | b"SC" | b"scn" | b"SCN" => {
                let fill = word == b"sc" || word == b"scn";
                self.set_color_operand::<SPEC>(exec, fill, word_name(word))?;
            }
            b"BT" => {
                exec.state.text_matrix = Matrix::identity();
                exec.state.text_line_matrix = Matrix::identity();
                if SPEC {
                    let s = Self::spec(exec);
                    s.flags &= !(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
                    s.bt_depth += 1;
                }
            }
            b"ET" => {
                self.apply_text_clip(exec);
                if SPEC {
                    let s = Self::spec(exec);
                    s.bt_depth = (s.bt_depth - 1).max(0);
                }
            }
            b"Tc" => {
                exec.operands.require(1, "Tc")?;
                exec.state.char_spacing = exec.operands.number(0, "Tc")?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_CHAR_SPACING;
                }
            }
            b"Tw" => {
                exec.operands.require(1, "Tw")?;
                exec.state.word_spacing = exec.operands.number(0, "Tw")?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_WORD_SPACING;
                }
            }
            b"Tz" => {
                exec.operands.require(1, "Tz")?;
                exec.state.horizontal_scale = exec.operands.number(0, "Tz")?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_HORIZONTAL_SCALE;
                }
            }
            b"TL" => {
                exec.operands.require(1, "TL")?;
                exec.state.leading = exec.operands.number(0, "TL")?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_LEADING;
                }
            }
            b"Tf" => {
                exec.operands.require(2, "Tf")?;
                let raw = exec.operands.name(1, "Tf")?;
                let size = exec.operands.number(0, "Tf")?;
                let cached = matches!(&exec.last_font, Some((name, _)) if name.as_slice() == raw);
                let font = if cached {
                    exec.last_font.as_ref().expect("fuente en caché").1
                } else {
                    let name = decode_name(raw)?;
                    let font = self.get_font(exec.scope, name.as_ref())?;
                    exec.last_font = Some((raw.to_vec(), font));
                    font
                };
                exec.state.font = Some(font);
                exec.state.font_size = size;
                if SPEC {
                    Self::spec(exec).flags &= !(INH_FONT | INH_FONT_SIZE);
                }
            }
            b"Tr" => {
                exec.operands.require(1, "Tr")?;
                let mode = exec.operands.integer(0, "Tr")?;
                if !(0..=7).contains(&mode) {
                    return Err(Error::Unsupported(format!("Tr {mode}")));
                }
                exec.state.render_mode = mode;
                if SPEC {
                    Self::spec(exec).flags &= !INH_RENDER_MODE;
                }
            }
            b"Ts" => {
                exec.operands.require(1, "Ts")?;
                exec.state.rise = exec.operands.number(0, "Ts")?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_RISE;
                }
            }
            b"Td" => {
                if SPEC {
                    let s = Self::spec(exec);
                    if s.flags & INH_TEXT_LINE_MATRIX != 0 {
                        s.used_default |= INH_TEXT_LINE_MATRIX;
                    }
                }
                exec.operands.require(2, "Td")?;
                let tx = exec.operands.number(1, "Td")?;
                let ty = exec.operands.number(0, "Td")?;
                let tlm = Matrix::translate(tx, ty).then(exec.state.text_line_matrix);
                exec.state.text_line_matrix = tlm;
                exec.state.text_matrix = tlm;
                if SPEC {
                    Self::spec(exec).flags &= !(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
                }
            }
            b"TD" => {
                if SPEC {
                    let s = Self::spec(exec);
                    if s.flags & INH_TEXT_LINE_MATRIX != 0 {
                        s.used_default |= INH_TEXT_LINE_MATRIX;
                    }
                }
                exec.operands.require(2, "TD")?;
                let tx = exec.operands.number(1, "TD")?;
                let ty = exec.operands.number(0, "TD")?;
                let tlm = Matrix::translate(tx, ty).then(exec.state.text_line_matrix);
                exec.state.text_line_matrix = tlm;
                exec.state.text_matrix = tlm;
                exec.state.leading = -ty;
                if SPEC {
                    let s = Self::spec(exec);
                    s.flags &= !(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX | INH_LEADING);
                }
            }
            b"Tm" => {
                exec.operands.require(6, "Tm")?;
                let m = Matrix::new(
                    exec.operands.number(5, "Tm")?,
                    exec.operands.number(4, "Tm")?,
                    exec.operands.number(3, "Tm")?,
                    exec.operands.number(2, "Tm")?,
                    exec.operands.number(1, "Tm")?,
                    exec.operands.number(0, "Tm")?,
                );
                exec.state.text_matrix = m;
                exec.state.text_line_matrix = m;
                if SPEC {
                    Self::spec(exec).flags &= !(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
                }
            }
            b"T*" => {
                if SPEC {
                    let s = Self::spec(exec);
                    if s.flags & INH_LEADING != 0 {
                        s.used_default |= INH_LEADING;
                    }
                    if s.flags & INH_TEXT_LINE_MATRIX != 0 {
                        s.used_default |= INH_TEXT_LINE_MATRIX;
                    }
                }
                self.next_text_line(exec);
                if SPEC {
                    Self::spec(exec).flags &= !(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
                }
            }
            b"Tj" => {
                exec.operands.require(1, "Tj")?;
                let (raw, kind) = exec.operands.string(0, "Tj")?;
                if SPEC {
                    Self::spec_note_show(exec);
                }
                let mut run = RunBuilder::new(exec);
                self.show_string(exec, raw, kind, &mut run)?;
                self.finish_text_run::<SPEC>(exec, run)?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_TEXT_MATRIX;
                }
            }
            b"TJ" => {
                exec.operands.require(1, "TJ")?;
                let (start, len) = exec.operands.array(0, "TJ")?;
                if SPEC {
                    Self::spec_note_show(exec);
                }
                let mut run = RunBuilder::new(exec);
                let mut pos = start;
                let end = start + len;
                while pos < end {
                    let take = (end - pos).min(32);
                    let mut buffer = [ArrayItem::Null; 32];
                    buffer[..take].copy_from_slice(&exec.arena[pos..pos + take]);
                    for item in &buffer[..take] {
                        match *item {
                            ArrayItem::Str(raw, kind) => {
                                self.show_string(exec, raw, kind, &mut run)?
                            }
                            ArrayItem::Number(n) => self.adjust_text(exec, n, &mut run.local_x),
                            _ => {
                                return Err(Error::Invalid("TJ espera cadenas y números".into()));
                            }
                        }
                    }
                    pos += take;
                }
                self.finish_text_run::<SPEC>(exec, run)?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_TEXT_MATRIX;
                }
            }
            b"'" => {
                exec.operands.require(1, "'")?;
                let (raw, kind) = exec.operands.string(0, "'")?;
                if SPEC {
                    Self::spec_note_next_line(exec);
                }
                self.next_text_line(exec);
                if SPEC {
                    Self::spec(exec).flags &= !(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
                    Self::spec_note_show(exec);
                }
                let mut run = RunBuilder::new(exec);
                self.show_string(exec, raw, kind, &mut run)?;
                self.finish_text_run::<SPEC>(exec, run)?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_TEXT_MATRIX;
                }
            }
            b"\"" => {
                exec.operands.require(3, "\"")?;
                let aw = exec.operands.number(2, "\"")?;
                let ac = exec.operands.number(1, "\"")?;
                let (raw, kind) = exec.operands.string(0, "\"")?;
                exec.state.word_spacing = aw;
                exec.state.char_spacing = ac;
                if SPEC {
                    Self::spec(exec).flags &= !(INH_WORD_SPACING | INH_CHAR_SPACING);
                    Self::spec_note_next_line(exec);
                }
                self.next_text_line(exec);
                if SPEC {
                    Self::spec(exec).flags &= !(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
                    Self::spec_note_show(exec);
                }
                let mut run = RunBuilder::new(exec);
                self.show_string(exec, raw, kind, &mut run)?;
                self.finish_text_run::<SPEC>(exec, run)?;
                if SPEC {
                    Self::spec(exec).flags &= !INH_TEXT_MATRIX;
                }
            }
            b"sh" => {
                if SPEC {
                    Self::spec(exec).renounced = true;
                    return Ok(());
                }
                self.paint_shading(exec)?;
            }
            b"Do" => {
                if SPEC {
                    Self::spec(exec).renounced = true;
                    return Ok(());
                }
                self.draw_xobject(exec)?;
            }
            b"m" => {
                exec.operands.require(2, "m")?;
                let x = exec.operands.number(1, "m")?;
                let y = exec.operands.number(0, "m")?;
                if SPEC {
                    let ctm = exec.state.ctm;
                    let s = Self::spec(exec);
                    if s.prior_possible {
                        if !s.local_ctm_captured {
                            s.local_path_ctm = ctm;
                            s.local_ctm_captured = true;
                        }
                        s.path_has_data = true;
                        s.current_sym = None;
                        s.subpath_sym = None;
                    }
                    s.used_ctm = true;
                }
                exec.path.ensure_started(exec.state.ctm);
                let p = Point::new(x, y);
                exec.path.builder.move_to(p);
                exec.path.current = Some(p);
                exec.path.subpath_start = Some(p);
            }
            b"l" => {
                exec.operands.require(2, "l")?;
                let x = exec.operands.number(1, "l")?;
                let y = exec.operands.number(0, "l")?;
                if exec.path.current.is_none() {
                    return Err(Error::Invalid("l sin punto actual".into()));
                }
                if SPEC {
                    let ctm = exec.state.ctm;
                    let s = Self::spec(exec);
                    if s.prior_possible {
                        if s.current_sym.is_some() {
                            s.requires_prior_open = true;
                        }
                        if !s.local_ctm_captured {
                            s.local_path_ctm = ctm;
                            s.local_ctm_captured = true;
                        }
                        s.path_has_data = true;
                        s.current_sym = None;
                    }
                    s.used_ctm = true;
                }
                exec.path.ensure_started(exec.state.ctm);
                let p = Point::new(x, y);
                exec.path.builder.line_to(p);
                exec.path.current = Some(p);
            }
            b"c" => {
                exec.operands.require(6, "c")?;
                let c1 = Point::new(exec.operands.number(5, "c")?, exec.operands.number(4, "c")?);
                let c2 = Point::new(exec.operands.number(3, "c")?, exec.operands.number(2, "c")?);
                let p = Point::new(exec.operands.number(1, "c")?, exec.operands.number(0, "c")?);
                if exec.path.current.is_none() {
                    return Err(Error::Invalid("c sin punto actual".into()));
                }
                if SPEC {
                    let ctm = exec.state.ctm;
                    let s = Self::spec(exec);
                    if s.prior_possible {
                        if s.current_sym.is_some() {
                            s.requires_prior_open = true;
                        }
                        if !s.local_ctm_captured {
                            s.local_path_ctm = ctm;
                            s.local_ctm_captured = true;
                        }
                        s.path_has_data = true;
                        s.current_sym = None;
                    }
                    s.used_ctm = true;
                }
                exec.path.ensure_started(exec.state.ctm);
                exec.path.builder.curve_to(c1, c2, p);
                exec.path.current = Some(p);
            }
            b"v" => {
                exec.operands.require(4, "v")?;
                let c2 = Point::new(exec.operands.number(3, "v")?, exec.operands.number(2, "v")?);
                let p = Point::new(exec.operands.number(1, "v")?, exec.operands.number(0, "v")?);
                let Some(cur) = exec.path.current else {
                    return Err(Error::Invalid("v sin punto actual".into()));
                };
                if SPEC {
                    let ctm = exec.state.ctm;
                    let point_index = exec.path.builder.points.len();
                    let s = Self::spec(exec);
                    if s.prior_possible {
                        if let Some(source) = s.current_sym {
                            s.requires_prior_open = true;
                            s.fixups.push(PathFixup {
                                point_index,
                                source,
                            });
                        }
                        if !s.local_ctm_captured {
                            s.local_path_ctm = ctm;
                            s.local_ctm_captured = true;
                        }
                        s.path_has_data = true;
                        s.current_sym = None;
                    }
                    s.used_ctm = true;
                }
                exec.path.ensure_started(exec.state.ctm);
                exec.path.builder.curve_to(cur, c2, p);
                exec.path.current = Some(p);
            }
            b"y" => {
                exec.operands.require(4, "y")?;
                let c1 = Point::new(exec.operands.number(3, "y")?, exec.operands.number(2, "y")?);
                let p = Point::new(exec.operands.number(1, "y")?, exec.operands.number(0, "y")?);
                if exec.path.current.is_none() {
                    return Err(Error::Invalid("y sin punto actual".into()));
                }
                if SPEC {
                    let ctm = exec.state.ctm;
                    let s = Self::spec(exec);
                    if s.prior_possible {
                        if s.current_sym.is_some() {
                            s.requires_prior_open = true;
                        }
                        if !s.local_ctm_captured {
                            s.local_path_ctm = ctm;
                            s.local_ctm_captured = true;
                        }
                        s.path_has_data = true;
                        s.current_sym = None;
                    }
                    s.used_ctm = true;
                }
                exec.path.ensure_started(exec.state.ctm);
                exec.path.builder.curve_to(c1, p, p);
                exec.path.current = Some(p);
            }
            b"h" => {
                let mut handled = false;
                if SPEC
                    && let Some(s) = exec.spec.as_mut()
                    && s.prior_possible
                {
                    if !s.path_has_data {
                        s.leading_virtual_close = true;
                    } else {
                        exec.path.builder.close();
                    }
                    if let Some(sym) = s.subpath_sym {
                        s.current_sym = Some(sym);
                        exec.path.current = Some(Point::new(0.0, 0.0));
                    } else {
                        s.current_sym = None;
                        exec.path.current = exec.path.subpath_start;
                    }
                    handled = true;
                }
                if !handled && exec.path.has_path {
                    exec.path.builder.close();
                    if let Some(start) = exec.path.subpath_start {
                        exec.path.current = Some(start);
                    }
                }
            }
            b"re" => {
                exec.operands.require(4, "re")?;
                let x = exec.operands.number(3, "re")?;
                let y = exec.operands.number(2, "re")?;
                let w = exec.operands.number(1, "re")?;
                let h = exec.operands.number(0, "re")?;
                if SPEC {
                    let ctm = exec.state.ctm;
                    let s = Self::spec(exec);
                    if s.prior_possible {
                        if !s.local_ctm_captured {
                            s.local_path_ctm = ctm;
                            s.local_ctm_captured = true;
                        }
                        s.path_has_data = true;
                        s.current_sym = None;
                        s.subpath_sym = None;
                    }
                    s.used_ctm = true;
                }
                exec.path.ensure_started(exec.state.ctm);
                let p0 = Point::new(x, y);
                let p1 = Point::new(x + w, y);
                let p2 = Point::new(x + w, y + h);
                let p3 = Point::new(x, y + h);
                exec.path.builder.move_to(p0);
                exec.path.builder.line_to(p1);
                exec.path.builder.line_to(p2);
                exec.path.builder.line_to(p3);
                exec.path.builder.close();
                exec.path.current = Some(p0);
                exec.path.subpath_start = Some(p0);
            }
            b"W" => {
                exec.path.pending_nonzero = true;
                if SPEC {
                    let s = Self::spec(exec);
                    s.pending_nz_inherited = false;
                    if s.prior_possible {
                        s.pending_nz_override = Some(true);
                        if !s.path_has_data {
                            s.clip_before_path = true;
                        }
                    }
                }
            }
            b"W*" => {
                exec.path.pending_evenodd = true;
                if SPEC {
                    let s = Self::spec(exec);
                    s.pending_eo_inherited = false;
                    if s.prior_possible {
                        s.pending_eo_override = Some(true);
                        if !s.path_has_data {
                            s.clip_before_path = true;
                        }
                    }
                }
            }
            b"S" => self.finish_paint::<SPEC>(exec, PaintMode::Stroke, FillRule::NonZero)?,
            b"s" => {
                self.close_current_path::<SPEC>(exec);
                self.finish_paint::<SPEC>(exec, PaintMode::Stroke, FillRule::NonZero)?;
            }
            b"f" | b"F" => self.finish_paint::<SPEC>(exec, PaintMode::Fill, FillRule::NonZero)?,
            b"f*" => self.finish_paint::<SPEC>(exec, PaintMode::Fill, FillRule::EvenOdd)?,
            b"B" => self.finish_paint::<SPEC>(exec, PaintMode::Both, FillRule::NonZero)?,
            b"B*" => self.finish_paint::<SPEC>(exec, PaintMode::Both, FillRule::EvenOdd)?,
            b"b" => {
                self.close_current_path::<SPEC>(exec);
                self.finish_paint::<SPEC>(exec, PaintMode::Both, FillRule::NonZero)?;
            }
            b"b*" => {
                self.close_current_path::<SPEC>(exec);
                self.finish_paint::<SPEC>(exec, PaintMode::Both, FillRule::EvenOdd)?;
            }
            b"n" => self.finish_no_paint::<SPEC>(exec)?,
            b"BMC" | b"MP" | b"BDC" | b"DP" | b"EMC" => self.marked_content(exec, word)?,
            _ => self.other_operator::<SPEC>(exec, word)?,
        }
        Ok(())
    }

    /// Un operador desconocido es un error del fichero fuera de `BX`/`EX`
    /// (ISO 32000-1, 7.8.2), pero los lectores lo saltan y siguen. Un trozo
    /// especulativo puede haber empezado a media cadena: se rehace en serie.
    fn other_operator<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        word: &[u8],
    ) -> Result<(), Error> {
        if is_known_operator(word) {
            return Err(Error::Unsupported(format!(
                "operador {}",
                String::from_utf8_lossy(word)
            )));
        }
        if SPEC {
            Self::spec(exec).renounced = true;
        }
        Ok(())
    }

    fn color_space_operand(
        &mut self,
        exec: &mut Exec<'_>,
        name: &str,
    ) -> Result<ColorSpace, Error> {
        exec.operands.require(1, name)?;
        match exec.operands.back(0)? {
            Operand::Name(raw) => {
                let decoded = decode_name(raw)?;
                self.get_colorspace(exec.scope, decoded.as_ref())
            }
            Operand::Array { start, len } => {
                self.color_space_from_array(exec, start as usize, len as usize)
            }
            _ => Err(Error::Invalid(format!(
                "el operador {name} espera un nombre de espacio de color"
            ))),
        }
    }

    fn color_space_from_array(
        &mut self,
        exec: &Exec<'_>,
        start: usize,
        len: usize,
    ) -> Result<ColorSpace, Error> {
        let items = &exec.arena[start..start + len];
        let Some(ArrayItem::Name(first)) = items.first() else {
            return Err(Error::Invalid("ColorSpace en array no válido".into()));
        };
        let first = decode_name(first)?;
        if first.as_ref() != b"Pattern" {
            return Err(Error::Unsupported(format!(
                "ColorSpace /{}",
                String::from_utf8_lossy(&first)
            )));
        }
        let base = match items.get(1) {
            Some(ArrayItem::Name(n)) => {
                let n = decode_name(n)?;
                Some(crate::content::resources::parse_device_space(&n)?)
            }
            None => None,
            _ => return Err(Error::Invalid("ColorSpace base no es nombre".into())),
        };
        Ok(ColorSpace::Pattern(base))
    }

    fn select_color_space<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        word: &[u8],
    ) -> Result<(), Error> {
        let fill = word == b"cs";
        let space = self.color_space_operand(exec, word_name(word))?;
        let color = space.initial_color()?;
        let flags = if fill {
            exec.state.fill_space = space;
            exec.state.fill_color = color;
            INH_FILL_SPACE | INH_FILL_COLOR
        } else {
            exec.state.stroke_space = space;
            exec.state.stroke_color = color;
            INH_STROKE_SPACE | INH_STROKE_COLOR
        };
        if SPEC {
            Self::spec(exec).flags &= !flags;
        }
        Ok(())
    }

    /// Lee los componentes de `space`, saltando los `skip` operandos de encima.
    fn read_color(
        exec: &Exec<'_>,
        space: &Space,
        skip: usize,
        name: &str,
    ) -> Result<Option<[f32; 3]>, Error> {
        let n = space.components();
        exec.operands.require(n + skip, name)?;
        let mut comps = [0.0f64; MAX_COMPONENTS];
        for (i, slot) in comps.iter_mut().take(n).enumerate() {
            *slot = exec.operands.number(n - 1 - i + skip, name)?;
        }
        space.to_rgb(&comps[..n.min(MAX_COMPONENTS)])
    }

    /// `scn` de un patrón; `space` es el espacio `Pattern` vigente.
    fn pattern_color(
        &mut self,
        exec: &mut Exec<'_>,
        space: &ColorSpace,
        name: &str,
    ) -> Result<ColorValue, Error> {
        let raw_name = exec.operands.name(0, name)?;
        let decoded = decode_name(raw_name)?;
        let def = self.get_pattern_def(exec.scope, decoded.as_ref())?;
        let is_uncolored = matches!(
            self.pattern_info(def),
            PatternInfo::Tiling {
                paint_type: PaintType::Uncolored,
                ..
            }
        );
        if !is_uncolored {
            return Ok(ColorValue::Pattern { def, color: None });
        }
        let base = match space {
            ColorSpace::PatternSpecial(SharedSpace(base)) => {
                let Some(rgb) = Self::read_color(exec, base, 1, name)? else {
                    return Ok(ColorValue::Invisible);
                };
                let color = Some(PatternColor {
                    rgb,
                    space: DeviceSpace::Rgb,
                });
                return Ok(ColorValue::Pattern { def, color });
            }
            ColorSpace::Pattern(Some(base)) => *base,
            _ => match exec.operands.len().saturating_sub(1) {
                1 => DeviceSpace::Gray,
                3 => DeviceSpace::Rgb,
                4 => DeviceSpace::Cmyk,
                _ => {
                    return Err(Error::Invalid(
                        "patrón sin coloración sin espacio base".into(),
                    ));
                }
            },
        };
        let n = base.components();
        exec.operands.require(n + 1, name)?;
        let mut comps = [0.0f32; 4];
        for i in 0..n {
            comps[n - 1 - i] = clamp_unit(exec.operands.number(i + 1, name)?);
        }
        let color = Some(PatternColor {
            rgb: base.to_rgb(&comps[..n]),
            space: base,
        });
        Ok(ColorValue::Pattern { def, color })
    }

    fn set_color_operand<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        fill: bool,
        name: &str,
    ) -> Result<(), Error> {
        exec.operands.require(1, name)?;
        let space = if fill {
            exec.state.fill_space.clone()
        } else {
            exec.state.stroke_space.clone()
        };
        if SPEC {
            let space_flag = if fill {
                INH_FILL_SPACE
            } else {
                INH_STROKE_SPACE
            };
            let s = Self::spec(exec);
            if s.flags & space_flag != 0 {
                s.used_default |= space_flag;
            }
        }
        let color = match &space {
            ColorSpace::Device(dev) => {
                let n = dev.components();
                exec.operands.require(n, name)?;
                let mut comps = [0.0f32; 4];
                for i in 0..n {
                    comps[n - 1 - i] = clamp_unit(exec.operands.number(i, name)?);
                }
                ColorValue::Rgb(dev.to_rgb(&comps[..n]))
            }
            ColorSpace::Special(SharedSpace(space)) => {
                ColorValue::from_tint(Self::read_color(exec, space, 0, name)?)
            }
            ColorSpace::Pattern(_) | ColorSpace::PatternSpecial(_) => {
                if SPEC {
                    Self::spec(exec).renounced = true;
                    return Ok(());
                }
                self.pattern_color(exec, &space, name)?
            }
        };
        if fill {
            exec.state.fill_color = color;
            if SPEC {
                Self::spec(exec).flags &= !INH_FILL_COLOR;
            }
        } else {
            exec.state.stroke_color = color;
            if SPEC {
                Self::spec(exec).flags &= !INH_STROKE_COLOR;
            }
        }
        Ok(())
    }

    /// `None`, o una fuente que no se puede leer, deja la página sin fuente:
    /// con la anterior se escribiría otro texto.
    fn apply_extgstate_font(
        &mut self,
        exec: &mut Exec<'_>,
        font: Option<(ObjRef, f64)>,
    ) -> Result<(), Error> {
        exec.state.font = None;
        exec.last_font = None;
        if let Some((reference, size)) = font {
            match self.get_font_ref(reference) {
                Ok(font) => {
                    exec.state.font = Some(font);
                    exec.state.font_size = size;
                }
                Err(error) => self.forgive(error)?,
            }
        }
        Ok(())
    }

    fn apply_extgstate(&mut self, exec: &mut Exec<'_>, def: &ExtGStateDef) -> Result<(), Error> {
        self.scene.alpha_is_shape |= def.ais_true;
        if let Some(lost) = &def.lost {
            self.forgive(lost.copy())?;
        }
        if let Some(v) = def.line_width {
            exec.state.line_width = v;
        }
        if let Some(v) = def.line_cap {
            exec.state.line_cap = v;
        }
        if let Some(v) = def.line_join {
            exec.state.line_join = v;
        }
        if let Some(v) = def.miter_limit {
            exec.state.miter_limit = v;
        }
        if let Some((dash, phase)) = &def.dash {
            exec.state.dash = Arc::from(dash.as_slice());
            exec.state.dash_phase = *phase;
        }
        if let Some(v) = def.fill_alpha {
            exec.state.fill_alpha = v;
        }
        if let Some(v) = def.stroke_alpha {
            exec.state.stroke_alpha = v;
        }
        if let Some(v) = def.blend {
            exec.state.blend = v;
        }
        if let Some(font) = &def.font {
            self.apply_extgstate_font(exec, *font)?;
        }
        if let Some(action) = &def.soft_mask {
            let ctm = exec.state.ctm;
            let depth = exec.depth + 1;
            self.apply_soft_mask_action(&mut exec.state, exec.scope, action, ctm, depth)?;
        }
        Ok(())
    }

    fn next_text_line(&self, exec: &mut Exec<'_>) {
        let leading = exec.state.leading;
        let tlm = Matrix::translate(0.0, -leading).then(exec.state.text_line_matrix);
        exec.state.text_line_matrix = tlm;
        exec.state.text_matrix = tlm;
    }

    fn show_string(
        &mut self,
        exec: &mut Exec<'_>,
        raw: &[u8],
        kind: StringKind,
        run: &mut RunBuilder,
    ) -> Result<(), Error> {
        if kind == StringKind::Literal
            && !raw.contains(&b'\\')
            && !raw.contains(&b'\r')
            && !raw.contains(&b'\n')
        {
            return self.show_bytes(exec, raw, run);
        }
        let mut decoded = Vec::new();
        decode_string(raw, kind, &mut decoded);
        self.show_bytes(exec, &decoded, run)
    }

    fn show_bytes(
        &mut self,
        exec: &mut Exec<'_>,
        bytes: &[u8],
        run: &mut RunBuilder,
    ) -> Result<(), Error> {
        if self.needs_outlines(exec) {
            return self.show_outlines(exec, bytes);
        }
        self.show_standard_bytes(exec, bytes, run)
    }

    fn show_standard_bytes(
        &mut self,
        exec: &mut Exec<'_>,
        bytes: &[u8],
        run: &mut RunBuilder,
    ) -> Result<(), Error> {
        let font_id = exec
            .state
            .font
            .ok_or_else(|| Error::Invalid("texto sin fuente seleccionada".into()))?;
        let font_size = exec.state.font_size;
        let hscale = exec.state.horizontal_scale / 100.0;
        let char_spacing = exec.state.char_spacing;
        let word_spacing = exec.state.word_spacing;
        let render_text = exec.state.render_mode == 0 && Self::shows_fill(exec);
        let def = self.font_def(font_id);
        let tables = text::code_tables(def.standard_encoding);
        let (outline, glyph_codes) = (&tables.outline, &tables.glyphs);
        let advances = &tables.advances;
        let widths = def.widths.as_ref();
        let scale_x = font_size * hscale;
        let mut m = exec.state.text_matrix;
        let mut local_x = run.local_x;
        if render_text {
            for &code in bytes {
                let glyph = GlyphId(glyph_codes[code as usize]);
                let width = match widths {
                    Some(table) => {
                        let index = i64::from(code) - table.first_char;
                        if index >= 0 && (index as usize) < table.widths.len() {
                            table.widths[index as usize]
                        } else {
                            advances[code as usize]
                        }
                    }
                    None => advances[code as usize],
                };
                if outline[code as usize] {
                    let x = if scale_x == 0.0 {
                        0.0
                    } else {
                        local_x / scale_x
                    };
                    run.glyphs.push(RunGlyph { glyph, x: x as f32 });
                }
                let spacing = if code == 32 { word_spacing } else { 0.0 };
                let tx = (width / 1000.0 * font_size + char_spacing + spacing) * hscale;
                m = Matrix::new(m.a, m.b, m.c, m.d, tx * m.a + m.e, tx * m.b + m.f);
                local_x += tx;
            }
        } else {
            for &code in bytes {
                let width = match widths {
                    Some(table) => {
                        let index = i64::from(code) - table.first_char;
                        if index >= 0 && (index as usize) < table.widths.len() {
                            table.widths[index as usize]
                        } else {
                            advances[code as usize]
                        }
                    }
                    None => advances[code as usize],
                };
                let spacing = if code == 32 { word_spacing } else { 0.0 };
                let tx = (width / 1000.0 * font_size + char_spacing + spacing) * hscale;
                m = Matrix::new(m.a, m.b, m.c, m.d, tx * m.a + m.e, tx * m.b + m.f);
                local_x += tx;
            }
        }
        exec.state.text_matrix = m;
        run.local_x = local_x;
        Ok(())
    }

    fn spec_note_show(exec: &mut Exec<'_>) {
        let s = Self::spec(exec);
        let used = s.flags
            & (INH_CHAR_SPACING
                | INH_WORD_SPACING
                | INH_HORIZONTAL_SCALE
                | INH_RISE
                | INH_RENDER_MODE
                | INH_TEXT_MATRIX
                | INH_FONT
                | INH_FONT_SIZE);
        s.used_default |= used;
        s.used_ctm = true;
    }

    fn spec_note_next_line(exec: &mut Exec<'_>) {
        let s = Self::spec(exec);
        let used = s.flags & (INH_LEADING | INH_TEXT_LINE_MATRIX);
        s.used_default |= used;
    }

    fn intern_spec_state(&mut self, exec: &mut Exec<'_>, mut state: State) -> StateId {
        let flags = Self::spec(exec).flags & STATE_INH_MASK;
        if flags & INH_CLIP != 0 {
            state.clip = None;
        }
        if flags & INH_BLEND != 0 {
            state.blend = Blend::Normal;
        }
        if flags & INH_FILL_ALPHA != 0 {
            state.fill_alpha = 1.0;
        }
        if flags & INH_STROKE_ALPHA != 0 {
            state.stroke_alpha = 1.0;
        }
        if flags & INH_SOFT_MASK != 0 {
            state.soft_mask = None;
        }
        self.insert_spec_state(exec, state, flags)
    }

    fn insert_spec_state(&mut self, exec: &mut Exec<'_>, state: State, flags: u32) -> StateId {
        if let Some((last_state, last_flags, id)) = &Self::spec(exec).last_state
            && *last_flags == flags
            && *last_state == state
        {
            return *id;
        }
        let key = (state_key(&state), flags);
        if let Some(&id) = Self::spec(exec).state_ids.get(&key) {
            Self::spec(exec).last_state = Some((state, flags, id));
            return id;
        }
        let id = self.scene.add_state(state.clone());
        let s = Self::spec(exec);
        s.state_ids.insert(key, id);
        s.state_meta.insert(id, flags);
        s.last_state = Some((state, flags, id));
        id
    }

    fn spec_inherited_paint(&mut self, exec: &mut Exec<'_>, fill: bool) -> PaintId {
        let existing = if fill {
            Self::spec(exec).inherited_paint_fill
        } else {
            Self::spec(exec).inherited_paint_stroke
        };
        if let Some(id) = existing {
            return id;
        }
        let id = self.scene.add_paint(Paint::Rgb([0.0, 0.0, 0.0]));
        let s = Self::spec(exec);
        if fill {
            s.inherited_paint_fill = Some(id);
        } else {
            s.inherited_paint_stroke = Some(id);
        }
        id
    }

    /// Pintura concreta o heredada de un trozo especulativo. `None` significa
    /// que el trozo renuncia (uso de un patrón).
    fn spec_paint(&mut self, exec: &mut Exec<'_>, fill: bool) -> Result<Option<PaintId>, Error> {
        let color_flag = if fill {
            INH_FILL_COLOR
        } else {
            INH_STROKE_COLOR
        };
        if Self::spec(exec).flags & color_flag != 0 {
            return Ok(Some(self.spec_inherited_paint(exec, fill)));
        }
        let color = if fill {
            exec.state.fill_color
        } else {
            exec.state.stroke_color
        };
        match color {
            ColorValue::Rgb(rgb) => Ok(Some(self.intern_paint(Paint::Rgb(rgb)))),
            ColorValue::UnsetPattern => {
                Err(Error::Invalid("color de patrón sin seleccionar".into()))
            }
            ColorValue::Pattern { .. } | ColorValue::Invisible => {
                Self::spec(exec).renounced = true;
                Ok(None)
            }
        }
    }

    fn intern_spec_stroke(&mut self, exec: &mut Exec<'_>, style: StrokeStyle) -> StrokeId {
        let flags = Self::spec(exec).flags & STROKE_INH_MASK;
        if flags == 0 {
            return self.intern_stroke(style);
        }
        let key = (stroke_key(&style), flags);
        if let Some(&id) = Self::spec(exec).stroke_ids.get(&key) {
            return id;
        }
        let id = self.scene.add_stroke(style);
        let s = Self::spec(exec);
        s.stroke_ids.insert(key, id);
        s.stroke_meta.insert(id, InheritedStroke { flags });
        id
    }

    fn intern_spec_path_matrix(
        &mut self,
        exec: &mut Exec<'_>,
        dual: bool,
        local_ctm: Matrix,
        concrete_ctm: Matrix,
    ) -> MatrixId {
        if !dual {
            return self.intern_matrix(concrete_ctm);
        }
        let id = self.scene.add_matrix(local_ctm);
        Self::spec(exec).dual_matrices.insert(id, local_ctm);
        id
    }

    fn intern_spec_clip(
        &mut self,
        exec: &mut Exec<'_>,
        path_id: PathId,
        stored_ctm: Matrix,
        dual: bool,
        rule: FillRule,
    ) -> ClipId {
        let flags = Self::spec(exec).flags & STATE_INH_MASK;
        let parent = if flags & INH_CLIP != 0 {
            ClipParent::Inherited
        } else {
            ClipParent::Local(exec.state.clip)
        };
        let clip = Clip {
            parent: match parent {
                ClipParent::Local(p) => p,
                ClipParent::Inherited => None,
            },
            path: path_id,
            to_node: stored_ctm,
            rule,
        };
        let id = self.scene.add_clip(clip);
        Self::spec(exec).clip_meta.insert(
            id,
            ClipMeta {
                parent,
                path_ctm_local: if dual { Some(stored_ctm) } else { None },
            },
        );
        id
    }

    fn finish_text_run<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        run: RunBuilder,
    ) -> Result<(), Error> {
        let to_node = run.to_node();
        let mut glyphs = run.glyphs;
        if glyphs.is_empty() {
            exec.run_glyphs = glyphs;
            return Ok(());
        }
        let paint = if SPEC {
            match self.spec_paint(exec, true)? {
                Some(p) => p,
                None => {
                    glyphs.clear();
                    exec.run_glyphs = glyphs;
                    return Ok(());
                }
            }
        } else {
            match self.resolve_paint(exec.state.fill_color, exec.depth)? {
                ResolvedPaint::Paint(paint) => self.intern_paint(paint),
                shading @ ResolvedPaint::Shading(_) => {
                    self.push_shaded_run(exec, &glyphs, to_node, shading)?;
                    glyphs.clear();
                    exec.run_glyphs = glyphs;
                    return Ok(());
                }
            }
        };
        let state = if SPEC {
            let state_value = exec.state.scene_state();
            self.intern_spec_state(exec, state_value)
        } else {
            self.intern_state(exec.state.scene_state())
        };
        let start = self.scene.glyphs.len() as u32;
        self.scene.glyphs.extend_from_slice(&glyphs);
        let end = self.scene.glyphs.len() as u32;
        let run_id = self.scene.add_run(GlyphRun {
            to_node,
            paint,
            glyphs: start..end,
        });
        exec.ops.push(Op::Glyphs { run: run_id, state });
        glyphs.clear();
        exec.run_glyphs = glyphs;
        Ok(())
    }

    fn paint_shading(&mut self, exec: &mut Exec<'_>) -> Result<(), Error> {
        exec.operands.require(1, "sh")?;
        let raw = exec.operands.name(0, "sh")?;
        let name = decode_name(raw)?;
        if exec.marks.hidden() {
            return Ok(());
        }
        let shading = self.get_shading(exec.scope, name.as_ref())?;
        let state = self.intern_state(exec.state.scene_state());
        let to_node = self.intern_matrix(exec.state.ctm);
        exec.ops.push(Op::Shade {
            shading,
            to_node,
            state,
        });
        Ok(())
    }

    /// El operador `Do` con su operando.
    fn draw_xobject(&mut self, exec: &mut Exec<'_>) -> Result<(), Error> {
        exec.operands.require(1, "Do")?;
        let raw = exec.operands.name(0, "Do")?;
        let name = decode_name(raw)?;
        self.paint_xobject(exec, name.as_ref())
    }

    /// `Do`, salvo que lo oculte la secuencia marcada o su propio `/OC`.
    fn paint_xobject(&mut self, exec: &mut Exec<'_>, name: &[u8]) -> Result<(), Error> {
        if exec.marks.hidden() {
            return Ok(());
        }
        let raw = self.get_xobject_raw(exec.scope, name)?;
        let resolved = self.doc.deref(&raw)?;
        let membership = resolved.as_stream().and_then(|s| s.dict.get(b"OC"));
        if membership.is_some_and(|object| self.is_hidden(object)) {
            return Ok(());
        }
        let result = self.do_xobject(exec, name);
        if result.as_ref().is_err_and(is_damage) {
            self.mark_xobject(exec, name);
        }
        result
    }

    fn marked_content(&mut self, exec: &mut Exec<'_>, word: &[u8]) -> Result<(), Error> {
        let name = word_name(word);
        match word {
            b"EMC" => exec.marks.end(),
            b"BMC" | b"MP" => {
                exec.operands.require(1, name)?;
                let _tag = exec.operands.name(0, name)?;
                if word == b"BMC" {
                    exec.marks.begin(false);
                }
            }
            _ => {
                exec.operands.require(2, name)?;
                let tag = decode_name(exec.operands.name(1, name)?)?;
                let properties = match exec.operands.back(0)? {
                    Operand::Name(raw) => Some(decode_name(raw)?),
                    Operand::Dict => None,
                    _ => {
                        return Err(Error::Invalid(format!(
                            "el operador {name} espera nombre o diccionario"
                        )));
                    }
                };
                if word == b"BDC" {
                    let hidden = match properties {
                        Some(list) if tag.as_ref() == b"OC" => {
                            self.hidden_properties(exec.scope, list.as_ref())?
                        }
                        _ => false,
                    };
                    exec.marks.begin(hidden);
                }
            }
        }
        Ok(())
    }

    fn do_xobject(&mut self, exec: &mut Exec<'_>, name: &[u8]) -> Result<(), Error> {
        let raw = self.get_xobject_raw(exec.scope, name)?;
        let reference = raw.as_ref();
        let resolved = self.doc.deref(&raw)?;
        let stream = resolved
            .as_stream()
            .ok_or_else(|| Error::Invalid("XObject no es un flujo".into()))?;
        let subtype = match stream.dict.get(b"Subtype") {
            None => return Err(Error::Invalid("XObject sin Subtype".into())),
            Some(v) => {
                let obj = self.doc.deref(v)?;
                obj.as_name().map(|n| n.to_vec())
            }
        };
        let Some(subtype) = subtype else {
            return Err(Error::Invalid("XObject Subtype no es nombre".into()));
        };
        match subtype.as_slice() {
            b"Form" => {
                let reference = reference
                    .ok_or_else(|| Error::Invalid("Form sin referencia indirecta".into()))?;
                let def = self.get_form_def(reference)?;
                let placement = def.matrix.then(exec.state.ctm);
                if placement.invert().is_none() {
                    return Ok(());
                }
                let child =
                    self.build_form_node(&def, exec.scope, &exec.state, placement, exec.depth + 1)?;
                let child_state = if def.group.is_some() {
                    State {
                        clip: exec.state.clip,
                        blend: exec.state.blend,
                        fill_alpha: exec.state.fill_alpha,
                        stroke_alpha: 1.0,
                        soft_mask: exec.state.soft_mask.clone(),
                    }
                } else {
                    State {
                        clip: exec.state.clip,
                        ..State::default()
                    }
                };
                let state = self.intern_state(child_state);
                let to_node = self.intern_matrix(placement);
                exec.ops.push(Op::Child {
                    node: child,
                    to_node,
                    state,
                });
            }
            b"Image" if self.is_stencil(stream)? => {
                self.stencil_xobject(exec, reference, stream)?;
            }
            b"Image" => {
                let reference = reference
                    .ok_or_else(|| Error::Invalid("Image sin referencia indirecta".into()))?;
                let image = self.get_image_id(reference)?;
                self.paint_image(exec, image);
            }
            // Los XObject PostScript y los de subtipo desconocido no se
            // pintan (ISO 32000-1, 8.10.1): la página sigue.
            _ => {}
        }
        Ok(())
    }

    pub(super) fn resolve_paint(&mut self, color: ColorValue, depth: usize) -> Resolved {
        match color {
            ColorValue::Rgb(rgb) => Ok(ResolvedPaint::Paint(Paint::Rgb(rgb))),
            ColorValue::UnsetPattern | ColorValue::Invisible => {
                Err(Error::Invalid("color de patrón sin seleccionar".into()))
            }
            ColorValue::Pattern { def, .. } if def.0 == u32::MAX => {
                Err(Error::Invalid(LOST_PATTERN.into()))
            }
            ColorValue::Pattern { def, color } => match self.pattern_info(def).clone() {
                PatternInfo::Tiling {
                    matrix,
                    bbox,
                    x_step,
                    y_step,
                    ..
                } => {
                    let cell = self.build_pattern_cell(def, color, depth + 1)?;
                    let tiling = self.intern_tiling(Tiling {
                        cell,
                        to_node: matrix,
                        bbox,
                        x_step,
                        y_step,
                    });
                    Ok(ResolvedPaint::Paint(Paint::Tiling(tiling)))
                }
                PatternInfo::Shading { .. } => Ok(ResolvedPaint::Shading(def)),
            },
        }
    }

    fn close_current_path<const SPEC: bool>(&self, exec: &mut Exec<'_>) {
        if SPEC
            && let Some(s) = exec.spec.as_mut()
            && s.prior_possible
        {
            if !s.path_has_data {
                s.leading_virtual_close = true;
            } else {
                exec.path.builder.close();
            }
            if let Some(sym) = s.subpath_sym {
                s.current_sym = Some(sym);
                exec.path.current = Some(Point::new(0.0, 0.0));
            } else {
                s.current_sym = None;
                exec.path.current = exec.path.subpath_start;
            }
            return;
        }
        if exec.path.has_path {
            exec.path.builder.close();
            if let Some(start) = exec.path.subpath_start {
                exec.path.current = Some(start);
            }
        }
    }

    /// Pinta el camino, salvo lo que esté en una capa oculta o sin tinta: el
    /// recorte pendiente se aplica igual.
    pub(crate) fn finish_paint<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        mode: PaintMode,
        rule: FillRule,
    ) -> Result<(), Error> {
        let fill = !matches!(mode, PaintMode::Stroke) && Self::shows_fill(exec);
        let stroke = !matches!(mode, PaintMode::Fill) && Self::shows_stroke(exec);
        let mode = match (fill, stroke) {
            (true, true) => PaintMode::Both,
            (true, false) => PaintMode::Fill,
            (false, true) => PaintMode::Stroke,
            (false, false) => return self.finish_no_paint::<SPEC>(exec),
        };
        self.finish_visible_paint::<SPEC>(exec, mode, rule)
    }

    pub(crate) fn shows_fill(exec: &Exec<'_>) -> bool {
        !exec.marks.hidden() && exec.state.fill_color != ColorValue::Invisible
    }

    pub(crate) fn shows_stroke(exec: &Exec<'_>) -> bool {
        !exec.marks.hidden() && exec.state.stroke_color != ColorValue::Invisible
    }

    fn finish_visible_paint<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        mode: PaintMode,
        rule: FillRule,
    ) -> Result<(), Error> {
        let path = std::mem::replace(&mut exec.path, PathState::new());
        let mut builder = path.builder;
        let (spec_prior, spec_local_ctm) = if SPEC {
            let s = Self::spec(exec);
            (s.prior_possible, s.local_path_ctm)
        } else {
            (false, path.path_ctm)
        };
        let nonempty = if SPEC && spec_prior {
            if !Self::spec(exec).path_has_data {
                Self::spec(exec).requires_prior_open = true;
            }
            true
        } else {
            !builder.verbs.is_empty()
        };
        if SPEC && spec_prior {
            let s = Self::spec(exec);
            if s.pending_nz_inherited {
                s.used_inherited_nz = true;
            }
            if s.pending_eo_inherited {
                s.used_inherited_eo = true;
            }
        }
        let need_path = nonempty || path.pending_nonzero || path.pending_evenodd;
        let path_id = if need_path {
            Some(self.scene.add_path_slice(&builder.verbs, &builder.points))
        } else {
            None
        };
        if SPEC
            && spec_prior
            && let Some(pid) = path_id
        {
            let s = Self::spec(exec);
            if s.path_meta.is_none() {
                let fixups = s.fixups.clone();
                let leading_virtual_close = s.leading_virtual_close;
                s.path_meta = Some((
                    pid,
                    PathEntryMeta {
                        continues_prior: true,
                        fixups,
                        leading_virtual_close,
                    },
                ));
            }
        }
        let dual = SPEC && spec_prior;
        let stored_ctm = if dual { spec_local_ctm } else { path.path_ctm };
        // El error espera: un `W` pendiente recorta aunque el pintado falle.
        let painted = if nonempty {
            let at = PaintedPath {
                mode,
                rule,
                path_id: path_id.expect("ruta con contenido"),
                path_ctm: path.path_ctm,
                dual,
                spec_local_ctm,
            };
            self.paint_or_mark::<SPEC>(exec, at)
        } else {
            Ok(())
        };
        if (path.pending_nonzero || path.pending_evenodd)
            && let Some(mut id) = path_id
        {
            if path.broken {
                id = self.scene.add_path_slice(&[], &[]);
            }
            for (pending, rule) in [
                (path.pending_nonzero, FillRule::NonZero),
                (path.pending_evenodd, FillRule::EvenOdd),
            ] {
                if pending {
                    self.pending_clip::<SPEC>(exec, id, (stored_ctm, path.path_ctm), dual, rule);
                }
            }
        }
        if SPEC {
            Self::spec(exec).reset_path_state();
        }
        builder.verbs.clear();
        builder.points.clear();
        exec.path.builder = builder;
        painted
    }

    /// Pinta, y si el daño lo impide deja la marca de lo que faltó. En `B`
    /// cada lado va por su cuenta: el sano se pinta.
    fn paint_or_mark<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        at: PaintedPath,
    ) -> Result<(), Error> {
        let apart = !SPEC && at.mode == PaintMode::Both && !fill_stroke::needs_group(&exec.state);
        if !apart {
            return self.paint_side::<SPEC>(exec, at);
        }
        let mode = PaintMode::Fill;
        let fill = self.paint_side::<SPEC>(exec, PaintedPath { mode, ..at });
        let mode = PaintMode::Stroke;
        let stroke = self.paint_side::<SPEC>(exec, PaintedPath { mode, ..at });
        fill.and(stroke)
    }

    fn paint_side<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        at: PaintedPath,
    ) -> Result<(), Error> {
        let painted = self.push_paint::<SPEC>(exec, at);
        if painted.as_ref().is_err_and(is_damage) {
            self.mark_paint(exec, at.mode, at.path_id, at.path_ctm, at.rule);
        }
        painted
    }

    fn push_paint<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        at: PaintedPath,
    ) -> Result<(), Error> {
        let PaintedPath {
            mode,
            rule,
            path_id,
            path_ctm,
            dual,
            spec_local_ctm,
        } = at;
        match mode {
            PaintMode::Fill => {
                if SPEC {
                    let paint = match self.spec_paint(exec, true)? {
                        Some(p) => p,
                        None => return Ok(()),
                    };
                    let state_value = exec.state.scene_state();
                    let state = self.intern_spec_state(exec, state_value);
                    let to_node =
                        self.intern_spec_path_matrix(exec, dual, spec_local_ctm, path_ctm);
                    exec.ops.push(Op::Fill {
                        path: path_id,
                        to_node,
                        rule,
                        paint,
                        state,
                    });
                } else {
                    let resolved = self.resolve_paint(exec.state.fill_color, exec.depth)?;
                    self.push_fill(exec, path_id, path_ctm, rule, resolved)?;
                }
            }
            PaintMode::Stroke => {
                if SPEC {
                    let paint = match self.spec_paint(exec, false)? {
                        Some(p) => p,
                        None => return Ok(()),
                    };
                    let style = self.intern_spec_stroke(exec, exec.state.stroke_style());
                    let state_value = exec.state.scene_state();
                    let state = self.intern_spec_state(exec, state_value);
                    let to_node =
                        self.intern_spec_path_matrix(exec, dual, spec_local_ctm, path_ctm);
                    exec.ops.push(Op::Stroke {
                        path: path_id,
                        to_node,
                        style,
                        paint,
                        state,
                    });
                } else {
                    let resolved = self.resolve_paint(exec.state.stroke_color, exec.depth)?;
                    self.push_stroke(exec, path_id, path_ctm, resolved)?;
                }
            }
            PaintMode::Both => {
                if SPEC {
                    let s = Self::spec(exec);
                    for bit in [INH_BLEND, INH_FILL_ALPHA, INH_STROKE_ALPHA, INH_SOFT_MASK] {
                        if s.flags & bit != 0 {
                            s.used_default |= bit;
                        }
                    }
                }
                // Con una máscara que no deja ver nada no hay grupo que formar.
                if exec
                    .state
                    .soft_mask
                    .as_ref()
                    .is_some_and(SoftMask::is_blank)
                {
                    return Ok(());
                }
                if fill_stroke::needs_group(&exec.state) {
                    if SPEC {
                        Self::spec(exec).renounced = true;
                        return Ok(());
                    }
                    self.push_knockout_pair(exec, path_id, path_ctm, rule)?;
                } else if SPEC {
                    let fill_paint = match self.spec_paint(exec, true)? {
                        Some(p) => p,
                        None => return Ok(()),
                    };
                    let stroke_paint = match self.spec_paint(exec, false)? {
                        Some(p) => p,
                        None => return Ok(()),
                    };
                    let style = self.intern_spec_stroke(exec, exec.state.stroke_style());
                    let state_value = exec.state.scene_state();
                    let state = self.intern_spec_state(exec, state_value);
                    let to_node =
                        self.intern_spec_path_matrix(exec, dual, spec_local_ctm, path_ctm);
                    exec.ops.push(Op::Fill {
                        path: path_id,
                        to_node,
                        rule,
                        paint: fill_paint,
                        state,
                    });
                    exec.ops.push(Op::Stroke {
                        path: path_id,
                        to_node,
                        style,
                        paint: stroke_paint,
                        state,
                    });
                } else {
                    let fill = self.resolve_paint(exec.state.fill_color, exec.depth)?;
                    let stroke = self.resolve_paint(exec.state.stroke_color, exec.depth)?;
                    self.push_fill(exec, path_id, path_ctm, rule, fill)?;
                    self.push_stroke(exec, path_id, path_ctm, stroke)?;
                }
            }
        }
        Ok(())
    }

    /// El recorte que dejó un `W` o `W*`; en un trozo especulativo se guarda
    /// con la matriz local.
    fn pending_clip<const SPEC: bool>(
        &mut self,
        exec: &mut Exec<'_>,
        id: PathId,
        (stored_ctm, path_ctm): (Matrix, Matrix),
        dual: bool,
        rule: FillRule,
    ) {
        let clip = if SPEC {
            let clip = self.intern_spec_clip(exec, id, stored_ctm, dual, rule);
            Self::spec(exec).flags &= !INH_CLIP;
            clip
        } else {
            self.intern_clip(exec.state.clip, id, path_ctm, rule)
        };
        exec.state.clip = Some(clip);
    }

    /// Un array sin `]` o con basura: se avisa, y en un trozo especulativo
    /// se rehace en serie.
    fn forgive_array(&mut self, flawed: bool, spec: bool, offset: u64) -> Result<(), Error> {
        if !flawed {
            return Ok(());
        }
        if spec {
            return Err(flawed_array(offset));
        }
        self.forgive(flawed_array(offset))
    }

    fn finish_no_paint<const SPEC: bool>(&mut self, exec: &mut Exec<'_>) -> Result<(), Error> {
        let path = std::mem::replace(&mut exec.path, PathState::new());
        let mut builder = path.builder;
        let (spec_prior, spec_local_ctm) = if SPEC {
            let s = Self::spec(exec);
            (s.prior_possible, s.local_path_ctm)
        } else {
            (false, path.path_ctm)
        };
        if SPEC && spec_prior {
            let s = Self::spec(exec);
            if s.pending_nz_inherited {
                s.used_inherited_nz = true;
            }
            if s.pending_eo_inherited {
                s.used_inherited_eo = true;
            }
        }
        let need_path = !builder.verbs.is_empty() || path.pending_nonzero || path.pending_evenodd;
        let path_id = if need_path {
            Some(self.scene.add_path_slice(&builder.verbs, &builder.points))
        } else {
            None
        };
        if SPEC
            && spec_prior
            && let Some(pid) = path_id
        {
            let s = Self::spec(exec);
            if s.path_meta.is_none() {
                let fixups = s.fixups.clone();
                let leading_virtual_close = s.leading_virtual_close;
                s.path_meta = Some((
                    pid,
                    PathEntryMeta {
                        continues_prior: true,
                        fixups,
                        leading_virtual_close,
                    },
                ));
            }
        }
        let dual = SPEC && spec_prior;
        let stored_ctm = if dual { spec_local_ctm } else { path.path_ctm };
        if (path.pending_nonzero || path.pending_evenodd)
            && let Some(mut id) = path_id
        {
            if path.broken {
                id = self.scene.add_path_slice(&[], &[]);
            }
            for (pending, rule) in [
                (path.pending_nonzero, FillRule::NonZero),
                (path.pending_evenodd, FillRule::EvenOdd),
            ] {
                if pending {
                    self.pending_clip::<SPEC>(exec, id, (stored_ctm, path.path_ctm), dual, rule);
                }
            }
        }
        if SPEC {
            Self::spec(exec).reset_path_state();
        }
        builder.verbs.clear();
        builder.points.clear();
        exec.path.builder = builder;
        Ok(())
    }
}

fn stray_close(offset: u64) -> Error {
    Error::Syntax {
        offset,
        what: "cierre de array o diccionario inesperado",
    }
}

fn word_name(word: &[u8]) -> &'static str {
    match word {
        b"g" => "g",
        b"G" => "G",
        b"rg" => "rg",
        b"RG" => "RG",
        b"k" => "k",
        b"K" => "K",
        b"cs" => "cs",
        b"CS" => "CS",
        b"sc" => "sc",
        b"SC" => "SC",
        b"scn" => "scn",
        b"SCN" => "SCN",
        b"BMC" => "BMC",
        b"MP" => "MP",
        b"BDC" => "BDC",
        b"DP" => "DP",
        _ => "",
    }
}

pub(crate) fn is_known_operator(word: &[u8]) -> bool {
    matches!(
        word,
        b"q" | b"Q"
            | b"cm"
            | b"w"
            | b"J"
            | b"j"
            | b"M"
            | b"d"
            | b"i"
            | b"ri"
            | b"gs"
            | b"cs"
            | b"CS"
            | b"g"
            | b"G"
            | b"rg"
            | b"RG"
            | b"k"
            | b"K"
            | b"sc"
            | b"SC"
            | b"scn"
            | b"SCN"
            | b"BT"
            | b"ET"
            | b"Tc"
            | b"Tw"
            | b"Tz"
            | b"TL"
            | b"Tf"
            | b"Tr"
            | b"Ts"
            | b"Td"
            | b"TD"
            | b"Tm"
            | b"T*"
            | b"Tj"
            | b"TJ"
            | b"'"
            | b"\""
            | b"sh"
            | b"Do"
            | b"m"
            | b"l"
            | b"c"
            | b"v"
            | b"y"
            | b"h"
            | b"re"
            | b"W"
            | b"W*"
            | b"S"
            | b"s"
            | b"f"
            | b"F"
            | b"f*"
            | b"B"
            | b"B*"
            | b"b"
            | b"b*"
            | b"n"
            | b"BMC"
            | b"BDC"
            | b"EMC"
            | b"MP"
            | b"DP"
            | b"BX"
            | b"EX"
    )
}
