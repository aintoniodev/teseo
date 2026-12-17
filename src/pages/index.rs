//! Índice estructural del árbol de páginas.
//!
//! Una pasada en paralelo por los object streams deja tablas planas por número
//! de objeto con solo lo que el recorrido necesita: si el objeto es una hoja o
//! un nodo, su `/Count`, sus hijos y los atributos propios que se heredan.

use crate::document::Document;
use crate::geom::Rect;
use crate::pages::Rotate;
use crate::pool;
use crate::syntax::{Dict, Lexer, Obj, ObjRef};
use std::sync::Arc;

const TAG_LEAF: u32 = 1;
const TAG_NODE: u32 = 2;
const NO_ATTRS: u32 = u32::MAX;
/// Tamaño máximo de la tabla plana de registros.
const MAX_INDEX_OBJECTS: u64 = 8_000_000;
const MAX_LEXER_DEPTH: usize = 256;
const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

#[derive(Clone, Copy, Default)]
struct Record {
    kind: u32,
    kids_start: u32,
    kids_len: u32,
    count: u32,
    attrs: u32,
}

/// Atributos de página que se heredan por el camino desde un nodo interno.
#[derive(Clone, Default)]
pub(super) struct NodeAttrs {
    pub media: Option<Rect>,
    pub rotate: Option<Rotate>,
    pub resources: Option<Arc<Dict>>,
}

pub(super) struct NodeRecord<'a> {
    pub count: u32,
    pub kids: &'a [ObjRef],
    pub attrs: Option<&'a NodeAttrs>,
}

pub(super) enum Indexed<'a> {
    Leaf,
    Node(NodeRecord<'a>),
}

/// Tablas del índice: registros por número de objeto, hijos y atributos.
pub(super) struct PageIndex {
    records: Vec<Record>,
    kids: Vec<ObjRef>,
    attrs: Vec<NodeAttrs>,
}

struct OutRecord {
    num: u32,
    kind: u32,
    kids_start: u32,
    kids_len: u32,
    count: u32,
    attrs: u32,
}

#[derive(Default)]
struct StreamOut {
    records: Vec<OutRecord>,
    kids: Vec<ObjRef>,
    attrs: Vec<NodeAttrs>,
}

impl PageIndex {
    /// Busca un registro por número de objeto. Solo contiene entradas que la
    /// xref señala como comprimidas en la secuencia e índice de origen.
    pub(super) fn lookup(&self, num: u32) -> Option<Indexed<'_>> {
        let record = *self.records.get(num as usize)?;
        match record.kind {
            TAG_LEAF => Some(Indexed::Leaf),
            TAG_NODE => {
                let start = record.kids_start as usize;
                let end = start.checked_add(record.kids_len as usize)?;
                let kids = self.kids.get(start..end)?;
                let attrs = if record.attrs == NO_ATTRS {
                    None
                } else {
                    Some(self.attrs.get(record.attrs as usize)?)
                };
                Some(Indexed::Node(NodeRecord {
                    count: record.count,
                    kids,
                    attrs,
                }))
            }
            _ => None,
        }
    }

    /// Construye el índice si el tamaño de la tabla es razonable.
    pub(super) fn build(doc: &Document) -> Option<Self> {
        let max_num = doc.max_object_number();
        let entries = doc.object_count() as u64;
        let limit = u64::from(max_num) + 1;
        if limit > MAX_INDEX_OBJECTS {
            return None;
        }
        if limit > entries.max(1).saturating_mul(4).max(4096) {
            return None;
        }
        let streams = doc.compressed_streams();
        if streams.is_empty() {
            return None;
        }
        let mut outs = pool::parallel_map(streams.len(), |i| extract_stream(doc, streams[i]));
        let mut records = vec![Record::default(); max_num as usize + 1];
        let mut kids: Vec<ObjRef> = Vec::new();
        let mut attrs: Vec<NodeAttrs> = Vec::new();
        for out in &mut outs {
            let kids_base = u32::try_from(kids.len()).ok()?;
            let attrs_base = u32::try_from(attrs.len()).ok()?;
            kids.append(&mut out.kids);
            attrs.append(&mut out.attrs);
            if kids.len() > u32::MAX as usize || attrs.len() > u32::MAX as usize {
                return None;
            }
            for record in out.records.drain(..) {
                let kids_start = if record.kind == TAG_NODE {
                    kids_base.checked_add(record.kids_start)?
                } else {
                    0
                };
                let attrs_index = if record.attrs == NO_ATTRS {
                    NO_ATTRS
                } else {
                    attrs_base.checked_add(record.attrs)?
                };
                records[record.num as usize] = Record {
                    kind: record.kind,
                    kids_start,
                    kids_len: record.kids_len,
                    count: record.count,
                    attrs: attrs_index,
                };
            }
        }
        Some(Self {
            records,
            kids,
            attrs,
        })
    }
}

