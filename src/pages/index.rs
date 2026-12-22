//! Índice estructural del árbol de páginas.
//!
//! Una pasada en paralelo por los object streams deja tablas planas por número
//! de objeto con solo lo que el recorrido necesita: si el objeto es una hoja o
//! un nodo, su `/Count`, sus hijos y los atributos propios que se heredan.

use crate::document::Document;
use crate::error::Error;
use crate::geom::Rect;
use crate::pages::{PageInfo, Rotate, leaf_page, parse_resources};
use crate::pool;
use crate::syntax::{Dict, Lexer, Obj, ObjRef};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TAG_LEAF: u32 = 1;
const TAG_NODE: u32 = 2;
const NO_ATTRS: u32 = u32::MAX;
/// Tamaño máximo de la tabla plana de registros.
const MAX_INDEX_OBJECTS: u64 = 8_000_000;
const MAX_LEXER_DEPTH: usize = 256;
/// Object streams seguidos que recorre un hilo antes de soltar sus páginas.
const RELEASE_CHUNK: usize = 16;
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
    pub crop: Option<Rect>,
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

/// Atributos heredables de un nodo de un object stream; `None` si alguno no
/// es directo o no tiene la forma habitual, y lo resuelve el camino general.
fn node_attrs(dict: &Dict) -> Option<Option<NodeAttrs>> {
    let mut attrs = NodeAttrs::default();
    let mut any_attr = false;
    if let Some(value) = dict.get(b"MediaBox")
        && !matches!(value, Obj::Null)
    {
        attrs.media = Some(index_rect(value)?);
        any_attr = true;
    }
    if let Some(value) = dict.get(b"CropBox")
        && !matches!(value, Obj::Null)
    {
        attrs.crop = Some(index_rect(value)?);
        any_attr = true;
    }
    if let Some(value) = dict.get(b"Rotate")
        && !matches!(value, Obj::Null)
    {
        attrs.rotate = Some(index_rotate(value)?);
        any_attr = true;
    }
    if let Some(value) = dict.get(b"Resources")
        && !matches!(value, Obj::Null)
    {
        let Obj::Dict(resources) = value else {
            return None;
        };
        attrs.resources = Some(Arc::clone(resources));
        any_attr = true;
    }
    Some(any_attr.then_some(attrs))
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
    let Some(attrs) = node_attrs(dict) else {
        return;
    };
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
            attrs,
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
    let mut attrs = NodeAttrs::default();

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
                attrs.media = None;
                if !reader.consume_null() {
                    match reader.parse_rect_array() {
                        Ok(rect) => attrs.media = Some(rect),
                        Err(()) => return ScanOutcome::Invalid,
                    }
                }
            }
            b"Rotate" => {
                other_relevant = true;
                attrs.rotate = None;
                if !reader.consume_null() {
                    match reader.parse_int_exact().and_then(rotate_from_i64) {
                        Some(value) => attrs.rotate = Some(value),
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
            b"CropBox" => {
                other_relevant = true;
                attrs.crop = None;
                if !reader.consume_null() {
                    match reader.parse_rect_array() {
                        Ok(rect) => attrs.crop = Some(rect),
                        Err(()) => return ScanOutcome::Slow,
                    }
                }
            }
            b"Contents" | b"UserUnit" => {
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
    let geometry = attrs.media.is_some() || attrs.crop.is_some() || attrs.rotate.is_some();
    let attrs = geometry.then_some(attrs);
    ScanOutcome::Record(Scanned {
        kind: TAG_NODE,
        count: count.unwrap(),
        attrs,
    })
}

const ZERO_REF: ObjRef = ObjRef { num: 0, r#gen: 0 };
/// Profundidades por trozo al validar la cadena en paralelo.
const VALIDATE_CHUNK: usize = 1 << 16;

/// Nodo de la cadena extraído en un trabajador; los atributos van aparte
/// porque casi ningún nodo los define.
#[derive(Clone, Copy)]
struct NodeOut {
    num: u32,
    count: u32,
    kid0: ObjRef,
    kid1: ObjRef,
    kids_len: u8,
}

/// Atributos heredables por profundidad, que casi ningún nodo define.
#[derive(Default)]
struct ChainAttrs {
    media: Vec<(u32, Rect)>,
    crops: Vec<(u32, Rect)>,
    rotates: Vec<(u32, Rotate)>,
    resources: Vec<(u32, Obj)>,
}

impl ChainAttrs {
    fn append(&mut self, other: &mut Self) {
        self.media.append(&mut other.media);
        self.crops.append(&mut other.crops);
        self.rotates.append(&mut other.rotates);
        self.resources.append(&mut other.resources);
    }
}

/// Lo que cada trabajador reutiliza de un object stream al siguiente: el
/// búfer descomprimido (sin ponerlo a cero), el índice de pares y los
/// atributos encontrados.
#[derive(Default)]
struct ChainScratch {
    data: Vec<u8>,
    pairs: Vec<(u32, u32)>,
    attrs: ChainAttrs,
}

/// Cadena que los trabajadores rellenan a la vez, una casilla por profundidad
/// (`total - /Count`). Así no hace falta juntar en serie un millón de nodos al
/// final. Las casillas se escriben con almacenamientos sueltos, que no esperan
/// a traer la línea de caché como haría un `compare_exchange`: un nodo
/// repetido no se detecta al escribir, sino al validar, porque entonces se
/// habrán colocado más nodos que profundidades.
struct SharedChain {
    total: u32,
    max_num: u32,
    /// Por profundidad: `[nodo, siguiente, página]`; las generaciones no nulas
    /// de las páginas se guardan aparte en `page_gens`.
    slots: Vec<[AtomicU32; 3]>,
    has_nonzero_gen: AtomicBool,
    page_gens: Mutex<Vec<(u32, u16)>>,
    /// Mapa de bits de los números de objeto que son nodos de la cadena.
    node_marks: Vec<AtomicU64>,
    placed: AtomicU64,
}

impl SharedChain {
    fn new(total: u32, max_num: u32) -> Self {
        let words = (max_num as usize / 64) + 1;
        Self {
            total,
            max_num,
            slots: (0..total)
                .map(|_| [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)])
                .collect(),
            has_nonzero_gen: AtomicBool::new(false),
            page_gens: Mutex::new(Vec::new()),
            node_marks: (0..words).map(|_| AtomicU64::new(0)).collect(),
            placed: AtomicU64::new(0),
        }
    }

    /// Coloca un nodo en su profundidad. Rechaza lo que la validación
    /// rechazaría de todos modos: el siguiente nodo vive en un object stream,
    /// así que su referencia tiene generación 0 y número no nulo.
    fn place(&self, node: NodeOut) -> bool {
        if node.count == 0 || node.count > self.total || node.num == 0 || node.num > self.max_num {
            return false;
        }
        let expected = if node.count == 1 { 1 } else { 2 };
        if u32::from(node.kids_len) != expected || node.kid0.num == 0 {
            return false;
        }
        let next = if node.kids_len == 2 {
            if node.kid1.r#gen != 0 || node.kid1.num == 0 {
                return false;
            }
            node.kid1.num
        } else {
            0
        };
        let depth = self.total - node.count;
        let slot = &self.slots[depth as usize];
        slot[0].store(node.num, Ordering::Relaxed);
        slot[1].store(next, Ordering::Relaxed);
        slot[2].store(node.kid0.num, Ordering::Relaxed);
        if node.kid0.r#gen != 0 {
            self.has_nonzero_gen.store(true, Ordering::Relaxed);
            self.page_gens
                .lock()
                .unwrap()
                .push((depth, node.kid0.r#gen));
        }
        let word = node.num as usize / 64;
        let bit = 1u64 << (node.num % 64);
        self.node_marks[word].fetch_or(bit, Ordering::Relaxed);
        true
    }

    fn is_node(&self, num: u32) -> bool {
        let word = num as usize / 64;
        let bit = 1u64 << (num % 64);
        self.node_marks
            .get(word)
            .is_some_and(|w| w.load(Ordering::Relaxed) & bit != 0)
    }

    /// Cada profundidad tiene nodo y página, la página no es un nodo y el
    /// nodo apunta al de la profundidad siguiente (o a ninguno al final).
    fn valid_at(&self, depth: usize) -> bool {
        let node = self.slots[depth][0].load(Ordering::Relaxed);
        let next = self.slots[depth][1].load(Ordering::Relaxed);
        let page = self.slots[depth][2].load(Ordering::Relaxed);
        if node == 0 || page == 0 || self.is_node(page) {
            return false;
        }
        match self.slots.get(depth + 1) {
            Some(following) => next == following[0].load(Ordering::Relaxed),
            None => next == 0,
        }
    }

    /// Con tantos nodos colocados como profundidades y todas ocupadas, cada
    /// profundidad tiene exactamente un nodo.
    fn validate(&self, root: ObjRef) -> bool {
        let first = self
            .slots
            .first()
            .map(|slot| slot[0].load(Ordering::Relaxed));
        if root.r#gen != 0
            || first != Some(root.num)
            || self.placed.load(Ordering::Relaxed) != u64::from(self.total)
        {
            return false;
        }
        let ok = AtomicBool::new(true);
        pool::parallel_chunks(self.slots.len(), VALIDATE_CHUNK, |_, range| {
            if ok.load(Ordering::Relaxed) && !range.into_iter().all(|depth| self.valid_at(depth)) {
                ok.store(false, Ordering::Relaxed);
            }
        });
        ok.into_inner()
    }

    fn page(&self, depth: usize) -> Option<ObjRef> {
        let slot = self.slots.get(depth)?;
        let num = slot[2].load(Ordering::Relaxed);
        let r#gen = if self.has_nonzero_gen.load(Ordering::Relaxed) {
            let target = depth as u32;
            self.page_gens
                .lock()
                .unwrap()
                .iter()
                .find(|&&(d, _)| d == target)
                .map_or(0, |&(_, g)| g)
        } else {
            0
        };
        Some(ObjRef { num, r#gen })
    }
}

/// Tiempos y cuentas de una construcción del índice de cadena, para medir
/// su reparto. Las sumas por object stream son tiempo de CPU de los hilos.
#[derive(Clone, Debug, Default)]
pub struct ChainProfile {
    /// Reserva de las casillas de la cadena, en serie.
    pub alloc: Duration,
    /// Pasada en paralelo por los object streams (pared).
    pub extract: Duration,
    /// Validación de la cadena, en paralelo.
    pub validate: Duration,
    /// Suma de inflados.
    pub inflate_cpu: Duration,
    /// Suma de lecturas del índice de pares de cada object stream.
    pub pairs_cpu: Duration,
    /// Suma de búsquedas de `/Kids` y análisis de nodos.
    pub scan_cpu: Duration,
    /// Tiempo ocupado de cada hilo, desde el arranque hasta su último object
    /// stream; la diferencia entre el más lento y el más rápido es la espera.
    pub worker_finish: Vec<Duration>,
    pub inflated_bytes: u64,
    pub objects: u64,
    pub nodes: u64,
    /// Object streams que no admitió el camino rápido.
    pub slow_streams: u64,
}

/// Acumuladores compartidos de `ChainProfile`.
pub(super) struct Probe {
    inflate_ns: AtomicU64,
    pairs_ns: AtomicU64,
    scan_ns: AtomicU64,
    inflated: AtomicU64,
    objects: AtomicU64,
    nodes: AtomicU64,
    slow_streams: AtomicU64,
    worker_finish_ns: Vec<AtomicU64>,
    serial: Mutex<[Duration; 3]>,
}

impl Probe {
    pub(super) fn new() -> Self {
        Self {
            inflate_ns: AtomicU64::new(0),
            pairs_ns: AtomicU64::new(0),
            scan_ns: AtomicU64::new(0),
            inflated: AtomicU64::new(0),
            objects: AtomicU64::new(0),
            nodes: AtomicU64::new(0),
            slow_streams: AtomicU64::new(0),
            worker_finish_ns: (0..pool::thread_count().max(1))
                .map(|_| AtomicU64::new(0))
                .collect(),
            serial: Mutex::new([Duration::ZERO; 3]),
        }
    }

    fn add(&self, counter: &AtomicU64, elapsed: Duration) {
        counter.fetch_add(elapsed.as_nanos() as u64, Ordering::Relaxed);
    }

    fn worker_done(&self, worker: usize, started: Instant) {
        let finish = started.elapsed().as_nanos() as u64;
        self.worker_finish_ns[worker].fetch_max(finish, Ordering::Relaxed);
    }

    fn set_serial(&self, alloc: Duration, extract: Duration, validate: Duration) {
        *self.serial.lock().unwrap() = [alloc, extract, validate];
    }

    pub(super) fn finish(&self) -> ChainProfile {
        let ns = |counter: &AtomicU64| Duration::from_nanos(counter.load(Ordering::Relaxed));
        let [alloc, extract, validate] = *self.serial.lock().unwrap();
        ChainProfile {
            alloc,
            extract,
            validate,
            inflate_cpu: ns(&self.inflate_ns),
            pairs_cpu: ns(&self.pairs_ns),
            scan_cpu: ns(&self.scan_ns),
            worker_finish: self.worker_finish_ns.iter().map(ns).collect(),
            inflated_bytes: self.inflated.load(Ordering::Relaxed),
            objects: self.objects.load(Ordering::Relaxed),
            nodes: self.nodes.load(Ordering::Relaxed),
            slow_streams: self.slow_streams.load(Ordering::Relaxed),
        }
    }
}

/// Índice de una cadena degenerada: la página `p` está en la profundidad
/// `p - 1` y el `/Count` de cada nodo la sitúa sin recorrer en serie.
pub(super) struct ChainIndex {
    chain: SharedChain,
    media: Vec<(u32, Rect)>,
    crops: Vec<(u32, Rect)>,
    rotates: Vec<(u32, Rotate)>,
    resources: Vec<(u32, Obj)>,
}

impl ChainIndex {
    /// Construye el índice solo si el árbol entero tiene forma de cadena
    /// `[hoja, nodo]` con un `/Count` por profundidad y todas las hojas
    /// apuntadas desde su nodo. Ante cualquier duda devuelve `None`.
    pub(super) fn build(doc: &Document, root: ObjRef, count: u32) -> Option<Self> {
        Self::build_probed(doc, root, count, None)
    }

    /// Igual que `build`, apuntando tiempos y cuentas en `probe` si lo hay.
    pub(super) fn build_probed(
        doc: &Document,
        root: ObjRef,
        count: u32,
        probe: Option<&Probe>,
    ) -> Option<Self> {
        // Cada profundidad necesita un objeto nodo distinto de la xref: un
        // `/Count` mayor no puede ser una cadena y no merece reservar casillas.
        if count == 0 || count as usize > doc.object_count() {
            return None;
        }
        let streams = doc.compressed_streams();
        if streams.is_empty() {
            return None;
        }
        let start = Instant::now();
        let chain = SharedChain::new(count, doc.max_object_number());
        let allocated = Instant::now();
        let attrs = extract_all(doc, &streams, &chain, probe);
        let extracted = Instant::now();
        let valid = attrs.is_some() && chain.validate(root);
        let validated = Instant::now();
        if let Some(probe) = probe {
            probe.set_serial(
                allocated - start,
                extracted - allocated,
                validated - extracted,
            );
        }
        let mut attrs = attrs.filter(|_| valid)?;
        attrs.media.sort_by_key(|(depth, _)| *depth);
        attrs.crops.sort_by_key(|(depth, _)| *depth);
        attrs.rotates.sort_by_key(|(depth, _)| *depth);
        attrs.resources.sort_by_key(|(depth, _)| *depth);
        Some(Self {
            chain,
            media: attrs.media,
            crops: attrs.crops,
            rotates: attrs.rotates,
            resources: attrs.resources,
        })
    }

    /// Resuelve una página de la cadena aplicando la herencia de sus ancestros.
    pub(super) fn page_info(&self, doc: &Document, number: u32) -> Result<PageInfo, Error> {
        let depth = number
            .checked_sub(1)
            .ok_or_else(|| Error::Invalid(format!("página {number} fuera de rango")))?;
        let page_ref = self
            .chain
            .page(depth as usize)
            .ok_or_else(|| Error::Invalid(format!("página {number} fuera de rango")))?;
        let mut inherited = NodeAttrs {
            media: latest(&self.media, depth).map(|(_, rect)| *rect),
            crop: latest(&self.crops, depth).map(|(_, rect)| *rect),
            rotate: latest(&self.rotates, depth).map(|(_, rotate)| *rotate),
            resources: self.nearest_resources(doc, depth)?,
        };
        let page_obj = doc.resolve(page_ref)?;
        let dict = page_obj
            .as_dict()
            .ok_or_else(|| Error::Invalid("nodo del árbol de páginas no es diccionario".into()))?;
        if let Some(kids) = dict.get(b"Kids")
            && !matches!(doc.deref(kids)?, Obj::Null)
        {
            return Err(Error::Invalid(
                "la página de la cadena tiene Kids no nulo".into(),
            ));
        }
        inherited.apply(doc, dict)?;
        leaf_page(doc, dict, inherited)
    }

    fn nearest_resources(&self, doc: &Document, depth: u32) -> Result<Option<Arc<Dict>>, Error> {
        let end = self.resources.partition_point(|(d, _)| *d <= depth);
        for (_, value) in self.resources[..end].iter().rev() {
            if matches!(doc.deref(value)?, Obj::Null) {
                continue;
            }
            return Ok(Some(parse_resources(doc, value)?));
        }
        Ok(None)
    }
}

fn latest<T>(defs: &[(u32, T)], depth: u32) -> Option<&(u32, T)> {
    let end = defs.partition_point(|(d, _)| *d <= depth);
    defs[..end].last()
}

const KIND_KIDS: u8 = 0;
const KIND_COUNT: u8 = 1;
const KIND_MEDIA: u8 = 2;
const KIND_ROTATE: u8 = 3;
const KIND_RESOURCES: u8 = 4;
const KIND_CROP: u8 = 5;

struct NodeAcc {
    has_kids: bool,
    kids: [ObjRef; 2],
    kids_len: u8,
    count: Option<u32>,
    media: Option<Rect>,
    crop: Option<Rect>,
    rotate: Option<Rotate>,
    resources: Option<Obj>,
    seen: [u8; 6],
    bad: bool,
}

impl Default for NodeAcc {
    fn default() -> Self {
        Self {
            has_kids: false,
            kids: [ZERO_REF; 2],
            kids_len: 0,
            count: None,
            media: None,
            crop: None,
            rotate: None,
            resources: None,
            seen: [0; 6],
            bad: false,
        }
    }
}

struct ScanState<'a> {
    doc: &'a Document,
    stream_num: u32,
    chain: &'a SharedChain,
    incremental: bool,
    pairs: &'a [(u32, u32)],
    first: usize,
    pair_idx: usize,
    last_parsed: Option<usize>,
    attrs: &'a mut ChainAttrs,
    placed: u64,
}

impl ScanState<'_> {
    fn kids_at(&mut self, data: &[u8], slash: usize) -> bool {
        let Some(relative) = slash.checked_sub(self.first) else {
            return false;
        };
        while self.pair_idx + 1 < self.pairs.len()
            && self.pairs[self.pair_idx + 1].1 as usize <= relative
        {
            self.pair_idx += 1;
        }
        if self.pair_idx >= self.pairs.len() || self.last_parsed == Some(self.pair_idx) {
            return self.last_parsed == Some(self.pair_idx) && self.pair_idx < self.pairs.len();
        }
        let start = self.first + self.pairs[self.pair_idx].1 as usize;
        let end = if self.pair_idx + 1 < self.pairs.len() {
            self.first + self.pairs[self.pair_idx + 1].1 as usize
        } else {
            data.len()
        };
        if start > end || end > data.len() || slash < start || slash >= end {
            return false;
        }
        let object = &data[start..end];
        let acc = parse_node_fast(object).map_or_else(|| parse_node_object(object), NodeAcc::from);
        let ok = self.finish_node(acc, self.pairs[self.pair_idx].0);
        self.last_parsed = Some(self.pair_idx);
        ok
    }

    fn finish_node(&mut self, mut acc: NodeAcc, num: u32) -> bool {
        if !acc.has_kids {
            return true;
        }
        if acc.bad || acc.kids_len == 0 || acc.kids_len > 2 {
            return false;
        }
        if self.incremental
            && self.doc.authoritative_compressed_location(num)
                != Some((self.stream_num, self.pair_idx as u32))
        {
            return true;
        }
        let Some(count) = acc.count else {
            return false;
        };
        let total = self.chain.total;
        if count == 0 || count > total {
            return false;
        }
        let depth = total - count;
        let placed = self.chain.place(NodeOut {
            num,
            count,
            kid0: acc.kids[0],
            kid1: acc.kids[1],
            kids_len: acc.kids_len,
        });
        if !placed {
            return false;
        }
        self.placed += 1;
        if let Some(rect) = acc.media {
            self.attrs.media.push((depth, rect));
        }
        if let Some(rect) = acc.crop {
            self.attrs.crops.push((depth, rect));
        }
        if let Some(rotate) = acc.rotate {
            self.attrs.rotates.push((depth, rotate));
        }
        if let Some(resources) = acc.resources.take() {
            self.attrs.resources.push((depth, resources));
        }
        true
    }
}

/// Recorre todos los object streams en paralelo, de uno en uno para que el
/// último trabajador no se quede con un trozo grande al final.
fn extract_all(
    doc: &Document,
    streams: &[u32],
    chain: &SharedChain,
    probe: Option<&Probe>,
) -> Option<ChainAttrs> {
    let incremental = doc.is_incremental();
    let scratches: Vec<Mutex<ChainScratch>> = (0..pool::thread_count().max(1))
        .map(|_| Mutex::default())
        .collect();
    let failed = AtomicBool::new(false);
    let started = Instant::now();
    pool::parallel_chunks(streams.len(), RELEASE_CHUNK, |worker, range| {
        if failed.load(Ordering::Relaxed) {
            return;
        }
        let worker = worker % scratches.len();
        let mut scratch = scratches[worker].lock().unwrap();
        for &stream_num in &streams[range.clone()] {
            let ok = extract_chain_stream(doc, stream_num, chain, incremental, &mut scratch, probe);
            if let Some(probe) = probe {
                probe.worker_done(worker, started);
            }
            if !ok {
                failed.store(true, Ordering::Relaxed);
                return;
            }
        }
        doc.release_streams(&streams[range]);
    });
    if failed.into_inner() {
        return None;
    }
    let mut attrs = ChainAttrs::default();
    for scratch in scratches {
        attrs.append(&mut scratch.into_inner().unwrap().attrs);
    }
    Some(attrs)
}

fn extract_chain_stream(
    doc: &Document,
    stream_num: u32,
    chain: &SharedChain,
    incremental: bool,
    scratch: &mut ChainScratch,
    probe: Option<&Probe>,
) -> bool {
    let ChainScratch { data, pairs, attrs } = scratch;
    let Some((len, first)) = load_chain_stream(doc, stream_num, data, pairs, probe) else {
        return false;
    };
    let scan_start = probe.map(|_| Instant::now());
    if len > u32::MAX as usize {
        return false;
    }
    let data = &data[..len];
    let mut state = ScanState {
        doc,
        stream_num,
        chain,
        incremental,
        pairs,
        first,
        pair_idx: 0,
        last_parsed: None,
        attrs,
        placed: 0,
    };
    let ok = scan_nodes(data, first.min(len), len, &mut state);
    if let (Some(probe), Some(scan_start)) = (probe, scan_start) {
        probe.add(&probe.scan_ns, scan_start.elapsed());
        probe.inflated.fetch_add(len as u64, Ordering::Relaxed);
        probe
            .objects
            .fetch_add(pairs.len() as u64, Ordering::Relaxed);
        probe.nodes.fetch_add(state.placed, Ordering::Relaxed);
    }
    if ok {
        chain.placed.fetch_add(state.placed, Ordering::Relaxed);
    }
    ok
}

const CLASS_WHITE: u8 = 1;
const CLASS_DELIMITER: u8 = 2;

/// Clase de cada byte para el camino rápido: una consulta en vez de una
/// cadena de comparaciones por byte. Coincide con `is_white` e `is_delimiter`.
const BYTE_CLASS: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let b = i as u8;
        if matches!(b, 0x00 | 0x09 | 0x0a | 0x0c | 0x0d | 0x20) {
            table[i] = CLASS_WHITE;
        }
        if matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        ) {
            table[i] = CLASS_DELIMITER;
        }
        i += 1;
    }
    table
};

