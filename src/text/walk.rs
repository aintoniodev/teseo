//! Recorrido del contenido de una página que solo sigue el texto: matrices,
//! estado de texto y fuentes. No dibuja nada ni decodifica imágenes ni
//! sombreados.

use super::font::TextFont;
use crate::content::resources::{get_optional, parse_number_array};
use crate::document::Document;
use crate::error::Error;
use crate::geom::{Matrix, Point};
use crate::pages::PageInfo;
use crate::syntax::{Dict, Lexer, Obj, ObjRef, Token};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Formularios anidados como mucho.
const MAX_DEPTH: usize = 8;
/// Bytes de contenido que se recorren como mucho, formularios incluidos.
const MAX_CONTENT: usize = 256 << 20;
/// Formularios que se recorren como mucho.
const MAX_FORMS: usize = 1 << 16;
/// Glifos que se guardan como mucho.
const MAX_GLYPHS: usize = 4 << 20;

/// Un glifo colocado en la página, en puntos con el origen arriba a la izquierda.
pub struct Placed {
    pub chars: Vec<char>,
    pub origin: Point,
    /// Donde acaba su avance.
    pub end: Point,
    /// Vectores del origen a la base y a la cima de la caja.
    pub bottom: Point,
    pub top: Point,
    /// Dirección unitaria de la línea base.
    pub dir: Point,
    /// Tamaño de la fuente en puntos.
    pub em: f64,
}

#[derive(Clone)]
struct GState {
    ctm: Matrix,
    font: Option<Arc<TextFont>>,
    size: f64,
    char_space: f64,
    word_space: f64,
    scale: f64,
    leading: f64,
    rise: f64,
}

enum Operand {
    Num(f64),
    Name(Arc<[u8]>),
    Str(Arc<[u8]>),
    Array(Vec<Item>),
    Other,
}

enum Item {
    Num(f64),
    Str(Arc<[u8]>),
}

#[derive(Hash, PartialEq, Eq)]
enum FontKey {
    Indirect(ObjRef),
    Direct(usize),
}

/// Lo que cambia de un flujo a otro: pila, matrices de texto y recursos.
struct Scope {
    gs: GState,
    stack: Vec<GState>,
    tm: Matrix,
    tlm: Matrix,
    resources: Arc<Dict>,
}

pub struct Walker<'d> {
    doc: &'d Document,
    to_page: Matrix,
    page_size: (f64, f64),
    fonts: HashMap<FontKey, (Option<Obj>, Arc<TextFont>)>,
    bytes_seen: usize,
    /// Formularios que ya se recorrieron sin sacar ningún glifo.
    textless: HashSet<ObjRef>,
    forms_run: usize,
    pub glyphs: Vec<Placed>,
}

impl<'d> Walker<'d> {
    pub fn new(doc: &'d Document, to_page: Matrix, page_size: (f64, f64)) -> Self {
        Self {
            doc,
            to_page,
            page_size,
            fonts: HashMap::new(),
            bytes_seen: 0,
            textless: HashSet::new(),
            forms_run: 0,
            glyphs: Vec::new(),
        }
    }

    pub fn run_page(&mut self, page: &PageInfo) -> Result<(), Error> {
        let mut data = Vec::new();
        for reference in &page.contents {
            let resolved = self.doc.resolve(*reference)?;
            let stream = resolved
                .as_stream()
                .ok_or_else(|| Error::Invalid("Contents no es un flujo".into()))?;
            data.extend_from_slice(&self.doc.stream_data(stream)?);
            data.push(b'\n');
        }
        let mut scope = Scope {
            gs: GState {
                ctm: Matrix::identity(),
                font: None,
                size: 0.0,
                char_space: 0.0,
                word_space: 0.0,
                scale: 1.0,
                leading: 0.0,
                rise: 0.0,
            },
            stack: Vec::new(),
            tm: Matrix::identity(),
            tlm: Matrix::identity(),
            resources: page.resources.clone(),
        };
        self.run(&data, &mut scope, 0);
        Ok(())
    }

