//! Operadores de texto del intérprete directo. Calculan la matriz de cada
//! serie y la posición de cada glifo con las mismas operaciones que el
//! intérprete general, para que el dibujo salga idéntico.

use super::exec::{Exec, Fail, Item, NEXT_LINE_BITS, Opd, SHOW_BITS};
use crate::content::interp::{
    INH_CHAR_SPACING, INH_FONT, INH_FONT_SIZE, INH_HORIZONTAL_SCALE, INH_LEADING, INH_RENDER_MODE,
    INH_RISE, INH_TEXT_LINE_MATRIX, INH_TEXT_MATRIX, INH_WORD_SPACING,
};
use crate::content::lexer::{StringKind, decode_name, decode_string};
use crate::geom::Matrix;
use crate::scene::{GlyphId, GlyphRun, Op, RunGlyph};

/// Serie de glifos en curso dentro de un operador de texto.
struct Run {
    origin: Matrix,
    font_size: f64,
    hscale: f64,
    rise: f64,
    ctm: Matrix,
    local_x: f64,
    glyphs: Vec<RunGlyph>,
}

impl Run {
    fn to_node(&self) -> Matrix {
        Matrix::scale(self.font_size * self.hscale, self.font_size)
            .then(Matrix::translate(0.0, self.rise))
            .then(self.origin)
            .then(self.ctm)
    }
}