fn extract_stream(doc: &Document, stream_num: u32) -> StreamOut {
    let mut out = StreamOut::default();
    let Ok(stream) = doc.object_stream_for_index(stream_num) else {
        return out;
    };
    let data = &stream.data;
    let first = stream.first;
    let entries = &stream.pairs;
    let mut scratch = Scratch::default();
    for (idx, &(num, offset)) in entries.iter().enumerate() {
        let Ok(index) = u32::try_from(idx) else {
            break;
        };
        if doc.authoritative_compressed_location(num) != Some((stream_num, index)) {
            continue;
        }
        let Some(start) = first.checked_add(offset) else {
            continue;
        };
        let end = if idx + 1 < entries.len() {
            match first.checked_add(entries[idx + 1].1) {
                Some(end) => end,
                None => continue,
            }
        } else {
            data.len()
        };
        if start > end || end > data.len() {
            continue;
        }
        match scan_record(&data[start..end], &mut scratch) {
            ScanOutcome::Record(scanned) => {
                push_scanned(&mut out, num, &scanned, &scratch.kids);
            }
            ScanOutcome::NotCandidate | ScanOutcome::Invalid => {}
            ScanOutcome::Slow => {
                let mut lex = Lexer::new(&data[start..end], 0);
                let Ok(obj) = lex.parse_object() else {
                    continue;
                };
                let Obj::Dict(dict) = obj else {
                    continue;
                };
                if looks_like_page_node(&dict) {
                    extract_record(&mut out, num, &dict);
                }
            }
        }
    }
    out
}

fn push_scanned(out: &mut StreamOut, num: u32, scanned: &Scanned, kids: &[ObjRef]) {
    let Ok(kids_start) = u32::try_from(out.kids.len()) else {
        return;
    };
    let Ok(kids_len) = u32::try_from(kids.len()) else {
        return;
    };
    if kids_start.checked_add(kids_len).is_none() {
        return;
    }
    let attrs_index = match &scanned.attrs {
        Some(attrs) => {
            let Ok(index) = u32::try_from(out.attrs.len()) else {
                return;
            };
            out.attrs.push(attrs.clone());
            index
        }
        None => NO_ATTRS,
    };
    out.kids.extend_from_slice(kids);
    out.records.push(OutRecord {
        num,
        kind: scanned.kind,
        kids_start,
        kids_len,
        count: scanned.count,
        attrs: attrs_index,
    });
}

fn looks_like_page_node(dict: &Dict) -> bool {
    if let Some(Obj::Name(name)) = dict.get(b"Type")
        && (name.as_ref() == b"Page" || name.as_ref() == b"Pages")
    {
        return true;
    }
    [
        b"Kids".as_slice(),
        b"Contents",
        b"MediaBox",
        b"CropBox",
        b"Rotate",
        b"Resources",
        b"UserUnit",
    ]
    .iter()
    .any(|key| dict.get(key).is_some())
}

