//! Texto que se pinta glifo a glifo con sus contornos: las fuentes del PDF
//! (también Type 3) y los modos de render distintos de relleno.

use crate::content::builder::Builder;
use crate::content::interp::{Exec, fill_stroke};
use crate::content::resources::{FontDef, FormDef};
use crate::content::text;
use crate::error::Error;
use crate::font;
use crate::fonts::{Kind, PdfFont, Shown, Type3Font};
use crate::geom::Matrix;
use crate::scene::{FillRule, GlyphId, Op, PathBuilder, PathData, PathId, State};
use std::collections::HashMap;
use std::sync::Arc;

/// Puntos de contorno que una página puede copiar al trazar o recortar texto.
const MAX_PLACED_POINTS: usize = 1 << 23;

/// Estado del constructor para el texto pintado glifo a glifo.
#[derive(Default)]
pub(crate) struct OutlineText {
    /// Trazados de glifo ya guardados en la escena.
    paths: HashMap<(usize, u32), PathId>,
    /// Recorte que acumula el texto con modo 4 a 7 hasta `ET`.
    clip: Option<PathBuilder>,
    /// Dentro de un glifo `d1`.
    pub(crate) uncolored: bool,
    placed_points: usize,
}

impl OutlineText {
    /// Deja abierto el recorte del texto, aunque se quede sin glifos.
    pub(crate) fn open_clip(&mut self) {
        self.clip.get_or_insert_default();
    }
}

impl OutlineText {
    /// Copia de un contorno en otro espacio, descontada del tope de la página.
    fn place(&mut self, path: &PathData, matrix: Matrix) -> Result<PathData, Error> {
        self.placed_points = self.placed_points.saturating_add(path.points.len());
        if self.placed_points > MAX_PLACED_POINTS {
            return Err(Error::Invalid("demasiado texto trazado o recortado".into()));
        }
        Ok(PathData {
            verbs: path.verbs.clone(),
            points: path.points.iter().map(|&p| matrix.apply(p)).collect(),
        })
    }
}

/// Lo común a todos los glifos de un operador de texto.
struct TextStyle {
    font: FontDef,
    size: f64,
    hscale: f64,
    mode: i64,
}

impl TextStyle {
    fn show(&self, bytes: &[u8]) -> Shown {
        if let Some(font) = &self.font.embedded {
            return font.show(bytes);
        }
        let code = bytes[0];
        let listed = self.font.widths.as_ref().and_then(|table| {
            let index = usize::try_from(i64::from(code) - table.first_char).ok()?;
            table.widths.get(index).copied()
        });
        let tables = text::code_tables(self.font.standard_encoding);
        let width = listed.unwrap_or(tables.advances[usize::from(code)]);
        let outline = tables.outline[usize::from(code)];
        Shown {
            len: 1,
            word_space: code == 32,
            glyph: outline.then_some(tables.glyphs[usize::from(code)]),
            width: width / 1000.0,
            vertical: None,
        }
    }

    /// Identidad de la fuente para compartir trazados en la escena.
    fn key(&self) -> usize {
        let font = self.font.embedded.as_ref();
        font.map_or(0, |f| Arc::as_ptr(f) as usize)
    }

    fn outline(&self, glyph: u32) -> Result<Option<Arc<PathData>>, Error> {
        match &self.font.embedded {
            Some(font) => font.outline(glyph),
            None => font::outline(GlyphId(glyph)).map(|p| Some(Arc::new(p))),
        }
    }
}

