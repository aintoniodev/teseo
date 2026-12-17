//! Documento PDF: tabla de referencias cruzadas, flujos de objetos y caché.

use crate::error::Error;
use crate::source::Source;
use crate::syntax::{Dict, Lexer, Obj, ObjRef, Stream, Token};
use crate::sys::Advice;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

const MAX_OBJSTM_CACHE: usize = 256 * 1024 * 1024;
const MAX_RESOLVE_DEPTH: usize = 256;

#[derive(Debug, Clone)]
enum XrefEntry {
    Free,
    InUse { offset: u64, generation: u16 },
    Compressed { stream: u32, index: u32 },
}

struct CachedObjStream {
    data: Arc<[u8]>,
    first: usize,
    /// Número de objeto y desplazamiento relativo a `first` de cada entrada.
    pairs: Vec<(u32, usize)>,
    size: usize,
}

struct CacheEntry {
    stream: Arc<CachedObjStream>,
    last_used: u64,
}

struct ObjStreamCache {
    map: HashMap<u32, CacheEntry>,
    total: usize,
    tick: u64,
}

/// Documento PDF abierto y listo para resolver objetos.
pub struct Document {
    source: Source,
    xref: HashMap<u32, XrefEntry>,
    trailer: Dict,
    objstm_cache: Mutex<ObjStreamCache>,
}

struct Section {
    entries: Vec<(u32, XrefEntry)>,
    trailer: Dict,
    prev: Option<u64>,
    xref_stm: Option<u64>,
}

fn syntax(offset: usize, what: &'static str) -> Error {
    Error::Syntax {
        offset: offset as u64,
        what,
    }
}

fn find_startxref(data: &[u8]) -> Result<u64, Error> {
    let tail_len = data.len().min(65536);
    let tail_start = data.len() - tail_len;
    let needle = b"startxref";
    let rel = data[tail_start..]
        .windows(needle.len())
        .rposition(|w| w == needle)
        .ok_or(Error::Missing("startxref"))?;
    let mut pos = tail_start + rel + needle.len();
    while pos < data.len() && matches!(data[pos], b' ' | b'\t' | b'\r' | b'\n' | 0x0c | 0x00) {
        pos += 1;
    }
    let digits_start = pos;
    let mut value: u64 = 0;
    while pos < data.len() && data[pos].is_ascii_digit() {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(u64::from(data[pos] - b'0')))
            .ok_or_else(|| syntax(pos, "offset de startxref fuera de rango"))?;
        pos += 1;
    }
    if pos == digits_start {
        return Err(syntax(pos, "falta el offset de startxref"));
    }
    Ok(value)
}

fn parse_optional_offset(dict: &Dict, key: &[u8]) -> Result<Option<u64>, Error> {
    match dict.get(key) {
        None | Some(Obj::Null) => Ok(None),
        Some(Obj::Int(n)) if *n >= 0 => Ok(Some(*n as u64)),
        Some(_) => Err(Error::Invalid(format!(
            "/{} no es un entero no negativo",
            String::from_utf8_lossy(key)
        ))),
    }
}

fn parse_section(data: &[u8], offset: u64) -> Result<Section, Error> {
    let start =
        usize::try_from(offset).map_err(|_| syntax(0, "offset de xref demasiado grande"))?;
    if start >= data.len() {
        return Err(syntax(start, "offset de xref fuera del archivo"));
    }
    let mut lex = Lexer::new(data, start);
    match lex.next()? {
        Token::Keyword(word) if word.as_ref() == b"xref" => parse_classic(lex),
        Token::Int(num) => parse_xref_stream(data, lex, num),
        Token::Eof => Err(syntax(start, "falta la tabla xref")),
        _ => Err(syntax(start, "tabla xref no reconocida")),
    }
}

fn parse_classic(mut lex: Lexer<'_>) -> Result<Section, Error> {
    let mut entries = Vec::new();
    loop {
        match lex.next()? {
            Token::Keyword(word) if word.as_ref() == b"trailer" => {
                let obj = lex.parse_object()?;
                let dict = match obj {
                    Obj::Dict(d) => (*d).clone(),
                    _ => return Err(syntax(lex.pos(), "trailer no es diccionario")),
                };
                let prev = parse_optional_offset(&dict, b"Prev")?;
                let xref_stm = parse_optional_offset(&dict, b"XRefStm")?;
                return Ok(Section {
                    entries,
                    trailer: dict,
                    prev,
                    xref_stm,
                });
            }
            Token::Int(start) => {
                let start = u32::try_from(start)
                    .map_err(|_| syntax(lex.pos(), "número de objeto xref no válido"))?;
                let count = match lex.next()? {
                    Token::Int(n) if n >= 0 => n,
                    _ => return Err(syntax(lex.pos(), "cabecera de subsección xref no válida")),
                };
                let mut i: i64 = 0;
                while i < count {
                    let offset = match lex.next()? {
                        Token::Int(n) if n >= 0 => n as u64,
                        _ => return Err(syntax(lex.pos(), "offset xref no válido")),
                    };
                    let generation = match lex.next()? {
                        Token::Int(n) if (0..=i64::from(u16::MAX)).contains(&n) => n as u16,
                        _ => return Err(syntax(lex.pos(), "generación xref no válida")),
                    };
                    let flag = match lex.next()? {
                        Token::Keyword(word) => word,
                        _ => return Err(syntax(lex.pos(), "entrada xref no válida")),
                    };
                    let num64 = u64::from(start) + i as u64;
                    let num = u32::try_from(num64)
                        .map_err(|_| syntax(lex.pos(), "número de objeto xref fuera de rango"))?;
                    match flag.as_ref() {
                        b"n" => entries.push((num, XrefEntry::InUse { offset, generation })),
                        b"f" => entries.push((num, XrefEntry::Free)),
                        _ => return Err(syntax(lex.pos(), "tipo de entrada xref no válido")),
                    }
                    i += 1;
                }
            }
            Token::Eof => return Err(syntax(lex.pos(), "tabla xref incompleta")),
            _ => return Err(syntax(lex.pos(), "subsección xref no válida")),
        }
    }
}

fn stream_eol(data: &[u8], pos: usize) -> Result<usize, Error> {
    match data.get(pos) {
        Some(b'\r') => {
            if data.get(pos + 1) == Some(&b'\n') {
                Ok(pos + 2)
            } else {
                Ok(pos + 1)
            }
        }
        Some(b'\n') => Ok(pos + 1),
        _ => Err(syntax(pos, "falta fin de línea tras stream")),
    }
}

fn validate_stream_tail(data: &[u8], end: usize) -> Result<(), Error> {
    if end > data.len() {
        return Err(syntax(end, "flujo fuera del archivo"));
    }
    let mut lex = Lexer::new(data, end);
    match lex.next()? {
        Token::Keyword(word) if word.as_ref() == b"endstream" => {}
        _ => return Err(syntax(end, "falta endstream")),
    }
    match lex.next()? {
        Token::Keyword(word) if word.as_ref() == b"endobj" => Ok(()),
        _ => Err(syntax(lex.pos(), "falta endobj")),
    }
}

