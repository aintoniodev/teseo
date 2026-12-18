//! Lectura del programa tipo 4 por segmentos de primer nivel.
//!
//! Un segmento es el código recto que acaba en un bloque `if` o `ifelse` de
//! primer nivel (o el resto hasta la llave final). Todos los saltos de un
//! segmento caen dentro de él, así que su código no depende de dónde esté y
//! los segmentos iguales comparten una sola «forma» con saltos relativos.
//! Un programa con muchas iteraciones desenrolladas del mismo paso se lee,
//! se analiza y se compila una vez por forma.
//!
//! El camino rápido trocea el texto ya inflado por sus llaves y compara los
//! bytes de cada segmento con los ya vistos: solo se tokeniza el texto de las
//! formas nuevas. Si el texto no tiene la estructura esperada, se lee entero
//! con el lector general y se trocea el código resultante: el resultado (o el
//! error) es el mismo que con el lector general.

use super::{Error, Frame, Instr, Lexer, Pending, Program, Tok, Value, lookup_op, patch_jump};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Estado del lector de tokens: llaves abiertas y bloque pendiente de `if`.
struct Parser {
    code: Vec<Instr>,
    frames: Vec<Frame>,
    pending: Option<Pending>,
    outer_seen: bool,
    outer_closed: bool,
    started: bool,
}

impl Parser {
    fn new(capacity: usize) -> Self {
        Self {
            code: Vec::with_capacity(capacity),
            frames: Vec::new(),
            pending: None,
            outer_seen: false,
            outer_closed: false,
            started: false,
        }
    }

    /// Lector situado dentro de la llave exterior, como al empezar un segmento.
    fn inside_outer() -> Self {
        let mut parser = Self::new(64);
        parser.frames.push(Frame::Outer);
        parser.outer_seen = true;
        parser.started = true;
        parser
    }

    fn brace_open(&mut self) -> Result<(), Error> {
        match self.pending.take() {
            Some(Pending::First { jf }) => {
                let je = self.code.len();
                self.code.push(Instr::Jump(usize::MAX));
                let else_start = self.code.len();
                patch_jump(&mut self.code, jf, else_start)?;
                self.frames.push(Frame::SecondBlock { je });
            }
            Some(Pending::Second { .. }) => {
                return Err(Error::Invalid("se esperaba ifelse".into()));
            }
            None => {
                if !self.started && !self.outer_seen && self.frames.is_empty() {
                    self.outer_seen = true;
                    self.frames.push(Frame::Outer);
                } else {
                    let jf = self.code.len();
                    self.code.push(Instr::JumpIfFalse(usize::MAX));
                    self.frames.push(Frame::Block { jf });
                }
                self.started = true;
            }
        }
        Ok(())
    }

    fn brace_close(&mut self) -> Result<(), Error> {
        if self.pending.is_some() {
            return Err(Error::Invalid("se esperaba if o ifelse".into()));
        }
        let frame = self
            .frames
            .pop()
            .ok_or_else(|| Error::Invalid("llave de cierre sin apertura".into()))?;
        match frame {
            Frame::Outer => self.outer_closed = true,
            Frame::Block { jf } => self.pending = Some(Pending::First { jf }),
            Frame::SecondBlock { je } => self.pending = Some(Pending::Second { je }),
        }
        Ok(())
    }

    fn word(&mut self, w: &[u8]) -> Result<(), Error> {
        if let Some(p) = self.pending.take() {
            let target = self.code.len();
            return match (p, w) {
                (Pending::First { jf }, b"if") => patch_jump(&mut self.code, jf, target),
                (Pending::Second { je }, b"ifelse") => patch_jump(&mut self.code, je, target),
                _ => Err(Error::Invalid("se esperaba if o ifelse".into())),
            };
        }
        if w == b"if" || w == b"ifelse" {
            return Err(Error::Invalid("falta bloque antes de if/ifelse".into()));
        }
        self.started = true;
        let instr = match w {
            b"true" => Instr::Push(Value::Bool(true)),
            b"false" => Instr::Push(Value::Bool(false)),
            other => match lookup_op(other) {
                Some(op) => Instr::Op(op),
                None => {
                    return Err(Error::Unsupported(format!(
                        "operador PostScript {}",
                        String::from_utf8_lossy(other)
                    )));
                }
            },
        };
        self.code.push(instr);
        Ok(())
    }

    /// Procesa un token que no es el final del texto.
    fn token(&mut self, tok: Tok<'_>) -> Result<(), Error> {
        if self.outer_closed {
            return Err(Error::Invalid("contenido tras el programa".into()));
        }
        match tok {
            Tok::Eof => Ok(()),
            Tok::LBrace => self.brace_open(),
            Tok::RBrace => self.brace_close(),
            Tok::Value(v) => {
                if self.pending.is_some() {
                    return Err(Error::Invalid("se esperaba if o ifelse".into()));
                }
                self.started = true;
                self.code.push(Instr::Push(v));
                Ok(())
            }
            Tok::Word(w) => self.word(w),
        }
    }

