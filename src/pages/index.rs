//! Índice estructural del árbol de páginas.
//!
//! Una pasada en paralelo por los object streams deja tablas planas por número
//! de objeto con solo lo que el recorrido necesita: si el objeto es una hoja o
//! un nodo, su `/Count`, sus hijos y los atributos propios que se heredan.

use crate::document::Document;
use crate::error::Error;
use crate::geom::Rect;
use crate::pages::{
    PageInfo, Rotate, parse_contents, parse_group_value, parse_rect, parse_resources, parse_rotate,
    parse_user_unit,
};
use crate::pool;
use crate::syntax::{Dict, Lexer, Obj, ObjRef};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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

const ZERO_REF: ObjRef = ObjRef { num: 0, r#gen: 0 };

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

#[derive(Default)]
struct StreamExtract {
    nodes: Vec<NodeOut>,
    media: Vec<(u32, Rect)>,
    rotates: Vec<(u32, Rotate)>,
    resources: Vec<(u32, Obj)>,
    ok: bool,
}

/// Índice de una cadena degenerada: la página `p` está en la profundidad
/// `p - 1` y el `/Count` de cada nodo la sitúa sin recorrer en serie.
pub(super) struct ChainIndex {
    pages: Vec<ObjRef>,
    media: Vec<(u32, Rect)>,
    rotates: Vec<(u32, Rotate)>,
    resources: Vec<(u32, Obj)>,
}

impl ChainIndex {
    /// Construye el índice solo si el árbol entero tiene forma de cadena
    /// `[hoja, nodo]` con un `/Count` por profundidad y todas las hojas
    /// apuntadas desde su nodo. Ante cualquier duda devuelve `None`.
    pub(super) fn build(doc: &Document, root: ObjRef, count: u32) -> Option<Self> {
        let streams = doc.compressed_streams();
        if streams.is_empty() || count == 0 {
            return None;
        }
        let max_num = doc.max_object_number() as usize;
        let incremental = doc.is_incremental();
        let collected = Mutex::new(Vec::<StreamExtract>::new());
        let failed = AtomicBool::new(false);
        pool::parallel_chunks(streams.len(), 4, |_, range| {
            if failed.load(Ordering::Relaxed) {
                return;
            }
            let mut chunk_out = StreamExtract {
                ok: true,
                ..StreamExtract::default()
            };
            for &stream_num in &streams[range] {
                let part = extract_chain_stream(doc, stream_num, count, incremental);
                if !part.ok {
                    failed.store(true, Ordering::Relaxed);
                    return;
                }
                if failed.load(Ordering::Relaxed) {
                    return;
                }
                chunk_out.nodes.extend(part.nodes);
                chunk_out.media.extend(part.media);
                chunk_out.rotates.extend(part.rotates);
                chunk_out.resources.extend(part.resources);
            }
            collected.lock().unwrap().push(chunk_out);
        });
        if failed.load(Ordering::Relaxed) {
            return None;
        }
        let mut outs = collected.into_inner().unwrap();
        let mut merged = merge_chain(nodes_capacity(count), max_num, &mut outs)?;
        if root.r#gen != 0 || merged.nodes.first() != Some(&root) {
            return None;
        }
        if !validate_chain(&merged.pages, &merged.nodes, &merged.next, &merged.is_node) {
            return None;
        }
        merged.media.sort_by_key(|(depth, _)| *depth);
        merged.rotates.sort_by_key(|(depth, _)| *depth);
        merged.resources.sort_by_key(|(depth, _)| *depth);
        Some(Self {
            pages: merged.pages,
            media: merged.media,
            rotates: merged.rotates,
            resources: merged.resources,
        })
    }

    /// Resuelve una página de la cadena aplicando la herencia de sus ancestros.
    pub(super) fn page_info(&self, doc: &Document, number: u32) -> Result<PageInfo, Error> {
        let depth = number
            .checked_sub(1)
            .ok_or_else(|| Error::Invalid(format!("página {number} fuera de rango")))?;
        let page_ref = *self
            .pages
            .get(depth as usize)
            .ok_or_else(|| Error::Invalid(format!("página {number} fuera de rango")))?;
        let mut inherited_media = latest(&self.media, depth).map(|(_, rect)| *rect);
        let mut inherited_rotate = latest(&self.rotates, depth).map(|(_, rotate)| *rotate);
        let mut inherited_resources = self.nearest_resources(doc, depth)?;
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
        apply_page_attrs(
            doc,
            dict,
            &mut inherited_media,
            &mut inherited_rotate,
            &mut inherited_resources,
        )?;
        let media_box = inherited_media.ok_or(Error::Missing("MediaBox"))?;
        let rotate = inherited_rotate.unwrap_or(Rotate::Deg0);
        let resources = inherited_resources.unwrap_or_else(|| Arc::new(Dict::new()));
        let user_unit = parse_user_unit(doc, dict)?;
        let contents = parse_contents(doc, dict)?;
        let group = parse_group_value(doc, dict.get(b"Group"))?;
        Ok(PageInfo {
            media_box,
            rotate,
            user_unit,
            resources,
            contents,
            group,
        })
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

struct ChainArrays {
    pages: Vec<ObjRef>,
    nodes: Vec<ObjRef>,
    next: Vec<ObjRef>,
    is_node: Vec<bool>,
    media: Vec<(u32, Rect)>,
    rotates: Vec<(u32, Rotate)>,
    resources: Vec<(u32, Obj)>,
}

fn nodes_capacity(count: u32) -> usize {
    count as usize
}

fn merge_chain(total: usize, max_num: usize, outs: &mut [StreamExtract]) -> Option<ChainArrays> {
    let mut pages = vec![ZERO_REF; total];
    let mut nodes = vec![ZERO_REF; total];
    let mut next = vec![ZERO_REF; total];
    let mut is_node = vec![false; max_num + 1];
    let mut media = Vec::new();
    let mut rotates = Vec::new();
    let mut resources = Vec::new();
    for out in outs.iter_mut() {
        if !out.ok {
            return None;
        }
        media.append(&mut out.media);
        rotates.append(&mut out.rotates);
        resources.append(&mut out.resources);
        for node in out.nodes.drain(..) {
            if !place_node(
                node,
                total as u32,
                max_num,
                &mut pages,
                &mut nodes,
                &mut next,
                &mut is_node,
            ) {
                return None;
            }
        }
    }
    Some(ChainArrays {
        pages,
        nodes,
        next,
        is_node,
        media,
        rotates,
        resources,
    })
}

fn latest<T>(defs: &[(u32, T)], depth: u32) -> Option<&(u32, T)> {
    let end = defs.partition_point(|(d, _)| *d <= depth);
    defs[..end].last()
}

fn apply_page_attrs(
    doc: &Document,
    dict: &Dict,
    media: &mut Option<Rect>,
    rotate: &mut Option<Rotate>,
    resources: &mut Option<Arc<Dict>>,
) -> Result<(), Error> {
    if let Some(v) = dict.get(b"MediaBox")
        && !matches!(doc.deref(v)?, Obj::Null)
    {
        *media = Some(parse_rect(doc, v)?);
    }
    if let Some(v) = dict.get(b"Rotate")
        && !matches!(doc.deref(v)?, Obj::Null)
    {
        *rotate = Some(parse_rotate(doc, v)?);
    }
    if let Some(v) = dict.get(b"Resources")
        && !matches!(doc.deref(v)?, Obj::Null)
    {
        *resources = Some(parse_resources(doc, v)?);
    }
    Ok(())
}

fn place_node(
    node: NodeOut,
    total: u32,
    max_num: usize,
    pages: &mut [ObjRef],
    nodes: &mut [ObjRef],
    next: &mut [ObjRef],
    is_node: &mut [bool],
) -> bool {
    if node.count == 0 || node.count > total || node.num as usize > max_num {
        return false;
    }
    let expected = if node.count == 1 { 1 } else { 2 };
    if node.kids_len as u32 != expected {
        return false;
    }
    let depth = (total - node.count) as usize;
    if nodes[depth].num != 0 {
        return false;
    }
    is_node[node.num as usize] = true;
    nodes[depth] = ObjRef {
        num: node.num,
        r#gen: 0,
    };
    pages[depth] = node.kid0;
    next[depth] = if node.kids_len == 2 {
        node.kid1
    } else {
        ZERO_REF
    };
    true
}

fn validate_chain(pages: &[ObjRef], nodes: &[ObjRef], next: &[ObjRef], is_node: &[bool]) -> bool {
    let total = pages.len();
    for depth in 0..total {
        if nodes[depth].num == 0 || pages[depth].num == 0 {
            return false;
        }
        let page_num = pages[depth].num as usize;
        if page_num < is_node.len() && is_node[page_num] {
            return false;
        }
        if depth + 1 < total {
            if next[depth] != nodes[depth + 1] {
                return false;
            }
        } else if next[depth].num != 0 {
            return false;
        }
    }
    true
}

const KIND_KIDS: u8 = 0;
const KIND_COUNT: u8 = 1;
const KIND_MEDIA: u8 = 2;
const KIND_ROTATE: u8 = 3;
const KIND_RESOURCES: u8 = 4;

struct NodeAcc {
    has_kids: bool,
    kids: [ObjRef; 2],
    kids_len: u8,
    count: Option<u32>,
    media: Option<Rect>,
    rotate: Option<Rotate>,
    resources: Option<Obj>,
    seen: [u8; 5],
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
            rotate: None,
            resources: None,
            seen: [0; 5],
            bad: false,
        }
    }
}