/// Lo que el camino rápido saca de un nodo: sin atributos heredables, que
/// van siempre por el analizador general. Pequeño para no copiar un
/// `NodeAcc` entero por cada nodo.
struct FastAcc {
    has_kids: bool,
    kids: [ObjRef; 2],
    kids_len: u8,
    count: Option<u32>,
}

impl From<FastAcc> for NodeAcc {
    fn from(fast: FastAcc) -> Self {
        Self {
            has_kids: fast.has_kids,
            kids: fast.kids,
            kids_len: fast.kids_len,
            count: fast.count,
            ..Self::default()
        }
    }
}

/// Lector de bytes del camino rápido de nodos: solo acepta valores con la
/// forma habitual y devuelve `None` en cuanto algo no encaja.
struct FastNode<'a> {
    data: &'a [u8],
    pos: usize,
}

impl FastNode<'_> {
    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    #[inline]
    fn skip_ws(&mut self) -> usize {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|b| BYTE_CLASS[usize::from(b)] == CLASS_WHITE)
        {
            self.pos += 1;
        }
        self.pos - start
    }

    fn at_boundary(&self) -> bool {
        is_boundary_at(self.data, self.pos)
    }

    /// Entero sin signo seguido de blanco o delimitador, como `read_digits`.
    #[inline]
    fn digits(&mut self, max: u64) -> Option<u64> {
        let start = self.pos;
        let value = match self.data.get(start..start + 8).and_then(swar_digits) {
            Some((value, len)) => {
                self.pos += len;
                value
            }
            None => {
                let mut value = 0u64;
                while let Some(b) = self.peek().filter(u8::is_ascii_digit) {
                    value = value * 10 + u64::from(b - b'0');
                    if value > max {
                        return None;
                    }
                    self.pos += 1;
                }
                value
            }
        };
        (self.pos > start && value <= max && self.at_boundary()).then_some(value)
    }

    /// `num gen R` separados por blancos, como `parse_reference_fast` sin
    /// comentarios.
    #[inline]
    fn reference(&mut self) -> Option<ObjRef> {
        let num = self.digits(u64::from(u32::MAX))?;
        if self.skip_ws() == 0 {
            return None;
        }
        let generation = self.digits(u64::from(u16::MAX))?;
        if self.skip_ws() == 0 || self.peek()? != b'R' {
            return None;
        }
        self.pos += 1;
        if !self.at_boundary() {
            return None;
        }
        Some(ObjRef {
            num: num as u32,
            r#gen: generation as u16,
        })
    }

    /// `[` con una o dos referencias y `]`, como `parse_kids_fixed`.
    fn kids(&mut self, acc: &mut FastAcc) -> Option<()> {
        self.skip_ws();
        if self.peek()? != b'[' {
            return None;
        }
        self.pos += 1;
        loop {
            self.skip_ws();
            if self.peek()? == b']' {
                break;
            }
            let reference = self.reference()?;
            let slot = acc.kids.get_mut(usize::from(acc.kids_len))?;
            *slot = reference;
            acc.kids_len += 1;
        }
        acc.has_kids = acc.kids_len > 0;
        acc.has_kids.then_some(())
    }

    fn count(&mut self, acc: &mut FastAcc) -> Option<()> {
        self.skip_ws();
        acc.count = Some(self.digits(u64::from(u32::MAX))? as u32);
        Some(())
    }
}

