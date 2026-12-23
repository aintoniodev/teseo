//! Intérprete directo de un bloque: lee y ejecuta cada operador en una sola
//! pasada y deja la escena mínima que dibujan las bandas (trazados, matrices,
//! pinturas, series de glifos y operaciones), sin la contabilidad de herencia
//! del intérprete general.
//!
//! En modo `Guess` el bloque no conoce el estado con el que empieza: parte
//! del estado por defecto, anota en `used` qué campos leyó sin haberlos
//! fijado y deja huecos (`*_ph`) para los colores, el estilo de trazo y la
//! matriz del trazado heredado. Quien consume los bloques en orden comprueba
//! lo anotado contra el estado real, rellena los huecos o repite el bloque en
//! modo `Exact`.

use super::lex::{Scanner, Tok, Unreadable};
use super::res::{FontEntry, Resources};
use crate::content::interp::{
    INH_ALL, INH_CHAR_SPACING, INH_DASH, INH_FILL_COLOR, INH_FILL_SPACE, INH_FONT, INH_FONT_SIZE,
    INH_HORIZONTAL_SCALE, INH_LEADING, INH_LINE_CAP, INH_LINE_JOIN, INH_LINE_WIDTH,
    INH_MITER_LIMIT, INH_RENDER_MODE, INH_RISE, INH_STROKE_COLOR, INH_STROKE_SPACE,
    INH_TEXT_LINE_MATRIX, INH_TEXT_MATRIX, INH_WORD_SPACING, STROKE_INH_MASK,
};
use crate::content::lexer::StringKind;
use crate::content::state::{
    ColorSpace, ColorValue, DeviceSpace, GraphicsState, clamp_unit, parse_line_cap, parse_line_join,
};
use crate::geom::{Matrix, Point};
use crate::scene::{
    FillRule, MatrixId, Op, Paint, PaintId, PathBuilder, PathId, RunGlyph, Scene, State, StateId,
    StrokeId,
};
use std::sync::Arc;

/// Por qué un bloque no sale del intérprete directo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fail {
    /// Depende del estado anterior de un modo que la suposición no cubre:
    /// hay que repetirlo con el estado real.
    NotReady,
    /// Usa algo que este intérprete no sabe hacer.
    Unsupported,
}

impl From<Unreadable> for Fail {
    fn from(_: Unreadable) -> Self {
        Fail::Unsupported
    }
}

/// Estado real con el que repetir un bloque.
pub(super) struct ExactStart {
    pub(super) state: GraphicsState,
    pub(super) saved: Vec<GraphicsState>,
    /// Queda un trazado abierto de bloques anteriores.
    pub(super) has_path: bool,
}