fn extract_record(out: &mut StreamOut, num: u32, dict: &Dict) {
    let kids_array = match dict.get(b"Kids") {
        None | Some(Obj::Null) => None,
        Some(Obj::Array(items)) => {
            if !items.iter().all(|item| item.as_ref().is_some()) {
                return;
            }
            Some(items)
        }
        Some(_) => return,
    };
    let Some(items) = kids_array else {
        push_scanned(
            out,
            num,
            &Scanned {
                kind: TAG_LEAF,
                count: 0,
                attrs: None,
            },
            &[],
        );
        return;
    };
    let count = match dict.get(b"Count") {
        Some(Obj::Int(n)) => match u32::try_from(*n) {
            Ok(count) => count,
            Err(_) => return,
        },
        _ => return,
    };
    let mut attrs = NodeAttrs::default();
    let mut any_attr = false;
    if let Some(value) = dict.get(b"MediaBox")
        && !matches!(value, Obj::Null)
    {
        let Some(rect) = index_rect(value) else {
            return;
        };
        attrs.media = Some(rect);
        any_attr = true;
    }
    if let Some(value) = dict.get(b"Rotate")
        && !matches!(value, Obj::Null)
    {
        let Some(rotate) = index_rotate(value) else {
            return;
        };
        attrs.rotate = Some(rotate);
        any_attr = true;
    }
    if let Some(value) = dict.get(b"Resources")
        && !matches!(value, Obj::Null)
    {
        let Obj::Dict(resources) = value else {
            return;
        };
        attrs.resources = Some(Arc::clone(resources));
        any_attr = true;
    }
    let mut kids = Vec::with_capacity(items.len());
    for item in items.iter() {
        if let Some(reference) = item.as_ref() {
            kids.push(reference);
        }
    }
    push_scanned(
        out,
        num,
        &Scanned {
            kind: TAG_NODE,
            count,
            attrs: if any_attr { Some(attrs) } else { None },
        },
        &kids,
    );
}

fn index_rect(value: &Obj) -> Option<Rect> {
    let Obj::Array(array) = value else {
        return None;
    };
    if array.len() != 4 {
        return None;
    }
    let mut values = [0.0f64; 4];
    for (i, item) in array.iter().enumerate() {
        let v = match item {
            Obj::Int(n) => *n as f64,
            Obj::Real(r) => *r,
            _ => return None,
        };
        if !v.is_finite() {
            return None;
        }
        values[i] = v;
    }
    Some(Rect::new(values[0], values[1], values[2], values[3]))
}

fn index_rotate(value: &Obj) -> Option<Rotate> {
    let Obj::Int(n) = value else {
        return None;
    };
    rotate_from_i64(*n)
}

fn rotate_from_i64(n: i64) -> Option<Rotate> {
    if n % 90 != 0 {
        return None;
    }
    match n.rem_euclid(360) {
        0 => Some(Rotate::Deg0),
        90 => Some(Rotate::Deg90),
        180 => Some(Rotate::Deg180),
        270 => Some(Rotate::Deg270),
        _ => None,
    }
}

#[derive(Default)]
struct Scratch {
    kids: Vec<ObjRef>,
}

struct Scanned {
    kind: u32,
    count: u32,
    attrs: Option<NodeAttrs>,
}

enum ScanOutcome {
    Record(Scanned),
    NotCandidate,
    Invalid,
    Slow,
}