/// Fin de un nombre o número: blanco, delimitador o fin de los datos.
fn is_boundary_at(data: &[u8], pos: usize) -> bool {
    data.get(pos)
        .is_none_or(|&b| BYTE_CLASS[usize::from(b)] != 0)
}

/// Ocho bytes desde `pos`, con ceros más allá del final.
fn load_word(data: &[u8], pos: usize) -> u64 {
    if let Some(bytes) = data.get(pos..pos.wrapping_add(8))
        && let Ok(bytes) = <[u8; 8]>::try_from(bytes)
    {
        return u64::from_le_bytes(bytes);
    }
    let mut bytes = [0u8; 8];
    let tail = data.get(pos..).unwrap_or(&[]);
    let n = tail.len().min(8);
    bytes[..n].copy_from_slice(&tail[..n]);
    u64::from_le_bytes(bytes)
}

/// Lee de una vez los dígitos iniciales de 8 bytes. Devuelve el valor y
/// cuántos dígitos hay (de 0 a 7), o `None` si los 8 son dígitos y el número
/// puede seguir. El primer byte no dígito es el más bajo con el bit alto en
/// `b - '0'` o en `b + 0x46`: los acarreos solo suben hacia bytes posteriores.
fn swar_digits(bytes: &[u8]) -> Option<(u64, usize)> {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let word = u64::from_le_bytes(bytes.try_into().ok()?);
    let values = word.wrapping_sub(0x3030_3030_3030_3030);
    let non_digit = (values | word.wrapping_add(0x4646_4646_4646_4646)) & HIGH;
    if non_digit == 0 {
        return None;
    }
    let len = (non_digit.trailing_zeros() / 8) as usize;
    if len == 0 {
        return Some((0, 0));
    }
    // Los dígitos pasan a los bytes altos; los bajos quedan como ceros a la
    // izquierda. Después se suman por parejas, cuartetos y octetos.
    let mut v = values << (8 * (8 - len));
    v = (v.wrapping_mul(10) + (v >> 8)) & 0x00ff_00ff_00ff_00ff;
    v = (v.wrapping_mul(100) + (v >> 16)) & 0x0000_ffff_0000_ffff;
    v = (v.wrapping_mul(10_000) + (v >> 32)) & 0x0000_0000_ffff_ffff;
    Some((v, len))
}