    fn run(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let mut lex = Lexer::new(bytes);
        loop {
            match lex.next()? {
                Tok::Eof => return Ok(()),
                tok => self.token(tok)?,
            }
        }
    }

    fn check_jumps(code: &[Instr]) -> Result<(), Error> {
        for instr in code {
            if let Instr::Jump(t) | Instr::JumpIfFalse(t) = instr
                && *t == usize::MAX
            {
                return Err(Error::Invalid("salto sin parchear".into()));
            }
        }
        Ok(())
    }
}

/// Lector general: el programa entero en un vector plano.
fn parse_flat(bytes: &[u8]) -> Result<Vec<Instr>, Error> {
    let mut parser = Parser::new(bytes.len() / 3);
    parser.run(bytes)?;
    if parser.pending.is_some() {
        return Err(Error::Invalid("falta if o ifelse".into()));
    }
    if !parser.frames.is_empty() {
        return Err(Error::Invalid("falta cerrar llave".into()));
    }
    Parser::check_jumps(&parser.code)?;
    Ok(parser.code)
}

/// Lee el texto de un segmento entre las llaves exteriores. `None` si no es
/// un segmento completo.
fn parse_segment(bytes: &[u8]) -> Option<Vec<Instr>> {
    let mut parser = Parser::inside_outer();
    parser.run(bytes).ok()?;
    let complete = parser.pending.is_none()
        && !parser.outer_closed
        && matches!(parser.frames.as_slice(), [Frame::Outer]);
    if !complete || Parser::check_jumps(&parser.code).is_err() {
        return None;
    }
    Some(parser.code)
}

fn is_delimiter(b: u8) -> bool {
    b <= b' ' || b == b'{' || b == b'}' || b == b'%'
}

/// Salta espacios y comentarios desde `pos`.
fn skip_blank(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() {
        match bytes[pos] {
            b if b <= b' ' => pos += 1,
            b'%' => {
                while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                    pos += 1;
                }
            }
            _ => break,
        }
    }
    pos
}

/// Posición del siguiente `{`, `}` o `%` desde `pos`, o el final del texto.
/// Mira ocho bytes a la vez: la prueba de byte nulo de cada palabra
/// (`(x - 0x01…) & !x & 0x80…`) puede dar falsos positivos tras un acierto,
/// pero nunca falsos negativos, y los aciertos se confirman byte a byte.
fn next_special(bytes: &[u8], mut pos: usize) -> usize {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let has_zero = |x: u64| x.wrapping_sub(ONES) & !x & HIGH;
    while let Some(chunk) = bytes.get(pos..pos + 8) {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        let w = u64::from_le_bytes(word);
        let hits = has_zero(w ^ (ONES * u64::from(b'{')))
            | has_zero(w ^ (ONES * u64::from(b'}')))
            | has_zero(w ^ (ONES * u64::from(b'%')));
        if hits != 0 {
            break;
        }
        pos += 8;
    }
    while pos < bytes.len() && !matches!(bytes[pos], b'{' | b'}' | b'%') {
        pos += 1;
    }
    pos
}

/// Trocea el texto en segmentos de primer nivel por sus llaves, sin
/// tokenizar. Devuelve los rangos de bytes, o `None` si el texto no es una
/// llave exterior con bloques bien cerrados dentro.
fn split_text(bytes: &[u8]) -> Option<Vec<(usize, usize)>> {
    let mut pos = skip_blank(bytes, 0);
    if bytes.get(pos) != Some(&b'{') {
        return None;
    }
    pos += 1;
    let mut segments = Vec::new();
    let mut start = pos;
    let mut depth = 0usize;
    loop {
        pos = next_special(bytes, pos);
        let &byte = bytes.get(pos)?;
        match byte {
            b'%' => pos = skip_blank(bytes, pos),
            b'{' => {
                depth += 1;
                pos += 1;
            }
            b'}' if depth == 0 => {
                segments.push((start, pos));
                return (skip_blank(bytes, pos + 1) == bytes.len()).then_some(segments);
            }
            b'}' => {
                depth -= 1;
                pos += 1;
                if depth == 0 {
                    let next = skip_blank(bytes, pos);
                    if bytes.get(next) == Some(&b'{') {
                        continue;
                    }
                    pos = next;
                    while pos < bytes.len() && !is_delimiter(bytes[pos]) {
                        pos += 1;
                    }
                    segments.push((start, pos));
                    start = pos;
                }
            }
            _ => pos += 1,
        }
    }
}