/// Operando de la pila.
#[derive(Clone, Copy)]
pub(super) enum Opd<'a> {
    Num(f64),
    Name(&'a [u8]),
    Str(&'a [u8], StringKind),
    Array(u32, u32),
    Other,
}

/// Elemento de un array de `TJ` o `d`.
#[derive(Clone, Copy)]
pub(super) enum Item<'a> {
    Num(f64),
    Str(&'a [u8], StringKind),
}

/// Copia guardada por `q`: estado y qué campos ya conocía el bloque.
struct Saved {
    state: GraphicsState,
    written: u32,
    ctm_written: bool,
}

/// Trazado en construcción. Mientras `prefix` sea cierto, lo leído puede
/// continuar el trazado abierto al empezar el bloque.
pub(super) struct PathCursor {
    pub(super) builder: PathBuilder,
    pub(super) has_path: bool,
    pub(super) ctm: Matrix,
    current: Option<Point>,
    subpath_start: Option<Point>,
    pub(super) prefix: bool,
    pub(super) local_ctm: Option<Matrix>,
    pub(super) leading_close: bool,
    pub(super) prior_pid: Option<PathId>,
}

/// Huecos que quien consume rellena con el estado real.
#[derive(Default)]
pub(super) struct Holes {
    pub(super) fill: Option<PaintId>,
    pub(super) stroke: Option<PaintId>,
    pub(super) style: Option<StrokeId>,
    pub(super) matrix: Option<MatrixId>,
}

/// Resultado de un bloque.
pub(super) struct BlockOut {
    pub(super) scene: Scene,
    pub(super) ops: Vec<Op>,
    pub(super) guess: GraphicsState,
    pub(super) used: u32,
    pub(super) used_ctm: bool,
    pub(super) written: u32,
    pub(super) ctm_written: bool,
    pub(super) state: GraphicsState,
    pub(super) saved: Vec<GraphicsState>,
    pub(super) holes: Holes,
    pub(super) path: PathCursor,
}

pub(super) struct Exec<'a, 'r, 'd> {
    pub(super) res: &'r Resources<'d>,
    pub(super) scene: Scene,
    pub(super) ops: Vec<Op>,
    pub(super) state: GraphicsState,
    saved: Vec<Saved>,
    exact: bool,
    pub(super) guess: GraphicsState,
    pub(super) used: u32,
    pub(super) used_ctm: bool,
    pub(super) written: u32,
    ctm_written: bool,
    pub(super) path: PathCursor,
    pub(super) holes: Holes,
    scene_state: Option<StateId>,
    last_matrix: Option<(Matrix, MatrixId)>,
    last_fill: Option<([f32; 3], PaintId)>,
    last_stroke: Option<([f32; 3], PaintId)>,
    last_style: Option<StrokeId>,
    pub(super) operands: Vec<Opd<'a>>,
    pub(super) arena: Vec<Item<'a>>,
    pub(super) font: Option<(Vec<u8>, Arc<FontEntry>)>,
    space: Option<(Vec<u8>, ColorSpace)>,
    pub(super) run_glyphs: Vec<RunGlyph>,
    /// Un glifo de fuente del PDF no cupo en los topes.
    pub(super) glyph_refused: bool,
    pub(super) decoded: Vec<u8>,
}

/// Sitio de un bloque donde se puede cortar el contenido.
#[derive(Clone, Copy)]
pub(super) struct Cut {
    pub(super) offset: usize,
    /// Operaciones emitidas antes del corte.
    pub(super) ops: usize,
}

/// Interpreta un bloque entero. Con `exact`, parte del estado real dado y deja
/// en `safe` el último sitio donde se puede cortar.
pub(super) fn run_block(
    res: &Resources<'_>,
    data: &[u8],
    scene: Scene,
    exact: Option<&ExactStart>,
    safe: &mut Option<Cut>,
) -> Result<BlockOut, Fail> {
    let inherited_path = exact.is_some_and(|start| start.has_path);
    let mut exec = Exec::new(res, scene, exact);
    let mut scanner = Scanner::new(data);
    loop {
        match scanner.next()? {
            Tok::Num(v) => {
                exec.operands.push(Opd::Num(v));
                while let Some(v) = scanner.next_number() {
                    exec.operands.push(Opd::Num(v));
                }
            }
            Tok::Name(n) => exec.operands.push(Opd::Name(n)),
            Tok::Str(s, kind) => exec.operands.push(Opd::Str(s, kind)),
            Tok::ArrayStart => exec.read_array(&mut scanner)?,
            Tok::ArrayEnd => return Err(Fail::Unsupported),
            Tok::Word(w) => match w {
                b"true" | b"false" | b"null" => exec.operands.push(Opd::Other),
                _ => {
                    if matches!(w, b"q" | b"BT") && exec.exact && exec.saved.is_empty() {
                        // Un `q` de nivel cero sin corte posible invalida el
                        // anterior: el estado guardado ya no sería el suyo.
                        *safe = exec.can_cut(inherited_path).then(|| Cut {
                            offset: w.as_ptr() as usize - data.as_ptr() as usize,
                            ops: exec.ops.len(),
                        });
                    }
                    exec.operator(w)?;
                    exec.operands.clear();
                    exec.arena.clear();
                    if matches!(w, b"m" | b"l" | b"c" | b"v" | b"y") {
                        exec.line_run(&mut scanner);
                    }
                }
            },
            Tok::End => break,
        }
    }
    // El corte cayó en un comentario: el bloque siguiente empezaría dentro.
    if scanner.open_comment {
        return Err(Fail::Unsupported);
    }
    exec.finish()
}