    /// Recorre un flujo. Un contenido roto corta el recorrido sin perder lo ya
    /// leído.
    fn run(&mut self, data: &[u8], scope: &mut Scope, depth: usize) {
        self.bytes_seen = self.bytes_seen.saturating_add(data.len());
        if self.bytes_seen > MAX_CONTENT {
            return;
        }
        if !may_show_text(data) {
            return;
        }
        let mut lexer = Lexer::new(data, 0);
        let mut args: Vec<Operand> = Vec::new();
        loop {
            let before = lexer.pos();
            let token = match lexer.next() {
                Ok(Token::Eof) => return,
                Ok(token) => token,
                Err(_) => {
                    lexer = Lexer::new(data, before.max(lexer.pos()) + 1);
                    continue;
                }
            };
            match token {
                Token::Int(n) => args.push(Operand::Num(n as f64)),
                Token::Real(n) => args.push(Operand::Num(n)),
                Token::Str(s) => args.push(Operand::Str(s)),
                Token::Name(n) => args.push(Operand::Name(n)),
                Token::ArrayStart => args.push(read_array(&mut lexer)),
                Token::DictStart => {
                    skip_dict(&mut lexer);
                    args.push(Operand::Other);
                }
                Token::Keyword(word) if &*word == b"BI" => {
                    let rest = lexer.pos();
                    lexer = Lexer::new(data, skip_inline_image(data, rest));
                    args.clear();
                }
                Token::Keyword(word) => {
                    self.operator(&word, &args, scope, depth);
                    args.clear();
                }
                _ => args.push(Operand::Other),
            }
            if args.len() > 64 {
                args.remove(0);
            }
            if self.glyphs.len() > MAX_GLYPHS {
                return;
            }
        }
    }

    fn operator(&mut self, op: &[u8], args: &[Operand], scope: &mut Scope, depth: usize) {
        let num = |back: usize| match args.len().checked_sub(back + 1).map(|i| &args[i]) {
            Some(Operand::Num(n)) if n.is_finite() => Some(*n),
            _ => None,
        };
        match op {
            b"q" => scope.stack.push(scope.gs.clone()),
            b"Q" => {
                if let Some(gs) = scope.stack.pop() {
                    scope.gs = gs;
                }
            }
            b"cm" => {
                if let Some(m) = matrix_from(args) {
                    scope.gs.ctm = m.then(scope.gs.ctm);
                }
            }
            b"BT" => (scope.tm, scope.tlm) = (Matrix::identity(), Matrix::identity()),
            b"Tc" => scope.gs.char_space = num(0).unwrap_or(scope.gs.char_space),
            b"Tw" => scope.gs.word_space = num(0).unwrap_or(scope.gs.word_space),
            b"Tz" => scope.gs.scale = num(0).map_or(scope.gs.scale, |n| n / 100.0),
            b"TL" => scope.gs.leading = num(0).unwrap_or(scope.gs.leading),
            b"Ts" => scope.gs.rise = num(0).unwrap_or(scope.gs.rise),
            b"Tf" => self.set_font(args, scope),
            b"Td" | b"TD" | b"T*" | b"Tm" => self.move_text(op, args, scope),
            b"Tj" | b"TJ" | b"'" | b"\"" => self.show_operator(op, args, scope),
            b"Do" => self.form(args, scope, depth),
            _ => {}
        }
    }

    fn move_text(&mut self, op: &[u8], args: &[Operand], scope: &mut Scope) {
        let num = |back: usize| match args.len().checked_sub(back + 1).map(|i| &args[i]) {
            Some(Operand::Num(n)) if n.is_finite() => Some(*n),
            _ => None,
        };
        match op {
            b"Tm" => {
                if let Some(m) = matrix_from(args) {
                    (scope.tm, scope.tlm) = (m, m);
                }
            }
            b"T*" => next_line(scope, 0.0, -scope.gs.leading),
            _ => {
                let (Some(tx), Some(ty)) = (num(1), num(0)) else {
                    return;
                };
                if op == b"TD" {
                    scope.gs.leading = -ty;
                }
                next_line(scope, tx, ty);
            }
        }
    }