/// Bits altos en los bytes de `word` que pueden ser `/`. Puede marcar de más
/// algún byte tras un `/` verdadero, nunca de menos: hay que comprobarlos.
fn slash_candidates(word: u64) -> u64 {
    const SLASHES: u64 = 0x2f2f_2f2f_2f2f_2f2f;
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let x = word ^ SLASHES;
    x.wrapping_sub(ONES) & !x & HIGHS
}

const fn name_word(name: &[u8]) -> u64 {
    let mut word = 0u64;
    let mut i = 0;
    while i < name.len() {
        word |= (name[i] as u64) << (8 * i);
        i += 1;
    }
    word
}

/// Qué hace el camino rápido con el nombre que empieza tras un `/`.
enum FastName {
    Kids,
    Count,
    /// Nombre que `parse_node_object` también ignora.
    Other,
    /// Atributo heredable: lo analiza el analizador general.
    Inherited,
}

/// Compara el nombre con las claves que mira `parse_node_object` sin
/// recorrerlo byte a byte: ocho bytes de golpe y el byte que debe cerrarlo.
fn classify_name(data: &[u8], start: usize) -> FastName {
    const LOW4: u64 = 0xffff_ffff;
    const LOW5: u64 = 0xff_ffff_ffff;
    const LOW6: u64 = 0xffff_ffff_ffff;
    const LOW7: u64 = 0xff_ffff_ffff_ffff;
    let word = load_word(data, start);
    let ends_at = |len: usize| is_boundary_at(data, start + len);
    // La primera letra descarta de un golpe casi todos los nombres
    // (`/Type`, `/Pages`, `/Parent`...), cuyo orden cambia de un objeto a otro.
    let matched = match word as u8 {
        b'K' => (word & LOW4 == name_word(b"Kids") && ends_at(4)).then_some(FastName::Kids),
        b'C' if word & LOW7 == name_word(b"CropBox") => ends_at(7).then_some(FastName::Inherited),
        b'C' => (word & LOW5 == name_word(b"Count") && ends_at(5)).then_some(FastName::Count),
        b'M' => (word == name_word(b"MediaBox") && ends_at(8)).then_some(FastName::Inherited),
        b'R' => ((word & LOW6 == name_word(b"Rotate") && ends_at(6))
            || (word == name_word(b"Resource")
                && data.get(start + 8) == Some(&b's')
                && ends_at(9)))
        .then_some(FastName::Inherited),
        _ => None,
    };
    matched.unwrap_or(FastName::Other)
}