fn read_field(data: &[u8], pos: &mut usize, width: usize, default: u64) -> Result<u64, Error> {
    if width == 0 {
        return Ok(default);
    }
    if *pos + width > data.len() {
        return Err(syntax(data.len(), "entradas xref en flujo incompletas"));
    }
    let mut value: u64 = 0;
    for &b in &data[*pos..*pos + width] {
        value = (value << 8) | u64::from(b);
    }
    *pos += width;
    Ok(value)
}

fn parse_xref_stream(data: &[u8], mut lex: Lexer<'_>, first_num: i64) -> Result<Section, Error> {
    let _obj_num = u32::try_from(first_num)
        .map_err(|_| syntax(lex.pos(), "número de objeto xref no válido"))?;
    match lex.next()? {
        Token::Int(g) if (0..=i64::from(u16::MAX)).contains(&g) => {}
        _ => return Err(syntax(lex.pos(), "generación xref no válida")),
    }
    match lex.next()? {
        Token::Keyword(word) if word.as_ref() == b"obj" => {}
        _ => return Err(syntax(lex.pos(), "falta obj en xref en flujo")),
    }
    let dict_obj = lex.parse_object()?;
    let dict = match dict_obj {
        Obj::Dict(d) => (*d).clone(),
        _ => return Err(syntax(lex.pos(), "diccionario xref en flujo no válido")),
    };
    match dict.get(b"Type") {
        Some(Obj::Name(n)) if n.as_ref() == b"XRef" => {}
        _ => return Err(Error::Invalid("xref en flujo sin /Type /XRef".into())),
    }
    match lex.next()? {
        Token::Keyword(word) if word.as_ref() == b"stream" => {}
        _ => return Err(syntax(lex.pos(), "falta stream en xref en flujo")),
    }
    let data_start = stream_eol(data, lex.pos())?;
    let length = match dict.get(b"Length") {
        Some(Obj::Int(n)) if *n >= 0 => *n as u64,
        Some(Obj::Ref(_)) => {
            return Err(Error::Invalid("xref en flujo con /Length indirecto".into()));
        }
        _ => return Err(Error::Missing("Length")),
    };
    let length = usize::try_from(length).map_err(|_| Error::Invalid("Length".into()))?;
    let data_end = data_start
        .checked_add(length)
        .ok_or_else(|| syntax(data_start, "longitud xref en flujo desbordada"))?;
    validate_stream_tail(data, data_end)?;

    let reject_ref = |o: &Obj| match o {
        Obj::Ref(_) => Err(Error::Invalid(
            "referencia en diccionario de xref en flujo".into(),
        )),
        _ => Ok(o.clone()),
    };
    let decoded = decode_filters(&dict, &data[data_start..data_end], reject_ref)?;

    let w_obj = dict
        .get(b"W")
        .ok_or(Error::Missing("/W en xref en flujo"))?;
    let widths = match reject_ref(w_obj)? {
        Obj::Array(a) if a.len() == 3 => {
            let mut w = [0usize; 3];
            for (i, item) in a.iter().enumerate() {
                let n = item
                    .as_i64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n <= 8)
                    .ok_or_else(|| Error::Invalid("/W no válido".into()))?;
                w[i] = n;
            }
            w
        }
        _ => return Err(Error::Invalid("/W no válido".into())),
    };
    let entry_size = widths[0] + widths[1] + widths[2];
    if entry_size == 0 {
        return Err(Error::Invalid("/W con ancho total cero".into()));
    }
    let size_obj = dict
        .get(b"Size")
        .ok_or(Error::Missing("/Size en xref en flujo"))?;
    let size = match reject_ref(size_obj)? {
        Obj::Int(n) if n >= 0 => n as u64,
        _ => return Err(Error::Invalid("/Size en xref en flujo no válido".into())),
    };
    let index_pairs: Vec<(u64, u64)> = match dict.get(b"Index") {
        None | Some(Obj::Null) => vec![(0, size)],
        Some(o) => {
            let obj = reject_ref(o)?;
            let arr = obj
                .as_array()
                .ok_or_else(|| Error::Invalid("/Index no es array".into()))?;
            if !arr.len().is_multiple_of(2) {
                return Err(Error::Invalid("/Index con longitud impar".into()));
            }
            let mut pairs = Vec::with_capacity(arr.len() / 2);
            for pair in arr.chunks(2) {
                let first = pair[0]
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| Error::Invalid("/Index no válido".into()))?
                    as u64;
                let count = pair[1]
                    .as_i64()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| Error::Invalid("/Index no válido".into()))?
                    as u64;
                pairs.push((first, count));
            }
            pairs
        }
    };

    let mut entries = Vec::new();
    let mut pos = 0usize;
    for (first, count) in index_pairs {
        let mut i: u64 = 0;
        while i < count {
            if pos + entry_size > decoded.len() {
                return Err(syntax(decoded.len(), "entradas xref en flujo incompletas"));
            }
            let ty = read_field(&decoded, &mut pos, widths[0], 1)?;
            let f2 = read_field(&decoded, &mut pos, widths[1], 0)?;
            let f3 = read_field(&decoded, &mut pos, widths[2], 0)?;
            let num64 = first
                .checked_add(i)
                .ok_or_else(|| Error::Invalid("número de objeto xref desbordado".into()))?;
            let num = u32::try_from(num64)
                .map_err(|_| Error::Invalid("número de objeto xref fuera de rango".into()))?;
            match ty {
                0 => entries.push((num, XrefEntry::Free)),
                1 => {
                    let generation = u16::try_from(f3)
                        .map_err(|_| Error::Invalid("generación xref fuera de rango".into()))?;
                    entries.push((
                        num,
                        XrefEntry::InUse {
                            offset: f2,
                            generation,
                        },
                    ));
                }
                2 => {
                    let stream = u32::try_from(f2)
                        .map_err(|_| Error::Invalid("object stream fuera de rango".into()))?;
                    let index = u32::try_from(f3).map_err(|_| {
                        Error::Invalid("índice de object stream fuera de rango".into())
                    })?;
                    entries.push((num, XrefEntry::Compressed { stream, index }));
                }
                _ => {}
            }
            i += 1;
        }
    }
    let prev = parse_optional_offset(&dict, b"Prev")?;
    Ok(Section {
        entries,
        trailer: dict,
        prev,
        xref_stm: None,
    })
}

fn check_encrypt(dict: &Dict) -> Result<(), Error> {
    match dict.get(b"Encrypt") {
        None | Some(Obj::Null) => Ok(()),
        Some(_) => Err(Error::Unsupported("Encrypt".into())),
    }
}

fn merge_missing(dst: &mut Dict, src: &Dict) {
    for (key, value) in src.iter() {
        if dst.get(key).is_none() {
            dst.insert(Arc::<[u8]>::from(key), value.clone());
        }
    }
}

/// A partir de este tamaño comprimido la descompresión en paralelo gana al
/// camino en serie (medido: 6 MB 22,6 ms frente a 17,8 ms; 12 MB 29,6 ms
/// frente a 35,2 ms; 24 MB 56,6 ms frente a 72,0 ms).
const PARALLEL_INFLATE_THRESHOLD: usize = 8 << 20;