impl BlockOut {
    /// Deja el bloque en lo anterior a `cut`, un `q` de nivel cero que quedó
    /// sin cerrar: su estado es el que ese `q` guardó. Lo que la escena tenga
    /// de más no lo usa ninguna operación.
    pub(super) fn truncate(&mut self, cut: Cut) {
        if let Some(state) = self.saved.drain(..).next() {
            self.state = state;
        }
        self.ops.truncate(cut.ops);
        self.path.builder.verbs.clear();
        self.path.builder.points.clear();
        self.path.has_path = false;
    }
}

impl<'a, 'r, 'd> Exec<'a, 'r, 'd> {
    fn new(res: &'r Resources<'d>, mut scene: Scene, exact: Option<&ExactStart>) -> Self {
        scene.matrices.clear();
        scene.matrices.push(Matrix::identity());
        if scene.nodes.is_empty() {
            scene.nodes.push(crate::scene::Node::default());
        }
        let (state, saved, written) = match exact {
            Some(start) => {
                let saved = start
                    .saved
                    .iter()
                    .map(|s| Saved {
                        state: s.clone(),
                        written: INH_ALL,
                        ctm_written: true,
                    })
                    .collect();
                (start.state.clone(), saved, INH_ALL)
            }
            None => {
                let state = GraphicsState {
                    ctm: res.ctm_hint(),
                    ..GraphicsState::default()
                };
                (state, Vec::new(), 0)
            }
        };
        Self {
            res,
            scene,
            ops: Vec::new(),
            guess: state.clone(),
            state,
            saved,
            exact: exact.is_some(),
            used: 0,
            used_ctm: false,
            written,
            ctm_written: exact.is_some(),
            path: PathCursor {
                builder: PathBuilder::new(),
                has_path: false,
                ctm: Matrix::identity(),
                current: None,
                subpath_start: None,
                prefix: true,
                local_ctm: None,
                leading_close: false,
                prior_pid: None,
            },
            holes: Holes::default(),
            scene_state: None,
            last_matrix: None,
            last_fill: None,
            last_stroke: None,
            last_style: None,
            operands: Vec::with_capacity(16),
            arena: Vec::new(),
            font: None,
            space: None,
            run_glyphs: Vec::new(),
            glyph_refused: false,
            decoded: Vec::new(),
        }
    }

    /// Sin trazado, propio o heredado: lo que siga se puede
    /// interpretar aparte con solo el estado gráfico.
    fn can_cut(&self, inherited_path: bool) -> bool {
        let path = &self.path;
        self.operands.is_empty()
            && path.builder.verbs.is_empty()
            && !path.has_path
            && !path.leading_close
            && !(path.prefix && inherited_path)
    }

    fn finish(mut self) -> Result<BlockOut, Fail> {
        if !self.operands.is_empty() {
            return Err(Fail::Unsupported);
        }
        if !self.exact && !self.saved.is_empty() {
            return Err(Fail::NotReady);
        }
        let saved = std::mem::take(&mut self.saved)
            .into_iter()
            .map(|s| s.state)
            .collect();
        self.scene.nodes[0].ops.clear();
        Ok(BlockOut {
            scene: self.scene,
            ops: self.ops,
            guess: self.guess,
            used: self.used,
            used_ctm: self.used_ctm,
            written: self.written,
            ctm_written: self.ctm_written,
            state: self.state,
            saved,
            holes: self.holes,
            path: self.path,
        })
    }

