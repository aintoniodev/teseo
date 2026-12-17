//! Intérprete de operadores de contenido PDF a operaciones de `Scene`.

use crate::content::builder::{Builder, PatternInfo};
use crate::content::lexer::{Lexer, StringKind, TokenKind, decode_name, decode_string};
use crate::content::operands::{ArrayItem, Operand, OperandStack, parse_array, skip_dict};
use crate::content::resources::{ExtGStateDef, PaintType, ResourceScopeId};
use crate::content::state::{
    ColorSpace, ColorValue, DeviceSpace, GraphicsState, PatternColor, clamp_unit, parse_line_cap,
    parse_line_join,
};
use crate::content::text;
use crate::error::Error;
use crate::font;
use crate::geom::{Matrix, Point};
use crate::scene::{
    Blend, FillRule, GlyphId, GlyphRun, Op, Paint, PathBuilder, RunGlyph, ShadingId, State, Tiling,
};
use std::sync::Arc;

struct PathState {
    builder: PathBuilder,
    has_path: bool,
    path_ctm: Matrix,
    current: Option<Point>,
    subpath_start: Option<Point>,
    pending_nonzero: bool,
    pending_evenodd: bool,
}

impl PathState {
    fn new() -> Self {
        Self {
            builder: PathBuilder::new(),
            has_path: false,
            path_ctm: Matrix::identity(),
            current: None,
            subpath_start: None,
            pending_nonzero: false,
            pending_evenodd: false,
        }
    }

    fn ensure_started(&mut self, ctm: Matrix) {
        if !self.has_path {
            self.has_path = true;
            self.path_ctm = ctm;
            self.builder = PathBuilder::new();
            self.current = None;
            self.subpath_start = None;
            self.pending_nonzero = false;
            self.pending_evenodd = false;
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
    fn new(exec: &Exec<'_>) -> Self {
        Self {
            origin_text_matrix: exec.state.text_matrix,
            font_size: exec.state.font_size,
            hscale: exec.state.horizontal_scale / 100.0,
            rise: exec.state.rise,
            ctm: exec.state.ctm,
            local_x: 0.0,
            glyphs: Vec::new(),
        }
    }

    fn push_glyph(&mut self, glyph: GlyphId) {
        let scale_x = self.font_size * self.hscale;
        let x = if scale_x == 0.0 {
            0.0
        } else {
            self.local_x / scale_x
        };
        self.glyphs.push(RunGlyph { glyph, x: x as f32 });
    }

    fn to_node(&self) -> Matrix {
        Matrix::scale(self.font_size * self.hscale, self.font_size)
            .then(Matrix::translate(0.0, self.rise))
            .then(self.origin_text_matrix)
            .then(self.ctm)
    }
}

pub struct Exec<'a> {
    scope: ResourceScopeId,
    depth: usize,
    state: GraphicsState,
    saved: Vec<GraphicsState>,
    ops: Vec<Op>,
    operands: OperandStack<'a>,
    arena: Vec<ArrayItem<'a>>,
    path: PathState,
    bx_depth: u32,
}

enum ResolvedPaint {
    Paint(Paint),
    Shading { shading: ShadingId, to_node: Matrix },
}

#[derive(Clone, Copy)]
enum PaintMode {
    Fill,
    Stroke,
    Both,
}

impl<'d> Builder<'d> {
    pub fn execute_content(
        &mut self,
        chunks: &[Arc<[u8]>],
        scope: ResourceScopeId,
        initial: GraphicsState,
        depth: usize,
    ) -> Result<Vec<Op>, Error> {
        let mut exec = Exec {
            scope,
            depth,
            state: initial,
            saved: Vec::new(),
            ops: Vec::new(),
            operands: OperandStack::new(),
            arena: Vec::new(),
            path: PathState::new(),
            bx_depth: 0,
        };
        let mut lex = Lexer::new(chunks);
        while let Some(tok) = lex.next()? {
            match tok.kind {
                TokenKind::Number(v) => exec.operands.push(Operand::Number(v)),
                TokenKind::Name(n) => exec.operands.push(Operand::Name(n)),
                TokenKind::Literal(s) => exec.operands.push(Operand::Str(s, StringKind::Literal)),
                TokenKind::Hex(s) => exec.operands.push(Operand::Str(s, StringKind::Hex)),
                TokenKind::ArrayStart => {
                    let (start, len) = parse_array(&mut lex, &mut exec.arena, tok.offset)?;
                    exec.operands.push(Operand::Array {
                        start: start as u32,
                        len: len as u32,
                    });
                }
                TokenKind::DictStart => {
                    skip_dict(&mut lex)?;
                    exec.operands.push(Operand::Dict);
                }
                TokenKind::ArrayEnd => {
                    return Err(Error::Syntax {
                        offset: tok.offset,
                        what: "cierre de array inesperado",
                    });
                }
                TokenKind::DictEnd => {
                    return Err(Error::Syntax {
                        offset: tok.offset,
                        what: "cierre de diccionario inesperado",
                    });
                }
                TokenKind::Keyword(word) => match word {
                    b"true" | b"false" => exec.operands.push(Operand::Bool),
                    b"null" => exec.operands.push(Operand::Null),
                    _ => {
                        self.handle_operator(&mut exec, word, tok.offset)?;
                        exec.operands.reset();
                        exec.arena.clear();
                    }
                },
            }
        }
        Ok(exec.ops)
    }