    fn show_operator(&mut self, op: &[u8], args: &[Operand], scope: &mut Scope) {
        let last = args.last();
        match (op, last) {
            (b"Tj", Some(Operand::Str(s))) => self.show(s, scope),
            (b"TJ", Some(Operand::Array(items))) => {
                for item in items {
                    match item {
                        Item::Str(s) => self.show(s, scope),
                        Item::Num(n) => self.kern(*n, scope),
                    }
                }
            }
            (b"'", Some(Operand::Str(s))) => {
                next_line(scope, 0.0, -scope.gs.leading);
                self.show(s, scope);
            }
            (b"\"", Some(Operand::Str(s))) if args.len() >= 3 => {
                if let (Operand::Num(aw), Operand::Num(ac)) =
                    (&args[args.len() - 3], &args[args.len() - 2])
                {
                    (scope.gs.word_space, scope.gs.char_space) = (*aw, *ac);
                }
                next_line(scope, 0.0, -scope.gs.leading);
                self.show(s, scope);
            }
            _ => {}
        }
    }

    /// Ajuste de `TJ`, en milésimas del cuerpo.
    fn kern(&self, n: f64, scope: &mut Scope) {
        let gs = &scope.gs;
        let vertical = gs.font.as_ref().is_some_and(|f| f.is_vertical());
        let shift = -n / 1000.0 * gs.size;
        let by = if vertical {
            Matrix::translate(0.0, shift)
        } else {
            Matrix::translate(shift * gs.scale, 0.0)
        };
        scope.tm = by.then(scope.tm);
    }

    fn set_font(&mut self, args: &[Operand], scope: &mut Scope) {
        let [.., Operand::Name(name), Operand::Num(size)] = args else {
            return;
        };
        scope.gs.size = *size;
        scope.gs.font = self.lookup_font(&scope.resources, name);
    }

    fn lookup_font(&mut self, resources: &Dict, name: &[u8]) -> Option<Arc<TextFont>> {
        let Ok(Some(Obj::Dict(fonts))) = get_optional(self.doc, resources, b"Font") else {
            return None;
        };
        let raw = fonts.get(name)?;
        let key = match raw {
            Obj::Ref(r) => FontKey::Indirect(*r),
            Obj::Dict(d) => FontKey::Direct(Arc::as_ptr(d) as usize),
            _ => return None,
        };
        if let Some((_, font)) = self.fonts.get(&key) {
            return Some(font.clone());
        }
        let font = Arc::new(TextFont::load(self.doc, raw).unwrap_or_else(|_| TextFont::fallback()));
        // Se guarda el objeto para que la dirección de un diccionario directo
        // no se reutilice mientras viva la caché.
        self.fonts.insert(key, (Some(raw.clone()), font.clone()));
        Some(font)
    }

    fn show(&mut self, bytes: &[u8], scope: &mut Scope) {
        let Some(font) = scope.gs.font.clone() else {
            return;
        };
        let mut pos = 0;
        while pos < bytes.len() {
            let glyph = font.read(&bytes[pos..]);
            pos += glyph.len.max(1);
            self.place(&font, &glyph, scope);
            let gs = &scope.gs;
            let space = gs.char_space + if glyph.word_space { gs.word_space } else { 0.0 };
            let by = match glyph.vertical {
                Some(v) => Matrix::translate(0.0, v.advance * gs.size + space),
                None => Matrix::translate((glyph.width * gs.size + space) * gs.scale, 0.0),
            };
            scope.tm = by.then(scope.tm);
        }
    }