/// Hash rápido de bytes: la longitud y, en textos largos, solo nueve
/// palabras de ocho bytes repartidas por el texto. Las colisiones solo
/// cuestan una comparación de más: la tabla compara siempre los bytes.
#[derive(Default)]
struct WordHasher(u64);

impl Hasher for WordHasher {
    fn write(&mut self, bytes: &[u8]) {
        const SAMPLES: usize = 8;
        if bytes.len() > 8 * (SAMPLES + 1) {
            let mut h = self.0 ^ bytes.len() as u64;
            let last = bytes.len() - 8;
            for k in 0..=SAMPLES {
                let at = last * k / SAMPLES;
                let mut word = [0u8; 8];
                word.copy_from_slice(&bytes[at..at + 8]);
                h = (h ^ u64::from_le_bytes(word)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                h ^= h >> 29;
            }
            self.0 = h;
            return;
        }
        let mut h = self.0 ^ bytes.len() as u64;
        let (words, rest) = bytes.as_chunks::<8>();
        for &word in words {
            h = (h ^ u64::from_le_bytes(word)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            h ^= h >> 29;
        }
        for &b in rest {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<WordHasher>>;

/// Clave de una instrucción para comparar formas: etiqueta y carga.
fn instr_key(instr: &Instr) -> (u8, u64) {
    match *instr {
        Instr::Push(Value::Int(x)) => (0, x as u32 as u64),
        Instr::Push(Value::Real(x)) => (1, x.to_bits()),
        Instr::Push(Value::Bool(b)) => (2, u64::from(b)),
        Instr::Op(op) => (3, op as u8 as u64),
        Instr::Jump(t) => (4, t as u64),
        Instr::JumpIfFalse(t) => (5, t as u64),
    }
}

/// Final del segmento de primer nivel que empieza en `start` del código
/// plano, o `None` si el código no tiene la forma que produce el lector.
fn flat_segment_end(code: &[Instr], start: usize) -> Option<usize> {
    let mut pc = start;
    while pc < code.len() {
        match code[pc] {
            Instr::Push(_) | Instr::Op(_) => pc += 1,
            Instr::Jump(_) => return None,
            Instr::JumpIfFalse(t) => {
                if t <= pc || t > code.len() {
                    return None;
                }
                return Some(match code[t - 1] {
                    Instr::Jump(e) if e >= t && e <= code.len() => e,
                    _ => t,
                });
            }
        }
    }
    Some(code.len())
}

/// Trocea el código plano en segmentos y comparte las formas iguales.
fn segment_flat(code: Vec<Instr>) -> Program {
    let mut bounds = Vec::new();
    let mut start = 0usize;
    while start < code.len() {
        let Some(end) = flat_segment_end(&code, start) else {
            // Estructura inesperada: una sola forma con todo el código.
            return Program::from_parts(vec![code], vec![0]);
        };
        bounds.push((start, end));
        start = end;
    }
    let mut forms: Vec<Vec<Instr>> = Vec::new();
    let mut known: HashMap<Vec<(u8, u64)>, u32> = HashMap::new();
    let mut segments = Vec::with_capacity(bounds.len());
    for (start, end) in bounds {
        let form: Vec<Instr> = code[start..end]
            .iter()
            .map(|&instr| match instr {
                Instr::Jump(t) => Instr::Jump(t - start),
                Instr::JumpIfFalse(t) => Instr::JumpIfFalse(t - start),
                other => other,
            })
            .collect();
        let key: Vec<(u8, u64)> = form.iter().map(instr_key).collect();
        let id = *known.entry(key).or_insert_with(|| {
            forms.push(form);
            forms.len() as u32 - 1
        });
        segments.push(id);
    }
    Program::from_parts(forms, segments)
}

/// Camino rápido: trocea el texto y tokeniza solo los segmentos nuevos.
fn parse_by_text(bytes: &[u8]) -> Option<Program> {
    let ranges = split_text(bytes)?;
    let mut known: FastMap<&[u8], Option<u32>> = FastMap::default();
    let mut forms: Vec<Vec<Instr>> = Vec::new();
    let mut segments = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        let text = &bytes[start..end];
        let id = match known.get(text) {
            Some(&id) => id,
            None => {
                let code = parse_segment(text)?;
                let id = (!code.is_empty()).then(|| {
                    forms.push(code);
                    forms.len() as u32 - 1
                });
                known.insert(text, id);
                id
            }
        };
        segments.extend(id);
    }
    Some(Program::from_parts(forms, segments))
}

impl Program {
    fn from_parts(forms: Vec<Vec<Instr>>, segments: Vec<u32>) -> Self {
        Self { forms, segments }
    }

    /// Lee el código PostScript y lo compila a instrucciones por segmentos.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if let Some(program) = parse_by_text(bytes) {
            return Ok(program);
        }
        parse_flat(bytes).map(segment_flat)
    }

    /// Código del segmento `index`, con saltos relativos a su inicio.
    pub(crate) fn segment(&self, index: usize) -> &[Instr] {
        &self.forms[self.segments[index] as usize]
    }

    /// Número de segmentos de primer nivel.
    pub(crate) fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// Forma del segmento `index`: dos segmentos con la misma forma tienen el
    /// mismo código.
    pub(crate) fn segment_form(&self, index: usize) -> u32 {
        self.segments[index]
    }

    /// Número total de instrucciones.
    #[cfg(test)]
    pub(crate) fn instr_count(&self) -> usize {
        self.segments
            .iter()
            .map(|&f| self.forms[f as usize].len())
            .sum()
    }

    /// Código plano de los segmentos `range`, con saltos relativos al primero.
    pub(crate) fn flat_range(&self, range: std::ops::Range<usize>) -> Vec<Instr> {
        let mut out = Vec::new();
        for index in range {
            let base = out.len();
            out.extend(self.segment(index).iter().map(|&instr| match instr {
                Instr::Jump(t) => Instr::Jump(t + base),
                Instr::JumpIfFalse(t) => Instr::JumpIfFalse(t + base),
                other => other,
            }));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(program: &Program) -> Vec<Instr> {
        program.flat_range(0..program.segment_count())
    }

    #[test]
    fn text_path_matches_flat_reader() {
        let sources = [
            "{ 1 2 add }",
            "{ dup 0 gt { 1 add } if 3 mul }",
            "{ dup 0 gt { 1 add } { 1 sub } ifelse dup 2 lt {pop 0} if }",
            "{ dup 0 gt {1 add} if dup 0 gt {1 add} if % comentario { }\n dup }",
            "{ dup 0 gt { dup 1 gt { 2 mul } if } { 1 sub } ifelse }",
            "{}",
        ];
        for src in sources {
            let by_text = parse_by_text(src.as_bytes()).expect(src);
            let general = parse_flat(src.as_bytes()).expect(src);
            assert_eq!(flat(&by_text), general, "{src}");
            assert_eq!(flat(&segment_flat(general.clone())), general, "{src}");
        }
    }

    /// Texto al azar con llaves, `if`, `ifelse`, números, operadores,
    /// comentarios y espacios: el camino por texto debe dar lo mismo que el
    /// lector general, o no aplicarse.
    #[test]
    fn random_texts_match_flat_reader() {
        let pieces = [
            "{",
            "}",
            "{",
            "}",
            " if",
            " ifelse",
            " 1",
            " 2.5",
            " add",
            " dup",
            " pop",
            "\n",
            " % c { }\n",
            "%x",
            " true",
            " gt",
            " exch",
            " if ",
            "{ 1 }",
            "{pop} if",
            " foo",
            "1.2.3",
            " -3",
            "}if",
            "{}",
        ];
        let mut state = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..4000 {
            let mut text = String::from("{");
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let len = (state % 24) as usize;
            for _ in 0..len {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                text.push_str(pieces[(state % pieces.len() as u64) as usize]);
            }
            if state & 3 != 0 {
                text.push('}');
            }
            let general = parse_flat(text.as_bytes());
            let program = Program::parse(text.as_bytes());
            match (&general, &program) {
                (Ok(code), Ok(p)) => assert_eq!(&flat(p), code, "{text:?}"),
                (Err(_), Err(_)) => {}
                _ => panic!("{text:?}: {general:?} frente a {program:?}"),
            }
        }
    }

    #[test]
    fn repeated_segments_share_forms() {
        let step = "dup 0 gt { 1 add } if ";
        let src = format!("{{ {} }}", step.repeat(50));
        let program = Program::parse(src.as_bytes()).unwrap();
        assert_eq!(program.segment_count(), 50);
        assert_eq!(program.forms.len(), 1);
    }

    #[test]
    fn irregular_text_falls_back_to_general_reader() {
        for src in [
            "1 { 2 } if",
            "{ 1 } 2",
            "{ { 1 } }",
            "{ 1 2 } }",
            "{ {1} if",
        ] {
            assert!(parse_by_text(src.as_bytes()).is_none(), "{src}");
        }
        assert!(Program::parse(b"{ 1 } 2").is_err());
        assert!(Program::parse(b"{ { 1 } }").is_err());
        assert!(Program::parse(b"{ 1 2 } }").is_err());
        let op = crate::function::Op::Add;
        assert_eq!(
            flat(&Program::parse(b"{ 1 2 add }").unwrap())[2],
            Instr::Op(op)
        );
    }
}