/// Mismo resultado que `parse_node_object`, que mira cada `/` del objeto como
/// comienzo de nombre e interpreta el valor de las claves que conoce, pero
/// sin recorrer el objeto byte a byte: los `/` se buscan de ocho en ocho y
/// solo se leen los valores de `/Kids` y `/Count`. Devuelve `None` (y el
/// llamador usa el analizador general) ante atributos heredables, claves
/// repetidas o valores con otra forma.
fn parse_node_fast(slice: &[u8]) -> Option<FastAcc> {
    let mut acc = FastAcc {
        has_kids: false,
        kids: [ZERO_REF; 2],
        kids_len: 0,
        count: None,
    };
    let mut seen_kids = false;
    let mut seen_count = false;
    let mut base = 0usize;
    while base < slice.len() {
        let mut mask = slash_candidates(load_word(slice, base));
        while mask != 0 {
            let at = base + (mask.trailing_zeros() / 8) as usize;
            mask &= mask - 1;
            if slice.get(at) != Some(&b'/') {
                continue;
            }
            let name_start = at + 1;
            match classify_name(slice, name_start) {
                FastName::Other => {}
                FastName::Inherited => return None,
                FastName::Kids if !seen_kids => {
                    seen_kids = true;
                    let mut reader = FastNode {
                        data: slice,
                        pos: name_start + 4,
                    };
                    reader.kids(&mut acc)?;
                }
                FastName::Count if !seen_count => {
                    seen_count = true;
                    let mut reader = FastNode {
                        data: slice,
                        pos: name_start + 5,
                    };
                    reader.count(&mut acc)?;
                }
                FastName::Kids | FastName::Count => return None,
            }
        }
        base += 8;
    }
    Some(acc)
}

fn parse_node_object(slice: &[u8]) -> NodeAcc {
    let mut acc = NodeAcc::default();
    let mut pos = 0usize;
    while pos < slice.len() {
        let Some(relative) = slice[pos..].iter().position(|&b| b == b'/') else {
            break;
        };
        let at = pos + relative;
        let name_start = at + 1;
        let mut end = name_start;
        while end < slice.len() && !is_white(slice[end]) && !is_delimiter(slice[end]) {
            end += 1;
        }
        let kind = match &slice[name_start..end] {
            b"Kids" => Some(KIND_KIDS),
            b"Count" => Some(KIND_COUNT),
            b"MediaBox" => Some(KIND_MEDIA),
            b"CropBox" => Some(KIND_CROP),
            b"Rotate" => Some(KIND_ROTATE),
            b"Resources" => Some(KIND_RESOURCES),
            _ => None,
        };
        if let Some(kind) = kind {
            apply_event(&mut acc, kind, &slice[end..]);
        }
        pos = end.max(at + 1);
    }
    acc
}