    fn handle_operator(
        &mut self,
        exec: &mut Exec<'_>,
        word: &[u8],
        _offset: u64,
    ) -> Result<(), Error> {
        if word == b"BI" {
            return Err(Error::Unsupported("BI".into()));
        }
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
            b"q" => {
                exec.saved.push(exec.state.clone());
            }
            b"Q" => {
                if let Some(saved) = exec.saved.pop() {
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
            }
            b"w" => {
                exec.operands.require(1, "w")?;
                exec.state.line_width = exec.operands.number(0, "w")?;
            }
            b"J" => {
                exec.operands.require(1, "J")?;
                let n = exec.operands.integer(0, "J")?;
                exec.state.line_cap = parse_line_cap(n)?;
            }
            b"j" => {
                exec.operands.require(1, "j")?;
                let n = exec.operands.integer(0, "j")?;
                exec.state.line_join = parse_line_join(n)?;
            }
            b"M" => {
                exec.operands.require(1, "M")?;
                exec.state.miter_limit = exec.operands.number(0, "M")?;
            }
            b"d" => {
                exec.operands.require(2, "d")?;
                let (start, len) = exec.operands.array(1, "d")?;
                let phase = exec.operands.number(0, "d")?;
                let mut dash = Vec::with_capacity(len);
                for item in &exec.arena[start..start + len] {
                    match item {
                        ArrayItem::Number(v) => dash.push(*v),
                        _ => return Err(Error::Invalid("d espera números en el array".into())),
                    }
                }
                exec.state.dash = dash;
                exec.state.dash_phase = phase;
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
                exec.operands.require(1, "gs")?;
                let raw = exec.operands.name(0, "gs")?;
                let name = decode_name(raw)?;
                let def = self.get_extgstate(exec.scope, name.as_ref())?;
                self.apply_extgstate(exec, &def)?;
            }
            b"cs" | b"CS" => {
                let fill = word == b"cs";
                let name = word_name(word);
                let space = self.color_space_operand(exec, name)?;
                if fill {
                    exec.state.fill_space = space;
                    exec.state.fill_color = match space.initial_rgb() {
                        Some(rgb) => ColorValue::Rgb(rgb),
                        None => ColorValue::UnsetPattern,
                    };
                } else {
                    exec.state.stroke_space = space;
                    exec.state.stroke_color = match space.initial_rgb() {
                        Some(rgb) => ColorValue::Rgb(rgb),
                        None => ColorValue::UnsetPattern,
                    };
                }
            }
            b"g" | b"G" => {
                let name = word_name(word);
                exec.operands.require(1, name)?;
                let g = clamp_unit(exec.operands.number(0, name)?);
                let rgb = [g, g, g];
                if word == b"g" {
                    exec.state.fill_space = ColorSpace::Device(DeviceSpace::Gray);
                    exec.state.fill_color = ColorValue::Rgb(rgb);
                } else {
                    exec.state.stroke_space = ColorSpace::Device(DeviceSpace::Gray);
                    exec.state.stroke_color = ColorValue::Rgb(rgb);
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
                } else {
                    exec.state.stroke_space = ColorSpace::Device(DeviceSpace::Rgb);
                    exec.state.stroke_color = ColorValue::Rgb(rgb);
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
                } else {
                    exec.state.stroke_space = ColorSpace::Device(DeviceSpace::Cmyk);
                    exec.state.stroke_color = ColorValue::Rgb(rgb);
                }
            }
            b"sc" | b"SC" | b"scn" | b"SCN" => {
                let fill = word == b"sc" || word == b"scn";
                self.set_color_operand(exec, fill, word_name(word))?;
            }
            b"BT" => {
                exec.state.text_matrix = Matrix::identity();
                exec.state.text_line_matrix = Matrix::identity();
            }
            b"ET" => {}
            b"Tc" => {
                exec.operands.require(1, "Tc")?;
                exec.state.char_spacing = exec.operands.number(0, "Tc")?;
            }
            b"Tw" => {
                exec.operands.require(1, "Tw")?;
                exec.state.word_spacing = exec.operands.number(0, "Tw")?;
            }
            b"Tz" => {
                exec.operands.require(1, "Tz")?;
                exec.state.horizontal_scale = exec.operands.number(0, "Tz")?;
            }
            b"TL" => {
                exec.operands.require(1, "TL")?;
                exec.state.leading = exec.operands.number(0, "TL")?;
            }
            b"Tf" => {
                exec.operands.require(2, "Tf")?;
                let raw = exec.operands.name(1, "Tf")?;
                let name = decode_name(raw)?;
                let size = exec.operands.number(0, "Tf")?;
                let font = self.get_font(exec.scope, name.as_ref())?;
                exec.state.font = Some(font);
                exec.state.font_size = size;
            }
            b"Tr" => {
                exec.operands.require(1, "Tr")?;
                let mode = exec.operands.integer(0, "Tr")?;
                if mode != 0 && mode != 3 {
                    return Err(Error::Unsupported(format!("Tr {mode}")));
                }
                exec.state.render_mode = mode;
            }
            b"Ts" => {
                exec.operands.require(1, "Ts")?;
                exec.state.rise = exec.operands.number(0, "Ts")?;
            }
            b"Td" => {
                exec.operands.require(2, "Td")?;
                let tx = exec.operands.number(1, "Td")?;
                let ty = exec.operands.number(0, "Td")?;
                let tlm = Matrix::translate(tx, ty).then(exec.state.text_line_matrix);
                exec.state.text_line_matrix = tlm;
                exec.state.text_matrix = tlm;
            }
            b"TD" => {
                exec.operands.require(2, "TD")?;
                let tx = exec.operands.number(1, "TD")?;
                let ty = exec.operands.number(0, "TD")?;
                let tlm = Matrix::translate(tx, ty).then(exec.state.text_line_matrix);
                exec.state.text_line_matrix = tlm;
                exec.state.text_matrix = tlm;
                exec.state.leading = -ty;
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
            }
            b"T*" => self.next_text_line(exec),
            b"Tj" => {
                exec.operands.require(1, "Tj")?;
                let (raw, kind) = exec.operands.string(0, "Tj")?;
                let mut run = RunBuilder::new(exec);
                self.show_string(exec, raw, kind, &mut run)?;
                self.finish_text_run(exec, run)?;
            }
            b"TJ" => {
                exec.operands.require(1, "TJ")?;
                let (start, len) = exec.operands.array(0, "TJ")?;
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
                            ArrayItem::Number(n) => {
                                let hscale = exec.state.horizontal_scale / 100.0;
                                let tx = (-n / 1000.0) * exec.state.font_size * hscale;
                                exec.state.text_matrix =
                                    Matrix::translate(tx, 0.0).then(exec.state.text_matrix);
                                run.local_x += tx;
                            }
                            _ => {
                                return Err(Error::Invalid("TJ espera cadenas y números".into()));
                            }
                        }
                    }
                    pos += take;
                }
                self.finish_text_run(exec, run)?;
            }
            b"'" => {
                exec.operands.require(1, "'")?;
                let (raw, kind) = exec.operands.string(0, "'")?;
                self.next_text_line(exec);
                let mut run = RunBuilder::new(exec);
                self.show_string(exec, raw, kind, &mut run)?;
                self.finish_text_run(exec, run)?;
            }
            b"\"" => {
                exec.operands.require(3, "\"")?;
                let aw = exec.operands.number(2, "\"")?;
                let ac = exec.operands.number(1, "\"")?;
                let (raw, kind) = exec.operands.string(0, "\"")?;
                exec.state.word_spacing = aw;
                exec.state.char_spacing = ac;
                self.next_text_line(exec);
                let mut run = RunBuilder::new(exec);
                self.show_string(exec, raw, kind, &mut run)?;
                self.finish_text_run(exec, run)?;
            }
            b"sh" => {
                exec.operands.require(1, "sh")?;
                let raw = exec.operands.name(0, "sh")?;
                let name = decode_name(raw)?;
                let shading = self.get_shading(exec.scope, name.as_ref())?;
                let state = self.intern_state(exec.state.scene_state());
                let to_node = self.intern_matrix(exec.state.ctm);
                exec.ops.push(Op::Shade {
                    shading,
                    to_node,
                    state,
                });
            }
            b"Do" => {
                exec.operands.require(1, "Do")?;
                let raw = exec.operands.name(0, "Do")?;
                let name = decode_name(raw)?;
                self.do_xobject(exec, name.as_ref())?;
            }
            b"m" => {
                exec.operands.require(2, "m")?;
                let x = exec.operands.number(1, "m")?;
                let y = exec.operands.number(0, "m")?;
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
                exec.path.ensure_started(exec.state.ctm);
                exec.path.builder.cubic_to(c1, c2, p);
                exec.path.current = Some(p);
            }
            b"v" => {
                exec.operands.require(4, "v")?;
                let c2 = Point::new(exec.operands.number(3, "v")?, exec.operands.number(2, "v")?);
                let p = Point::new(exec.operands.number(1, "v")?, exec.operands.number(0, "v")?);
                let Some(cur) = exec.path.current else {
                    return Err(Error::Invalid("v sin punto actual".into()));
                };
                exec.path.ensure_started(exec.state.ctm);
                exec.path.builder.cubic_to(cur, c2, p);
                exec.path.current = Some(p);
            }
            b"y" => {
                exec.operands.require(4, "y")?;
                let c1 = Point::new(exec.operands.number(3, "y")?, exec.operands.number(2, "y")?);
                let p = Point::new(exec.operands.number(1, "y")?, exec.operands.number(0, "y")?);
                if exec.path.current.is_none() {
                    return Err(Error::Invalid("y sin punto actual".into()));
                }
                exec.path.ensure_started(exec.state.ctm);
                exec.path.builder.cubic_to(c1, p, p);
                exec.path.current = Some(p);
            }
            b"h" => {
                if exec.path.has_path {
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
            b"W" => exec.path.pending_nonzero = true,
            b"W*" => exec.path.pending_evenodd = true,
            b"S" => self.finish_paint(exec, PaintMode::Stroke, FillRule::NonZero)?,
            b"s" => {
                self.close_current_path(exec);
                self.finish_paint(exec, PaintMode::Stroke, FillRule::NonZero)?;
            }
            b"f" | b"F" => self.finish_paint(exec, PaintMode::Fill, FillRule::NonZero)?,
            b"f*" => self.finish_paint(exec, PaintMode::Fill, FillRule::EvenOdd)?,
            b"B" => self.finish_paint(exec, PaintMode::Both, FillRule::NonZero)?,
            b"B*" => self.finish_paint(exec, PaintMode::Both, FillRule::EvenOdd)?,
            b"b" => {
                self.close_current_path(exec);
                self.finish_paint(exec, PaintMode::Both, FillRule::NonZero)?;
            }
            b"b*" => {
                self.close_current_path(exec);
                self.finish_paint(exec, PaintMode::Both, FillRule::EvenOdd)?;
            }
            b"n" => self.finish_no_paint(exec)?,
            b"BMC" | b"MP" => {
                let name = word_name(word);
                exec.operands.require(1, name)?;
                let _ = exec.operands.name(0, name)?;
            }
            b"BDC" | b"DP" => {
                let name = word_name(word);
                exec.operands.require(2, name)?;
                let _ = exec.operands.name(1, name)?;
                match exec.operands.back(0)? {
                    Operand::Name(_) | Operand::Dict => {}
                    _ => {
                        return Err(Error::Invalid(format!(
                            "el operador {name} espera nombre o diccionario"
                        )));
                    }
                }
            }
            b"EMC" => {}
            _ => {
                return Err(Error::Unsupported(format!(
                    "operador {}",
                    String::from_utf8_lossy(word)
                )));
            }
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

    fn set_color_operand(
        &mut self,
        exec: &mut Exec<'_>,
        fill: bool,
        name: &str,
    ) -> Result<(), Error> {
        exec.operands.require(1, name)?;
        let space = if fill {
            exec.state.fill_space
        } else {
            exec.state.stroke_space
        };
        let color = match space {
            ColorSpace::Device(dev) => {
                let n = dev.components();
                exec.operands.require(n, name)?;
                let mut comps = [0.0f32; 4];
                for i in 0..n {
                    comps[n - 1 - i] = clamp_unit(exec.operands.number(i, name)?);
                }
                ColorValue::Rgb(dev.to_rgb(&comps[..n]))
            }
            ColorSpace::Pattern(base) => {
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
                let color = if is_uncolored {
                    let inferred;
                    let base = match base {
                        Some(space) => space,
                        None => {
                            let count = exec.operands.len().saturating_sub(1);
                            inferred = match count {
                                1 => DeviceSpace::Gray,
                                3 => DeviceSpace::Rgb,
                                4 => DeviceSpace::Cmyk,
                                _ => {
                                    return Err(Error::Invalid(
                                        "patrón sin coloración sin espacio base".into(),
                                    ));
                                }
                            };
                            inferred
                        }
                    };
                    let n = base.components();
                    exec.operands.require(n + 1, name)?;
                    let mut comps = [0.0f32; 4];
                    for i in 0..n {
                        comps[n - 1 - i] = clamp_unit(exec.operands.number(i + 1, name)?);
                    }
                    Some(PatternColor {
                        rgb: base.to_rgb(&comps[..n]),
                        space: base,
                    })
                } else {
                    None
                };
                ColorValue::Pattern { def, color }
            }
        };
        if fill {
            exec.state.fill_color = color;
        } else {
            exec.state.stroke_color = color;
        }
        Ok(())
    }

    fn apply_extgstate(&mut self, exec: &mut Exec<'_>, def: &ExtGStateDef) -> Result<(), Error> {
        if def.ais_true {
            return Err(Error::Unsupported("AIS".into()));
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
            exec.state.dash = dash.clone();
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
        if let Some((reference, size)) = &def.font {
            let font = self.get_font_ref(*reference)?;
            exec.state.font = Some(font);
            exec.state.font_size = *size;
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
        let font_id = exec
            .state
            .font
            .ok_or_else(|| Error::Invalid("texto sin fuente seleccionada".into()))?;
        let font_size = exec.state.font_size;
        let hscale = exec.state.horizontal_scale / 100.0;
        for &code in bytes {
            let glyph = font::glyph_for_code(code);
            let width = {
                let def = self.font_def(font_id);
                text::width_units(def, code, glyph)
            };
            if exec.state.render_mode == 0 && text::code_has_outline(code) {
                run.push_glyph(glyph);
            }
            let word_spacing = if code == 32 {
                exec.state.word_spacing
            } else {
                0.0
            };
            let tx = (width / 1000.0 * font_size + exec.state.char_spacing + word_spacing) * hscale;
            exec.state.text_matrix = Matrix::translate(tx, 0.0).then(exec.state.text_matrix);
            run.local_x += tx;
        }
        Ok(())
    }

    fn finish_text_run(&mut self, exec: &mut Exec<'_>, run: RunBuilder) -> Result<(), Error> {
        if run.glyphs.is_empty() {
            return Ok(());
        }
        let paint = match self.resolve_paint(exec.state.fill_color, exec.depth)? {
            ResolvedPaint::Paint(p) => p,
            ResolvedPaint::Shading { .. } => {
                return Err(Error::Unsupported("patrón de sombreado con texto".into()));
            }
        };
        let paint = self.intern_paint(paint);
        let state = self.intern_state(exec.state.scene_state());
        let start = self.scene.glyphs.len() as u32;
        self.scene.glyphs.extend_from_slice(&run.glyphs);
        let end = self.scene.glyphs.len() as u32;
        let run_id = self.scene.add_run(GlyphRun {
            to_node: run.to_node(),
            paint,
            glyphs: start..end,
        });
        exec.ops.push(Op::Glyphs { run: run_id, state });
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
            b"Image" => {
                let reference = reference
                    .ok_or_else(|| Error::Invalid("Image sin referencia indirecta".into()))?;
                let image = self.get_image_id(reference)?;
                let state = self.intern_state(exec.state.scene_state());
                let to_node = self.intern_matrix(exec.state.ctm);
                exec.ops.push(Op::Image {
                    image,
                    to_node,
                    state,
                });
            }
            other => {
                return Err(Error::Unsupported(format!(
                    "XObject /Subtype /{}",
                    String::from_utf8_lossy(other)
                )));
            }
        }
        Ok(())
    }

    fn resolve_paint(&mut self, color: ColorValue, depth: usize) -> Result<ResolvedPaint, Error> {
        match color {
            ColorValue::Rgb(rgb) => Ok(ResolvedPaint::Paint(Paint::Rgb(rgb))),
            ColorValue::UnsetPattern => {
                Err(Error::Invalid("color de patrón sin seleccionar".into()))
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
                PatternInfo::Shading { shading, matrix } => Ok(ResolvedPaint::Shading {
                    shading,
                    to_node: matrix,
                }),
            },
        }
    }

    fn close_current_path(&self, exec: &mut Exec<'_>) {
        if exec.path.has_path {
            exec.path.builder.close();
            if let Some(start) = exec.path.subpath_start {
                exec.path.current = Some(start);
            }
        }
    }

    fn finish_paint(
        &mut self,
        exec: &mut Exec<'_>,
        mode: PaintMode,
        rule: FillRule,
    ) -> Result<(), Error> {
        let path = std::mem::replace(&mut exec.path, PathState::new());
        let mut builder = path.builder;
        let data = std::mem::take(&mut builder).finish();
        let nonempty = !data.is_empty();
        let need_path = nonempty || path.pending_nonzero || path.pending_evenodd;
        let path_id = if need_path {
            Some(self.scene.add_path(data))
        } else {
            None
        };
        if nonempty {
            match mode {
                PaintMode::Fill => {
                    let resolved = self.resolve_paint(exec.state.fill_color, exec.depth)?;
                    let path_id = path_id.expect("ruta con contenido");
                    match resolved {
                        ResolvedPaint::Paint(paint) => {
                            let state = self.intern_state(exec.state.scene_state());
                            let paint = self.intern_paint(paint);
                            let to_node = self.intern_matrix(path.path_ctm);
                            exec.ops.push(Op::Fill {
                                path: path_id,
                                to_node,
                                rule,
                                paint,
                                state,
                            });
                        }
                        ResolvedPaint::Shading { shading, to_node } => {
                            let clip =
                                self.intern_clip(exec.state.clip, path_id, path.path_ctm, rule);
                            let mut temp = exec.state.scene_state();
                            temp.clip = Some(clip);
                            let state = self.intern_state(temp);
                            let to_node = self.intern_matrix(to_node);
                            exec.ops.push(Op::Shade {
                                shading,
                                to_node,
                                state,
                            });
                        }
                    }
                }
                PaintMode::Stroke => {
                    let paint = match self.resolve_paint(exec.state.stroke_color, exec.depth)? {
                        ResolvedPaint::Paint(p) => p,
                        ResolvedPaint::Shading { .. } => {
                            return Err(Error::Unsupported("patrón de sombreado con trazo".into()));
                        }
                    };
                    let style = self.intern_stroke(exec.state.stroke_style());
                    let state = self.intern_state(exec.state.scene_state());
                    let paint = self.intern_paint(paint);
                    let to_node = self.intern_matrix(path.path_ctm);
                    exec.ops.push(Op::Stroke {
                        path: path_id.expect("ruta con contenido"),
                        to_node,
                        style,
                        paint,
                        state,
                    });
                }
                PaintMode::Both => {
                    if exec.state.fill_alpha != 1.0
                        || exec.state.stroke_alpha != 1.0
                        || exec.state.blend != Blend::Normal
                        || exec.state.soft_mask.is_some()
                    {
                        return Err(Error::Unsupported(
                            "B/b con transparencia: ISO 32000 11.7.4.4 forma un grupo knockout"
                                .into(),
                        ));
                    }
                    let fill_paint = match self.resolve_paint(exec.state.fill_color, exec.depth)? {
                        ResolvedPaint::Paint(p) => p,
                        ResolvedPaint::Shading { .. } => {
                            return Err(Error::Unsupported("patrón de sombreado con trazo".into()));
                        }
                    };
                    let stroke_paint = match self
                        .resolve_paint(exec.state.stroke_color, exec.depth)?
                    {
                        ResolvedPaint::Paint(p) => p,
                        ResolvedPaint::Shading { .. } => {
                            return Err(Error::Unsupported("patrón de sombreado con trazo".into()));
                        }
                    };
                    let path_id = path_id.expect("ruta con contenido");
                    let style = self.intern_stroke(exec.state.stroke_style());
                    let state = self.intern_state(exec.state.scene_state());
                    let fill_paint = self.intern_paint(fill_paint);
                    let stroke_paint = self.intern_paint(stroke_paint);
                    let to_node = self.intern_matrix(path.path_ctm);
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
                }
            }
        }
        if (path.pending_nonzero || path.pending_evenodd)
            && let Some(id) = path_id
        {
            if path.pending_nonzero {
                let clip = self.intern_clip(exec.state.clip, id, path.path_ctm, FillRule::NonZero);
                exec.state.clip = Some(clip);
            }
            if path.pending_evenodd {
                let clip = self.intern_clip(exec.state.clip, id, path.path_ctm, FillRule::EvenOdd);
                exec.state.clip = Some(clip);
            }
        }
        Ok(())
    }

    fn finish_no_paint(&mut self, exec: &mut Exec<'_>) -> Result<(), Error> {
        let path = std::mem::replace(&mut exec.path, PathState::new());
        let mut builder = path.builder;
        let data = std::mem::take(&mut builder).finish();
        let need_path = !data.is_empty() || path.pending_nonzero || path.pending_evenodd;
        let path_id = if need_path {
            Some(self.scene.add_path(data))
        } else {
            None
        };
        if (path.pending_nonzero || path.pending_evenodd)
            && let Some(id) = path_id
        {
            if path.pending_nonzero {
                let clip = self.intern_clip(exec.state.clip, id, path.path_ctm, FillRule::NonZero);
                exec.state.clip = Some(clip);
            }
            if path.pending_evenodd {
                let clip = self.intern_clip(exec.state.clip, id, path.path_ctm, FillRule::EvenOdd);
                exec.state.clip = Some(clip);
            }
        }
        Ok(())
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

fn is_known_operator(word: &[u8]) -> bool {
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