impl Builder<'_> {
    /// Si el texto actual no puede ir como serie de glifos de la fuente incluida.
    pub(crate) fn needs_outlines(&self, exec: &Exec<'_>) -> bool {
        let font = exec.state.font;
        let embedded = font.is_some_and(|id| self.font_def(id).embedded.is_some());
        embedded || !matches!(exec.state.render_mode, 0 | 3)
    }

    pub(crate) fn show_outlines(
        &mut self,
        exec: &mut Exec<'_>,
        mut bytes: &[u8],
    ) -> Result<(), Error> {
        // Un trozo especulativo no crea nodos ni recortes: se rehará.
        if let Some(spec) = exec.spec.as_mut() {
            spec.renounced = true;
            return Ok(());
        }
        let id = exec.state.font;
        let id = id.ok_or_else(|| Error::Invalid("texto sin fuente seleccionada".into()))?;
        let style = TextStyle {
            font: self.font_def(id).clone(),
            size: exec.state.font_size,
            hscale: exec.state.horizontal_scale / 100.0,
            mode: exec.state.render_mode,
        };
        // El modo de recorte no alcanza a las fuentes Type 3.
        let embedded = style.font.embedded.as_ref();
        let type3 = embedded.is_some_and(|f| matches!(f.kind, Kind::Type3(_)));
        if style.mode >= 4 && !type3 {
            self.text.clip.get_or_insert_default();
        }
        while !bytes.is_empty() {
            let shown = style.show(bytes);
            bytes = &bytes[shown.len.clamp(1, bytes.len())..];
            let font = style.font.embedded.as_ref();
            if !matches!(style.mode, 3 | 7)
                && !exec.hidden()
                && let Some(font) = font.filter(|f| f.lost(shown.glyph))
            {
                self.scene.lost_text.add(&font.name);
            }
            if let Some(glyph) = shown.glyph {
                self.paint_glyph(exec, &style, &shown, glyph)?;
            }
            advance(exec, &style, &shown);
        }
        Ok(())
    }

    fn paint_glyph(
        &mut self,
        exec: &mut Exec<'_>,
        style: &TextStyle,
        shown: &Shown,
        glyph: u32,
    ) -> Result<(), Error> {
        let (dx, dy) = shown.vertical.map_or((0.0, 0.0), |v| v.origin);
        // De em al espacio de usuario.
        let to_user = Matrix::translate(-dx, -dy)
            .then(Matrix::scale(style.size * style.hscale, style.size))
            .then(Matrix::translate(0.0, exec.state.rise))
            .then(exec.state.text_matrix);
        let to_node = to_user.then(exec.state.ctm);
        if let Some(font) = &style.font.embedded
            && let Kind::Type3(type3) = &font.kind
        {
            return match style.mode {
                3 | 7 => Ok(()),
                _ if exec.hidden() => Ok(()),
                _ => self.paint_type3(exec, type3, glyph, type3.matrix.then(to_node)),
            };
        }
        if style.mode == 3 || to_node.invert().is_none() {
            return Ok(());
        }
        let Some(path) = style.outline(glyph)?.filter(|p| !p.is_empty()) else {
            return Ok(());
        };
        // En una capa oculta no se pinta, pero el recorte se acumula igual.
        let grouped = matches!(style.mode, 2 | 6)
            && Self::shows_fill(exec)
            && Self::shows_stroke(exec)
            && fill_stroke::needs_group(&exec.state);
        if grouped {
            let id = self.glyph_path((style.key(), glyph), &path);
            let placed = self.text.place(&path, to_user)?;
            self.knockout_glyph(exec, (id, to_node), placed)?;
        }
        if !grouped && matches!(style.mode, 0 | 2 | 4 | 6) && Self::shows_fill(exec) {
            let id = self.glyph_path((style.key(), glyph), &path);
            self.fill_glyph(exec, id, to_node)?;
        }
        if !grouped && matches!(style.mode, 1 | 2 | 5 | 6) && Self::shows_stroke(exec) {
            // El ancho de línea va en unidades de usuario, no de em.
            let placed = self.text.place(&path, to_user)?;
            self.stroke_glyph(exec, placed)?;
        }
        if style.mode >= 4 {
            let placed = self.text.place(&path, to_node)?;
            let clip = self.text.clip.get_or_insert_default();
            clip.verbs.extend_from_slice(&placed.verbs);
            clip.points.extend_from_slice(&placed.points);
        }
        Ok(())
    }

    /// El trazado de un glifo se guarda una vez por escena.
    fn glyph_path(&mut self, key: (usize, u32), path: &PathData) -> PathId {
        if let Some(&id) = self.text.paths.get(&key) {
            return id;
        }
        let id = self.scene.add_path_slice(&path.verbs, &path.points);
        self.text.paths.insert(key, id);
        id
    }

    /// Relleno y trazo de un glifo como los de `B` (ISO 32000-1, 11.7.4.4).
    fn knockout_glyph(
        &mut self,
        exec: &mut Exec<'_>,
        (id, to_node): (PathId, Matrix),
        outline: PathData,
    ) -> Result<(), Error> {
        let placed = self.scene.add_path_slice(&outline.verbs, &outline.points);
        let style = exec.state.stroke_style();
        let bbox = self.painted_box(placed, exec.state.ctm, style);
        self.push_knockout_group(exec, bbox, |builder, exec| {
            builder.fill_glyph(exec, id, to_node)?;
            builder.stroke_glyph(exec, outline)
        })
    }

    fn fill_glyph(
        &mut self,
        exec: &mut Exec<'_>,
        path: PathId,
        to_node: Matrix,
    ) -> Result<(), Error> {
        let paint = self.resolve_paint(exec.state.fill_color, exec.depth)?;
        self.push_fill(exec, path, to_node, FillRule::NonZero, paint)
    }

    fn stroke_glyph(&mut self, exec: &mut Exec<'_>, path: PathData) -> Result<(), Error> {
        let paint = self.resolve_paint(exec.state.stroke_color, exec.depth)?;
        let path = self.scene.add_path_slice(&path.verbs, &path.points);
        self.push_stroke(exec, path, exec.state.ctm, paint)
    }

    /// Un glifo Type 3 es un formulario sin caja cuya matriz es `FontMatrix`.
    fn paint_type3(
        &mut self,
        exec: &mut Exec<'_>,
        font: &Type3Font,
        code: u32,
        placement: Matrix,
    ) -> Result<(), Error> {
        let Some(object) = font.glyphs.get(code as usize).and_then(|g| g.0) else {
            return Ok(());
        };
        if placement.invert().is_none() {
            return Ok(());
        }
        let resolved = self.doc.resolve(object)?;
        let stream = resolved
            .as_stream()
            .ok_or_else(|| Error::Invalid("CharProc no es un flujo".into()))?;
        let def = FormDef {
            object,
            stream: Arc::new(stream.clone()),
            bbox: None,
            matrix: Matrix::identity(),
            group: None,
            resources: font.resources.clone(),
        };
        if let crate::content::resources::FormResources::Own { scope, dict } = &def.resources {
            self.ensure_scope(*scope, dict.clone());
        }
        let outer = (self.text.uncolored, self.text.clip.take());
        self.text.uncolored = false;
        let depth = exec.depth + 1;
        let node = self.build_form_node(&def, exec.scope, &exec.state, placement, depth);
        (self.text.uncolored, self.text.clip) = outer;
        let state = self.intern_state(State {
            clip: exec.state.clip,
            ..State::default()
        });
        let to_node = self.intern_matrix(placement);
        exec.ops.push(Op::Child {
            node: node?,
            to_node,
            state,
        });
        Ok(())
    }

    /// Dentro de un glifo `d1` el color lo pone quien lo usa.
    pub(crate) fn skips_color(&self, word: &[u8]) -> bool {
        const COLOR: [&[u8]; 14] = [
            b"g", b"G", b"rg", b"RG", b"k", b"K", b"cs", b"CS", b"sc", b"SC", b"scn", b"SCN",
            b"sh", b"ri",
        ];
        self.text.uncolored && COLOR.contains(&word)
    }

    /// `ET`: el texto con modo 4 a 7 recorta lo que venga después.
    pub(crate) fn apply_text_clip(&mut self, exec: &mut Exec<'_>) {
        let Some(clip) = self.text.clip.take() else {
            return;
        };
        let path = self.scene.add_path_slice(&clip.verbs, &clip.points);
        let id = self.intern_clip(exec.state.clip, path, Matrix::identity(), FillRule::NonZero);
        exec.state.clip = Some(id);
    }

    /// Número de un `TJ`: retrocede a lo largo de la dirección de escritura.
    pub(crate) fn adjust_text(&self, exec: &mut Exec<'_>, n: f64, local_x: &mut f64) {
        let font = exec.state.font;
        let embedded = font.and_then(|id| self.font_def(id).embedded.as_deref());
        if embedded.is_some_and(PdfFont::is_vertical) {
            let ty = (-n / 1000.0) * exec.state.font_size;
            move_text(exec, 0.0, ty);
        } else {
            let hscale = exec.state.horizontal_scale / 100.0;
            let tx = (-n / 1000.0) * exec.state.font_size * hscale;
            move_text(exec, tx, 0.0);
            *local_x += tx;
        }
    }
}

fn move_text(exec: &mut Exec<'_>, tx: f64, ty: f64) {
    let m = exec.state.text_matrix;
    let e = tx * m.a + ty * m.c + m.e;
    let f = tx * m.b + ty * m.d + m.f;
    exec.state.text_matrix = Matrix::new(m.a, m.b, m.c, m.d, e, f);
}

fn advance(exec: &mut Exec<'_>, style: &TextStyle, shown: &Shown) {
    let word = if shown.word_space {
        exec.state.word_spacing
    } else {
        0.0
    };
    let spacing = exec.state.char_spacing + word;
    match shown.vertical {
        Some(v) => move_text(exec, 0.0, v.advance * style.size + spacing),
        None => move_text(
            exec,
            (shown.width * style.size + spacing) * style.hscale,
            0.0,
        ),
    }
}