struct ScanState<'a> {
    doc: &'a Document,
    stream_num: u32,
    total: u32,
    incremental: bool,
    pairs: &'a [(u32, u32)],
    first: usize,
    pair_idx: usize,
    last_parsed: Option<usize>,
    out: StreamExtract,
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
        let acc = parse_node_object(&data[start..end]);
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
        if count == 0 || count > self.total {
            return false;
        }
        let depth = self.total - count;
        self.out.nodes.push(NodeOut {
            num,
            count,
            kid0: acc.kids[0],
            kid1: acc.kids[1],
            kids_len: acc.kids_len,
        });
        if let Some(rect) = acc.media {
            self.out.media.push((depth, rect));
        }
        if let Some(rotate) = acc.rotate {
            self.out.rotates.push((depth, rotate));
        }
        if let Some(resources) = acc.resources.take() {
            self.out.resources.push((depth, resources));
        }
        true
    }
}

fn extract_chain_stream(
    doc: &Document,
    stream_num: u32,
    total: u32,
    incremental: bool,
) -> StreamExtract {
    let mut out = StreamExtract::default();
    let Some((data, first, pairs)) = load_chain_stream(doc, stream_num) else {
        return out;
    };
    out.ok = true;
    if data.len() > u32::MAX as usize {
        return failed_extract();
    }
    let mut state = ScanState {
        doc,
        stream_num,
        total,
        incremental,
        pairs: &pairs,
        first,
        pair_idx: 0,
        last_parsed: None,
        out,
    };
    if !scan_nodes(&data, first.min(data.len()), data.len(), &mut state) {
        return failed_extract();
    }
    state.out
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

fn failed_extract() -> StreamExtract {
    StreamExtract {
        ok: false,
        ..StreamExtract::default()
    }
}

type ChainStream = (Vec<u8>, usize, Vec<(u32, u32)>);

fn load_chain_stream(doc: &Document, stream_num: u32) -> Option<ChainStream> {
    if let Some(fast) = load_chain_stream_fast(doc, stream_num) {
        return Some(fast);
    }
    let stream = doc.object_stream_for_index(stream_num).ok()?;
    let mut pairs = Vec::with_capacity(stream.pairs.len());
    for &(num, offset) in &stream.pairs {
        pairs.push((num, u32::try_from(offset).ok()?));
    }
    Some((stream.data.to_vec(), stream.first, pairs))
}

fn load_chain_stream_fast(doc: &Document, stream_num: u32) -> Option<ChainStream> {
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
    let data = inflate_object_stream(dict, raw)?;
    if first > data.len() {
        return None;
    }
    let pairs = parse_pairs_fast(&data[..first], count, first, data.len())?;
    Some((data, first, pairs))
}

fn inflate_object_stream(dict: &Dict, raw: &[u8]) -> Option<Vec<u8>> {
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
        return Some(raw.to_vec());
    }
    crate::flate::inflate(raw, None).ok()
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

fn read_u32_fast(data: &[u8], pos: &mut usize) -> Option<u32> {
    skip_ws_comment(data, pos);
    let start = *pos;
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

fn parse_pairs_fast(
    data: &[u8],
    count: usize,
    first: usize,
    total_len: usize,
) -> Option<Vec<(u32, u32)>> {
    if count > data.len() / 2 + 1 {
        return None;
    }
    let mut pos = 0usize;
    let mut pairs = Vec::with_capacity(count);
    let mut previous = 0u32;
    for _ in 0..count {
        let num = read_u32_fast(data, &mut pos)?;
        let offset = read_u32_fast(data, &mut pos)?;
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
    skip_ws_comment(data, &mut pos);
    if pos != data.len() {
        return None;
    }
    Some(pairs)
}

fn kids_byte_mask(word: u64) -> u64 {
    const K_BYTES: u64 = 0x4b4b_4b4b_4b4b_4b4b;
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let x = word ^ K_BYTES;
    x.wrapping_sub(ONES) & !x & HIGHS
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
    while pos + 8 <= end {
        let word = u64::from_le_bytes([
            data[pos],
            data[pos + 1],
            data[pos + 2],
            data[pos + 3],
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
        ]);
        let mut mask = kids_byte_mask(word);
        while mask != 0 {
            let lane = (mask.trailing_zeros() / 8) as usize;
            let at = pos + lane;
            if is_kids_start(data, end, at) {
                return Some(at - 1);
            }
            mask &= mask - 1;
        }
        pos += 8;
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