fn is_white(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

fn is_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

enum Num {
    Int(i64),
    Real(f64),
}

fn parse_pdf_number(word: &[u8]) -> Option<Num> {
    let first = *word.first()?;
    let mut i = 0usize;
    let mut negative = false;
    if first == b'+' || first == b'-' {
        negative = first == b'-';
        i += 1;
    }
    let int_start = i;
    while i < word.len() && word[i].is_ascii_digit() {
        i += 1;
    }
    let int_end = i;
    let mut is_real = false;
    if i < word.len() && word[i] == b'.' {
        is_real = true;
        i += 1;
        while i < word.len() && word[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i != word.len() || (int_end == int_start && !is_real) {
        return None;
    }
    if is_real && int_end == int_start && i == int_end + 1 {
        return None;
    }
    if !is_real {
        let text = std::str::from_utf8(word).ok()?;
        let n: i64 = text.parse().ok()?;
        return Some(Num::Int(n));
    }
    let mut mantissa = 0u64;
    let mut frac_digits = 0u32;
    let mut after_point = false;
    for &b in word {
        match b {
            b'+' | b'-' if mantissa == 0 && !after_point => {}
            b'.' => after_point = true,
            b'0'..=b'9' => {
                mantissa = mantissa.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
                if mantissa > (1u64 << 53) {
                    return None;
                }
                if after_point {
                    frac_digits = frac_digits.checked_add(1)?;
                }
            }
            _ => return None,
        }
    }
    if frac_digits > 22 {
        return None;
    }
    let value = if frac_digits == 0 {
        mantissa as f64
    } else {
        mantissa as f64 / POW10[frac_digits as usize]
    };
    Some(Num::Real(if negative { -value } else { value }))
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn skip_white(&mut self) {
        loop {
            while self.pos < self.data.len() && is_white(self.data[self.pos]) {
                self.pos += 1;
            }
            if self.pos < self.data.len() && self.data[self.pos] == b'%' {
                self.pos += 1;
                while self.pos < self.data.len()
                    && self.data[self.pos] != b'\r'
                    && self.data[self.pos] != b'\n'
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn read_word(&mut self) -> &'a [u8] {
        let start = self.pos;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_white(b) || is_delimiter(b) {
                break;
            }
            self.pos += 1;
        }
        &self.data[start..self.pos]
    }

    fn scan_name_raw(&mut self) -> Result<&'a [u8], ()> {
        if self.data.get(self.pos) != Some(&b'/') {
            return Err(());
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_white(b) || is_delimiter(b) {
                break;
            }
            if b == b'#' {
                return Err(());
            }
            self.pos += 1;
        }
        Ok(&self.data[start..self.pos])
    }

    fn consume_null(&mut self) -> bool {
        self.skip_white();
        if self.data[self.pos..].starts_with(b"null") {
            let after = self.pos + 4;
            if self
                .data
                .get(after)
                .is_none_or(|b| is_white(*b) || is_delimiter(*b))
            {
                self.pos = after;
                return true;
            }
        }
        false
    }

    fn parse_number_token(&mut self) -> Option<Num> {
        self.skip_white();
        let before = self.pos;
        let word = self.read_word();
        if word.is_empty() {
            self.pos = before;
            return None;
        }
        parse_pdf_number(word)
    }

    fn parse_int_exact(&mut self) -> Option<i64> {
        match self.parse_number_token() {
            Some(Num::Int(n)) => Some(n),
            _ => None,
        }
    }

    fn skip_literal(&mut self) -> Result<(), ()> {
        if self.data.get(self.pos) != Some(&b'(') {
            return Err(());
        }
        self.pos += 1;
        let mut depth = 1usize;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            match b {
                b'\\' => {
                    if self.pos >= self.data.len() {
                        return Err(());
                    }
                    if self.data[self.pos] == b'\r' && self.data.get(self.pos + 1) == Some(&b'\n') {
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                    }
                }
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Err(())
    }

    fn skip_hex(&mut self) -> Result<(), ()> {
        if self.data.get(self.pos) != Some(&b'<') {
            return Err(());
        }
        self.pos += 1;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            if b == b'>' {
                return Ok(());
            }
            if is_white(b) {
                continue;
            }
            if !b.is_ascii_hexdigit() {
                return Err(());
            }
        }
        Err(())
    }

    fn try_ref_after(&mut self, after_first: usize) -> Option<usize> {
        let saved = self.pos;
        self.pos = after_first;
        self.skip_white();
        let word = self.read_word();
        let Some(Num::Int(generation)) = parse_pdf_number(word) else {
            self.pos = saved;
            return None;
        };
        if !(0..=i64::from(u16::MAX)).contains(&generation) {
            self.pos = saved;
            return None;
        }
        self.skip_white();
        let word = self.read_word();
        if word == b"R" {
            Some(self.pos)
        } else {
            self.pos = saved;
            None
        }
    }

    fn skip_value(&mut self, depth: usize) -> Result<(), ()> {
        self.skip_white();
        let b = *self.data.get(self.pos).ok_or(())?;
        match b {
            b'/' => {
                self.scan_name_raw()?;
                Ok(())
            }
            b'(' => self.skip_literal(),
            b'[' => {
                if depth >= MAX_LEXER_DEPTH {
                    return Err(());
                }
                self.pos += 1;
                loop {
                    self.skip_white();
                    match self.data.get(self.pos) {
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        Some(_) => self.skip_value(depth + 1)?,
                        None => return Err(()),
                    }
                }
            }
            b'<' => {
                if self.data.get(self.pos + 1) == Some(&b'<') {
                    if depth >= MAX_LEXER_DEPTH {
                        return Err(());
                    }
                    self.pos += 2;
                    loop {
                        self.skip_white();
                        match self.data.get(self.pos) {
                            Some(b'>') if self.data.get(self.pos + 1) == Some(&b'>') => {
                                self.pos += 2;
                                return Ok(());
                            }
                            Some(b'/') => {
                                self.scan_name_raw()?;
                                self.skip_white();
                                self.skip_value(depth + 1)?;
                            }
                            _ => return Err(()),
                        }
                    }
                } else {
                    self.skip_hex()
                }
            }
            b')' | b'>' | b']' | b'{' | b'}' => Err(()),
            _ => {
                let word = self.read_word();
                if word.is_empty() {
                    return Err(());
                }
                let after_word = self.pos;
                if let Some(parsed) = parse_pdf_number(word) {
                    if let Num::Int(n) = parsed
                        && (0..=i64::from(u32::MAX)).contains(&n)
                        && let Some(end) = self.try_ref_after(after_word)
                    {
                        self.pos = end;
                        return Ok(());
                    }
                    return Ok(());
                }
                if word == b"true" || word == b"false" || word == b"null" {
                    return Ok(());
                }
                Err(())
            }
        }
    }

    fn parse_reference(&mut self) -> Option<ObjRef> {
        let saved = self.pos;
        let Some(Num::Int(num)) = self.parse_number_token() else {
            self.pos = saved;
            return None;
        };
        if !(0..=i64::from(u32::MAX)).contains(&num) {
            self.pos = saved;
            return None;
        }
        let Some(Num::Int(generation)) = self.parse_number_token() else {
            self.pos = saved;
            return None;
        };
        if !(0..=i64::from(u16::MAX)).contains(&generation) {
            self.pos = saved;
            return None;
        }
        self.skip_white();
        let word = self.read_word();
        if word != b"R" {
            self.pos = saved;
            return None;
        }
        Some(ObjRef {
            num: num as u32,
            r#gen: generation as u16,
        })
    }

    fn parse_kids_array(&mut self, kids: &mut Vec<ObjRef>) -> Result<(), ()> {
        self.skip_white();
        if self.data.get(self.pos) != Some(&b'[') {
            return Err(());
        }
        self.pos += 1;
        loop {
            self.skip_white();
            match self.data.get(self.pos) {
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                Some(_) => {
                    let reference = self.parse_reference().ok_or(())?;
                    kids.push(reference);
                }
                None => return Err(()),
            }
        }
    }

    fn parse_rect_array(&mut self) -> Result<Rect, ()> {
        self.skip_white();
        if self.data.get(self.pos) != Some(&b'[') {
            return Err(());
        }
        self.pos += 1;
        let mut values = [0.0f64; 4];
        for slot in &mut values {
            let number = self.parse_number_token().ok_or(())?;
            let value = match number {
                Num::Int(n) => n as f64,
                Num::Real(r) => r,
            };
            if !value.is_finite() {
                return Err(());
            }
            *slot = value;
        }
        self.skip_white();
        if self.data.get(self.pos) != Some(&b']') {
            return Err(());
        }
        self.pos += 1;
        Ok(Rect::new(values[0], values[1], values[2], values[3]))
    }
}

fn scan_record(data: &[u8], scratch: &mut Scratch) -> ScanOutcome {
    let mut reader = Reader { data, pos: 0 };
    reader.skip_white();
    if !data[reader.pos..].starts_with(b"<<") {
        return ScanOutcome::NotCandidate;
    }
    reader.pos += 2;
    scratch.kids.clear();
    let mut other_relevant = false;
    let mut type_page = false;
    let mut kids_present = false;
    let mut count: Option<u32> = None;
    let mut count_bad = false;
    let mut media: Option<Rect> = None;
    let mut rotate: Option<Rotate> = None;

    loop {
        reader.skip_white();
        match data.get(reader.pos) {
            Some(b'>') if data.get(reader.pos + 1) == Some(&b'>') => break,
            Some(b'/') => {}
            _ => return ScanOutcome::Slow,
        }
        let key = match reader.scan_name_raw() {
            Ok(key) => key,
            Err(()) => return ScanOutcome::Slow,
        };
        reader.skip_white();
        match key {
            b"Type" => {
                if data.get(reader.pos) == Some(&b'/') {
                    match reader.scan_name_raw() {
                        Ok(name) => {
                            type_page = name == b"Page" || name == b"Pages";
                        }
                        Err(()) => return ScanOutcome::Slow,
                    }
                } else {
                    type_page = false;
                    if reader.skip_value(0).is_err() {
                        return ScanOutcome::Slow;
                    }
                }
            }
            b"Kids" => {
                other_relevant = true;
                scratch.kids.clear();
                if reader.consume_null() {
                    kids_present = false;
                } else if data.get(reader.pos) == Some(&b'[') {
                    if reader.parse_kids_array(&mut scratch.kids).is_err() {
                        return ScanOutcome::Invalid;
                    }
                    kids_present = true;
                } else {
                    return ScanOutcome::Invalid;
                }
            }
            b"Count" => {
                count = None;
                count_bad = false;
                if reader.consume_null() {
                    count_bad = true;
                } else {
                    match reader.parse_int_exact() {
                        Some(n) => match u32::try_from(n) {
                            Ok(value) => count = Some(value),
                            Err(_) => count_bad = true,
                        },
                        None => {
                            count_bad = true;
                            if reader.skip_value(0).is_err() {
                                return ScanOutcome::Slow;
                            }
                        }
                    }
                }
            }
            b"MediaBox" => {
                other_relevant = true;
                media = None;
                if !reader.consume_null() {
                    match reader.parse_rect_array() {
                        Ok(rect) => media = Some(rect),
                        Err(()) => return ScanOutcome::Invalid,
                    }
                }
            }
            b"Rotate" => {
                other_relevant = true;
                rotate = None;
                if !reader.consume_null() {
                    match reader.parse_int_exact().and_then(rotate_from_i64) {
                        Some(value) => rotate = Some(value),
                        None => return ScanOutcome::Invalid,
                    }
                }
            }
            b"Resources" => {
                other_relevant = true;
                if !reader.consume_null() {
                    return ScanOutcome::Slow;
                }
            }
            b"Contents" | b"CropBox" | b"UserUnit" => {
                other_relevant = true;
                if reader.skip_value(0).is_err() {
                    return ScanOutcome::Slow;
                }
            }
            _ => {
                if reader.skip_value(0).is_err() {
                    return ScanOutcome::Slow;
                }
            }
        }
    }

    let relevant = other_relevant || type_page;
    if !relevant {
        return ScanOutcome::NotCandidate;
    }
    if !kids_present {
        return ScanOutcome::Record(Scanned {
            kind: TAG_LEAF,
            count: 0,
            attrs: None,
        });
    }
    if count_bad || count.is_none() {
        return ScanOutcome::Invalid;
    }
    let attrs = if media.is_some() || rotate.is_some() {
        Some(NodeAttrs {
            media,
            rotate,
            resources: None,
        })
    } else {
        None
    };
    ScanOutcome::Record(Scanned {
        kind: TAG_NODE,
        count: count.unwrap(),
        attrs,
    })
}