fn apply_event(acc: &mut NodeAcc, kind: u8, value: &[u8]) {
    let slot = &mut acc.seen[usize::from(kind)];
    *slot = slot.saturating_add(1);
    if *slot > 1 {
        acc.bad = true;
        return;
    }
    let mut reader = Reader {
        data: value,
        pos: 0,
    };
    reader.skip_white();
    match kind {
        KIND_KIDS => {
            if reader.consume_null() {
                acc.has_kids = false;
                acc.kids_len = 0;
            } else if value.get(reader.pos) == Some(&b'[') {
                acc.kids_len = 0;
                if reader
                    .parse_kids_fixed(&mut acc.kids, &mut acc.kids_len)
                    .is_err()
                {
                    acc.bad = true;
                } else {
                    acc.has_kids = true;
                }
            } else {
                acc.bad = true;
            }
        }
        KIND_COUNT => {
            if reader.consume_null() {
                acc.bad = true;
            } else {
                match parse_u32_token(&mut reader) {
                    Some(count) => acc.count = Some(count),
                    None => acc.bad = true,
                }
            }
        }
        KIND_MEDIA => {
            if !reader.consume_null() {
                match reader.parse_rect_array() {
                    Ok(rect) => acc.media = Some(rect),
                    Err(()) => acc.bad = true,
                }
            }
        }
        KIND_CROP => {
            if !reader.consume_null() {
                match reader.parse_rect_array() {
                    Ok(rect) => acc.crop = Some(rect),
                    Err(()) => acc.bad = true,
                }
            }
        }
        KIND_ROTATE => {
            if !reader.consume_null() {
                match reader.parse_int_exact().and_then(rotate_from_i64) {
                    Some(value) => acc.rotate = Some(value),
                    None => acc.bad = true,
                }
            }
        }
        KIND_RESOURCES => {
            if !reader.consume_null() {
                match reader.parse_resource_value() {
                    Some(value) => acc.resources = Some(value),
                    None => acc.bad = true,
                }
            }
        }
        _ => acc.bad = true,
    }
}

fn parse_u32_token(reader: &mut Reader<'_>) -> Option<u32> {
    reader.skip_white();
    let start = reader.pos;
    if reader.data.get(reader.pos).is_some_and(u8::is_ascii_digit) {
        let mut value = 0u64;
        while reader.pos < reader.data.len() && reader.data[reader.pos].is_ascii_digit() {
            value = value * 10 + u64::from(reader.data[reader.pos] - b'0');
            if value > u64::from(u32::MAX) {
                return None;
            }
            reader.pos += 1;
        }
        let next = reader.data.get(reader.pos).copied();
        if next.is_none_or(|b| is_white(b) || is_delimiter(b)) {
            return Some(value as u32);
        }
        reader.pos = start;
        return None;
    }
    match reader.parse_int_exact() {
        Some(n) => u32::try_from(n).ok(),
        None => None,
    }
}

/// Deja en `data[..len]` el contenido del object stream y en `pairs` su
/// índice; devuelve `(len, first)`.
fn load_chain_stream(
    doc: &Document,
    stream_num: u32,
    data: &mut Vec<u8>,
    pairs: &mut Vec<(u32, u32)>,
    probe: Option<&Probe>,
) -> Option<(usize, usize)> {
    if let Some(fast) = load_chain_stream_fast(doc, stream_num, data, pairs, probe) {
        return Some(fast);
    }
    if let Some(probe) = probe {
        probe.slow_streams.fetch_add(1, Ordering::Relaxed);
    }
    let stream = doc.object_stream_for_index(stream_num).ok()?;
    pairs.clear();
    for &(num, offset) in &stream.pairs {
        pairs.push((num, u32::try_from(offset).ok()?));
    }
    data.clear();
    data.extend_from_slice(&stream.data);
    Some((stream.data.len(), stream.first))
}

fn load_chain_stream_fast(
    doc: &Document,
    stream_num: u32,
    data: &mut Vec<u8>,
    pairs: &mut Vec<(u32, u32)>,
    probe: Option<&Probe>,
) -> Option<(usize, usize)> {
    let stream = doc.direct_stream(stream_num).ok()?;
    let dict = &stream.dict;
    let count = match dict.get(b"N") {
        Some(Obj::Int(n)) if *n >= 0 => usize::try_from(*n).ok()?,
        _ => return None,
    };
    let first = match dict.get(b"First") {
        Some(Obj::Int(n)) if *n >= 0 => usize::try_from(*n).ok()?,
        _ => return None,
    };
    let raw = doc.raw_stream(&stream).ok()?;
    let inflate_start = probe.map(|_| Instant::now());
    let len = inflate_object_stream(dict, raw, data)?;
    let pairs_start = probe.map(|_| Instant::now());
    if first > len {
        return None;
    }
    let parsed = parse_pairs_fast(&data[..first], count, first, len, pairs);
    if let (Some(probe), Some(inflate_start), Some(pairs_start)) =
        (probe, inflate_start, pairs_start)
    {
        probe.add(&probe.inflate_ns, pairs_start - inflate_start);
        probe.add(&probe.pairs_ns, pairs_start.elapsed());
    }
    parsed?;
    Some((len, first))
}

fn inflate_object_stream(dict: &Dict, raw: &[u8], out: &mut Vec<u8>) -> Option<usize> {
    let flate = match dict.get(b"Filter") {
        None | Some(Obj::Null) => false,
        Some(Obj::Name(name)) if name.as_ref() == b"FlateDecode" => true,
        Some(Obj::Array(items))
            if items.len() == 1 && items[0].as_name() == Some(b"FlateDecode") =>
        {
            true
        }
        _ => return None,
    };
    match dict.get(b"DecodeParms") {
        None | Some(Obj::Null) => {}
        _ => return None,
    }
    if !flate {
        out.clear();
        out.extend_from_slice(raw);
        return Some(raw.len());
    }
    crate::flate::inflate_reusing(raw, out).ok()
}

fn skip_ws_comment(data: &[u8], pos: &mut usize) {
    loop {
        while *pos < data.len() && is_white(data[*pos]) {
            *pos += 1;
        }
        if *pos < data.len() && data[*pos] == b'%' {
            while *pos < data.len() && data[*pos] != b'\r' && data[*pos] != b'\n' {
                *pos += 1;
            }
        } else {
            break;
        }
    }
}

/// Entero sin signo en `pos`, sin saltar nada antes.
fn read_u32_digits(data: &[u8], pos: &mut usize) -> Option<u32> {
    let start = *pos;
    if let Some((value, len)) = data.get(start..start + 8).and_then(swar_digits) {
        *pos += len;
        return (len > 0).then_some(value as u32);
    }
    let mut value = 0u64;
    while *pos < data.len() && data[*pos].is_ascii_digit() {
        value = value * 10 + u64::from(data[*pos] - b'0');
        if value > u64::from(u32::MAX) {
            return None;
        }
        *pos += 1;
    }
    if *pos == start {
        return None;
    }
    Some(value as u32)
}

/// Salta blancos y comentarios tras un número. Lo habitual es un solo
/// espacio, que se salta sin entrar en el bucle general.
fn skip_separator(data: &[u8], pos: &mut usize) {
    if data.get(*pos) == Some(&b' ') {
        *pos += 1;
    }
    if data.get(*pos).is_some_and(|&b| is_white(b) || b == b'%') {
        skip_ws_comment(data, pos);
    }
}