impl<'a> Exec<'a, '_, '_> {
    pub(super) fn text_operator(&mut self, word: &[u8]) -> Result<(), Fail> {
        match word {
            b"BT" => {
                self.state.text_matrix = Matrix::identity();
                self.state.text_line_matrix = Matrix::identity();
                self.wrote(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
            }
            b"ET" => {}
            b"Tf" => self.set_font()?,
            b"Td" | b"TD" => {
                self.read(INH_TEXT_LINE_MATRIX);
                let tx = self.num(1)?;
                let ty = self.num(0)?;
                let tlm = Matrix::translate(tx, ty).then(self.state.text_line_matrix);
                self.state.text_line_matrix = tlm;
                self.state.text_matrix = tlm;
                self.wrote(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
                if word == b"TD" {
                    self.state.leading = -ty;
                    self.wrote(INH_LEADING);
                }
            }
            b"Tm" => {
                let m = self.matrix6()?;
                self.state.text_matrix = m;
                self.state.text_line_matrix = m;
                self.wrote(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
            }
            b"T*" => self.next_line(),
            b"Tj" => {
                let (raw, kind) = self.string(0)?;
                self.show_one(raw, kind)?;
            }
            b"TJ" => self.show_array()?,
            b"'" => {
                let (raw, kind) = self.string(0)?;
                self.next_line();
                self.show_one(raw, kind)?;
            }
            b"\"" => {
                let aw = self.num(2)?;
                let ac = self.num(1)?;
                let (raw, kind) = self.string(0)?;
                self.state.word_spacing = aw;
                self.state.char_spacing = ac;
                self.wrote(INH_WORD_SPACING | INH_CHAR_SPACING);
                self.next_line();
                self.show_one(raw, kind)?;
            }
            _ => return self.text_param(word),
        }
        Ok(())
    }

    fn text_param(&mut self, word: &[u8]) -> Result<(), Fail> {
        match word {
            b"Tc" => {
                self.state.char_spacing = self.num(0)?;
                self.wrote(INH_CHAR_SPACING);
            }
            b"Tw" => {
                self.state.word_spacing = self.num(0)?;
                self.wrote(INH_WORD_SPACING);
            }
            b"Tz" => {
                self.state.horizontal_scale = self.num(0)?;
                self.wrote(INH_HORIZONTAL_SCALE);
            }
            b"TL" => {
                self.state.leading = self.num(0)?;
                self.wrote(INH_LEADING);
            }
            b"Ts" => {
                self.state.rise = self.num(0)?;
                self.wrote(INH_RISE);
            }
            b"Tr" => {
                let mode = self.integer(0)?;
                if mode != 0 && mode != 3 {
                    return Err(Fail::Unsupported);
                }
                self.state.render_mode = mode;
                self.wrote(INH_RENDER_MODE);
            }
            _ => return Err(Fail::Unsupported),
        }
        Ok(())
    }

    fn set_font(&mut self) -> Result<(), Fail> {
        let raw = self.name(1)?;
        let size = self.num(0)?;
        let cached = matches!(&self.font, Some((name, _)) if name.as_slice() == raw);
        if !cached {
            let name = decode_name(raw).map_err(|_| Fail::Unsupported)?;
            let entry = self.res.font(name.as_ref())?;
            self.font = Some((raw.to_vec(), entry));
        }
        let id = self.font.as_ref().map(|(_, entry)| entry.id);
        self.state.font = id;
        self.state.font_size = size;
        self.wrote(INH_FONT | INH_FONT_SIZE);
        Ok(())
    }

    fn next_line(&mut self) {
        self.read(NEXT_LINE_BITS);
        let tlm = Matrix::translate(0.0, -self.state.leading).then(self.state.text_line_matrix);
        self.state.text_line_matrix = tlm;
        self.state.text_matrix = tlm;
        self.wrote(INH_TEXT_MATRIX | INH_TEXT_LINE_MATRIX);
    }

    fn string(&self, back: usize) -> Result<(&'a [u8], StringKind), Fail> {
        let len = self.operands.len();
        match self.operands.get(len.wrapping_sub(1 + back)) {
            Some(&Opd::Str(raw, kind)) => Ok((raw, kind)),
            _ => Err(Fail::Unsupported),
        }
    }

    fn begin_run(&mut self) -> Result<Run, Fail> {
        self.read(SHOW_BITS);
        if self.state.font.is_none() {
            return Err(if self.written & INH_FONT == 0 {
                Fail::NotReady
            } else {
                Fail::Unsupported
            });
        }
        let id = self.state.font.ok_or(Fail::Unsupported)?;
        if self.font.as_ref().map(|(_, entry)| entry.id) != Some(id) {
            // `Q` pudo devolver otra fuente que la del último `Tf`.
            let entry = self.res.font_by_id(id)?;
            self.font = Some((Vec::new(), entry));
        }
        let ctm = self.read_ctm();
        Ok(Run {
            origin: self.state.text_matrix,
            font_size: self.state.font_size,
            hscale: self.state.horizontal_scale / 100.0,
            rise: self.state.rise,
            ctm,
            local_x: 0.0,
            glyphs: std::mem::take(&mut self.run_glyphs),
        })
    }

    fn show_one(&mut self, raw: &'a [u8], kind: StringKind) -> Result<(), Fail> {
        let mut run = self.begin_run()?;
        self.show_string(raw, kind, &mut run);
        self.finish_run(run)
    }

    fn show_array(&mut self) -> Result<(), Fail> {
        let len = self.operands.len();
        let Some(&Opd::Array(start, count)) = self.operands.get(len.wrapping_sub(1)) else {
            return Err(Fail::Unsupported);
        };
        let mut run = self.begin_run()?;
        for index in start as usize..(start + count) as usize {
            match self.arena[index] {
                Item::Str(raw, kind) => self.show_string(raw, kind, &mut run),
                Item::Num(n) => {
                    let hscale = self.state.horizontal_scale / 100.0;
                    let tx = (-n / 1000.0) * self.state.font_size * hscale;
                    let m = self.state.text_matrix;
                    self.state.text_matrix =
                        Matrix::new(m.a, m.b, m.c, m.d, tx * m.a + m.e, tx * m.b + m.f);
                    run.local_x += tx;
                }
            }
        }
        self.finish_run(run)
    }

    fn show_string(&mut self, raw: &[u8], kind: StringKind, run: &mut Run) {
        if kind == StringKind::Literal
            && !raw.contains(&b'\\')
            && !raw.contains(&b'\r')
            && !raw.contains(&b'\n')
        {
            self.show_bytes(raw, run);
            return;
        }
        let mut decoded = std::mem::take(&mut self.decoded);
        decode_string(raw, kind, &mut decoded);
        self.show_bytes(&decoded, run);
        self.decoded = decoded;
    }

    /// Avanza por los códigos de la cadena como `Builder::show_bytes`.
    fn show_bytes(&mut self, bytes: &[u8], run: &mut Run) {
        let Some((_, entry)) = self.font.as_ref() else {
            return;
        };
        if entry.codes.is_some() {
            // La fuente sale un momento del estado para no copiar su tabla.
            let font = self.font.take();
            if let Some(codes) = font.as_ref().and_then(|(_, e)| e.codes.as_deref()) {
                self.show_codes(codes, bytes, run);
            }
            self.font = font;
            return;
        }
        let font_size = self.state.font_size;
        let hscale = self.state.horizontal_scale / 100.0;
        let char_spacing = self.state.char_spacing;
        let word_spacing = self.state.word_spacing;
        let render_text = self.state.render_mode == 0;
        let tables = crate::content::text::code_tables(entry.standard_encoding);
        let (outline, glyph_codes) = (&tables.outline, &tables.glyphs);
        let advances = &tables.advances;
        let scale_x = font_size * hscale;
        let mut m = self.state.text_matrix;
        let mut local_x = run.local_x;
        for &code in bytes {
            let width = match &entry.widths {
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
            if render_text && outline[code as usize] {
                let x = if scale_x == 0.0 {
                    0.0
                } else {
                    local_x / scale_x
                };
                let glyph = GlyphId(glyph_codes[code as usize]);
                run.glyphs.push(RunGlyph { glyph, x: x as f32 });
            }
            let spacing = if code == 32 { word_spacing } else { 0.0 };
            let tx = (width / 1000.0 * font_size + char_spacing + spacing) * hscale;
            m = Matrix::new(m.a, m.b, m.c, m.d, tx * m.a + m.e, tx * m.b + m.f);
            local_x += tx;
        }
        self.state.text_matrix = m;
        run.local_x = local_x;
    }

    /// Como `show_bytes`, con los glifos y avances de una fuente del PDF: las
    /// mismas cuentas que `embedded_text::advance`.
    fn show_codes(&mut self, codes: &[(Option<GlyphId>, f64); 256], bytes: &[u8], run: &mut Run) {
        let font_size = self.state.font_size;
        let hscale = self.state.horizontal_scale / 100.0;
        let char_spacing = self.state.char_spacing;
        let word_spacing = self.state.word_spacing;
        let render_text = self.state.render_mode == 0;
        let scale_x = font_size * hscale;
        let mut m = self.state.text_matrix;
        let mut local_x = run.local_x;
        for &code in bytes {
            let (glyph, width) = codes[usize::from(code)];
            if let Some(glyph) = glyph.filter(|_| render_text)
                && self.has_ink(glyph)
            {
                let x = if scale_x == 0.0 {
                    0.0
                } else {
                    local_x / scale_x
                };
                run.glyphs.push(RunGlyph { glyph, x: x as f32 });
            }
            let spacing = char_spacing + if code == 32 { word_spacing } else { 0.0 };
            let tx = (width * font_size + spacing) * hscale;
            m = Matrix::new(m.a, m.b, m.c, m.d, tx * m.a + m.e, tx * m.b + m.f);
            local_x += tx;
        }
        self.state.text_matrix = m;
        run.local_x = local_x;
    }

    /// Un glifo que no se puede preparar anula el bloque al acabar la serie.
    fn has_ink(&mut self, glyph: GlyphId) -> bool {
        self.res.inked(glyph).unwrap_or_else(|_| {
            self.glyph_refused = true;
            false
        })
    }

    fn finish_run(&mut self, run: Run) -> Result<(), Fail> {
        if self.glyph_refused {
            return Err(Fail::Unsupported);
        }
        let to_node = run.to_node();
        let mut glyphs = run.glyphs;
        if !glyphs.is_empty() {
            let paint = self.fill_paint()?;
            let state = self.scene_state();
            let start = self.scene.glyphs.len() as u32;
            self.scene.glyphs.extend_from_slice(&glyphs);
            let end = self.scene.glyphs.len() as u32;
            let run_id = self.scene.add_run(GlyphRun {
                to_node,
                paint,
                glyphs: start..end,
            });
            self.ops.push(Op::Glyphs { run: run_id, state });
        }
        glyphs.clear();
        self.run_glyphs = glyphs;
        Ok(())
    }
}