    fn place(&mut self, font: &TextFont, glyph: &super::font::TextGlyph, scope: &Scope) {
        let gs = &scope.gs;
        let local = Matrix::new(gs.size * gs.scale, 0.0, 0.0, gs.size, 0.0, gs.rise);
        let base = local.then(scope.tm).then(gs.ctm).then(self.to_page);
        let (dx, dy) = glyph
            .vertical
            .map_or((0.0, 0.0), |v| (-v.origin.0, -v.origin.1));
        let chars = super::unicode::expand(&glyph.text);
        let origin = base.apply(Point::new(dx, dy));
        let end = base.apply(Point::new(dx + glyph.width, dy));
        let bottom = base.apply_vector(Point::new(0.0, font.descent));
        let top = base.apply_vector(Point::new(0.0, font.ascent));
        let axis = base.apply_vector(Point::new(1.0, 0.0));
        let length = axis.x.hypot(axis.y);
        let dir = if length > 0.0 {
            Point::new(axis.x / length, axis.y / length)
        } else {
            Point::new(1.0, 0.0)
        };
        let em = base.apply_vector(Point::new(0.0, 1.0));
        let placed = Placed {
            chars,
            origin,
            end,
            bottom,
            top,
            dir,
            em: em.x.hypot(em.y),
        };
        let values = [
            origin.x, origin.y, end.x, end.y, top.x, top.y, bottom.x, bottom.y,
        ];
        if values.iter().all(|v| v.is_finite()) && self.on_page(&placed) {
            self.glyphs.push(placed);
        }
    }

    /// Descarta lo que queda del todo fuera de la página.
    fn on_page(&self, g: &Placed) -> bool {
        let (w, h) = self.page_size;
        let xs = [
            g.origin.x,
            g.end.x,
            g.origin.x + g.top.x,
            g.origin.x + g.bottom.x,
        ];
        let ys = [
            g.origin.y,
            g.end.y,
            g.origin.y + g.top.y,
            g.origin.y + g.bottom.y,
        ];
        let (x0, x1) = (
            xs.iter().cloned().fold(f64::MAX, f64::min),
            xs.iter().cloned().fold(f64::MIN, f64::max),
        );
        let (y0, y1) = (
            ys.iter().cloned().fold(f64::MAX, f64::min),
            ys.iter().cloned().fold(f64::MIN, f64::max),
        );
        x1 >= -1.0 && y1 >= -1.0 && x0 <= w + 1.0 && y0 <= h + 1.0
    }

    fn form(&mut self, args: &[Operand], scope: &mut Scope, depth: usize) {
        let Some(Operand::Name(name)) = args.last() else {
            return;
        };
        if depth >= MAX_DEPTH {
            return;
        }
        let Ok(Some(Obj::Dict(xobjects))) = get_optional(self.doc, &scope.resources, b"XObject")
        else {
            return;
        };
        let Some(raw) = xobjects.get(name) else {
            return;
        };
        let reference = raw.as_ref();
        if reference.is_some_and(|r| self.textless.contains(&r)) || self.forms_run >= MAX_FORMS {
            return;
        }
        let Ok(Obj::Stream(stream)) = self.doc.deref(raw) else {
            return;
        };
        let is_form = matches!(get_optional(self.doc, &stream.dict, b"Subtype"), Ok(Some(Obj::Name(n))) if &*n == b"Form");
        if !is_form {
            return;
        }
        let Ok(data) = self.doc.stream_data(&stream) else {
            return;
        };
        let matrix = match get_optional(self.doc, &stream.dict, b"Matrix") {
            Ok(Some(list)) => parse_number_array(self.doc, &list, "Matrix").ok(),
            _ => None,
        };
        let matrix = matrix
            .filter(|v| v.len() == 6)
            .map_or(Matrix::identity(), |v| {
                Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5])
            });
        let resources = match get_optional(self.doc, &stream.dict, b"Resources") {
            Ok(Some(Obj::Dict(d))) => d,
            _ => scope.resources.clone(),
        };
        let mut inner = Scope {
            gs: scope.gs.clone(),
            stack: Vec::new(),
            tm: Matrix::identity(),
            tlm: Matrix::identity(),
            resources,
        };
        inner.gs.ctm = matrix.then(scope.gs.ctm);
        self.forms_run += 1;
        let before = self.glyphs.len();
        self.run(&data, &mut inner, depth + 1);
        if let (Some(r), true) = (reference, self.glyphs.len() == before) {
            self.textless.insert(r);
        }
    }
}