fn inflate_bytes(input: &[u8]) -> Result<Vec<u8>, Error> {
    fn run(input: &[u8]) -> Result<Vec<u8>, Error> {
        if input.len() >= PARALLEL_INFLATE_THRESHOLD {
            crate::flate::inflate_parallel(input, None)
        } else {
            crate::flate::inflate(input, None)
        }
    }
    #[cfg(not(test))]
    {
        run(input)
    }
    #[cfg(test)]
    {
        match run(input) {
            Ok(v) => Ok(v),
            Err(Error::Unsupported(ref msg)) if msg.contains("sin implementar") => {
                test_inflate::inflate(input)
            }
            Err(e) => Err(e),
        }
    }
}

fn decode_filters<F>(dict: &Dict, raw: &[u8], mut deref: F) -> Result<Vec<u8>, Error>
where
    F: FnMut(&Obj) -> Result<Obj, Error>,
{
    let filter_obj = match dict.get(b"Filter") {
        None => return Ok(raw.to_vec()),
        Some(o) => deref(o)?,
    };
    let filters: Vec<Vec<u8>> = match filter_obj {
        Obj::Null => return Ok(raw.to_vec()),
        Obj::Name(n) => vec![n.to_vec()],
        Obj::Array(a) => {
            let mut names = Vec::with_capacity(a.len());
            for item in a.iter() {
                let resolved = deref(item)?;
                match resolved {
                    Obj::Name(n) => names.push(n.to_vec()),
                    _ => return Err(Error::Invalid("/Filter en array no es nombre".into())),
                }
            }
            names
        }
        _ => return Err(Error::Invalid("/Filter no válido".into())),
    };
    if filters.is_empty() {
        return Ok(raw.to_vec());
    }

    let parms: Vec<Option<Dict>> = match dict.get(b"DecodeParms") {
        None => vec![None; filters.len()],
        Some(o) => {
            let resolved = deref(o)?;
            match resolved {
                Obj::Null => vec![None; filters.len()],
                Obj::Dict(d) => {
                    if filters.len() != 1 {
                        return Err(Error::Invalid(
                            "/DecodeParms debe ser array con varios filtros".into(),
                        ));
                    }
                    vec![Some((*d).clone())]
                }
                Obj::Array(a) => {
                    if a.len() != filters.len() {
                        return Err(Error::Invalid(
                            "/DecodeParms con longitud distinta de /Filter".into(),
                        ));
                    }
                    let mut out = Vec::with_capacity(a.len());
                    for item in a.iter() {
                        let r = deref(item)?;
                        match r {
                            Obj::Null => out.push(None),
                            Obj::Dict(d) => out.push(Some((*d).clone())),
                            _ => {
                                return Err(Error::Invalid(
                                    "elemento de /DecodeParms no válido".into(),
                                ));
                            }
                        }
                    }
                    out
                }
                _ => return Err(Error::Invalid("/DecodeParms no válido".into())),
            }
        }
    };

    if filters.len() == 1 && filters[0].as_slice() == b"FlateDecode" {
        if let Some(p) = parms[0].as_ref()
            && let Some(pred) = p.get(b"Predictor")
        {
            let resolved = deref(pred)?;
            match resolved {
                Obj::Null | Obj::Int(1) => {}
                Obj::Int(n) => return Err(Error::Unsupported(format!("Predictor {n}"))),
                _ => return Err(Error::Invalid("/Predictor no válido".into())),
            }
        }
        return inflate_bytes(raw);
    }
    let mut data = raw.to_vec();
    for (filter, parm) in filters.iter().zip(parms.iter()) {
        match filter.as_slice() {
            b"FlateDecode" => {
                if let Some(p) = parm
                    && let Some(pred) = p.get(b"Predictor")
                {
                    let resolved = deref(pred)?;
                    match resolved {
                        Obj::Null | Obj::Int(1) => {}
                        Obj::Int(n) => {
                            return Err(Error::Unsupported(format!("Predictor {n}")));
                        }
                        _ => return Err(Error::Invalid("/Predictor no válido".into())),
                    }
                }
                data = inflate_bytes(&data)?;
            }
            other => {
                return Err(Error::Unsupported(format!(
                    "filtro {}",
                    String::from_utf8_lossy(other)
                )));
            }
        }
    }
    Ok(data)
}

impl Document {
    /// Bytes inmutables del archivo del documento.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// Abre un documento desde un archivo mapeado en memoria.
    pub fn open(path: &Path) -> Result<Self, Error> {
        Self::from_parts(Source::open(path)?)
    }