    fn read_array(&mut self, scanner: &mut Scanner<'a>) -> Result<(), Fail> {
        let start = self.arena.len();
        loop {
            match scanner.next()? {
                Tok::Num(v) => self.arena.push(Item::Num(v)),
                Tok::Str(s, kind) => self.arena.push(Item::Str(s, kind)),
                Tok::ArrayEnd => break,
                _ => return Err(Fail::Unsupported),
            }
        }
        let len = self.arena.len() - start;
        self.operands.push(Opd::Array(start as u32, len as u32));
        Ok(())
    }

    /// Anota la lectura de campos del estado que el bloque aún no fijó.
    #[inline]
    pub(super) fn read(&mut self, bits: u32) {
        self.used |= bits & !self.written;
    }

    #[inline]
    pub(super) fn wrote(&mut self, bits: u32) {
        self.written |= bits;
    }

    #[inline]
    pub(super) fn read_ctm(&mut self) -> Matrix {
        self.used_ctm = true;
        self.state.ctm
    }

    #[inline]
    pub(super) fn num(&self, back: usize) -> Result<f64, Fail> {
        let len = self.operands.len();
        if back >= len {
            return Err(Fail::Unsupported);
        }
        match self.operands[len - 1 - back] {
            Opd::Num(v) => Ok(v),
            _ => Err(Fail::Unsupported),
        }
    }

    #[inline]
    fn pair(&self) -> Result<Point, Fail> {
        Ok(Point::new(self.num(1)?, self.num(0)?))
    }

    pub(super) fn integer(&self, back: usize) -> Result<i64, Fail> {
        let v = self.num(back)?;
        if v.is_finite() && v.fract() == 0.0 && v >= i64::MIN as f64 && v <= i64::MAX as f64 {
            Ok(v as i64)
        } else {
            Err(Fail::Unsupported)
        }
    }