fn next_line(scope: &mut Scope, tx: f64, ty: f64) {
    scope.tlm = Matrix::translate(tx, ty).then(scope.tlm);
    scope.tm = scope.tlm;
}

fn matrix_from(args: &[Operand]) -> Option<Matrix> {
    let tail = args.get(args.len().checked_sub(6)?..)?;
    let mut v = [0.0; 6];
    for (slot, arg) in v.iter_mut().zip(tail) {
        match arg {
            Operand::Num(n) if n.is_finite() => *slot = *n,
            _ => return None,
        }
    }
    Some(Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5]))
}

/// Lee un array hasta su `]`; los elementos que no son números ni cadenas se
/// ignoran.
fn read_array(lexer: &mut Lexer<'_>) -> Operand {
    let mut items = Vec::new();
    let mut depth = 1;
    while let Ok(token) = lexer.next() {
        match token {
            Token::Int(n) => items.push(Item::Num(n as f64)),
            Token::Real(n) => items.push(Item::Num(n)),
            Token::Str(s) if depth == 1 => items.push(Item::Str(s)),
            Token::ArrayStart => depth += 1,
            Token::ArrayEnd => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Token::Eof => break,
            _ => {}
        }
    }
    Operand::Array(items)
}

fn skip_dict(lexer: &mut Lexer<'_>) {
    let mut depth = 1;
    while let Ok(token) = lexer.next() {
        match token {
            Token::DictStart => depth += 1,
            Token::DictEnd => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Token::Eof => break,
            _ => {}
        }
    }
}

/// Indica si el contenido puede tener `BT` o `Do`; sin ellos no hay texto que
/// leer y se evita el léxico, que es lo que más cuesta en una página grande.
fn may_show_text(data: &[u8]) -> bool {
    let mut at = 1;
    while let Some(found) = data
        .get(at..)
        .and_then(|d| d.iter().position(|&b| b == b'T' || b == b'o'))
    {
        let i = at + found;
        match (data[i - 1], data[i]) {
            (b'B', b'T') | (b'D', b'o') => return true,
            _ => at = i + 1,
        }
    }
    false
}

fn is_white(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

/// Dónde sigue el contenido tras una imagen en línea que empieza en `from`
/// (detrás de `BI`). Sin decodificar nada: busca `ID`, y luego el primer `EI`
/// separado cuyo resto parezca contenido de texto.
fn skip_inline_image(data: &[u8], from: usize) -> usize {
    let mut at = from;
    let id = loop {
        let Some(found) = data
            .get(at..)
            .and_then(|d| d.windows(2).position(|w| w == b"ID"))
        else {
            return data.len();
        };
        let start = at + found;
        let before = start == from || data.get(start - 1).is_some_and(|&b| is_white(b));
        if before && data.get(start + 2).is_none_or(|&b| is_white(b)) {
            break start + 2;
        }
        at = start + 1;
    };
    let mut at = id + 1;
    while at + 2 <= data.len() {
        let separated = data.get(at - 1).is_some_and(|&b| is_white(b));
        let ends = data.get(at + 2).is_none_or(|&b| is_white(b));
        if separated && ends && &data[at..at + 2] == b"EI" && looks_like_content(&data[at + 2..]) {
            return at + 2;
        }
        at += 1;
    }
    data.len()
}

/// Lo que sigue a un `EI` verdadero es texto ASCII, no muestras binarias.
fn looks_like_content(rest: &[u8]) -> bool {
    rest.iter()
        .take(48)
        .all(|&b| is_white(b) || (0x20..0x7f).contains(&b))
}