fn parse_pairs_fast(
    data: &[u8],
    count: usize,
    first: usize,
    total_len: usize,
    pairs: &mut Vec<(u32, u32)>,
) -> Option<()> {
    pairs.clear();
    if count > data.len() / 2 + 1 {
        return None;
    }
    pairs.reserve(count);
    let mut pos = 0usize;
    let mut previous = 0u32;
    skip_ws_comment(data, &mut pos);
    for _ in 0..count {
        let num = read_u32_digits(data, &mut pos)?;
        skip_separator(data, &mut pos);
        let offset = read_u32_digits(data, &mut pos)?;
        skip_separator(data, &mut pos);
        if offset < previous
            || usize::try_from(offset)
                .ok()
                .and_then(|o| first.checked_add(o))
                .is_none_or(|end| end > total_len)
        {
            return None;
        }
        previous = offset;
        pairs.push((num, offset));
    }
    (pos == data.len()).then_some(())
}

/// Bytes por bloque al buscar `K`: el compilador vectoriza la comparación del
/// bloque entero, y solo los bloques con alguna `K` se miran byte a byte.
const KIDS_BLOCK: usize = 32;

fn block_has_k(block: &[u8; KIDS_BLOCK]) -> bool {
    block.iter().fold(false, |found, &b| found | (b == b'K'))
}

fn is_kids_start(data: &[u8], end: usize, at: usize) -> bool {
    if at == 0 || data[at - 1] != b'/' {
        return false;
    }
    let after = at + 4;
    if after > end || data.get(at + 1..after) != Some(b"ids") {
        return false;
    }
    after == data.len()
        || data
            .get(after)
            .is_some_and(|&b| is_white(b) || is_delimiter(b))
}

fn next_kids(data: &[u8], mut pos: usize, end: usize) -> Option<usize> {
    while pos + KIDS_BLOCK <= end {
        let block: &[u8; KIDS_BLOCK] = data[pos..pos + KIDS_BLOCK].try_into().ok()?;
        if block_has_k(block) {
            for (lane, &b) in block.iter().enumerate() {
                if b == b'K' && is_kids_start(data, end, pos + lane) {
                    return Some(pos + lane - 1);
                }
            }
        }
        pos += KIDS_BLOCK;
    }
    while pos + 4 <= end {
        if data[pos] == b'K' && is_kids_start(data, end, pos) {
            return Some(pos - 1);
        }
        pos += 1;
    }
    None
}

fn scan_nodes(data: &[u8], from: usize, end: usize, state: &mut ScanState<'_>) -> bool {
    let mut pos = from;
    while let Some(slash) = next_kids(data, pos, end) {
        if !state.kids_at(data, slash) {
            return false;
        }
        pos = slash + 5;
    }
    true
}