    pub(super) fn name(&self, back: usize) -> Result<&'a [u8], Fail> {
        let len = self.operands.len();
        match self.operands.get(len.wrapping_sub(1 + back)) {
            Some(Opd::Name(n)) => Ok(n),
            _ => Err(Fail::Unsupported),
        }
    }

    pub(super) fn matrix6(&self) -> Result<Matrix, Fail> {
        Ok(Matrix::new(
            self.num(5)?,
            self.num(4)?,
            self.num(3)?,
            self.num(2)?,
            self.num(1)?,
            self.num(0)?,
        ))
    }

    /// Despacha un operador; los más frecuentes se reconocen primero por
    /// longitud y bytes, sin recorrer la lista entera.
    #[inline]
    fn operator(&mut self, word: &[u8]) -> Result<(), Fail> {
        match *word {
            [b'l'] => self.line_to(),
            [b'm'] => self.move_to(),
            [b'h'] => {
                self.close_path();
                Ok(())
            }
            [b'c' | b'v' | b'y'] => self.curve(word),
            [b'f'] => self.paint(true, false, FillRule::NonZero),
            [b'r', b'e'] => self.rect(),
            [b'r', b'g'] => self.set_device(true, DeviceSpace::Rgb),
            [b's', b'c'] | [b's', b'c', b'n'] => self.set_color(true),
            [b'c', b's'] => self.set_space(true),
            [b'B', b'T'] | [b'E', b'T'] | [b'T', _] => self.text_operator(word),
            _ => self.paint_operator(word),
        }
    }

    fn paint_operator(&mut self, word: &[u8]) -> Result<(), Fail> {
        match word {
            b"l" => self.line_to(),
            b"m" => self.move_to(),
            b"h" => {
                self.close_path();
                Ok(())
            }
            b"re" => self.rect(),
            b"c" | b"v" | b"y" => self.curve(word),
            b"f" | b"F" => self.paint(true, false, FillRule::NonZero),
            b"f*" => self.paint(true, false, FillRule::EvenOdd),
            b"S" => self.paint(false, true, FillRule::NonZero),
            b"s" => {
                self.close_path();
                self.paint(false, true, FillRule::NonZero)
            }
            b"B" => self.paint(true, true, FillRule::NonZero),
            b"B*" => self.paint(true, true, FillRule::EvenOdd),
            b"b" => {
                self.close_path();
                self.paint(true, true, FillRule::NonZero)
            }
            b"b*" => {
                self.close_path();
                self.paint(true, true, FillRule::EvenOdd)
            }
            b"n" => {
                self.end_path();
                Ok(())
            }
            _ => self.state_operator(word),
        }
    }

    fn state_operator(&mut self, word: &[u8]) -> Result<(), Fail> {
        match word {
            b"rg" | b"RG" => self.set_device(word == b"rg", DeviceSpace::Rgb),
            b"g" | b"G" => self.set_device(word == b"g", DeviceSpace::Gray),
            b"k" | b"K" => self.set_device(word == b"k", DeviceSpace::Cmyk),
            b"cs" | b"CS" => self.set_space(word == b"cs"),
            b"sc" | b"scn" => self.set_color(true),
            b"SC" | b"SCN" => self.set_color(false),
            b"q" => {
                self.saved.push(Saved {
                    state: self.state.clone(),
                    written: self.written,
                    ctm_written: self.ctm_written,
                });
                Ok(())
            }
            b"Q" => self.restore(),
            b"cm" => {
                let m = self.matrix6()?;
                let ctm = self.read_ctm();
                self.state.ctm = m.then(ctm);
                self.ctm_written = true;
                Ok(())
            }
            _ => self.style_operator(word),
        }
    }

    fn style_operator(&mut self, word: &[u8]) -> Result<(), Fail> {
        match word {
            b"w" => {
                self.state.line_width = self.num(0)?.abs();
                self.wrote(INH_LINE_WIDTH);
            }
            b"J" => {
                let n = self.integer(0)?;
                self.state.line_cap = parse_line_cap(n).map_err(|_| Fail::Unsupported)?;
                self.wrote(INH_LINE_CAP);
            }
            b"j" => {
                let n = self.integer(0)?;
                self.state.line_join = parse_line_join(n).map_err(|_| Fail::Unsupported)?;
                self.wrote(INH_LINE_JOIN);
            }
            b"M" => {
                self.state.miter_limit = self.num(0)?;
                self.wrote(INH_MITER_LIMIT);
            }
            b"d" => self.set_dash()?,
            b"i" => {
                self.num(0)?;
            }
            b"ri" | b"BMC" | b"MP" => {
                self.name(0)?;
            }
            b"BDC" | b"DP" => {
                self.name(1)?;
                self.name(0)?;
            }
            b"EMC" => {}
            _ => return self.text_operator(word),
        }
        Ok(())
    }

    fn set_dash(&mut self) -> Result<(), Fail> {
        let len = self.operands.len();
        let Some(&Opd::Array(start, count)) = self.operands.get(len.wrapping_sub(2)) else {
            return Err(Fail::Unsupported);
        };
        let phase = self.num(0)?;
        let mut dash = Vec::with_capacity(count as usize);
        for item in &self.arena[start as usize..(start + count) as usize] {
            match *item {
                Item::Num(v) => dash.push(v),
                Item::Str(..) => return Err(Fail::Unsupported),
            }
        }
        self.state.dash = dash.into();
        self.state.dash_phase = phase;
        self.wrote(INH_DASH);
        Ok(())
    }

    fn restore(&mut self) -> Result<(), Fail> {
        match self.saved.pop() {
            Some(saved) => {
                self.state = saved.state;
                self.written = saved.written;
                self.ctm_written = saved.ctm_written;
                Ok(())
            }
            None if self.exact => Ok(()),
            None => Err(Fail::NotReady),
        }
    }

    fn set_device(&mut self, fill: bool, space: DeviceSpace) -> Result<(), Fail> {
        let n = space.components();
        let mut comps = [0.0f32; 4];
        for i in 0..n {
            comps[n - 1 - i] = clamp_unit(self.num(i)?);
        }
        let rgb = space.to_rgb(&comps[..n]);
        self.store_color(fill, ColorSpace::Device(space), rgb);
        Ok(())
    }

    fn store_color(&mut self, fill: bool, space: ColorSpace, rgb: [f32; 3]) {
        if fill {
            self.state.fill_space = space;
            self.state.fill_color = ColorValue::Rgb(rgb);
            self.wrote(INH_FILL_SPACE | INH_FILL_COLOR);
        } else {
            self.state.stroke_space = space;
            self.state.stroke_color = ColorValue::Rgb(rgb);
            self.wrote(INH_STROKE_SPACE | INH_STROKE_COLOR);
        }
    }

    fn set_space(&mut self, fill: bool) -> Result<(), Fail> {
        let raw = self.name(0)?;
        let space = match &self.space {
            Some((name, space)) if name.as_slice() == raw => space.clone(),
            _ => {
                let space = self.res.color_space(raw)?;
                self.space = Some((raw.to_vec(), space.clone()));
                space
            }
        };
        let ColorSpace::Device(device) = space else {
            return Err(Fail::Unsupported);
        };
        let rgb = device.initial_rgb();
        self.store_color(fill, space, rgb);
        Ok(())
    }

    /// `sc`/`scn`: si el bloque aún no fijó el espacio, lo supone por el
    /// número de operandos y lo anota para comprobarlo después.
    fn set_color(&mut self, fill: bool) -> Result<(), Fail> {
        let bit = if fill {
            INH_FILL_SPACE
        } else {
            INH_STROKE_SPACE
        };
        if self.written & bit == 0 && self.used & bit == 0 {
            let space = match self.operands.len() {
                1 => DeviceSpace::Gray,
                3 => DeviceSpace::Rgb,
                4 => DeviceSpace::Cmyk,
                _ => return Err(Fail::NotReady),
            };
            let space = ColorSpace::Device(space);
            if fill {
                self.state.fill_space = space.clone();
                self.guess.fill_space = space;
            } else {
                self.state.stroke_space = space.clone();
                self.guess.stroke_space = space;
            }
        }
        self.read(bit);
        let space = if fill {
            &self.state.fill_space
        } else {
            &self.state.stroke_space
        };
        let &ColorSpace::Device(dev) = space else {
            return Err(Fail::Unsupported);
        };
        let n = dev.components();
        let mut comps = [0.0f32; 4];
        for i in 0..n {
            comps[n - 1 - i] = clamp_unit(self.num(i)?);
        }
        let rgb = dev.to_rgb(&comps[..n]);
        let color_bit = if fill {
            INH_FILL_COLOR
        } else {
            INH_STROKE_COLOR
        };
        if fill {
            self.state.fill_color = ColorValue::Rgb(rgb);
        } else {
            self.state.stroke_color = ColorValue::Rgb(rgb);
        }
        self.wrote(color_bit);
        Ok(())
    }

    /// Marca el principio de un trazado y guarda la matriz con que se lee.
    #[inline]
    fn start_path(&mut self) {
        let ctm = self.read_ctm();
        let path = &mut self.path;
        if path.prefix {
            if path.local_ctm.is_none() {
                path.local_ctm = Some(ctm);
            }
        } else if !path.has_path {
            path.has_path = true;
            path.ctm = ctm;
            path.builder.verbs.clear();
            path.builder.points.clear();
            path.current = None;
            path.subpath_start = None;
        }
    }

    #[inline]
    fn move_to(&mut self) -> Result<(), Fail> {
        let p = self.pair()?;
        self.start_path();
        let path = &mut self.path;
        path.builder.move_to(p);
        path.current = Some(p);
        path.subpath_start = Some(p);
        Ok(())
    }

    #[inline]
    fn line_to(&mut self) -> Result<(), Fail> {
        let p = self.pair()?;
        if self.path.current.is_none() && !self.path.prefix {
            return Err(Fail::Unsupported);
        }
        self.start_path();
        let path = &mut self.path;
        path.builder.line_to(p);
        path.current = Some(p);
        Ok(())
    }

    /// Tramos `l` y curvas seguidos, sin pasar por la pila de operandos. Solo
    /// tras un tramo o un `m`: el trazado ya está empezado, hay punto actual y
    /// la matriz no cambia.
    #[inline]
    fn line_run(&mut self, scanner: &mut Scanner<'a>) {
        let mut a = [0.0; 6];
        while let Some(op) = scanner.next_segment(&mut a) {
            let path = &mut self.path;
            let point = |i: usize| Point::new(a[i], a[i + 1]);
            let end = match op {
                b'l' => {
                    let p = point(0);
                    path.builder.line_to(p);
                    p
                }
                b'c' => {
                    path.builder.curve_to(point(0), point(2), point(4));
                    point(4)
                }
                b'v' => {
                    let from = path.current.unwrap_or(Point::new(f64::NAN, f64::NAN));
                    path.builder.curve_to(from, point(0), point(2));
                    point(2)
                }
                _ => {
                    path.builder.curve_to(point(0), point(2), point(2));
                    point(2)
                }
            };
            path.current = Some(end);
        }
    }

    fn curve(&mut self, word: &[u8]) -> Result<(), Fail> {
        let current = self.path.current;
        // Un `v` al principio de un bloque toma por primer control un punto
        // que está en el bloque anterior: se marca y lo pone `append_path`.
        // Tras cerrar el trazado heredado ese punto es otro, y no se admite.
        if current.is_none()
            && (!self.path.prefix
                || (word == b"v" && !self.path.builder.verbs.is_empty())
                || (word == b"v" && self.path.leading_close))
        {
            return Err(Fail::Unsupported);
        }
        let (c1, c2, p) = match word {
            b"c" => (
                Point::new(self.num(5)?, self.num(4)?),
                Point::new(self.num(3)?, self.num(2)?),
                self.pair()?,
            ),
            b"v" => {
                let p = self.pair()?;
                let c2 = Point::new(self.num(3)?, self.num(2)?);
                (current.unwrap_or(Point::new(f64::NAN, f64::NAN)), c2, p)
            }
            _ => {
                let p = self.pair()?;
                (Point::new(self.num(3)?, self.num(2)?), p, p)
            }
        };
        self.start_path();
        self.path.builder.curve_to(c1, c2, p);
        self.path.current = Some(p);
        Ok(())
    }

    fn rect(&mut self) -> Result<(), Fail> {
        let x = self.num(3)?;
        let y = self.num(2)?;
        let w = self.num(1)?;
        let h = self.num(0)?;
        self.start_path();
        let p0 = Point::new(x, y);
        let builder = &mut self.path.builder;
        builder.move_to(p0);
        builder.line_to(Point::new(x + w, y));
        builder.line_to(Point::new(x + w, y + h));
        builder.line_to(Point::new(x, y + h));
        builder.close();
        self.path.current = Some(p0);
        self.path.subpath_start = Some(p0);
        Ok(())
    }

    fn close_path(&mut self) {
        let path = &mut self.path;
        if path.prefix && path.builder.verbs.is_empty() {
            // Cierra el trazado heredado: lo resuelve quien consume.
            path.leading_close = true;
            path.current = None;
            return;
        }
        if path.prefix || path.has_path {
            path.builder.close();
            path.current = path.subpath_start;
        }
    }

    /// Acaba el trazado sin pintarlo (`n`, o tras pintar).
    fn end_path(&mut self) {
        let path = &mut self.path;
        path.prefix = false;
        path.has_path = false;
        path.builder.verbs.clear();
        path.builder.points.clear();
        path.current = None;
        path.subpath_start = None;
    }

    fn paint(&mut self, fill: bool, stroke: bool, rule: FillRule) -> Result<(), Fail> {
        let (pid, to_node) = if self.path.prefix {
            let pid = self
                .scene
                .add_path_slice(&self.path.builder.verbs, &self.path.builder.points);
            self.path.prior_pid = Some(pid);
            let id = self.scene.add_matrix(Matrix::identity());
            self.holes.matrix = Some(id);
            (pid, id)
        } else if self.path.builder.verbs.is_empty() {
            self.end_path();
            return Ok(());
        } else {
            let pid = self
                .scene
                .add_path_slice(&self.path.builder.verbs, &self.path.builder.points);
            (pid, self.intern_matrix(self.path.ctm))
        };
        let state = self.scene_state();
        if fill {
            let paint = self.fill_paint()?;
            self.ops.push(Op::Fill {
                path: pid,
                to_node,
                rule,
                paint,
                state,
            });
        }
        if stroke {
            let paint = self.stroke_paint()?;
            let style = self.stroke_style()?;
            self.ops.push(Op::Stroke {
                path: pid,
                to_node,
                style,
                paint,
                state,
            });
        }
        self.end_path();
        Ok(())
    }

    pub(super) fn scene_state(&mut self) -> StateId {
        *self
            .scene_state
            .get_or_insert_with(|| self.scene.add_state(State::default()))
    }

    pub(super) fn intern_matrix(&mut self, m: Matrix) -> MatrixId {
        if let Some((last, id)) = self.last_matrix
            && last == m
        {
            return id;
        }
        let id = self.scene.add_matrix(m);
        self.last_matrix = Some((m, id));
        id
    }

    /// Pintura de relleno; si el bloque aún no fijó el color, el hueco.
    pub(super) fn fill_paint(&mut self) -> Result<PaintId, Fail> {
        if self.written & INH_FILL_COLOR == 0 {
            let id = match self.holes.fill {
                Some(id) => id,
                None => self.scene.add_paint(Paint::Rgb([0.0; 3])),
            };
            self.holes.fill = Some(id);
            return Ok(id);
        }
        let ColorValue::Rgb(rgb) = self.state.fill_color else {
            return Err(Fail::Unsupported);
        };
        Ok(intern_paint(&mut self.scene, &mut self.last_fill, rgb))
    }

    fn stroke_paint(&mut self) -> Result<PaintId, Fail> {
        if self.written & INH_STROKE_COLOR == 0 {
            let id = match self.holes.stroke {
                Some(id) => id,
                None => self.scene.add_paint(Paint::Rgb([0.0; 3])),
            };
            self.holes.stroke = Some(id);
            return Ok(id);
        }
        let ColorValue::Rgb(rgb) = self.state.stroke_color else {
            return Err(Fail::Unsupported);
        };
        Ok(intern_paint(&mut self.scene, &mut self.last_stroke, rgb))
    }

    fn stroke_style(&mut self) -> Result<StrokeId, Fail> {
        let known = self.written & STROKE_INH_MASK;
        if known == 0 {
            let id = match self.holes.style {
                Some(id) => id,
                None => self.scene.add_stroke(self.state.stroke_style()),
            };
            self.holes.style = Some(id);
            return Ok(id);
        }
        if known != STROKE_INH_MASK {
            return Err(Fail::NotReady);
        }
        let style = self.state.stroke_style();
        if let Some(id) = self.last_style
            && self.scene.strokes[id.index()] == style
        {
            return Ok(id);
        }
        let id = self.scene.add_stroke(style);
        self.last_style = Some(id);
        Ok(id)
    }
}

fn intern_paint(
    scene: &mut Scene,
    last: &mut Option<([f32; 3], PaintId)>,
    rgb: [f32; 3],
) -> PaintId {
    if let Some((color, id)) = *last
        && color == rgb
    {
        return id;
    }
    let id = scene.add_paint(Paint::Rgb(rgb));
    *last = Some((rgb, id));
    id
}

/// Campos del estado de texto que lee un operador que muestra cadenas.
pub(super) const SHOW_BITS: u32 = INH_CHAR_SPACING
    | INH_WORD_SPACING
    | INH_HORIZONTAL_SCALE
    | INH_RISE
    | INH_RENDER_MODE
    | INH_TEXT_MATRIX
    | INH_FONT
    | INH_FONT_SIZE;

/// Campos que lee el paso a la línea siguiente.
pub(super) const NEXT_LINE_BITS: u32 = INH_LEADING | INH_TEXT_LINE_MATRIX;