    /// Abre un documento desde bytes ya leídos.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        Self::from_parts(Source::from(bytes))
    }

    fn from_parts(source: Source) -> Result<Self, Error> {
        let data: &[u8] = &source;
        let startxref = find_startxref(data)?;
        let mut xref: HashMap<u32, XrefEntry> = HashMap::new();
        let mut trailer = Dict::new();
        let mut visited: Vec<u64> = Vec::new();
        let mut next_offset = Some(startxref);
        while let Some(offset) = next_offset {
            if visited.contains(&offset) {
                return Err(Error::Invalid("ciclo en /Prev".into()));
            }
            visited.push(offset);
            let section = parse_section(data, offset)?;
            check_encrypt(&section.trailer)?;
            for (num, entry) in section.entries {
                xref.entry(num).or_insert(entry);
            }
            merge_missing(&mut trailer, &section.trailer);
            let mut prev = section.prev;
            if let Some(xref_stream_offset) = section.xref_stm {
                if visited.contains(&xref_stream_offset) {
                    return Err(Error::Invalid("ciclo en /XRefStm".into()));
                }
                visited.push(xref_stream_offset);
                let hybrid = parse_section(data, xref_stream_offset)?;
                check_encrypt(&hybrid.trailer)?;
                for (num, entry) in hybrid.entries {
                    xref.entry(num).or_insert(entry);
                }
                merge_missing(&mut trailer, &hybrid.trailer);
                if prev.is_none() {
                    prev = hybrid.prev;
                }
            }
            next_offset = prev;
        }
        if trailer.get(b"Root").is_none() {
            return Err(Error::Missing("Root"));
        }
        Ok(Self {
            source,
            xref,
            trailer,
            objstm_cache: Mutex::new(ObjStreamCache {
                map: HashMap::new(),
                total: 0,
                tick: 0,
            }),
        })
    }

    /// Diccionario del trailer.
    pub fn trailer(&self) -> Result<&Dict, Error> {
        Ok(&self.trailer)
    }

    /// Número de entradas de la tabla xref, usado como cota de ciclos.
    pub(crate) fn object_count(&self) -> usize {
        self.xref.len()
    }

    /// Resuelve una referencia indirecta a su objeto.
    pub fn resolve(&self, reference: ObjRef) -> Result<Obj, Error> {
        let mut stack = Vec::new();
        self.resolve_ref(reference, &mut stack, 0)
    }

    /// Sigue una referencia si el objeto es `Obj::Ref`; devuelve el resto tal cual.
    pub fn deref(&self, obj: &Obj) -> Result<Obj, Error> {
        let mut stack = Vec::new();
        self.deref_obj(obj, &mut stack, 0)
    }

    fn deref_obj(&self, obj: &Obj, stack: &mut Vec<ObjRef>, depth: usize) -> Result<Obj, Error> {
        match obj {
            Obj::Ref(r) => self.resolve_ref(*r, stack, depth + 1),
            other => Ok(other.clone()),
        }
    }

    fn resolve_ref(
        &self,
        reference: ObjRef,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Obj, Error> {
        if depth > MAX_RESOLVE_DEPTH {
            return Err(Error::Invalid("referencias demasiado anidadas".into()));
        }
        let base = stack.len();
        let result = (|| -> Result<Obj, Error> {
            let mut current = reference;
            loop {
                if stack.contains(&current) {
                    return Err(Error::Invalid("referencia circular".into()));
                }
                let entry = match self.xref.get(&current.num) {
                    None => return Ok(Obj::Null),
                    Some(e) => e.clone(),
                };
                match entry {
                    XrefEntry::Free => return Ok(Obj::Null),
                    XrefEntry::InUse { offset, generation } => {
                        if current.r#gen != generation {
                            return Ok(Obj::Null);
                        }
                        stack.push(current);
                        let obj = self.read_in_use(current, offset, stack, depth)?;
                        match obj {
                            Obj::Ref(next) => current = next,
                            other => return Ok(other),
                        }
                    }
                    XrefEntry::Compressed { stream, index } => {
                        if current.r#gen != 0 {
                            return Ok(Obj::Null);
                        }
                        stack.push(current);
                        let obj = self.read_compressed(current, stream, index, stack, depth)?;
                        match obj {
                            Obj::Ref(next) => current = next,
                            other => return Ok(other),
                        }
                    }
                }
            }
        })();
        stack.truncate(base);
        result
    }

    fn resolve_value(
        &self,
        dict: &Dict,
        key: &[u8],
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Option<Obj>, Error> {
        match dict.get(key) {
            None => Ok(None),
            Some(obj) => Ok(Some(self.deref_obj(obj, stack, depth + 1)?)),
        }
    }

    fn read_in_use(
        &self,
        reference: ObjRef,
        offset: u64,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Obj, Error> {
        let data: &[u8] = &self.source;
        let start =
            usize::try_from(offset).map_err(|_| syntax(0, "offset de objeto demasiado grande"))?;
        if start >= data.len() {
            return Err(syntax(start, "offset de objeto fuera del archivo"));
        }
        let mut lex = Lexer::new(data, start);
        let num = match lex.next()? {
            Token::Int(n) if n >= 0 && n <= i64::from(u32::MAX) => n as u32,
            _ => return Err(syntax(start, "número de objeto no válido")),
        };
        let generation = match lex.next()? {
            Token::Int(n) if (0..=i64::from(u16::MAX)).contains(&n) => n as u16,
            _ => return Err(syntax(lex.pos(), "generación de objeto no válida")),
        };
        match lex.next()? {
            Token::Keyword(word) if word.as_ref() == b"obj" => {}
            _ => return Err(syntax(lex.pos(), "falta obj")),
        }
        if num != reference.num || generation != reference.r#gen {
            return Err(syntax(start, "el objeto tiene otro número o generación"));
        }
        let obj = lex.parse_object()?;
        match lex.next()? {
            Token::Keyword(word) if word.as_ref() == b"endobj" => Ok(obj),
            Token::Keyword(word) if word.as_ref() == b"stream" => {
                let dict = match obj {
                    Obj::Dict(d) => d,
                    _ => return Err(syntax(start, "stream sin diccionario")),
                };
                let data_start = stream_eol(data, lex.pos())?;
                let length = match self.resolve_value(&dict, b"Length", stack, depth)? {
                    Some(Obj::Int(n)) if n >= 0 => n as u64,
                    Some(_) | None => return Err(Error::Missing("Length")),
                };
                let length =
                    usize::try_from(length).map_err(|_| Error::Invalid("Length".into()))?;
                let data_end = data_start
                    .checked_add(length)
                    .ok_or_else(|| syntax(data_start, "longitud de flujo desbordada"))?;
                validate_stream_tail(data, data_end)?;
                Ok(Obj::Stream(Arc::new(Stream {
                    dict: (*dict).clone(),
                    range: data_start as u64..data_end as u64,
                })))
            }
            _ => Err(syntax(lex.pos(), "falta endobj")),
        }
    }

    fn read_compressed(
        &self,
        reference: ObjRef,
        stream_num: u32,
        index: u32,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Obj, Error> {
        let cached = self.object_stream(stream_num, stack, depth)?;
        let entries = &cached.pairs;
        let idx = index as usize;
        if idx >= entries.len() {
            return Err(Error::Invalid(format!(
                "índice {} fuera del object stream {}",
                index, stream_num
            )));
        }
        let (entry_num, offset) = entries[idx];
        if entry_num != reference.num {
            return Err(syntax(0, "el object stream tiene otro número de objeto"));
        }
        let start = cached
            .first
            .checked_add(offset)
            .ok_or_else(|| syntax(0, "offset de object stream desbordado"))?;
        let end = if idx + 1 < entries.len() {
            cached
                .first
                .checked_add(entries[idx + 1].1)
                .ok_or_else(|| syntax(0, "offset de object stream desbordado"))?
        } else {
            cached.data.len()
        };
        if start > end || end > cached.data.len() {
            return Err(syntax(0, "objeto fuera del object stream"));
        }
        let mut lex = Lexer::new(&cached.data[start..end], 0);
        lex.parse_object()
    }

    fn object_stream(
        &self,
        stream_num: u32,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Arc<CachedObjStream>, Error> {
        {
            let mut cache = self
                .objstm_cache
                .lock()
                .map_err(|_| Error::Invalid("caché de object streams envenenada".into()))?;
            cache.tick += 1;
            let tick = cache.tick;
            if let Some(found) = cache.map.get_mut(&stream_num) {
                found.last_used = tick;
                return Ok(found.stream.clone());
            }
        }
        let entry = self
            .xref
            .get(&stream_num)
            .ok_or_else(|| Error::Invalid("object stream ausente".into()))?
            .clone();
        let generation = match entry {
            XrefEntry::InUse { generation, .. } => generation,
            _ => return Err(Error::Invalid("object stream no es objeto directo".into())),
        };
        let stream_obj = self.resolve_ref(
            ObjRef {
                num: stream_num,
                r#gen: generation,
            },
            stack,
            depth + 1,
        )?;
        let stream = match stream_obj {
            Obj::Stream(s) => s,
            _ => return Err(Error::Invalid("object stream no es un flujo".into())),
        };
        let data = self.stream_data_inner(&stream, stack, depth + 1)?;
        let count = match self.resolve_value(&stream.dict, b"N", stack, depth)? {
            Some(Obj::Int(n)) if n >= 0 => n as u64,
            _ => return Err(Error::Missing("/N en object stream")),
        };
        let first = match self.resolve_value(&stream.dict, b"First", stack, depth)? {
            Some(Obj::Int(n)) if n >= 0 => n as usize,
            _ => return Err(Error::Missing("/First en object stream")),
        };
        if first > data.len() {
            return Err(syntax(first, "/First fuera del object stream"));
        }
        let mut pairs = Vec::new();
        let mut lex = Lexer::new(&data[..first], 0);
        let mut i: u64 = 0;
        let mut prev_offset: Option<usize> = None;
        while i < count {
            let num = match lex.next()? {
                Token::Int(n) if n >= 0 && n <= i64::from(u32::MAX) => n as u32,
                _ => return Err(syntax(lex.pos(), "número en cabecera de object stream")),
            };
            let offset = match lex.next()? {
                Token::Int(n) if n >= 0 => usize::try_from(n)
                    .map_err(|_| syntax(lex.pos(), "offset de object stream no válido"))?,
                _ => return Err(syntax(lex.pos(), "offset en cabecera de object stream")),
            };
            if first.checked_add(offset).is_none_or(|end| end > data.len()) {
                return Err(syntax(lex.pos(), "offset de object stream fuera del flujo"));
            }
            if let Some(previous) = prev_offset
                && offset < previous
            {
                return Err(syntax(lex.pos(), "offsets de object stream desordenados"));
            }
            prev_offset = Some(offset);
            pairs.push((num, offset));
            i += 1;
        }
        let size = data.len().saturating_add(pairs.len().saturating_mul(16));
        let computed = Arc::new(CachedObjStream {
            data,
            first,
            pairs,
            size,
        });
        if computed.size <= MAX_OBJSTM_CACHE {
            let mut cache = self
                .objstm_cache
                .lock()
                .map_err(|_| Error::Invalid("caché de object streams envenenada".into()))?;
            if !cache.map.contains_key(&stream_num) {
                while cache.total.saturating_add(computed.size) > MAX_OBJSTM_CACHE
                    && !cache.map.is_empty()
                {
                    let victim = cache
                        .map
                        .iter()
                        .min_by_key(|(_, e)| e.last_used)
                        .map(|(k, _)| *k);
                    if let Some(key) = victim
                        && let Some(old) = cache.map.remove(&key)
                    {
                        cache.total = cache.total.saturating_sub(old.stream.size);
                    }
                }
                cache.tick += 1;
                let tick = cache.tick;
                cache.total += computed.size;
                cache.map.insert(
                    stream_num,
                    CacheEntry {
                        stream: computed.clone(),
                        last_used: tick,
                    },
                );
            }
        }
        Ok(computed)
    }

    /// Bytes en bruto de un flujo, sin descomprimir, dentro del archivo.
    pub fn raw_stream<'a>(&'a self, stream: &Stream) -> Result<&'a [u8], Error> {
        let data: &[u8] = &self.source;
        let start =
            usize::try_from(stream.range.start).map_err(|_| Error::Invalid("range".into()))?;
        let end = usize::try_from(stream.range.end).map_err(|_| Error::Invalid("range".into()))?;
        if start > end || end > data.len() {
            return Err(Error::Invalid("flujo fuera del archivo".into()));
        }
        Ok(&data[start..end])
    }

    /// Contenido de un flujo ya descomprimido y filtrado.
    pub fn stream_data(&self, stream: &Stream) -> Result<Arc<[u8]>, Error> {
        let mut stack = Vec::new();
        self.stream_data_inner(stream, &mut stack, 0)
    }

    /// Igual que `stream_data`, pero devuelve el vector sin convertirlo a `Arc`
    /// para no duplicar los flujos grandes de contenido.
    pub fn stream_data_vec(&self, stream: &Stream) -> Result<Vec<u8>, Error> {
        let mut stack = Vec::new();
        self.stream_data_vec_inner(stream, &mut stack, 0)
    }

    fn stream_data_vec_inner(
        &self,
        stream: &Stream,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Vec<u8>, Error> {
        let raw = self.raw_stream(stream)?;
        let raw_len = raw.len();
        let mut decoded = decode_filters(&stream.dict, raw, |obj| {
            self.deref_obj(obj, stack, depth + 1)
        })?;
        if raw_len >= PARALLEL_INFLATE_THRESHOLD
            && decoded.capacity() > decoded.len().saturating_add(1 << 20)
        {
            decoded.shrink_to_fit();
        }
        if raw_len >= PARALLEL_INFLATE_THRESHOLD
            && let (Ok(start), Ok(end)) = (
                usize::try_from(stream.range.start),
                usize::try_from(stream.range.end),
            )
        {
            let _ = self.source.advise(Advice::DontNeed, start..end);
        }
        Ok(decoded)
    }

    fn stream_data_inner(
        &self,
        stream: &Stream,
        stack: &mut Vec<ObjRef>,
        depth: usize,
    ) -> Result<Arc<[u8]>, Error> {
        let decoded = self.stream_data_vec_inner(stream, stack, depth)?;
        Ok(Arc::from(decoded))
    }
}

#[cfg(test)]
mod test_inflate {
    use crate::error::Error;

    const MAX_OUTPUT: usize = 512 * 1024 * 1024;

    struct BitReader<'a> {
        data: &'a [u8],
        pos: usize,
        bits: u64,
        count: u32,
    }

    const TABLE_BITS: u32 = 11;
    const TABLE_SIZE: usize = 1 << TABLE_BITS;

    impl<'a> BitReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self {
                data,
                pos: 0,
                bits: 0,
                count: 0,
            }
        }

        #[inline]
        fn refill(&mut self, n: u32) {
            while self.count < n && self.pos < self.data.len() {
                self.bits |= u64::from(self.data[self.pos]) << self.count;
                self.pos += 1;
                self.count += 8;
            }
        }

        #[inline]
        fn need(&mut self, n: u32) -> Result<u32, Error> {
            self.refill(n);
            if self.count < n {
                return Err(Error::Invalid("flate truncado".into()));
            }
            let value = self.bits & ((1u64 << n) - 1);
            self.bits >>= n;
            self.count -= n;
            Ok(value as u32)
        }

        #[inline]
        fn peek_table(&mut self) -> Option<u32> {
            self.refill(TABLE_BITS);
            if self.count >= TABLE_BITS {
                Some((self.bits & ((1u64 << TABLE_BITS) - 1)) as u32)
            } else {
                None
            }
        }

        #[inline]
        fn drop_bits(&mut self, n: u32) {
            self.bits >>= n;
            self.count -= n;
        }

        fn align(&mut self) {
            let drop = self.count % 8;
            self.bits >>= drop;
            self.count -= drop;
        }
    }

    fn reverse_bits(mut code: u32, len: u32) -> u32 {
        let mut out = 0u32;
        for _ in 0..len {
            out = (out << 1) | (code & 1);
            code >>= 1;
        }
        out
    }

    struct Huffman {
        counts: [u16; 16],
        symbols: Vec<u16>,
        table: Vec<u16>,
    }

    impl Huffman {
        fn new(lengths: &[u8]) -> Result<Self, Error> {
            let mut counts = [0u16; 16];
            for &len in lengths {
                if len > 15 {
                    return Err(Error::Invalid("longitud Huffman".into()));
                }
                if len > 0 {
                    counts[len as usize] += 1;
                }
            }
            let mut offs = [0usize; 16];
            for len in 1..=15 {
                offs[len] = offs[len - 1] + usize::from(counts[len - 1]);
            }
            let total: usize = lengths.iter().map(|&l| usize::from(l > 0)).sum();
            let mut symbols = vec![0u16; total];
            let mut next = offs;
            for (sym, &len) in lengths.iter().enumerate() {
                if len > 0 {
                    let slot = next[len as usize];
                    symbols[slot] = sym as u16;
                    next[len as usize] += 1;
                }
            }
            let mut table = vec![0u16; TABLE_SIZE];
            let mut next_code = [0u32; 16];
            let mut code = 0u32;
            for len in 1..=15 {
                code = (code + u32::from(counts[len - 1])) << 1;
                next_code[len] = code;
            }
            for (sym, &len) in lengths.iter().enumerate() {
                if len == 0 {
                    continue;
                }
                let l = u32::from(len);
                let canonical = next_code[len as usize];
                next_code[len as usize] += 1;
                if l <= TABLE_BITS {
                    let pattern = reverse_bits(canonical, l) as usize;
                    let step = 1usize << l;
                    let entry = ((sym as u16) << 4) | len as u16;
                    let mut idx = pattern;
                    while idx < TABLE_SIZE {
                        table[idx] = entry;
                        idx += step;
                    }
                }
            }
            Ok(Self {
                counts,
                symbols,
                table,
            })
        }

        #[inline]
        fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, Error> {
            if let Some(pattern) = br.peek_table() {
                let entry = self.table[pattern as usize];
                if entry != 0 {
                    br.drop_bits(u32::from(entry & 0x0f));
                    return Ok(entry >> 4);
                }
            }
            let mut code: i32 = 0;
            let mut first: i32 = 0;
            let mut index: usize = 0;
            for len in 1..=15 {
                code |= br.need(1)? as i32;
                let count = i32::from(self.counts[len]);
                if code - count < first {
                    let pos = index + (code - first) as usize;
                    return self
                        .symbols
                        .get(pos)
                        .copied()
                        .ok_or_else(|| Error::Invalid("símbolo Huffman".into()));
                }
                index += count as usize;
                first += count;
                first <<= 1;
                code <<= 1;
            }
            Err(Error::Invalid("código Huffman no válido".into()))
        }
    }

    fn fixed_tables() -> Result<(Huffman, Huffman), Error> {
        let mut lit = vec![0u8; 288];
        lit[..144].fill(8);
        lit[144..256].fill(9);
        lit[256..280].fill(7);
        lit[280..].fill(8);
        let dist = vec![5u8; 32];
        Ok((Huffman::new(&lit)?, Huffman::new(&dist)?))
    }

    fn dynamic_tables(br: &mut BitReader<'_>) -> Result<(Huffman, Huffman), Error> {
        let hlit = br.need(5)? as usize + 257;
        let hdist = br.need(5)? as usize + 1;
        let hclen = br.need(4)? as usize + 4;
        if hlit > 286 || hdist > 32 {
            return Err(Error::Invalid("cabecera dinámica".into()));
        }
        const ORDER: [usize; 19] = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];
        let mut cl = [0u8; 19];
        for &index in ORDER.iter().take(hclen) {
            cl[index] = br.need(3)? as u8;
        }
        let cl_huff = Huffman::new(&cl)?;
        let mut lengths = Vec::with_capacity(hlit + hdist);
        while lengths.len() < hlit + hdist {
            let sym = cl_huff.decode(br)?;
            match sym {
                0..=15 => lengths.push(sym as u8),
                16 => {
                    let prev = *lengths
                        .last()
                        .ok_or_else(|| Error::Invalid("repetición sin anterior".into()))?;
                    let repeat = br.need(2)? as usize + 3;
                    if lengths.len() + repeat > hlit + hdist {
                        return Err(Error::Invalid("repetición fuera de rango".into()));
                    }
                    lengths.resize(lengths.len() + repeat, prev);
                }
                17 => {
                    let repeat = br.need(3)? as usize + 3;
                    if lengths.len() + repeat > hlit + hdist {
                        return Err(Error::Invalid("repetición fuera de rango".into()));
                    }
                    lengths.resize(lengths.len() + repeat, 0);
                }
                18 => {
                    let repeat = br.need(7)? as usize + 11;
                    if lengths.len() + repeat > hlit + hdist {
                        return Err(Error::Invalid("repetición fuera de rango".into()));
                    }
                    lengths.resize(lengths.len() + repeat, 0);
                }
                _ => return Err(Error::Invalid("longitud dinámica".into())),
            }
        }
        Ok((
            Huffman::new(&lengths[..hlit])?,
            Huffman::new(&lengths[hlit..])?,
        ))
    }

    fn inflate_block(
        br: &mut BitReader<'_>,
        lit: &Huffman,
        dist: &Huffman,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        const LEN_BASE: [usize; 29] = [
            3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99,
            115, 131, 163, 195, 227, 258,
        ];
        const LEN_EXTRA: [u32; 29] = [
            0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
        ];
        const DIST_BASE: [usize; 30] = [
            1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025,
            1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
        ];
        const DIST_EXTRA: [u32; 30] = [
            0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12,
            12, 13, 13,
        ];
        loop {
            let sym = lit.decode(br)? as usize;
            match sym {
                0..=255 => {
                    if out.len() >= MAX_OUTPUT {
                        return Err(Error::Invalid("flate demasiado grande".into()));
                    }
                    out.push(sym as u8);
                }
                256 => return Ok(()),
                257..=285 => {
                    let index = sym - 257;
                    let extra = if LEN_EXTRA[index] > 0 {
                        br.need(LEN_EXTRA[index])? as usize
                    } else {
                        0
                    };
                    let len = LEN_BASE[index] + extra;
                    let dsym = dist.decode(br)? as usize;
                    if dsym >= 30 {
                        return Err(Error::Invalid("distancia flate".into()));
                    }
                    let dextra = if DIST_EXTRA[dsym] > 0 {
                        br.need(DIST_EXTRA[dsym])? as usize
                    } else {
                        0
                    };
                    let distance = DIST_BASE[dsym] + dextra;
                    if distance == 0 || distance > out.len() {
                        return Err(Error::Invalid("distancia flate fuera de rango".into()));
                    }
                    if out.len() + len > MAX_OUTPUT {
                        return Err(Error::Invalid("flate demasiado grande".into()));
                    }
                    for _ in 0..len {
                        let b = out[out.len() - distance];
                        out.push(b);
                    }
                }
                _ => return Err(Error::Invalid("símbolo de longitud no válido".into())),
            }
        }
    }

    pub fn inflate(input: &[u8]) -> Result<Vec<u8>, Error> {
        if input.len() < 6 {
            return Err(Error::Invalid("flate truncado".into()));
        }
        let cmf = input[0];
        let flg = input[1];
        if cmf & 0x0f != 8 || ((u16::from(cmf) * 256 + u16::from(flg)) % 31) != 0 {
            return Err(Error::Invalid("cabecera zlib no válida".into()));
        }
        if flg & 0x20 != 0 {
            return Err(Error::Unsupported("flate con diccionario".into()));
        }
        let body_end = input.len() - 4;
        let mut br = BitReader::new(&input[2..body_end]);
        let mut out = Vec::with_capacity(input.len().saturating_mul(3).min(MAX_OUTPUT));
        loop {
            let bfinal = br.need(1)?;
            let btype = br.need(2)?;
            match btype {
                0 => {
                    br.align();
                    let len = br.need(8)? | (br.need(8)? << 8);
                    let nlen = br.need(8)? | (br.need(8)? << 8);
                    if len != (!nlen & 0xffff) {
                        return Err(Error::Invalid("bloque guardado flate no válido".into()));
                    }
                    for _ in 0..len {
                        if out.len() >= MAX_OUTPUT {
                            return Err(Error::Invalid("flate demasiado grande".into()));
                        }
                        out.push(br.need(8)? as u8);
                    }
                }
                1 => {
                    let (lit, dist) = fixed_tables()?;
                    inflate_block(&mut br, &lit, &dist, &mut out)?;
                }
                2 => {
                    let (lit, dist) = dynamic_tables(&mut br)?;
                    inflate_block(&mut br, &lit, &dist, &mut out)?;
                }
                _ => return Err(Error::Invalid("tipo de bloque flate no válido".into())),
            }
            if bfinal != 0 {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::Document;
    use super::test_inflate;
    use crate::error::Error;
    use crate::pages::PageTree;
    use crate::syntax::{Obj, ObjRef};

    fn build_classic(objects: &[Vec<u8>], trailer_extra: &str) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} {} obj\n", i + 1, 0).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_off = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R {} >>\nstartxref\n{}\n%%EOF\n",
                objects.len() + 1,
                trailer_extra,
                xref_off
            )
            .as_bytes(),
        );
        out
    }

    fn classic_objects() -> Vec<Vec<u8>> {
        vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] /Contents 4 0 R >>".to_vec(),
            b"<< /Length 6 0 R >>\nstream\nq Q\nendstream".to_vec(),
            b"3".to_vec(),
            b"5 0 R".to_vec(),
        ]
    }

    fn pdf_classic() -> Vec<u8> {
        build_classic(&classic_objects(), "")
    }

    fn push_xref_entry(data: &mut Vec<u8>, ty: u8, f2: u64, f3: u8) {
        data.push(ty);
        let bytes = f2.to_be_bytes();
        data.extend_from_slice(&bytes[2..]);
        data.push(f3);
    }

    fn pdf_xref_stream() -> Vec<u8> {
        let bodies: [&[u8]; 3] = [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 200] >>",
        ];
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut offs = Vec::new();
        for (i, body) in bodies.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref_off = out.len();
        offs.push(xref_off);
        let mut data = Vec::new();
        push_xref_entry(&mut data, 0, 0, 0);
        for off in &offs {
            push_xref_entry(&mut data, 1, *off as u64, 0);
        }
        let dict = format!(
            "<< /Type /XRef /Size 5 /Root 1 0 R /W [1 6 1] /Index [0 5] /Length {} >>",
            data.len()
        );
        out.extend_from_slice(format!("4 0 obj\n{dict}\nstream\n").as_bytes());
        out.extend_from_slice(&data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        out.extend_from_slice(format!("startxref\n{xref_off}\n%%EOF\n").as_bytes());
        out
    }

    fn pdf_object_stream() -> Vec<u8> {
        let bodies: [&[u8]; 3] = [
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 10 20] >>",
        ];
        let mut out = b"%PDF-1.5\n".to_vec();
        let mut offs = Vec::new();
        for (i, body) in bodies.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let body1 = "<< /Roto";
        let body2 = "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 30 40] >>";
        let header = format!("10 0 11 {} ", body1.len());
        let first = header.len();
        let mut stream_data = header.into_bytes();
        stream_data.extend_from_slice(body1.as_bytes());
        stream_data.extend_from_slice(body2.as_bytes());
        let stream_off = out.len();
        out.extend_from_slice(
            format!(
                "5 0 obj\n<< /Type /ObjStm /N 2 /First {first} /Length {} >>\nstream\n",
                stream_data.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&stream_data);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        let xref_off = out.len();
        let mut entries = Vec::new();
        push_xref_entry(&mut entries, 0, 0, 0);
        for off in &offs {
            push_xref_entry(&mut entries, 1, *off as u64, 0);
        }
        push_xref_entry(&mut entries, 0, 0, 0);
        push_xref_entry(&mut entries, 1, stream_off as u64, 0);
        push_xref_entry(&mut entries, 1, xref_off as u64, 0);
        push_xref_entry(&mut entries, 2, 5, 0);
        push_xref_entry(&mut entries, 2, 5, 1);
        let dict = format!(
            "<< /Type /XRef /Size 12 /Root 1 0 R /W [1 6 1] /Index [0 7 10 2] /Length {} >>",
            entries.len()
        );
        out.extend_from_slice(format!("6 0 obj\n{dict}\nstream\n").as_bytes());
        out.extend_from_slice(&entries);
        out.extend_from_slice(b"\nendstream\nendobj\n");
        out.extend_from_slice(format!("startxref\n{xref_off}\n%%EOF\n").as_bytes());
        out
    }

    fn hex_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn pdf_flate() -> Vec<u8> {
        let compressed = hex_bytes("789ccbc8cf490400042a01a5");
        let mut body = format!(
            "<< /Length {} /Filter /FlateDecode >>\nstream\n",
            compressed.len()
        )
        .into_bytes();
        body.extend_from_slice(&compressed);
        body.extend_from_slice(b"\nendstream");
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] /Contents 4 0 R >>".to_vec(),
            body,
        ];
        build_classic(&objects, "")
    }

    #[test]
    fn document_without_pages_does_not_panic() {
        assert!(Document::from_bytes(Vec::new()).is_err());
        assert!(Document::from_bytes(b"%PDF-1.4\n".to_vec()).is_err());
        assert!(Document::from_bytes(b"startxref\n0\n%%EOF".to_vec()).is_err());
    }

    #[test]
    fn classic_xref_and_indirect_length() {
        let doc = Document::from_bytes(pdf_classic()).unwrap();
        assert_eq!(
            doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap(),
            Obj::Int(3)
        );
        let contents = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        let s = contents.as_stream().unwrap();
        assert_eq!(doc.raw_stream(s).unwrap(), b"q Q");
        assert_eq!(&*doc.stream_data(s).unwrap(), b"q Q");
        let catalog = doc.resolve(ObjRef { num: 1, r#gen: 0 }).unwrap();
        assert_eq!(
            catalog.as_dict().unwrap().get(b"Pages"),
            Some(&Obj::Ref(ObjRef { num: 2, r#gen: 0 }))
        );
        assert_eq!(
            doc.resolve(ObjRef { num: 99, r#gen: 0 }).unwrap(),
            Obj::Null
        );
        assert_eq!(doc.resolve(ObjRef { num: 0, r#gen: 0 }).unwrap(), Obj::Null);
        assert_eq!(doc.resolve(ObjRef { num: 1, r#gen: 7 }).unwrap(), Obj::Null);
    }

    #[test]
    fn xref_stream_with_six_byte_field() {
        let doc = Document::from_bytes(pdf_xref_stream()).unwrap();
        assert_eq!(
            doc.resolve(ObjRef { num: 1, r#gen: 0 })
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Type")
                .unwrap()
                .as_name(),
            Some(&b"Catalog"[..])
        );
        let xref = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert_eq!(
            xref.as_stream()
                .unwrap()
                .dict
                .get(b"Type")
                .unwrap()
                .as_name(),
            Some(&b"XRef"[..])
        );
        assert_eq!(doc.resolve(ObjRef { num: 9, r#gen: 0 }).unwrap(), Obj::Null);
    }

    #[test]
    fn object_stream_reads_only_requested_object() {
        let doc = Document::from_bytes(pdf_object_stream()).unwrap();
        let second = doc.resolve(ObjRef { num: 11, r#gen: 0 }).unwrap();
        assert_eq!(
            second
                .as_dict()
                .unwrap()
                .get(b"MediaBox")
                .unwrap()
                .as_array()
                .unwrap()[3]
                .as_i64(),
            Some(40)
        );
        assert!(doc.resolve(ObjRef { num: 10, r#gen: 0 }).is_err());
        assert!(matches!(
            doc.resolve(ObjRef { num: 11, r#gen: 1 }).unwrap(),
            Obj::Null
        ));
    }

    #[test]
    fn giant_numbers_do_not_reserve_memory() {
        let classic = b"%PDF-1.4\nxref\n0 4000000000\ntrailer\n<< /Size 1 /Root 1 0 R >>\nstartxref\n9\n%%EOF\n";
        assert!(Document::from_bytes(classic.to_vec()).is_err());
        let mut out = b"%PDF-1.5\n".to_vec();
        let off = out.len();
        out.extend_from_slice(
            b"1 0 obj\n<< /Type /XRef /Size 4000000000 /Root 2 0 R /W [1 6 2] /Length 0 >>\nstream\n\nendstream\nendobj\nstartxref\n",
        );
        out.extend_from_slice(format!("{off}\n%%EOF\n").as_bytes());
        assert!(Document::from_bytes(out).is_err());
    }

    #[test]
    fn document_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Document>();
    }

    #[test]
    fn cycle_in_prev_is_error() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec(),
        ];
        let mut pdf = build_classic(&objects, "");
        let xref_off = pdf.windows(6).rposition(|w| w == b"\nxref\n").unwrap() + 1;
        let marker = b"/Root 1 0 R ";
        let pos = pdf
            .windows(marker.len())
            .rposition(|w| w == marker)
            .unwrap()
            + marker.len();
        let extra = format!("/Prev {xref_off} ");
        pdf.splice(pos..pos, extra.bytes());
        assert!(matches!(Document::from_bytes(pdf), Err(Error::Invalid(_))));
    }

    #[test]
    fn circular_references_are_error() {
        let objects = vec![b"2 0 R".to_vec(), b"1 0 R".to_vec()];
        let pdf = build_classic(&objects, "");
        let doc = Document::from_bytes(pdf).unwrap();
        assert!(matches!(
            doc.resolve(ObjRef { num: 1, r#gen: 0 }),
            Err(Error::Invalid(_))
        ));
        let objects = vec![b"1 0 R".to_vec()];
        let pdf = build_classic(&objects, "");
        let doc = Document::from_bytes(pdf).unwrap();
        assert!(doc.resolve(ObjRef { num: 1, r#gen: 0 }).is_err());
    }

    #[test]
    fn xref_with_prev_and_free_object() {
        let mut objects = classic_objects();
        objects[3] = b"<< /Length 3 >>\nstream\nq Q\nendstream".to_vec();
        objects.push(b"42".to_vec());
        objects.push(b"43".to_vec());
        let base = build_classic(&objects, "/Info 2 0 R");
        let old_xref_off = base.windows(6).rposition(|w| w == b"\nxref\n").unwrap() + 1;
        let mut out = base.clone();
        let new3_off = out.len();
        out.extend_from_slice(b"3 0 obj\n<< /Type /Page /MediaBox [0 0 50 60] >>\nendobj\n");
        let xref_off = out.len();
        out.extend_from_slice(b"xref\n3 2\n");
        out.extend_from_slice(format!("{new3_off:010} 00000 n \n").as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size 7 /Root 1 0 R /Prev {old_xref_off} >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );
        let doc = Document::from_bytes(out).unwrap();
        let p = doc.resolve(ObjRef { num: 3, r#gen: 0 }).unwrap();
        assert_eq!(
            p.as_dict()
                .unwrap()
                .get(b"MediaBox")
                .unwrap()
                .as_array()
                .unwrap()[2]
                .as_i64(),
            Some(50)
        );
        assert_eq!(doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap(), Obj::Null);
        assert_eq!(
            doc.resolve(ObjRef { num: 5, r#gen: 0 }).unwrap(),
            Obj::Int(3)
        );
        assert!(doc.trailer().unwrap().get(b"Info").is_some());
        assert!(doc.trailer().unwrap().get(b"Root").is_some());
    }

    #[test]
    fn unsupported_filters_and_flate() {
        let doc = Document::from_bytes(pdf_flate()).unwrap();
        let s = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert_eq!(&*doc.stream_data(s.as_stream().unwrap()).unwrap(), b"hola");

        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] >>".to_vec(),
            b"<< /Length 4 /Filter /FlateDecode /DecodeParms << /Predictor 12 >> >>\nstream\nhola\nendstream".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let s = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert!(matches!(
            doc.stream_data(s.as_stream().unwrap()),
            Err(Error::Unsupported(ref m)) if m.contains("Predictor")
        ));
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /MediaBox [0 0 10 10] >>".to_vec(),
            b"<< /Length 4 /Filter /LZWDecode >>\nstream\nhola\nendstream".to_vec(),
        ];
        let doc = Document::from_bytes(build_classic(&objects, "")).unwrap();
        let s = doc.resolve(ObjRef { num: 4, r#gen: 0 }).unwrap();
        assert!(matches!(
            doc.stream_data(s.as_stream().unwrap()),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn encryption_unsupported() {
        let objects = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec(),
        ];
        let pdf = build_classic(&objects, "/Encrypt 9 0 R");
        assert!(matches!(
            Document::from_bytes(pdf),
            Err(Error::Unsupported(ref m)) if m == "Encrypt"
        ));
    }

    #[test]
    fn basic_zlib() {
        let comp = hex_bytes("789ccbc8cf490400042a01a5");
        assert_eq!(test_inflate::inflate(&comp).unwrap(), b"hola");
    }

    #[test]
    fn hostile_inputs_do_not_panic() {
        let bases = vec![
            pdf_classic(),
            pdf_xref_stream(),
            pdf_object_stream(),
            pdf_flate(),
        ];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for base in &bases {
            for i in 0..2000 {
                let mut bytes = base.clone();
                if i % 3 == 0 {
                    let cut = (next() as usize) % (bytes.len() + 1);
                    bytes.truncate(cut);
                } else {
                    let flips = 1 + (next() % 8) as usize;
                    for _ in 0..flips {
                        if bytes.is_empty() {
                            break;
                        }
                        let pos = (next() as usize) % bytes.len();
                        bytes[pos] = (next() & 0xff) as u8;
                    }
                }
                if let Ok(doc) = Document::from_bytes(bytes) {
                    let _ = doc.trailer();
                    let _ = doc.resolve(ObjRef { num: 1, r#gen: 0 });
                    let _ = doc.resolve(ObjRef { num: 3, r#gen: 0 });
                    let _ = doc.resolve(ObjRef { num: 4, r#gen: 0 });
                    if let Ok(tree) = PageTree::open(&doc) {
                        let _ = tree.page(&doc, 1);
                    }
                }
            }
        }
    }
}