impl Reader<'_> {
    fn parse_kids_fixed(&mut self, out: &mut [ObjRef; 2], len: &mut u8) -> Result<(), ()> {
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
                    let reference = self.parse_reference_fast().ok_or(())?;
                    if usize::from(*len) < out.len() {
                        out[usize::from(*len)] = reference;
                    }
                    *len = len.saturating_add(1);
                }
                None => return Err(()),
            }
        }
    }

    fn read_digits(&mut self) -> Option<u64> {
        let start = self.pos;
        let mut value = 0u64;
        while self.pos < self.data.len() && self.data[self.pos].is_ascii_digit() {
            value = value * 10 + u64::from(self.data[self.pos] - b'0');
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let next = self.data.get(self.pos).copied();
        if next.is_none_or(|b| is_white(b) || is_delimiter(b)) {
            Some(value)
        } else {
            self.pos = start;
            None
        }
    }

    fn parse_reference_fast(&mut self) -> Option<ObjRef> {
        self.skip_white();
        let saved = self.pos;
        let num = self.read_digits()?;
        if num > u64::from(u32::MAX) {
            self.pos = saved;
            return None;
        }
        self.skip_white();
        let generation = self.read_digits()?;
        if generation > u64::from(u16::MAX) {
            self.pos = saved;
            return None;
        }
        self.skip_white();
        if self.read_word() != b"R" {
            self.pos = saved;
            return None;
        }
        Some(ObjRef {
            num: num as u32,
            r#gen: generation as u16,
        })
    }

    fn parse_resource_value(&mut self) -> Option<Obj> {
        let b = *self.data.get(self.pos)?;
        if b.is_ascii_digit() || b == b'+' || b == b'-' {
            let saved = self.pos;
            if let Some(reference) = self.parse_reference_fast() {
                return Some(Obj::Ref(reference));
            }
            self.pos = saved;
            return None;
        }
        if b == b'<' && self.data.get(self.pos + 1) == Some(&b'<') {
            let start = self.pos;
            self.skip_value(0).ok()?;
            let mut lex = Lexer::new(&self.data[start..self.pos], 0);
            return match lex.parse_object().ok()? {
                Obj::Dict(dict) => Some(Obj::Dict(dict)),
                _ => None,
            };
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same_acc(fast: &NodeAcc, general: &NodeAcc) -> bool {
        !general.bad
            && fast.has_kids == general.has_kids
            && fast.kids_len == general.kids_len
            && fast.kids[..usize::from(fast.kids_len.min(2))]
                == general.kids[..usize::from(general.kids_len.min(2))]
            && fast.count == general.count
            && general.media.is_none()
            && general.crop.is_none()
            && general.rotate.is_none()
            && general.resources.is_none()
    }

    #[test]
    fn fast_node_parser_accepts_usual_shapes() {
        let usual: [&[u8]; 5] = [
            b"<< /Parent 535303 0 R /Type /Pages /Kids [2718123 0 R 561898 0 R] /Count 995166 >>",
            b"<</Count 986467/Parent 222541 0 R/Type/Pages/Kids[1666146 0 R 831548 0 R]>>",
            b"<<\n/Count 1\n/Type /Pages\n/Kids [2655028 0 R]\n/Parent 723752 0 R\n>>",
            b"<</Kids[1 0 R 2 0 R]/Count 4294967295>>",
            b"<</Kids [12345678 0 R 1 65535 R] /Count 7/Foo<</Bar/Baz>>>>",
        ];
        for body in usual {
            let fast = NodeAcc::from(parse_node_fast(body).expect("forma habitual"));
            assert!(same_acc(&fast, &parse_node_object(body)));
        }
    }

    #[test]
    fn fast_node_parser_defers_unusual_shapes() {
        let unusual: [&[u8]; 9] = [
            b"<< /Kids % c\n[1 0 R 2 0 R] /Count 3 >>",
            b"<< /Kids [1 0 R 2 0 R] /Count +3 >>",
            b"<< /Kids [1 0 R 2 0 R] /Count 3.0 >>",
            b"<< /Kids [1 0 R 2 0 R 3 0 R] /Count 3 >>",
            b"<< /Kids [] /Count 3 >>",
            b"<< /Kids null /Count 3 >>",
            b"<< /Kids [1 0 R 2 0 R] /Count 4294967296 >>",
            b"<< /Kids [1 0 R 2 0 R] /Count 3 /Kids [1 0 R] >>",
            b"<< /Kids [1 0 R 2 0 R] /Count 3 /MediaBox [0 0 1 1] >>",
        ];
        for body in unusual {
            assert!(
                parse_node_fast(body).is_none(),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    /// Generador congruencial para mezclar piezas de nodos en las pruebas.
    struct Lcg(u64);

    impl Lcg {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as usize % n
        }

        fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[self.below(items.len())]
        }
    }

    fn random_node(rng: &mut Lcg) -> String {
        let seps = [" ", "\n", "\t", "\r\n", "", "  ", "%c\n", "\0"];
        let numbers = [
            "0",
            "7",
            "42",
            "1234567",
            "12345678",
            "123456789",
            "4294967295",
            "4294967296",
            "99999999999",
            "+5",
            "-1",
            "3.0",
            "007",
        ];
        let generations = ["0", "00", "65535", "65536", "1"];
        let reference = |rng: &mut Lcg| {
            format!(
                "{}{}{}{}R",
                rng.pick(&numbers),
                rng.pick(&[" ", "\n", "", "  "]),
                rng.pick(&generations),
                rng.pick(&[" ", "\t", ""]),
            )
        };
        let kids_len = rng.below(4);
        let mut kids = String::from("[");
        for i in 0..kids_len {
            if i > 0 || rng.below(2) == 0 {
                kids.push_str(rng.pick(&seps));
            }
            kids.push_str(&reference(rng));
        }
        kids.push_str(rng.pick(&["]", " ]", "\n]"]));
        let kids_value = if rng.below(12) == 0 {
            "null".to_string()
        } else {
            kids
        };
        let mut entries = vec![
            format!("/Kids{}{kids_value}", rng.pick(&seps)),
            format!("/Count{}{}", rng.pick(&[" ", "", "\n"]), rng.pick(&numbers)),
            format!(
                "/Type{}{}",
                rng.pick(&seps),
                rng.pick(&["/Pages", "/Page", "/Kids"])
            ),
            format!("/Parent {}", reference(rng)),
        ];
        let extras = [
            "/MediaBox [0 0 1 1]",
            "/Rotate 90",
            "/Resources 5 0 R",
            "/Kids [1 0 R]",
            "/Count 9",
            "/Foo (a /Kids b)",
            "/Kidsx 3",
            "/Coun 3",
            "/MediaBoxes 1",
            "/Resourcesx 1",
            "/Rotat 1",
            "/Bar << /Count 2 >>",
        ];
        for _ in 0..rng.below(3) {
            entries.push(rng.pick(&extras).to_string());
        }
        for i in (1..entries.len()).rev() {
            let j = rng.below(i + 1);
            entries.swap(i, j);
        }
        let mut body = String::from("<<");
        for entry in &entries {
            body.push_str(rng.pick(&seps));
            body.push_str(entry);
        }
        body.push_str(rng.pick(&[">>", " >>", "\n>>\n", ">>  "]));
        body
    }

    #[test]
    fn fast_node_parser_matches_general_on_random_nodes() {
        let mut rng = Lcg(0x5eed);
        let mut accepted = 0;
        for _ in 0..200_000 {
            let body = random_node(&mut rng);
            let bytes = body.as_bytes();
            if let Some(fast) = parse_node_fast(bytes) {
                accepted += 1;
                let fast = NodeAcc::from(fast);
                assert!(same_acc(&fast, &parse_node_object(bytes)), "{body:?}");
            }
            // Recortes: el objeto puede acabar en cualquier byte del flujo.
            let cut = rng.below(bytes.len() + 1);
            if let Some(fast) = parse_node_fast(&bytes[..cut]) {
                let fast = NodeAcc::from(fast);
                assert!(
                    same_acc(&fast, &parse_node_object(&bytes[..cut])),
                    "{body:?} hasta {cut}"
                );
            }
        }
        assert!(
            accepted > 1_000,
            "el camino rápido casi nunca entra: {accepted}"
        );
    }

    #[test]
    fn swar_digits_matches_byte_loop() {
        let mut rng = Lcg(7);
        for _ in 0..100_000 {
            let mut bytes = [0u8; 8];
            for b in &mut bytes {
                *b = match rng.below(4) {
                    0 => b"0123456789 /]R\0\xff"[rng.below(16)],
                    _ => b'0' + rng.below(10) as u8,
                };
            }
            let len = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
            let value = bytes[..len]
                .iter()
                .fold(0u64, |v, &b| v * 10 + u64::from(b - b'0'));
            let expected = (len < 8).then_some((value, len));
            assert_eq!(swar_digits(&bytes), expected, "{bytes:?}");
        }
    }

    #[test]
    fn kids_search_matches_byte_search() {
        let mut rng = Lcg(11);
        for _ in 0..2_000 {
            let len = rng.below(200);
            let data: Vec<u8> = (0..len)
                .map(|_| b"/Kids K i d s/ \n["[rng.below(15)])
                .collect();
            let from = rng.below(len + 1);
            let mut expected = None;
            for at in from..len {
                if at + 4 <= len && data[at] == b'K' && is_kids_start(&data, len, at) {
                    expected = Some(at - 1);
                    break;
                }
            }
            assert_eq!(next_kids(&data, from, len), expected);
        }
    }

    /// Lo que acepta `Document::load_object_stream` en la cabecera de pares.
    fn lexer_pairs(header: &[u8], count: usize, total: usize) -> Option<Vec<(u32, u32)>> {
        let mut lex = Lexer::new(header, 0);
        let mut pairs = Vec::new();
        let mut previous = 0u32;
        for _ in 0..count {
            let num = match lex.next().ok()? {
                crate::syntax::Token::Int(n) => u32::try_from(n).ok()?,
                _ => return None,
            };
            let offset = match lex.next().ok()? {
                crate::syntax::Token::Int(n) => u32::try_from(n).ok()?,
                _ => return None,
            };
            if offset < previous || header.len() + offset as usize > total {
                return None;
            }
            previous = offset;
            pairs.push((num, offset));
        }
        Some(pairs)
    }

    #[test]
    fn fast_pairs_match_lexer_on_random_headers() {
        let mut rng = Lcg(0xa11);
        let seps = [" ", " ", " ", "  ", "\n", "\r\n", "\t", "%c\n", "\0", ""];
        let odd = ["+5", "3.0", "a", "4294967296", "12345678", "-1", "007"];
        let mut accepted = 0;
        for _ in 0..50_000 {
            let count = rng.below(6);
            let mut header = String::from(rng.pick(&["", " ", "%x\n"]));
            let mut offset = 0u32;
            for _ in 0..count * 2 {
                let token = if rng.below(40) == 0 {
                    rng.pick(&odd).to_string()
                } else {
                    offset += rng.below(3) as u32;
                    offset.to_string()
                };
                header.push_str(&token);
                header.push_str(rng.pick(&seps));
            }
            let bytes = header.as_bytes();
            let total = bytes.len() + 64;
            let mut fast = Vec::new();
            if parse_pairs_fast(bytes, count, bytes.len(), total, &mut fast).is_some() {
                accepted += 1;
                assert_eq!(lexer_pairs(bytes, count, total), Some(fast), "{header:?}");
            }
        }
        assert!(accepted > 10_000, "aceptadas {accepted}");
    }
}
